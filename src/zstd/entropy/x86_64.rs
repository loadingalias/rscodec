//! The x86-64 kernels of the four-stream Huffman loops, for a CPU with BMI2. Each decodes the symbols of the portable
//! loop in the same order, with the same tables. A set bit below the loaded bytes of a word counts the bits read.
//!
//! A stream waits on each lookup in turn: the bits of a symbol give the place of the next. A reload after the
//! lookups of a round adds its load to that wait. So a round has three lookups, and the next word of a stream loads
//! after the first: the other two lookups read the old word and also shift the new one. A word then has at most 29
//! bits read at the start of a round and 62 at its end.
//!
//! An Intel CPU runs each shift, rotate, and add with carry on one of two ports, and the two shifts of a lookup are
//! in the wait of its stream. So a lookup has no other instruction of these kinds: it reads each field of a cell with
//! its own load.
//!
//! A kernel holds 15 values in registers: a scratch value, the four words, the four next words, the four outputs, the
//! table, and the shift or a second scratch value. Rust does not lend `rbx` and `rbp` to `asm!`, so each kernel saves
//! them. The place of each word is on the stack, as the address of its first bit, and so is the round count.

use core::{arch::asm, mem::offset_of};

use super::{Lanes, Pair};

/// The symbols of a round of the one-symbol loop, and the lookups of a round of the two-symbol loop.
pub(super) const ROUND: usize = 3;

/// The output bytes that a round of the two-symbol loop needs: each lookup writes two bytes and keeps one or two.
pub(super) const PAIRS_ROOM: usize = 2 * ROUND;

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

