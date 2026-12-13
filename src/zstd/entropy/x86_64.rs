//! The x86-64 kernels of the four-stream Huffman loops, for a CPU with BMI2. Each runs rounds of the portable loop,
//! with the same reads and writes: each stream decodes five lookups, then moves back by the whole bytes that it read
//! and loads eight bytes. A set bit below the loaded bytes counts the bits read.
//!
//! A kernel holds 15 values in registers. Rust does not lend `rbx` and `rbp` to `asm!`, so each kernel saves them,
//! takes its values from a frame, and counts its rounds on the stack.

use core::{arch::asm, mem::offset_of};

use super::Lanes;

/// The CPU runs the kernels.
pub(super) fn available() -> bool {
    super::super::bmi2()
}

/// The values of a kernel run. The kernel reads all of them, and writes back the words, their positions, and the
/// outputs.
#[repr(C)]
struct Frame {
    bits: [u64; 4],
    words: [*const u8; 4],
    outs: [*mut u8; 4],
    table: *const u8,
    /// The rounds to run. The one-symbol kernel writes back the rounds that it did not run.
    rounds: usize,
    /// The shift that leaves the table index of the one-symbol loop.
    shift: u64,
    /// The start of the section that holds the four words of the one-symbol loop.
    base: *const u8,
}

/// Saves `rbx` and `rbp`, then the frame at `[rsp + 8]` and the round count at `[rsp]`.
macro_rules! enter {
    () => {
        "   push rbx
            push rbp
            push rax
            push qword ptr [rax + {ROUNDS}]
        "
    };
}

/// One round less. At the last, takes the frame back into `rax`.
macro_rules! next {
    () => {
        "   dec qword ptr [rsp]
            jnz 2b
            pop rax
            pop rax
        "
    };
}

/// Moves the stream of word `$b` at `$p` back by the whole bytes read, at most 7, and loads its word with the
/// counting bit. `$d` is the low half of `$b`.
macro_rules! reload {
    ($b:literal, $d:literal, $p:literal) => {
        concat!(
            "   tzcnt rax, ",
            $b,
            "
                mov ",
            $d,
            ", eax
                shr ",
            $d,
            ", 3
                and ",
            $d,
            ", 7
                sub ",
            $p,
            ", ",
            $b,
            "
                and eax, 7
                mov ",
            $b,
            ", qword ptr [",
            $p,
            "]
                or ",
            $b,
            ", 1
                shlx ",
            $b,
            ", ",
            $b,
            ", rax
            "
        )
    };
}

