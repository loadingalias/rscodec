//! The x86-64 kernels of the Zstd sequence loop. `sequences`, for a CPU with BMI2, decodes and copies the sequences
//! of the portable loop in the same order, with the same tables and repeat offsets, while each sequence has 16 block
//! bytes below the reader and passes the checks of `wild::Cursor`. It stops before any other sequence and before
//! the last one, and the portable loop continues from the same state.
//!
//! The stages of a frame use the two halves of that kernel. `decode` runs the same decode and stores each sequence,
//! and `copies` loads each sequence and runs the same copies. The three kernels share the text of each half.
//!
//! `sequences` holds 15 values in registers. Rust does not lend `rbx` and `rbp` to `asm!`, so the kernel saves them,
//! takes its values from a frame, and keeps the cold ones on the stack.
//!
//! | Register | Value |
//! | --- | --- |
//! | `r8`, `rcx`, `r9` | the stream word, its unread bits, and its address |
//! | `r10`, `r11`, `r12` | the literal-length, match-length, and offset states |
//! | `r13` | the tables |
//! | `r14` | the first repeat offset, which is the distance of the last sequence |
//! | `rdi`, `rsi` | the output and the literals |
//! | `r15` | the sequences left, less one |
//! | `rax`, `rdx`, `rbx`, `rbp` | scratch: `rbx` and `rbp` hold the literal and match lengths of a sequence |

use core::{arch::asm, mem::offset_of, ptr};

use super::super::bmi2;
use super::super::entropy::{Cell, Reverse};
use super::stage::{Bounds, LESS_MAX, Sequence};
use super::wild::Cursor;
use super::{Exit, Seat, Tables, WILD};

/// The values of a run of `sequences` or of `decode`, which has no output: its `op` is the next sequence.
#[repr(C)]
struct Frame {
    /// The address of the stream word, and its unread bits: 64 less the bits read.
    ip: *const u8,
    rem: u64,
    states: [usize; 3],
    tables: *const Tables,
    repeats: [usize; 3],
    op: *mut u8,
    lit: *const u8,
    /// The sequences left, less one.
    left: usize,
    /// The lowest word address that a sequence may start at, with 16 readable bytes below it.
    floor: *const u8,
    /// The highest literal address after a sequence's literals: 32 bytes before the end of the literal slice.
    lend: *const u8,
    limit: *mut u8,
    base: *mut u8,
    window: usize,
    spread: *const [i64; 18],
    /// How the kernel ended, and the literal length and the match length of a sequence for the exact path.
    exit: usize,
    n: usize,
    length: usize,
}

/// libzstd's spread of a short match, for distances 0 to 8: what the source moves before its second four bytes, then
/// what it moves after them. Distances from 8 on take the row of a plain copy.
static SPREAD: [i64; 18] = [0, 1, 2, 1, 4, 4, 4, 4, 4, 0, 0, 0, 1, 0, -1, -2, -3, 4];

// The stack of the kernel: the frame, the second and third repeat offsets, and the cold values.
const FRAME: usize = 0;
const R1: usize = 8;
const R2: usize = 16;
const FLOOR: usize = 24;
const LEND: usize = 32;
const LIMIT: usize = 40;
const BASE: usize = 48;
const WINDOW: usize = 56;
const SPREAD_AT: usize = 64;
const STACK: usize = 72;

/// `$dst` = the code's base plus its extra bits, read from the word. `$d` is the low half of `$dst`, `$b` its low
/// byte, `$state` the state register, and `$table` the name of the table's offsets.
macro_rules! value {
    ($dst:literal, $d:literal, $b:literal, $state:literal, $table:literal) => {
        concat!(
            "   movzx ",
            $d,
            ", byte ptr [r13 + ",
            $state,
            "*8 + {",
            $table,
            "_EXTRA}]
                sub cl, ",
            $b,
            "
                shrx rdx, r8, rcx
                bzhi ",
            $dst,
            ", rdx, ",
            $dst,
            "
                add ",
            $d,
            ", dword ptr [r13 + ",
            $state,
            "*8 + {",
            $table,
            "_BASE}]
            "
        )
    };
}

