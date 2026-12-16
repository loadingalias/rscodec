//! The x86-64 kernel of the Zstd sequence loop, for a CPU with BMI2. It decodes and copies the sequences of the
//! portable loop in the same order, with the same tables and repeat offsets, while each sequence has 16 block bytes
//! below the reader and passes the checks of `wild::Cursor`. It stops before any other sequence and before the last
//! one, and the portable loop continues from the same state.
//!
//! The kernel holds 15 values in registers. Rust does not lend `rbx` and `rbp` to `asm!`, so the kernel saves them,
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

use core::{arch::asm, mem::offset_of};

use super::super::bmi2;
use super::super::entropy::{Cell, Reverse};
use super::wild::Cursor;
use super::{Exit, Seat, Tables, WILD};

/// The values of a kernel run.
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

/// Runs sequences until the stream start is near, one sequence is left, or a decoded sequence needs the exact path.
#[expect(
    unsafe_code,
    reason = "the kernel reads the stream, the tables, the literals, and the output, and writes the output room"
)]
#[expect(clippy::too_many_lines, reason = "one asm block holds the loop")]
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
            "   push rbx",
            "   push rbp",
            "   sub rsp, {STACK}",
            "   mov qword ptr [rsp + {FRAME}], rax",
            "   mov rcx, qword ptr [rax + {F_REPEATS} + 8]",
            "   mov qword ptr [rsp + {R1}], rcx",
            "   mov rcx, qword ptr [rax + {F_REPEATS} + 16]",
            "   mov qword ptr [rsp + {R2}], rcx",
            "   mov rcx, qword ptr [rax + {F_FLOOR}]",
            "   mov qword ptr [rsp + {FLOOR}], rcx",
            "   mov rcx, qword ptr [rax + {F_LEND}]",
            "   mov qword ptr [rsp + {LEND}], rcx",
            "   mov rcx, qword ptr [rax + {F_LIMIT}]",
            "   mov qword ptr [rsp + {LIMIT}], rcx",
            "   mov rcx, qword ptr [rax + {F_BASE}]",
            "   mov qword ptr [rsp + {BASE}], rcx",
            "   mov rcx, qword ptr [rax + {F_WINDOW}]",
            "   mov qword ptr [rsp + {WINDOW}], rcx",
            "   mov rcx, qword ptr [rax + {F_SPREAD}]",
            "   mov qword ptr [rsp + {SPREAD_AT}], rcx",
            "   mov r9, qword ptr [rax + {F_IP}]",
            "   mov rcx, qword ptr [rax + {F_REM}]",
            "   mov r10, qword ptr [rax + {F_STATES}]",
            "   mov r11, qword ptr [rax + {F_STATES} + 8]",
            "   mov r12, qword ptr [rax + {F_STATES} + 16]",
            "   mov r13, qword ptr [rax + {F_TABLES}]",
            "   mov r14, qword ptr [rax + {F_REPEATS}]",
            "   mov rdi, qword ptr [rax + {F_OP}]",
            "   mov rsi, qword ptr [rax + {F_LIT}]",
            "   mov r15, qword ptr [rax + {F_LEFT}]",
            "   mov r8, qword ptr [r9]",
            "   .p2align 5",
            // A sequence starts with 16 stream bytes below the word, and is not the last.
            "2:",
            // The offset value in `rax`, the match length in `rbp`, and the literal length in `rbx`.
            value!("rax", "eax", "al", "r12", "OF"),
            value!("rbp", "ebp", "bpl", "r11", "ML"),
            "   movzx ebx, byte ptr [r13 + r10*8 + {LL_EXTRA}]",
            "   sub cl, bl",
            // A reload before the literal length when the word cannot also hold the 26 bits of the states.
            "   cmp cl, 26",
            "   jl 70f",
            "3:",
            "   shrx rdx, r8, rcx",
            "   bzhi rbx, rdx, rbx",
            "   add ebx, dword ptr [r13 + r10*8 + {LL_BASE}]",
            // The distance in `r14`, with the repeat offsets of `repeat`.
            "   cmp rax, 3",
            "   jbe 40f",
            "   mov rdx, qword ptr [rsp + {R1}]",
            "   mov qword ptr [rsp + {R2}], rdx",
            "   mov qword ptr [rsp + {R1}], r14",
            "   lea r14, [rax - 3]",
            "15:",
            // The checks of `Cursor::sequence` and the window: `rax` is the match start and `rdx` its end.
            "   cmp r14, qword ptr [rsp + {WINDOW}]",
            "   ja 82f",
            "   lea rax, [rdi + rbx]",
            "   lea rdx, [rax + rbp]",
            "   cmp rdx, qword ptr [rsp + {LIMIT}]",
            "   ja 82f",
            // The first 32 literals on one path, with no check: 32 bytes follow each literal position. A branch at 16
            // mispredicts on literal runs near that length.
            "   movups xmm0, xmmword ptr [rsi]",
            "   movups xmm1, xmmword ptr [rsi + 16]",
            "   movups xmmword ptr [rdi], xmm0",
            "   movups xmmword ptr [rdi + 16], xmm1",
            "   add rsi, rbx",
            "   cmp rsi, qword ptr [rsp + {LEND}]",
            "   ja 84f",
            "   cmp rbx, 32",
            "   ja 60f",
            "20:",
            // The match source in `rbx`.
            "   mov rbx, rax",
            "   sub rbx, r14",
            "   cmp rbx, qword ptr [rsp + {BASE}]",
            "   jl 85f",
            "   mov rdi, rdx",
            "   .if {STRAIGHT}",
            "   jmp 30f",
            "   .endif",
            "   cmp r14, 32",
            "   jb 26f",
            // A distance of 32 or more: 32 bytes on one path, then 32-byte steps. A step of 16 gives the loop twice
            // as many lengths to predict.
            "   movups xmm0, xmmword ptr [rbx]",
            "   movups xmm1, xmmword ptr [rbx + 16]",
            "   movups xmmword ptr [rax], xmm0",
            "   movups xmmword ptr [rax + 16], xmm1",
            "   cmp rbp, 32",
            "   ja 25f",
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
            // The repeat offsets: the offset value less one, plus one after no literals, selects the first, the
            // second, the third, or the first less one.
            "40:",
            "   cmp rbx, 1",
            "   adc rax, -1",
            "   jz 15b",
            "   cmp rax, 2",
            "   jb 41f",
            "   je 42f",
            "   mov rdx, qword ptr [rsp + {R1}]",
            "   mov qword ptr [rsp + {R2}], rdx",
            "   mov qword ptr [rsp + {R1}], r14",
            "   sub r14, 1",
            "   jz 83f",
            "   jmp 15b",
            "41:",
            "   mov rdx, qword ptr [rsp + {R1}]",
            "   mov qword ptr [rsp + {R1}], r14",
            "   mov r14, rdx",
            "   jmp 15b",
            "42:",
            "   mov rdx, qword ptr [rsp + {R2}]",
            "   mov rax, qword ptr [rsp + {R1}]",
            "   mov qword ptr [rsp + {R2}], rax",
            "   mov qword ptr [rsp + {R1}], r14",
            "   mov r14, rdx",
            "   jmp 15b",
            // More than 32 bytes of a match from 32 bytes back or more.
            "25:",
            "   add rbx, 32",
            "   add rax, 32",
            "28:",
            "   movups xmm0, xmmword ptr [rbx]",
            "   movups xmm1, xmmword ptr [rbx + 16]",
            "   movups xmmword ptr [rax], xmm0",
            "   movups xmmword ptr [rax + 16], xmm1",
            "   add rbx, 32",
            "   add rax, 32",
            "   cmp rax, rdi",
            "   jb 28b",
            "   jmp 39b",
            "26:",
            "   cmp r14, 16",
            "   jb 30f",
            // A distance of 16 or more in 16-byte steps.
            "27:",
            "   movups xmm0, xmmword ptr [rbx]",
            "   movups xmmword ptr [rax], xmm0",
            "   add rbx, 16",
            "   add rax, 16",
            "   cmp rax, rdi",
            "   jb 27b",
            "   jmp 39b",
            // Any distance: the spread of the first 8 bytes, 8 more, then steps that read written bytes.
            "30:",
            "   mov edx, 8",
            "   cmp r14, 8",
            "   cmovb rdx, r14",
            "   movzx ebp, byte ptr [rbx]",
            "   mov byte ptr [rax], bpl",
            "   movzx ebp, byte ptr [rbx + 1]",
            "   mov byte ptr [rax + 1], bpl",
            "   movzx ebp, byte ptr [rbx + 2]",
            "   mov byte ptr [rax + 2], bpl",
            "   movzx ebp, byte ptr [rbx + 3]",
            "   mov byte ptr [rax + 3], bpl",
            "   mov rbp, qword ptr [rsp + {SPREAD_AT}]",
            "   add rbx, qword ptr [rbp + rdx*8]",
            "   movd xmm0, dword ptr [rbx]",
            "   movd dword ptr [rax + 4], xmm0",
            "   add rbx, qword ptr [rbp + rdx*8 + 72]",
            "   movq xmm0, qword ptr [rbx]",
            "   movq qword ptr [rax + 8], xmm0",
            "   add rbx, 8",
            "   add rax, 16",
            "   cmp rax, rdi",
            "   jae 39b",
            "   cmp r14, 16",
            "   jae 27b",
            "31:",
            "   movq xmm0, qword ptr [rbx]",
            "   movq qword ptr [rax], xmm0",
            "   add rbx, 8",
            "   add rax, 8",
            "   cmp rax, rdi",
            "   jb 31b",
            "   jmp 39b",
            // More than 32 literals, in 32-byte steps: `rsi` and `rax` are the ends of the literals and of their copy.
            "60:",
            "   neg rbx",
            "   add rbx, 32",
            "61:",
            "   movups xmm0, xmmword ptr [rsi + rbx]",
            "   movups xmm1, xmmword ptr [rsi + rbx + 16]",
            "   movups xmmword ptr [rax + rbx], xmm0",
            "   movups xmmword ptr [rax + rbx + 16], xmm1",
            "   add rbx, 32",
            "   jl 61b",
            "   jmp 20b",
            // The reload before the literal length.
            "70:",
            "   add cl, bl",
            reload!("rdx", "edx"),
            "   sub cl, bl",
            "   jmp 3b",
            // A decoded sequence for the exact path, with its literal length in `rbx`, its match length in `rbp`, and
            // its distance in `r14`. The literals and the output stay at its start. The frame takes both lengths
            // before the states use their registers.
            "85:",
            "   mov rbx, rax",
            "   sub rbx, rdi",
            "84:",
            "   sub rsi, rbx",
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
            "   mov rdx, qword ptr [rsp + {FRAME}]",
            "   mov qword ptr [rdx + {F_EXIT}], rax",
            "   mov qword ptr [rdx + {F_REPEATS}], r14",
            "   mov rax, qword ptr [rsp + {R1}]",
            "   mov qword ptr [rdx + {F_REPEATS} + 8], rax",
            "   mov rax, qword ptr [rsp + {R2}]",
            "   mov qword ptr [rdx + {F_REPEATS} + 16], rax",
            "   mov qword ptr [rdx + {F_IP}], r9",
            "   mov qword ptr [rdx + {F_REM}], rcx",
            "   mov qword ptr [rdx + {F_STATES}], r10",
            "   mov qword ptr [rdx + {F_STATES} + 8], r11",
            "   mov qword ptr [rdx + {F_STATES} + 16], r12",
            "   mov qword ptr [rdx + {F_OP}], rdi",
            "   mov qword ptr [rdx + {F_LIT}], rsi",
            "   mov qword ptr [rdx + {F_LEFT}], r15",
            "   add rsp, {STACK}",
            "   pop rbp",
            "   pop rbx",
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

const _: () = assert!(WILD >= 32 && size_of::<Cell>() == 8);