/// A one-symbol lookup of the stream of word `$b`, written at byte `$j` of its round at `$o`. The cell holds the
/// symbol above its code length, and `shlx` uses the low six bits of its count. A store of `ah` takes no register
/// from `r8` on.
macro_rules! single {
    ($b:literal, $o:literal, $j:literal) => {
        concat!(
            "   shrx rax, ",
            $b,
            ", r15
                movzx eax, word ptr [r14 + rax*2]
                shlx ",
            $b,
            ", ",
            $b,
            ", rax
                mov byte ptr [",
            $o,
            " + ",
            $j,
            "], ah
            "
        )
    };
}

/// The lookups of one symbol position in the four streams, so that their chains overlap.
macro_rules! singles {
    ($j:literal) => {
        concat!(
            single!("rcx", "rsi", $j),
            single!("rdx", "rdi", $j),
            single!("r8", "rbp", $j),
            single!("r9", "rbx", $j)
        )
    };
}

/// Runs at most `rounds` rounds of the one-symbol loop, and returns the rounds that ran. Each output has `5 * rounds`
/// bytes, and the four words lie in one section. The kernel runs in passes: a pass takes one round for each 8 bytes
/// between the lowest word and the section start, so a frame with short streams enters the kernel once.
#[expect(
    unsafe_code,
    reason = "the kernel reads the streams and the table and writes the outputs, within the room it checks"
)]
pub(super) fn singles(
    table: &[u16; 2048],
    log: u8,
    mut lanes: Lanes<'_, '_>,
    outs: [&mut [u8]; 4],
    rounds: usize,
) -> usize {
    let base = lanes.sections[0].as_ptr();
    assert!(available() && (1..=11).contains(&log));
    assert!(outs.iter().all(|out| out.len() >= 5 * rounds));
    assert!(
        lanes
            .sections
            .iter()
            .all(|section| core::ptr::eq(section.as_ptr(), base))
    );
    let mut frame = Frame {
        bits: *lanes.bits,
        words: lanes.words(0),
        outs: outs.map(<[u8]>::as_mut_ptr),
        table: table.as_ptr().cast(),
        rounds,
        shift: 64 - u64::from(log),
        base,
    };
    // SAFETY: the CPU has BMI2. The shift of at least 53 keeps each index below 2048, the table's length. A round
    // moves its word back by `(count >> 3) & 7` bytes, at most 7 for any table and any count, also the count that
    // `tzcnt` gives for a zero word on a CPU that runs it as `bsf`. `Lanes::words` checked that the section holds the
    // 8 bytes of each word, and a word only moves back. A pass starts with each word at the section start or above
    // it, and takes one round for each 8 bytes between the lowest word and that start, so each word stays there and
    // each load lies in the section. A round writes the 5 bytes at the round's offset of each output. The passes run
    // at most `rounds` rounds, and each output has `5 * rounds` bytes. The stack holds the rounds of the pass at
    // `[rsp]`, the rounds left at `[rsp + 8]`, the section start at `[rsp + 16]`, and the frame at `[rsp + 24]`. The
    // kernel restores `rbx`, `rbp`, and the stack pointer.
    unsafe {
        asm!(
            "   push rbx",
            "   push rbp",
            "   push rax",
            "   push qword ptr [rax + {BASE}]",
            "   push qword ptr [rax + {ROUNDS}]",
            "   push rax",
            "   mov rcx, qword ptr [rax + {BITS}]",
            "   mov rdx, qword ptr [rax + {BITS} + 8]",
            "   mov r8, qword ptr [rax + {BITS} + 16]",
            "   mov r9, qword ptr [rax + {BITS} + 24]",
            "   mov r10, qword ptr [rax + {WORDS}]",
            "   mov r11, qword ptr [rax + {WORDS} + 8]",
            "   mov r12, qword ptr [rax + {WORDS} + 16]",
            "   mov r13, qword ptr [rax + {WORDS} + 24]",
            "   mov rsi, qword ptr [rax + {OUTS}]",
            "   mov rdi, qword ptr [rax + {OUTS} + 8]",
            "   mov rbp, qword ptr [rax + {OUTS} + 16]",
            "   mov rbx, qword ptr [rax + {OUTS} + 24]",
            "   mov r14, qword ptr [rax + {TABLE}]",
            "   mov r15, qword ptr [rax + {SHIFT}]",
            // The rounds of a pass, from the lowest word and the rounds left.
            "2:",
            "   mov rax, r10",
            "   cmp rax, r11",
            "   cmova rax, r11",
            "   cmp rax, r12",
            "   cmova rax, r12",
            "   cmp rax, r13",
            "   cmova rax, r13",
            "   sub rax, qword ptr [rsp + 16]",
            "   shr rax, 3",
            "   cmp rax, qword ptr [rsp + 8]",
            "   cmova rax, qword ptr [rsp + 8]",
            "   test rax, rax",
            "   jz 9f",
            "   sub qword ptr [rsp + 8], rax",
            "   mov qword ptr [rsp], rax",
            "   .p2align 4",
            "3:",
            singles!("0"),
            singles!("1"),
            singles!("2"),
            singles!("3"),
            singles!("4"),
            reload!("rcx", "ecx", "r10"),
            reload!("rdx", "edx", "r11"),
            reload!("r8", "r8d", "r12"),
            reload!("r9", "r9d", "r13"),
            "   add rsi, 5",
            "   add rdi, 5",
            "   add rbp, 5",
            "   add rbx, 5",
            "   dec qword ptr [rsp]",
            "   jnz 3b",
            "   jmp 2b",
            "9:",
            "   mov rax, qword ptr [rsp + 24]",
            "   mov qword ptr [rax + {BITS}], rcx",
            "   mov qword ptr [rax + {BITS} + 8], rdx",
            "   mov qword ptr [rax + {BITS} + 16], r8",
            "   mov qword ptr [rax + {BITS} + 24], r9",
            "   mov qword ptr [rax + {WORDS}], r10",
            "   mov qword ptr [rax + {WORDS} + 8], r11",
            "   mov qword ptr [rax + {WORDS} + 16], r12",
            "   mov qword ptr [rax + {WORDS} + 24], r13",
            "   mov rcx, qword ptr [rsp + 8]",
            "   mov qword ptr [rax + {ROUNDS}], rcx",
            "   add rsp, 32",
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
            BITS = const offset_of!(Frame, bits),
            WORDS = const offset_of!(Frame, words),
            OUTS = const offset_of!(Frame, outs),
            TABLE = const offset_of!(Frame, table),
            ROUNDS = const offset_of!(Frame, rounds),
            SHIFT = const offset_of!(Frame, shift),
            BASE = const offset_of!(Frame, base),
        );
    }
    lanes.set(frame.words, frame.bits);
    rounds - frame.rounds
}