/// `Reverse::reload` far from the stream start: move back by the whole bytes read. `$t` and `$d` are a scratch
/// register and its low half.
macro_rules! reload {
    ($t:literal, $d:literal) => {
        concat!(
            "   mov ",
            $d,
            ", 64
                sub ",
            $d,
            ", ecx
                shr ",
            $d,
            ", 3
                sub r9, ",
            $t,
            "
                lea ecx, [rcx + ",
            $t,
            "*8]
                mov r8, qword ptr [r9]
            "
        )
    };
}

/// The next state of `$state`: its bits, read into `rbx` from the word at the position in `$at` with the width in
/// `$width`, plus the next state of its cell.
macro_rules! state {
    ($state:literal, $table:literal, $at:literal, $width:literal) => {
        concat!(
            "   shrx rbx, r8, ",
            $at,
            "
                bzhi rbx, rbx, ",
            $width,
            "
                movzx eax, word ptr [r13 + ",
            $state,
            "*8 + {",
            $table,
            "_NEXT}]
                lea ",
            $state,
            ", [rax + rbx]
            "
        )
    };
}

/// The three next states and the reload that end each sequence but the last, with `rax`, `rdx`, `rbx`, and `rbp` as
/// scratch. The offset state is the last field of a sequence and the first that the next sequence needs. Its position
/// is the position after the extra bits less the sum of the three widths, which does not wait on the other states.
macro_rules! advance {
    () => {
        concat!(
            "   movzx eax, byte ptr [r13 + r10*8 + {LL_BITS}]
                movzx edx, byte ptr [r13 + r11*8 + {ML_BITS}]
                lea ebp, [rax + rdx]
                add bpl, byte ptr [r13 + r12*8 + {OF_BITS}]
                mov ebx, ecx
                sub ebx, eax
                shrx rbx, r8, rbx
                bzhi rbx, rbx, rax
                movzx eax, word ptr [r13 + r10*8 + {LL_NEXT}]
                lea r10, [rax + rbx]
                sub ecx, ebp
                movzx ebp, byte ptr [r13 + r12*8 + {OF_BITS}]
            ",
            state!("r12", "OF", "rcx", "rbp"),
            "   add ebp, ecx
            ",
            state!("r11", "ML", "rbp", "rdx"),
            reload!("rax", "eax")
        )
    };
}

/// Saves `rbx` and `rbp`, and takes the values of the frame in `rax` into the registers and the stack.
macro_rules! enter {
    () => {
        concat!(
            "   push rbx\n",
            "   push rbp\n",
            "   sub rsp, {STACK}\n",
            "   mov qword ptr [rsp + {FRAME}], rax\n",
            "   mov rcx, qword ptr [rax + {F_REPEATS} + 8]\n",
            "   mov qword ptr [rsp + {R1}], rcx\n",
            "   mov rcx, qword ptr [rax + {F_REPEATS} + 16]\n",
            "   mov qword ptr [rsp + {R2}], rcx\n",
            "   mov rcx, qword ptr [rax + {F_FLOOR}]\n",
            "   mov qword ptr [rsp + {FLOOR}], rcx\n",
            "   mov rcx, qword ptr [rax + {F_LEND}]\n",
            "   mov qword ptr [rsp + {LEND}], rcx\n",
            "   mov rcx, qword ptr [rax + {F_LIMIT}]\n",
            "   mov qword ptr [rsp + {LIMIT}], rcx\n",
            "   mov rcx, qword ptr [rax + {F_BASE}]\n",
            "   mov qword ptr [rsp + {BASE}], rcx\n",
            "   mov rcx, qword ptr [rax + {F_WINDOW}]\n",
            "   mov qword ptr [rsp + {WINDOW}], rcx\n",
            "   mov rcx, qword ptr [rax + {F_SPREAD}]\n",
            "   mov qword ptr [rsp + {SPREAD_AT}], rcx\n",
            "   mov r9, qword ptr [rax + {F_IP}]\n",
            "   mov rcx, qword ptr [rax + {F_REM}]\n",
            "   mov r10, qword ptr [rax + {F_STATES}]\n",
            "   mov r11, qword ptr [rax + {F_STATES} + 8]\n",
            "   mov r12, qword ptr [rax + {F_STATES} + 16]\n",
            "   mov r13, qword ptr [rax + {F_TABLES}]\n",
            "   mov r14, qword ptr [rax + {F_REPEATS}]\n",
            "   mov rdi, qword ptr [rax + {F_OP}]\n",
            "   mov rsi, qword ptr [rax + {F_LIT}]\n",
            "   mov r15, qword ptr [rax + {F_LEFT}]\n",
            "   mov r8, qword ptr [r9]\n",
        )
    };
}

/// Gives the frame the result in `rax` and the registers, and restores `rbx`, `rbp`, and the stack pointer.
macro_rules! leave {
    () => {
        concat!(
            "   mov rdx, qword ptr [rsp + {FRAME}]\n",
            "   mov qword ptr [rdx + {F_EXIT}], rax\n",
            "   mov qword ptr [rdx + {F_REPEATS}], r14\n",
            "   mov rax, qword ptr [rsp + {R1}]\n",
            "   mov qword ptr [rdx + {F_REPEATS} + 8], rax\n",
            "   mov rax, qword ptr [rsp + {R2}]\n",
            "   mov qword ptr [rdx + {F_REPEATS} + 16], rax\n",
            "   mov qword ptr [rdx + {F_IP}], r9\n",
            "   mov qword ptr [rdx + {F_REM}], rcx\n",
            "   mov qword ptr [rdx + {F_STATES}], r10\n",
            "   mov qword ptr [rdx + {F_STATES} + 8], r11\n",
            "   mov qword ptr [rdx + {F_STATES} + 16], r12\n",
            "   mov qword ptr [rdx + {F_OP}], rdi\n",
            "   mov qword ptr [rdx + {F_LIT}], rsi\n",
            "   mov qword ptr [rdx + {F_LEFT}], r15\n",
            "   add rsp, {STACK}\n",
            "   pop rbp\n",
            "   pop rbx\n",
        )
    };
}

/// Decodes one sequence at `2:`: the offset value in `rax`, the match length in `rbp`, and the literal length in
/// `rbx`. Label `3:` is where `reload_literals` returns.
macro_rules! fields {
    () => {
        concat!(
            "2:\n",
            // The offset value in `rax`, the match length in `rbp`, and the literal length in `rbx`.
            value!("rax", "eax", "al", "r12", "OF"),
            value!("rbp", "ebp", "bpl", "r11", "ML"),
            "   movzx ebx, byte ptr [r13 + r10*8 + {LL_EXTRA}]\n",
            "   sub cl, bl\n",
            // A reload before the literal length when the word cannot also hold the 26 bits of the states.
            "   cmp cl, 26\n",
            "   jl 70f\n",
            "3:\n",
            "   shrx rdx, r8, rcx\n",
            "   bzhi rbx, rdx, rbx\n",
            "   add ebx, dword ptr [r13 + r10*8 + {LL_BASE}]\n",
        )
    };
}

/// The distance of the offset value in `rax`, in `r14`, with the repeat offsets of `repeat`, at `15:`.
macro_rules! repeat {
    () => {
        concat!(
            "   cmp rax, 3\n",
            "   jbe 40f\n",
            "   mov rdx, qword ptr [rsp + {R1}]\n",
            "   mov qword ptr [rsp + {R2}], rdx\n",
            "   mov qword ptr [rsp + {R1}], r14\n",
            "   lea r14, [rax - 3]\n",
            "15:\n",
        )
    };
}

/// The repeat offsets: the offset value less one, plus one after no literals, selects the first, the second, the
/// third, or the first less one. An invalid offset goes to `83:`.
macro_rules! repeat_cases {
    () => {
        concat!(
            "40:\n",
            "   cmp rbx, 1\n",
            "   adc rax, -1\n",
            "   jz 15b\n",
            "   cmp rax, 2\n",
            "   jb 41f\n",
            "   je 42f\n",
            "   mov rdx, qword ptr [rsp + {R1}]\n",
            "   mov qword ptr [rsp + {R2}], rdx\n",
            "   mov qword ptr [rsp + {R1}], r14\n",
            "   sub r14, 1\n",
            "   jz 83f\n",
            "   jmp 15b\n",
            "41:\n",
            "   mov rdx, qword ptr [rsp + {R1}]\n",
            "   mov qword ptr [rsp + {R1}], r14\n",
            "   mov r14, rdx\n",
            "   jmp 15b\n",
            "42:\n",
            "   mov rdx, qword ptr [rsp + {R2}]\n",
            "   mov rax, qword ptr [rsp + {R1}]\n",
            "   mov qword ptr [rsp + {R2}], rax\n",
            "   mov qword ptr [rsp + {R1}], r14\n",
            "   mov r14, rdx\n",
            "   jmp 15b\n",
        )
    };
}

/// The reload before the literal length.
macro_rules! reload_literals {
    () => {
        concat!(
            "70:\n",
            "   add cl, bl\n",
            reload!("rdx", "edx"),
            "   sub cl, bl\n",
            "   jmp 3b\n",
        )
    };
}

/// The checks of `Cursor::sequence` and the window, and the copies of a sequence that has at most 32 literals and
/// a match of at most 32 bytes from 32 bytes back or more: `rax` is the match start and `rdx` its end. A done
/// sequence reaches `39:`. Without `CHECKED`, the block holds each check.
macro_rules! copy {
    () => {
        concat!(
            "   .if {CHECKED}\n",
            "   cmp r14, qword ptr [rsp + {WINDOW}]\n",
            "   ja 82f\n",
            "   .endif\n",
            "   lea rax, [rdi + rbx]\n",
            "   lea rdx, [rax + rbp]\n",
            "   .if {CHECKED}\n",
            "   cmp rdx, qword ptr [rsp + {LIMIT}]\n",
            "   ja 82f\n",
            "   .endif\n",
            // The first 32 literals on one path, with no check: 32 bytes follow each literal position. A branch at 16
            // mispredicts on literal runs near that length.
            "   movups xmm0, xmmword ptr [rsi]\n",
            "   movups xmm1, xmmword ptr [rsi + 16]\n",
            "   movups xmmword ptr [rdi], xmm0\n",
            "   movups xmmword ptr [rdi + 16], xmm1\n",
            "   add rsi, rbx\n",
            "   .if {CHECKED}\n",
            "   cmp rsi, qword ptr [rsp + {LEND}]\n",
            "   ja 84f\n",
            "   .endif\n",
            "   cmp rbx, 32\n",
            "   ja 60f\n",
            "20:\n",
            // The match source in `rbx`.
            "   mov rbx, rax\n",
            "   sub rbx, r14\n",
            "   .if {CHECKED}\n",
            "   cmp rbx, qword ptr [rsp + {BASE}]\n",
            "   jl 85f\n",
            "   .endif\n",
            "   mov rdi, rdx\n",
            "   .if {STRAIGHT}\n",
            "   jmp 30f\n",
            "   .endif\n",
            "   cmp r14, 32\n",
            "   jb 26f\n",
            // A distance of 32 or more: 32 bytes on one path, then 32-byte steps. A step of 16 gives the loop twice
            // as many lengths to predict.
            "   movups xmm0, xmmword ptr [rbx]\n",
            "   movups xmm1, xmmword ptr [rbx + 16]\n",
            "   movups xmmword ptr [rax], xmm0\n",
            "   movups xmmword ptr [rax + 16], xmm1\n",
            "   cmp rbp, 32\n",
            "   ja 25f\n",
        )
    };
}

/// The other copies of a match: more than 32 bytes, or from less than 32 bytes back.
macro_rules! match_paths {
    () => {
        concat!(
            // More than 32 bytes of a match from 32 bytes back or more.
            "25:\n",
            "   add rbx, 32\n",
            "   add rax, 32\n",
            "28:\n",
            "   movups xmm0, xmmword ptr [rbx]\n",
            "   movups xmm1, xmmword ptr [rbx + 16]\n",
            "   movups xmmword ptr [rax], xmm0\n",
            "   movups xmmword ptr [rax + 16], xmm1\n",
            "   add rbx, 32\n",
            "   add rax, 32\n",
            "   cmp rax, rdi\n",
            "   jb 28b\n",
            "   jmp 39b\n",
            "26:\n",
            "   cmp r14, 16\n",
            "   jb 30f\n",
            // A distance of 16 or more in 16-byte steps.
            "27:\n",
            "   movups xmm0, xmmword ptr [rbx]\n",
            "   movups xmmword ptr [rax], xmm0\n",
            "   add rbx, 16\n",
            "   add rax, 16\n",
            "   cmp rax, rdi\n",
            "   jb 27b\n",
            "   jmp 39b\n",
            // Any distance: the spread of the first 8 bytes, 8 more, then steps that read written bytes.
            "30:\n",
            "   mov edx, 8\n",
            "   cmp r14, 8\n",
            "   cmovb rdx, r14\n",
            "   movzx ebp, byte ptr [rbx]\n",
            "   mov byte ptr [rax], bpl\n",
            "   movzx ebp, byte ptr [rbx + 1]\n",
            "   mov byte ptr [rax + 1], bpl\n",
            "   movzx ebp, byte ptr [rbx + 2]\n",
            "   mov byte ptr [rax + 2], bpl\n",
            "   movzx ebp, byte ptr [rbx + 3]\n",
            "   mov byte ptr [rax + 3], bpl\n",
            "   mov rbp, qword ptr [rsp + {SPREAD_AT}]\n",
            "   add rbx, qword ptr [rbp + rdx*8]\n",
            "   movd xmm0, dword ptr [rbx]\n",
            "   movd dword ptr [rax + 4], xmm0\n",
            "   add rbx, qword ptr [rbp + rdx*8 + 72]\n",
            "   movq xmm0, qword ptr [rbx]\n",
            "   movq qword ptr [rax + 8], xmm0\n",
            "   add rbx, 8\n",
            "   add rax, 16\n",
            "   cmp rax, rdi\n",
            "   jae 39b\n",
            "   cmp r14, 16\n",
            "   jae 27b\n",
            "31:\n",
            "   movq xmm0, qword ptr [rbx]\n",
            "   movq qword ptr [rax], xmm0\n",
            "   add rbx, 8\n",
            "   add rax, 8\n",
            "   cmp rax, rdi\n",
            "   jb 31b\n",
            "   jmp 39b\n",
        )
    };
}

/// More than 32 literals.
macro_rules! literal_paths {
    () => {
        concat!(
            // More than 32 literals, in 32-byte steps: `rsi` and `rax` are the ends of the literals and of their copy.
            "60:\n",
            "   neg rbx\n",
            "   add rbx, 32\n",
            "61:\n",
            "   movups xmm0, xmmword ptr [rsi + rbx]\n",
            "   movups xmm1, xmmword ptr [rsi + rbx + 16]\n",
            "   movups xmmword ptr [rax + rbx], xmm0\n",
            "   movups xmmword ptr [rax + rbx + 16], xmm1\n",
            "   add rbx, 32\n",
            "   jl 61b\n",
            "   jmp 20b\n",
        )
    };
}

/// A sequence for the exact path, with its literal length in `rbx`, its match length in `rbp`, and its distance in
/// `r14`: the literals and the output go back to its start, at `82:`.
macro_rules! back {
    () => {
        concat!(
            "85:\n",
            "   mov rbx, rax\n",
            "   sub rbx, rdi\n",
            "84:\n",
            "   sub rsi, rbx\n",
        )
    };
}

/// Runs sequences until the stream start is near, one sequence is left, or a decoded sequence needs the exact path.
#[expect(
    unsafe_code,
    reason = "the kernel reads the stream, the tables, the literals, and the output, and writes the output room"
)]
pub(super) fn sequences<const STRAIGHT: bool>(
    cursor: &mut Cursor<'_>,
    (bits, block, start): (&mut Reverse<'_>, &[u8], usize),
    tables: &Tables,
    states: &mut [usize; 3],
    repeats: &mut [usize; 3],
    left: &mut usize,
    window: usize,
) -> Exit {
    // The kernel needs 32 literal bytes after the next literal. The exact path can leave fewer in a full literal
    // buffer. The kernel leaves the last sequence, which reads no state.
    let room = cursor.lits_len.checked_sub(WILD).is_some_and(|end| cursor.at <= end);
    if !bmi2() || *left < 2 || !room {
        return Exit::Near;
    }
    let Some(seat) = Seat::new(bits, block, start) else {
        return Exit::Near;
    };
    assert!(cursor.op <= cursor.limit);
    // The FSE build keeps each next state plus its largest read value below the table size, so the states that start
    // below it stay below it.
    assert!(
        states[0] < tables.ll.cells.len() && states[1] < tables.ml.cells.len() && states[2] < tables.of.cells.len()
    );
    let [ls, ms, os] = *states;
    let mut frame = Frame {
        ip: seat.ip,
        rem: 64 - u64::from(seat.used),
        states: [ls, ms, os],
        tables,
        repeats: *repeats,
        op: cursor.base.wrapping_add(cursor.op),
        lit: cursor.lits.wrapping_add(cursor.at),
        left: *left - 1,
        floor: seat.floor,
        lend: cursor.lits.wrapping_add(cursor.lits_len - WILD),
        limit: cursor.base.wrapping_add(cursor.limit),
        base: cursor.base,
        window,
        spread: &raw const SPREAD,
        exit: 0,
        n: 0,
        length: 0,
    };
    // SAFETY: the CPU has BMI2. Each state indexes its table: the assert holds at entry, and `Fse::fill` gives each
    // cell a next state `next` and state bits `b` with `next + 2^b <= size`, so the next state stays below the table
    // size. `Seat::new` gives a word of 8 bytes in the block and a floor with 16 block bytes below it. A sequence starts
    // with `ip >= floor` and at least 57 unread bits in its word. The offset and match
    // length take at most 47 of them. The first reload runs when fewer than 26 would remain after the literal length,
    // and the states take at most 26, so each read stays inside the word. The two reloads move back at most 6 and 8
    // bytes, so each stream load lies in the block, and `ip` only falls. A literal
    // copy reads 32 bytes at `lit <= lend`, then 32-byte steps up to `lit + n + 31` after it checked
    // `lit + n <= lend`, inside the literal slice. The output steps write up to 32 bytes past the output position or a match start, or 31
    // past a match start or end, inside the `WILD` room after `limit`, which `Cursor::new` checked against the buffer, because
    // `end <= limit` and a match has at least 3 bytes. A match reads from `start - distance >= base`: the signed
    // comparison also refuses a distance above the address of the start. Each copy step reads bytes before its write,
    // as in `wild`. The kernel restores `rbx`, `rbp`, and the stack pointer.
    unsafe {
        asm!(
            enter!(),
            "   .p2align 5",
            // A sequence starts with 16 stream bytes below the word, and is not the last.
            fields!(),
            repeat!(),
            copy!(),
            // The sequence is done: its states and the reload, then the next one.
            "39:",
            advance!(),
            "   dec r15",
            "   jz 80f",
            "   cmp r9, qword ptr [rsp + {FLOOR}]",
            "   jae 2b",
            // Near the stream start, or one sequence left.
            "80:",
            "   xor eax, eax",
            "   jmp 99f",
            repeat_cases!(),
            match_paths!(),
            literal_paths!(),
            reload_literals!(),
            back!(),
            // The frame takes both lengths of the sequence before the states use their registers.
            "82:",
            "   mov rdx, qword ptr [rsp + {FRAME}]",
            "   mov qword ptr [rdx + {F_N}], rbx",
            "   mov qword ptr [rdx + {F_LENGTH}], rbp",
            "   dec r15",
            advance!(),
            "   mov eax, 2",
            "   jmp 99f",
            // An invalid repeat offset.
            "83:",
            "   mov eax, 3",
            "99:",
            leave!(),
            inout("rax") &raw mut frame => _,
            out("rcx") _,
            out("rdx") _,
            out("rsi") _,
            out("rdi") _,
            out("r8") _,
            out("r9") _,
            out("r10") _,
            out("r11") _,
            out("r12") _,
            out("r13") _,
            out("r14") _,
            out("r15") _,
            out("xmm0") _,
            out("xmm1") _,
            STRAIGHT = const STRAIGHT as usize,
            CHECKED = const 1,
            STACK = const STACK,
            FRAME = const FRAME,
            R1 = const R1,
            R2 = const R2,
            FLOOR = const FLOOR,
            LEND = const LEND,
            LIMIT = const LIMIT,
            BASE = const BASE,
            WINDOW = const WINDOW,
            SPREAD_AT = const SPREAD_AT,
            F_IP = const offset_of!(Frame, ip),
            F_REM = const offset_of!(Frame, rem),
            F_STATES = const offset_of!(Frame, states),
            F_TABLES = const offset_of!(Frame, tables),
            F_REPEATS = const offset_of!(Frame, repeats),
            F_OP = const offset_of!(Frame, op),
            F_LIT = const offset_of!(Frame, lit),
            F_LEFT = const offset_of!(Frame, left),
            F_FLOOR = const offset_of!(Frame, floor),
            F_LEND = const offset_of!(Frame, lend),
            F_LIMIT = const offset_of!(Frame, limit),
            F_BASE = const offset_of!(Frame, base),
            F_WINDOW = const offset_of!(Frame, window),
            F_SPREAD = const offset_of!(Frame, spread),
            F_EXIT = const offset_of!(Frame, exit),
            F_N = const offset_of!(Frame, n),
            F_LENGTH = const offset_of!(Frame, length),
            LL_EXTRA = const offset_of!(Tables, ll.cells) + Cell::EXTRA,
            LL_BASE = const offset_of!(Tables, ll.cells) + Cell::BASE,
            LL_BITS = const offset_of!(Tables, ll.cells) + Cell::BITS,
            LL_NEXT = const offset_of!(Tables, ll.cells) + Cell::NEXT,
            ML_EXTRA = const offset_of!(Tables, ml.cells) + Cell::EXTRA,
            ML_BASE = const offset_of!(Tables, ml.cells) + Cell::BASE,
            ML_BITS = const offset_of!(Tables, ml.cells) + Cell::BITS,
            ML_NEXT = const offset_of!(Tables, ml.cells) + Cell::NEXT,
            OF_EXTRA = const offset_of!(Tables, of.cells) + Cell::EXTRA,
            OF_BASE = const offset_of!(Tables, of.cells) + Cell::BASE,
            OF_BITS = const offset_of!(Tables, of.cells) + Cell::BITS,
            OF_NEXT = const offset_of!(Tables, of.cells) + Cell::NEXT,
        );
    }
    // A position past the first bit of the stream is an error of the stream, as in the portable loop.
    let used = u32::try_from(64u64.wrapping_sub(frame.rem)).unwrap_or(u32::MAX);
    if !bits.place(seat.offset(frame.ip), used) {
        return Exit::Corrupt;
    }
    *states = frame.states;
    *repeats = frame.repeats;
    *left = frame.left + 1;
    cursor.op = frame.op.addr() - cursor.base.addr();
    cursor.at = frame.lit.addr() - cursor.lits.addr();
    match frame.exit {
        0 => Exit::Near,
        2 => Exit::Pending([frame.n, frame.length, frame.repeats[0]]),
        _ => Exit::Corrupt,
    }
}

/// Stage 2 of a block: decodes sequences into `out` as `sequences` decodes them, with no copy, until the stream
/// start is near or one sequence is left. `left` counts the sequences that `out` still takes.
#[expect(
    unsafe_code,
    reason = "the kernel reads the stream and the tables, and writes the sequences"
)]
pub(super) fn decode(
    (bits, block, start): (&mut Reverse<'_>, &[u8], usize),
    tables: &Tables,
    states: &mut [usize; 3],
    repeats: &mut [usize; 3],
    out: &mut [Sequence],
    left: &mut usize,
) -> Exit {
    // The kernel leaves the last sequence, which reads no state.
    if !bmi2() || *left < 2 || out.len() < *left {
        return Exit::Near;
    }
    let Some(seat) = Seat::new(bits, block, start) else {
        return Exit::Near;
    };
    assert!(
        states[0] < tables.ll.cells.len() && states[1] < tables.ml.cells.len() && states[2] < tables.of.cells.len()
    );
    let mut frame = Frame {
        ip: seat.ip,
        rem: 64 - u64::from(seat.used),
        states: *states,
        tables,
        repeats: *repeats,
        // The next sequence of `out`.
        op: out.as_mut_ptr().cast(),
        lit: ptr::null(),
        left: *left - 1,
        floor: seat.floor,
        lend: ptr::null(),
        limit: ptr::null_mut(),
        base: ptr::null_mut(),
        window: 0,
        spread: &raw const SPREAD,
        exit: 0,
        n: 0,
        length: 0,
    };
    // SAFETY: the CPU has BMI2. The stream and the tables have the bounds of `sequences`, with the same text. The
    // kernel stores one sequence of 12 bytes for each one that it decodes, at most `left - 1` of them, and `out`
    // holds `left`. The kernel restores `rbx`, `rbp`, and the stack pointer.
    unsafe {
        asm!(
            enter!(),
            "   .p2align 5",
            fields!(),
            repeat!(),
            // The sequence, at the address in `rdi`.
            "   mov dword ptr [rdi], ebx",
            "   mov dword ptr [rdi + 4], ebp",
            "   mov dword ptr [rdi + 8], r14d",
            "   add rdi, 12",
            advance!(),
            "   dec r15",
            "   jz 80f",
            "   cmp r9, qword ptr [rsp + {FLOOR}]",
            "   jae 2b",
            // Near the stream start, or one sequence left.
            "80:",
            "   xor eax, eax",
            "   jmp 99f",
            repeat_cases!(),
            reload_literals!(),
            // An invalid repeat offset.
            "83:",
            "   mov eax, 3",
            "99:",
            leave!(),
            inout("rax") &raw mut frame => _,
            out("rcx") _,
            out("rdx") _,
            out("rsi") _,
            out("rdi") _,
            out("r8") _,
            out("r9") _,
            out("r10") _,
            out("r11") _,
            out("r12") _,
            out("r13") _,
            out("r14") _,
            out("r15") _,
            STACK = const STACK,
            FRAME = const FRAME,
            R1 = const R1,
            R2 = const R2,
            FLOOR = const FLOOR,
            LEND = const LEND,
            LIMIT = const LIMIT,
            BASE = const BASE,
            WINDOW = const WINDOW,
            SPREAD_AT = const SPREAD_AT,
            F_IP = const offset_of!(Frame, ip),
            F_REM = const offset_of!(Frame, rem),
            F_STATES = const offset_of!(Frame, states),
            F_TABLES = const offset_of!(Frame, tables),
            F_REPEATS = const offset_of!(Frame, repeats),
            F_OP = const offset_of!(Frame, op),
            F_LIT = const offset_of!(Frame, lit),
            F_LEFT = const offset_of!(Frame, left),
            F_FLOOR = const offset_of!(Frame, floor),
            F_LEND = const offset_of!(Frame, lend),
            F_LIMIT = const offset_of!(Frame, limit),
            F_BASE = const offset_of!(Frame, base),
            F_WINDOW = const offset_of!(Frame, window),
            F_SPREAD = const offset_of!(Frame, spread),
            F_EXIT = const offset_of!(Frame, exit),
            LL_EXTRA = const offset_of!(Tables, ll.cells) + Cell::EXTRA,
            LL_BASE = const offset_of!(Tables, ll.cells) + Cell::BASE,
            LL_BITS = const offset_of!(Tables, ll.cells) + Cell::BITS,
            LL_NEXT = const offset_of!(Tables, ll.cells) + Cell::NEXT,
            ML_EXTRA = const offset_of!(Tables, ml.cells) + Cell::EXTRA,
            ML_BASE = const offset_of!(Tables, ml.cells) + Cell::BASE,
            ML_BITS = const offset_of!(Tables, ml.cells) + Cell::BITS,
            ML_NEXT = const offset_of!(Tables, ml.cells) + Cell::NEXT,
            OF_EXTRA = const offset_of!(Tables, of.cells) + Cell::EXTRA,
            OF_BASE = const offset_of!(Tables, of.cells) + Cell::BASE,
            OF_BITS = const offset_of!(Tables, of.cells) + Cell::BITS,
            OF_NEXT = const offset_of!(Tables, of.cells) + Cell::NEXT,
        );
    }
    // A position past the first bit of the stream is an error of the stream, as in the portable loop.
    let used = u32::try_from(64u64.wrapping_sub(frame.rem)).unwrap_or(u32::MAX);
    if frame.exit != 0 || !bits.place(seat.offset(frame.ip), used) {
        return Exit::Corrupt;
    }
    *states = frame.states;
    *repeats = frame.repeats;
    *left = frame.left + 1;
    Exit::Near
}

/// The values of a run of `copies`.
#[repr(C)]
struct Run {
    next: *const Sequence,
    end: *const Sequence,
    op: *mut u8,
    lit: *const u8,
    lend: *const u8,
    limit: *mut u8,
    base: *mut u8,
    window: usize,
    spread: *const [i64; 18],
    /// The repeat offsets at the start of the block, and a zero for a symbol with no offset.
    entry: [usize; 4],
    /// How the kernel ended, and the sequence for the exact path.
    exit: usize,
    n: usize,
    length: usize,
    distance: usize,
}

/// Stage 3 of a block: runs the copies of `sequences` as `sequences` runs them, until none is left or one needs the
/// exact path. `entry` holds the repeat offsets at the start of the block, for the symbols of stage 2. Gives the
/// count of the sequences that it ran. This kernel needs no BMI2.
///
/// When the sequences end inside the room of the cursor and reach no byte before the output, the kernel checks
/// only each symbol. Else it checks each sequence, as `sequences` does.
///
/// # Safety
///
/// `bounds` holds the output position and the literal position after `sequences`, from the positions of `cursor`,
/// and a distance that is not less than each distance of `sequences` that is not a symbol.
#[expect(
    unsafe_code,
    reason = "the kernel reads the sequences, the literals, and the output, and writes the output room"
)]
pub(super) unsafe fn copies<const STRAIGHT: bool>(
    cursor: &mut Cursor<'_>,
    sequences: &[Sequence],
    entry: &[usize; 3],
    window: usize,
    bounds: &Bounds,
) -> (usize, Exit) {
    let inside = bounds.output <= cursor.limit
        && cursor
            .lits_len
            .checked_sub(WILD)
            .is_some_and(|end| bounds.literals <= end)
        && bounds.reach <= window.min(cursor.op);
    // SAFETY: the caller gives the bounds of the sequences, and `inside` holds them against the cursor.
    unsafe {
        if inside {
            run::<STRAIGHT, false>(cursor, sequences, entry, window)
        } else {
            run::<STRAIGHT, true>(cursor, sequences, entry, window)
        }
    }
}