/// Moves the stream of word `$b` back by the whole bytes that the word has read, and loads its next word `$w` with
/// the counting bit, shifted by the other bits read. `$q` is the stack slot with the address of the first bit of the
/// word. The mask keeps the step at most 7 bytes for any count, also the count that `tzcnt` gives for a zero word on a
/// CPU that runs it as `bsf`.
macro_rules! ahead {
    ($b:literal, $w:literal, $q:literal) => {
        concat!(
            "   tzcnt rax, ",
            $b,
            "
                and eax, 63
                mov ",
            $w,
            ", qword ptr [",
            $q,
            "]
                sub ",
            $w,
            ", rax
                and eax, 7
                add ",
            $w,
            ", rax
                mov qword ptr [",
            $q,
            "], ",
            $w,
            "
                shr ",
            $w,
            ", 3
                mov ",
            $w,
            ", qword ptr [",
            $w,
            "]
                or ",
            $w,
            ", 1
                shlx ",
            $w,
            ", ",
            $w,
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

/// The second lookup of a round: it reads the old word `$b` and shifts both words.
macro_rules! single_both {
    ($b:literal, $w:literal, $o:literal, $j:literal) => {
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
                shlx ",
            $w,
            ", ",
            $w,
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

/// The last lookup of a round: it reads the old word, and the next word shifted by its bits becomes the word.
macro_rules! single_last {
    ($b:literal, $w:literal, $o:literal, $j:literal) => {
        concat!(
            "   shrx rax, ",
            $b,
            ", r15
                movzx eax, word ptr [r14 + rax*2]
                shlx ",
            $b,
            ", ",
            $w,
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

/// Runs at most `rounds` rounds of the one-symbol loop, and returns the rounds that ran. Each output has
/// `ROUND * rounds` bytes, and the four words lie in one section. The kernel runs in passes: a pass takes one round
/// for each 8 bytes between the lowest word and the section start, so a frame with short streams enters the kernel
/// once.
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
    assert!(outs.iter().all(|out| out.len() >= ROUND * rounds));
    // A word that the portable loop or a kernel leaves has at most 29 bits read.
    assert!(lanes.bits.iter().all(|bits| bits.trailing_zeros() <= 29));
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
    // moves its word back once, by the whole bytes of a count that the mask keeps below 64: at most 7 bytes for any
    // table. `Lanes::words` checked that the section holds the 8 bytes of each word, and a word only moves back. A pass
    // starts with each word at the section start or above it, and takes one round for each 8 bytes between the lowest
    // word and that start, so each word stays there and each load lies in the section. A round writes the 3 bytes at
    // the round's offset of each output. The passes run at most `rounds` rounds, and each output has `ROUND * rounds`
    // bytes. The stack holds the rounds of the pass at `[rsp]`, the rounds left at `[rsp + 8]`, the section start at
    // `[rsp + 16]`, eight times the address of each word from `[rsp + 24]`, and the frame at `[rsp + 56]`. A user
    // address is below 2^56, so eight times it is exact. The kernel restores `rbx`, `rbp`, and the stack pointer.
    unsafe {
        asm!(
            "   push rbx",
            "   push rbp",
            "   push rax",
            "   mov rcx, qword ptr [rax + {WORDS} + 24]",
            "   shl rcx, 3",
            "   push rcx",
            "   mov rcx, qword ptr [rax + {WORDS} + 16]",
            "   shl rcx, 3",
            "   push rcx",
            "   mov rcx, qword ptr [rax + {WORDS} + 8]",
            "   shl rcx, 3",
            "   push rcx",
            "   mov rcx, qword ptr [rax + {WORDS}]",
            "   shl rcx, 3",
            "   push rcx",
            "   push qword ptr [rax + {BASE}]",
            "   push qword ptr [rax + {ROUNDS}]",
            "   push rax",
            "   mov rcx, qword ptr [rax + {BITS}]",
            "   mov rdx, qword ptr [rax + {BITS} + 8]",
            "   mov r8, qword ptr [rax + {BITS} + 16]",
            "   mov r9, qword ptr [rax + {BITS} + 24]",
            "   mov rsi, qword ptr [rax + {OUTS}]",
            "   mov rdi, qword ptr [rax + {OUTS} + 8]",
            "   mov rbp, qword ptr [rax + {OUTS} + 16]",
            "   mov rbx, qword ptr [rax + {OUTS} + 24]",
            "   mov r14, qword ptr [rax + {TABLE}]",
            "   mov r15, qword ptr [rax + {SHIFT}]",
            // The rounds of a pass, from the lowest word and the rounds left.
            "2:",
            "   mov rax, qword ptr [rsp + 24]",
            "   cmp rax, qword ptr [rsp + 32]",
            "   cmova rax, qword ptr [rsp + 32]",
            "   cmp rax, qword ptr [rsp + 40]",
            "   cmova rax, qword ptr [rsp + 40]",
            "   cmp rax, qword ptr [rsp + 48]",
            "   cmova rax, qword ptr [rsp + 48]",
            "   shr rax, 3",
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
            single!("rcx", "rsi", "0"),
            single!("rdx", "rdi", "0"),
            single!("r8", "rbp", "0"),
            single!("r9", "rbx", "0"),
            ahead!("rcx", "r10", "rsp + 24"),
            ahead!("rdx", "r11", "rsp + 32"),
            ahead!("r8", "r12", "rsp + 40"),
            ahead!("r9", "r13", "rsp + 48"),
            single_both!("rcx", "r10", "rsi", "1"),
            single_both!("rdx", "r11", "rdi", "1"),
            single_both!("r8", "r12", "rbp", "1"),
            single_both!("r9", "r13", "rbx", "1"),
            single_last!("rcx", "r10", "rsi", "2"),
            single_last!("rdx", "r11", "rdi", "2"),
            single_last!("r8", "r12", "rbp", "2"),
            single_last!("r9", "r13", "rbx", "2"),
            "   add rsi, 3",
            "   add rdi, 3",
            "   add rbp, 3",
            "   add rbx, 3",
            "   dec qword ptr [rsp]",
            "   jnz 3b",
            "   jmp 2b",
            "9:",
            "   mov rax, qword ptr [rsp + 56]",
            "   mov qword ptr [rax + {BITS}], rcx",
            "   mov qword ptr [rax + {BITS} + 8], rdx",
            "   mov qword ptr [rax + {BITS} + 16], r8",
            "   mov qword ptr [rax + {BITS} + 24], r9",
            "   mov rcx, qword ptr [rsp + 24]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS}], rcx",
            "   mov rcx, qword ptr [rsp + 32]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS} + 8], rcx",
            "   mov rcx, qword ptr [rsp + 40]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS} + 16], rcx",
            "   mov rcx, qword ptr [rsp + 48]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS} + 24], rcx",
            "   mov rcx, qword ptr [rsp + 8]",
            "   mov qword ptr [rax + {ROUNDS}], rcx",
            "   add rsp, 64",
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

/// A two-symbol lookup of the stream of word `$b`: two bytes written at `$o`, and the output moved by the count of the
/// cell. The cell holds the bits of its codes in byte 0, the symbols in bytes 1 and 2, and their count in byte 3. The
/// load of the whole cell is first, because the stream waits on it.
macro_rules! pair {
    ($b:literal, $o:literal) => {
        concat!(
            "   mov rax, ",
            $b,
            "
                shr rax, 53
                mov ecx, dword ptr [rdi + rax*4]
                shlx ",
            $b,
            ", ",
            $b,
            ", rcx
                movzx ecx, word ptr [rdi + rax*4 + 1]
                mov word ptr [",
            $o,
            "], cx
                movzx eax, byte ptr [rdi + rax*4 + 3]
                add ",
            $o,
            ", rax
            "
        )
    };
}

/// The second lookup of a round of the two-symbol loop: it reads the old word `$b` and shifts both words.
macro_rules! pair_both {
    ($b:literal, $w:literal, $o:literal) => {
        concat!(
            "   mov rax, ",
            $b,
            "
                shr rax, 53
                mov ecx, dword ptr [rdi + rax*4]
                shlx ",
            $b,
            ", ",
            $b,
            ", rcx
                shlx ",
            $w,
            ", ",
            $w,
            ", rcx
                movzx ecx, word ptr [rdi + rax*4 + 1]
                mov word ptr [",
            $o,
            "], cx
                movzx eax, byte ptr [rdi + rax*4 + 3]
                add ",
            $o,
            ", rax
            "
        )
    };
}

/// The last lookup of a round of the two-symbol loop: the next word shifted by its bits becomes the word.
macro_rules! pair_last {
    ($b:literal, $w:literal, $o:literal) => {
        concat!(
            "   mov rax, ",
            $b,
            "
                shr rax, 53
                mov ecx, dword ptr [rdi + rax*4]
                shlx ",
            $b,
            ", ",
            $w,
            ", rcx
                movzx ecx, word ptr [rdi + rax*4 + 1]
                mov word ptr [",
            $o,
            "], cx
                movzx eax, byte ptr [rdi + rax*4 + 3]
                add ",
            $o,
            ", rax
            "
        )
    };
}

/// Runs `rounds` rounds of the two-symbol loop. Each output has `PAIRS_ROOM * rounds` bytes, and each position moves
/// by the output that the lookups kept.
#[expect(
    unsafe_code,
    reason = "the kernel reads the streams and the table and writes the outputs, within the room it checks"
)]
pub(super) fn pairs(
    table: &[Pair; 2048],
    mut lanes: Lanes<'_, '_>,
    outs: [&mut [u8]; 4],
    ops: &mut [usize; 4],
    rounds: usize,
) {
    assert!(available() && rounds > 0 && outs.iter().all(|out| out.len() >= PAIRS_ROOM * rounds));
    // A word that the portable loop or a kernel leaves has at most 29 bits read.
    assert!(lanes.bits.iter().all(|bits| bits.trailing_zeros() <= 29));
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
    // in `singles`, and `Lanes::words` checked 7 bytes for each round below each word. A lookup reads its cell and
    // the two fields inside it, writes 2 bytes at its output, and moves the output by the count of the cell, at most 2
    // for any `Pair`. So a round writes and moves inside the 6 bytes of each round. The stack holds the rounds at `[rsp]`, eight times the
    // address of each word from `[rsp + 8]`, and the frame at `[rsp + 40]`. The kernel restores `rbx`, `rbp`, and the
    // stack pointer.
    unsafe {
        asm!(
            "   push rbx",
            "   push rbp",
            "   push rax",
            "   mov rcx, qword ptr [rax + {WORDS} + 24]",
            "   shl rcx, 3",
            "   push rcx",
            "   mov rcx, qword ptr [rax + {WORDS} + 16]",
            "   shl rcx, 3",
            "   push rcx",
            "   mov rcx, qword ptr [rax + {WORDS} + 8]",
            "   shl rcx, 3",
            "   push rcx",
            "   mov rcx, qword ptr [rax + {WORDS}]",
            "   shl rcx, 3",
            "   push rcx",
            "   push qword ptr [rax + {ROUNDS}]",
            "   mov rdx, qword ptr [rax + {BITS}]",
            "   mov rsi, qword ptr [rax + {BITS} + 8]",
            "   mov r8, qword ptr [rax + {BITS} + 16]",
            "   mov r9, qword ptr [rax + {BITS} + 24]",
            "   mov r14, qword ptr [rax + {OUTS}]",
            "   mov r15, qword ptr [rax + {OUTS} + 8]",
            "   mov rbx, qword ptr [rax + {OUTS} + 16]",
            "   mov rbp, qword ptr [rax + {OUTS} + 24]",
            "   mov rdi, qword ptr [rax + {TABLE}]",
            "   .p2align 4",
            "2:",
            pair!("rdx", "r14"),
            pair!("rsi", "r15"),
            pair!("r8", "rbx"),
            pair!("r9", "rbp"),
            ahead!("rdx", "r10", "rsp + 8"),
            ahead!("rsi", "r11", "rsp + 16"),
            ahead!("r8", "r12", "rsp + 24"),
            ahead!("r9", "r13", "rsp + 32"),
            pair_both!("rdx", "r10", "r14"),
            pair_both!("rsi", "r11", "r15"),
            pair_both!("r8", "r12", "rbx"),
            pair_both!("r9", "r13", "rbp"),
            pair_last!("rdx", "r10", "r14"),
            pair_last!("rsi", "r11", "r15"),
            pair_last!("r8", "r12", "rbx"),
            pair_last!("r9", "r13", "rbp"),
            "   dec qword ptr [rsp]",
            "   jnz 2b",
            "   mov rax, qword ptr [rsp + 40]",
            "   mov qword ptr [rax + {BITS}], rdx",
            "   mov qword ptr [rax + {BITS} + 8], rsi",
            "   mov qword ptr [rax + {BITS} + 16], r8",
            "   mov qword ptr [rax + {BITS} + 24], r9",
            "   mov rcx, qword ptr [rsp + 8]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS}], rcx",
            "   mov rcx, qword ptr [rsp + 16]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS} + 8], rcx",
            "   mov rcx, qword ptr [rsp + 24]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS} + 16], rcx",
            "   mov rcx, qword ptr [rsp + 32]",
            "   shr rcx, 3",
            "   mov qword ptr [rax + {WORDS} + 24], rcx",
            "   mov qword ptr [rax + {OUTS}], r14",
            "   mov qword ptr [rax + {OUTS} + 8], r15",
            "   mov qword ptr [rax + {OUTS} + 16], rbx",
            "   mov qword ptr [rax + {OUTS} + 24], rbp",
            "   add rsp, 48",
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