/// A two-symbol lookup of the stream of word `$b`: two bytes written at `$o`, and the output moved by the symbol
/// count, 1 or 2. The cell holds the bits of its codes in byte 0, the symbols in bytes 1 and 2, and bit 31 for two
/// symbols. The carry is that bit, so the output moves by 1 and the carry.
macro_rules! pair {
    ($b:literal, $o:literal) => {
        concat!(
            "   mov rax, ",
            $b,
            "
                shr rax, 53
                mov eax, dword ptr [rdi + rax*4]
                shlx ",
            $b,
            ", ",
            $b,
            ", rax
                rorx ecx, eax, 8
                mov word ptr [",
            $o,
            "], cx
                bt eax, 31
                adc ",
            $o,
            ", 1
            "
        )
    };
}

macro_rules! pairs {
    () => {
        concat!(
            pair!("rdx", "r14"),
            pair!("rsi", "r15"),
            pair!("r8", "rbx"),
            pair!("r9", "rbp")
        )
    };
}

/// Runs `rounds` rounds of the two-symbol loop. Each output has `10 * rounds` bytes, and each position moves by the
/// output that the lookups kept.
#[expect(
    unsafe_code,
    reason = "the kernel reads the streams and the table and writes the outputs, within the room it checks"
)]
pub(super) fn pairs(
    table: &[u32; 2048],
    mut lanes: Lanes<'_, '_>,
    outs: [&mut [u8]; 4],
    ops: &mut [usize; 4],
    rounds: usize,
) {
    assert!(available() && rounds > 0 && outs.iter().all(|out| out.len() >= 10 * rounds));
    let starts = outs.map(<[u8]>::as_mut_ptr);
    let mut frame = Frame {
        bits: *lanes.bits,
        words: lanes.words(rounds),
        outs: starts,
        table: table.as_ptr().cast(),
        rounds,
        shift: 0,
        base: core::ptr::null(),
    };
    // SAFETY: the CPU has BMI2. The shift of 53 keeps each index below 2048, the table's length. The streams move as
    // in `singles`. A lookup moves its output by 1 and one bit of its cell, 1 or 2 for any cell, so a round moves it
    // at most 10 bytes and writes at most 2 bytes past its fourth move, inside the 10 bytes of each round. The kernel
    // restores `rbx`, `rbp`, and the stack pointer.
    unsafe {
        asm!(
            enter!(),
            "   mov rdx, qword ptr [rax + {BITS}]",
            "   mov rsi, qword ptr [rax + {BITS} + 8]",
            "   mov r8, qword ptr [rax + {BITS} + 16]",
            "   mov r9, qword ptr [rax + {BITS} + 24]",
            "   mov r10, qword ptr [rax + {WORDS}]",
            "   mov r11, qword ptr [rax + {WORDS} + 8]",
            "   mov r12, qword ptr [rax + {WORDS} + 16]",
            "   mov r13, qword ptr [rax + {WORDS} + 24]",
            "   mov r14, qword ptr [rax + {OUTS}]",
            "   mov r15, qword ptr [rax + {OUTS} + 8]",
            "   mov rbx, qword ptr [rax + {OUTS} + 16]",
            "   mov rbp, qword ptr [rax + {OUTS} + 24]",
            "   mov rdi, qword ptr [rax + {TABLE}]",
            "   .p2align 4",
            "2:",
            pairs!(),
            pairs!(),
            pairs!(),
            pairs!(),
            pairs!(),
            reload!("rdx", "edx", "r10"),
            reload!("rsi", "esi", "r11"),
            reload!("r8", "r8d", "r12"),
            reload!("r9", "r9d", "r13"),
            next!(),
            "   mov qword ptr [rax + {BITS}], rdx",
            "   mov qword ptr [rax + {BITS} + 8], rsi",
            "   mov qword ptr [rax + {BITS} + 16], r8",
            "   mov qword ptr [rax + {BITS} + 24], r9",
            "   mov qword ptr [rax + {WORDS}], r10",
            "   mov qword ptr [rax + {WORDS} + 8], r11",
            "   mov qword ptr [rax + {WORDS} + 16], r12",
            "   mov qword ptr [rax + {WORDS} + 24], r13",
            "   mov qword ptr [rax + {OUTS}], r14",
            "   mov qword ptr [rax + {OUTS} + 8], r15",
            "   mov qword ptr [rax + {OUTS} + 16], rbx",
            "   mov qword ptr [rax + {OUTS} + 24], rbp",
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
            BITS = const offset_of!(Frame, bits),
            WORDS = const offset_of!(Frame, words),
            OUTS = const offset_of!(Frame, outs),
            TABLE = const offset_of!(Frame, table),
            ROUNDS = const offset_of!(Frame, rounds),
        );
    }
    lanes.set(frame.words, frame.bits);
    for ((op, end), start) in ops.iter_mut().zip(frame.outs).zip(starts) {
        *op += end.addr() - start.addr();
    }
}