/// The copies of `copies`, with or without the checks of each sequence.
///
/// # Safety
///
/// With `CHECKED` false, the sequences end at or before `cursor.limit`, their literals end `WILD` bytes or more
/// before the end of the literal slice, and each distance that is not a symbol is at most `cursor.op`.
#[expect(
    unsafe_code,
    reason = "the kernel reads the sequences, the literals, and the output, and writes the output room"
)]
unsafe fn run<const STRAIGHT: bool, const CHECKED: bool>(
    cursor: &mut Cursor<'_>,
    sequences: &[Sequence],
    entry: &[usize; 3],
    window: usize,
) -> (usize, Exit) {
    // The kernel needs 32 literal bytes after the next literal. The exact path can leave fewer in a full literal
    // buffer.
    let room = cursor.lits_len.checked_sub(WILD).is_some_and(|end| cursor.at <= end);
    if sequences.is_empty() || !room {
        return (0, Exit::Near);
    }
    assert!(cursor.op <= cursor.limit);
    let range = sequences.as_ptr_range();
    let mut frame = Run {
        next: range.start,
        end: range.end,
        op: cursor.base.wrapping_add(cursor.op),
        lit: cursor.lits.wrapping_add(cursor.at),
        lend: cursor.lits.wrapping_add(cursor.lits_len - WILD),
        limit: cursor.base.wrapping_add(cursor.limit),
        base: cursor.base,
        window,
        spread: &raw const SPREAD,
        entry: [entry[0], entry[1], entry[2], 0],
        exit: 0,
        n: 0,
        length: 0,
        distance: 0,
    };
    // SAFETY: the kernel loads sequences of 12 bytes from `next < end`, inside the slice. With its checks, the copies
    // have the bounds of `sequences`, with the same text, for each value of a sequence: a literal copy and a match
    // copy check their ends against `lend` and `limit` before a step past the first 32 bytes, and a match reads from
    // `start - distance >= base`. Without them, the caller gives the same bounds for the last sequence, each
    // sequence ends at or before the last one, and each match starts at or after `cursor.op`, so a distance of at
    // most `cursor.op` reads from the output. The kernel checks the distance of each symbol against the window and
    // the output start. A match that starts at its source copies bytes of the output room. A symbol reads one of the
    // four words of `entry`. The kernel restores `rbx`, `rbp`, and the stack pointer.
    unsafe {
        asm!(
            "   push rbx",
            "   push rbp",
            "   sub rsp, {STACK}",
            "   mov qword ptr [rsp + {FRAME}], rax",
            "   mov rcx, qword ptr [rax + {R_LEND}]",
            "   mov qword ptr [rsp + {LEND}], rcx",
            "   mov rcx, qword ptr [rax + {R_LIMIT}]",
            "   mov qword ptr [rsp + {LIMIT}], rcx",
            "   mov rcx, qword ptr [rax + {R_BASE}]",
            "   mov qword ptr [rsp + {BASE}], rcx",
            "   mov rcx, qword ptr [rax + {R_WINDOW}]",
            "   mov qword ptr [rsp + {WINDOW}], rcx",
            "   mov rcx, qword ptr [rax + {R_SPREAD}]",
            "   mov qword ptr [rsp + {SPREAD_AT}], rcx",
            "   mov r9, qword ptr [rax + {R_NEXT}]",
            "   mov r15, qword ptr [rax + {R_END}]",
            "   mov rdi, qword ptr [rax + {R_OP}]",
            "   mov rsi, qword ptr [rax + {R_LIT}]",
            "   .p2align 5",
            // The sequence at `r9`: its literal length in `rbx`, its match length in `rbp`, and its distance in `r14`.
            "2:",
            "   mov ebx, dword ptr [r9]",
            "   mov ebp, dword ptr [r9 + 4]",
            "   mov r14d, dword ptr [r9 + 8]",
            "   test r14d, r14d",
            "   js 90f",
            "15:",
            copy!(),
            "39:",
            "   add r9, 12",
            "   cmp r9, r15",
            "   jb 2b",
            "   xor eax, eax",
            "   jmp 99f",
            match_paths!(),
            literal_paths!(),
            back!(),
            "82:",
            "   mov rdx, qword ptr [rsp + {FRAME}]",
            "   mov qword ptr [rdx + {R_N}], rbx",
            "   mov qword ptr [rdx + {R_LENGTH}], rbp",
            "   mov eax, 2",
            "   jmp 99f",
            // A symbol: the repeat offset of its number at the start of the block, less its count. A distance of
            // zero or less is an error of the stream. Then the checks of the window and of the match source, which
            // a block does not make for a symbol.
            "90:",
            "   mov eax, r14d",
            "   shr eax, 24",
            "   and eax, 3",
            "   mov rdx, qword ptr [rsp + {FRAME}]",
            "   mov rdx, qword ptr [rdx + rax*8 + {R_ENTRY}]",
            "   and r14d, 0xffffff",
            "   mov eax, {LESS_MAX}",
            "   sub rax, r14",
            "   mov r14, rdx",
            "   sub r14, rax",
            "   jbe 83f",
            "   cmp r14, qword ptr [rsp + {WINDOW}]",
            "   ja 82b",
            "   lea rax, [rdi + rbx]",
            "   sub rax, r14",
            "   cmp rax, qword ptr [rsp + {BASE}]",
            "   jl 82b",
            "   jmp 15b",
            "83:",
            "   mov eax, 3",
            "99:",
            "   mov rdx, qword ptr [rsp + {FRAME}]",
            "   mov qword ptr [rdx + {R_EXIT}], rax",
            "   mov qword ptr [rdx + {R_DISTANCE}], r14",
            "   mov qword ptr [rdx + {R_NEXT}], r9",
            "   mov qword ptr [rdx + {R_OP}], rdi",
            "   mov qword ptr [rdx + {R_LIT}], rsi",
            "   add rsp, {STACK}",
            "   pop rbp",
            "   pop rbx",
            inout("rax") &raw mut frame => _,
            out("rcx") _,
            out("rdx") _,
            out("rsi") _,
            out("rdi") _,
            out("r9") _,
            out("r14") _,
            out("r15") _,
            out("xmm0") _,
            out("xmm1") _,
            STRAIGHT = const STRAIGHT as usize,
            CHECKED = const CHECKED as usize,
            LESS_MAX = const LESS_MAX,
            STACK = const STACK,
            FRAME = const FRAME,
            LEND = const LEND,
            LIMIT = const LIMIT,
            BASE = const BASE,
            WINDOW = const WINDOW,
            SPREAD_AT = const SPREAD_AT,
            R_NEXT = const offset_of!(Run, next),
            R_END = const offset_of!(Run, end),
            R_OP = const offset_of!(Run, op),
            R_LIT = const offset_of!(Run, lit),
            R_LEND = const offset_of!(Run, lend),
            R_LIMIT = const offset_of!(Run, limit),
            R_BASE = const offset_of!(Run, base),
            R_WINDOW = const offset_of!(Run, window),
            R_SPREAD = const offset_of!(Run, spread),
            R_ENTRY = const offset_of!(Run, entry),
            R_EXIT = const offset_of!(Run, exit),
            R_N = const offset_of!(Run, n),
            R_LENGTH = const offset_of!(Run, length),
            R_DISTANCE = const offset_of!(Run, distance),
        );
    }
    cursor.op = frame.op.addr() - cursor.base.addr();
    cursor.at = frame.lit.addr() - cursor.lits.addr();
    let done = (frame.next.addr() - range.start.addr()) / size_of::<Sequence>();
    match frame.exit {
        0 => (done, Exit::Near),
        2 => (done, Exit::Pending([frame.n, frame.length, frame.distance])),
        _ => (done, Exit::Corrupt),
    }
}

const _: () = assert!(WILD >= 32 && size_of::<Cell>() == 8);
// A kernel stores and loads a sequence as three words.
const _: () = assert!(size_of::<Sequence>() == 12 && align_of::<Sequence>() == 4);
