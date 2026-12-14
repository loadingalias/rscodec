//! The AArch64 kernels of the four-stream Huffman loops. Each decodes the symbols of the portable loop in the same
//! order, with the same tables. A set bit below the loaded bytes of a word counts the bits read.
//!
//! A stream waits on each lookup in turn: the bits of a symbol give the place of the next. A reload after the
//! lookups of a round adds its load to that wait. So a round has three lookups, and the next word of a stream loads
//! after the first: the other two lookups read the old word and also shift the new one. A word then has at most 29
//! bits read at the start of a round and 62 at its end.

use core::arch::asm;

use super::Lanes;

/// Each AArch64 CPU runs the kernels.
pub(super) const fn available() -> bool {
    true
}

/// The symbols of a round of the one-symbol loop, and the lookups of a round of the two-symbol loop.
pub(super) const ROUND: usize = 3;

/// The output bytes that a round of the two-symbol loop needs: each lookup writes two bytes and keeps one or two.
pub(super) const PAIRS_ROOM: usize = 2 * ROUND;

/// Moves stream `$k` back by the whole bytes that its word has read, at most 5 after the first lookup of a round, and
/// loads the next word `{w$k}` with the counting bit, shifted by the other bits read.
macro_rules! ahead {
    ($k:literal) => {
        concat!(
            "   rbit {t0}, {b",
            $k,
            "}
                clz {t0}, {t0}
                ubfx {t1}, {t0}, #3, #3
                sub {p",
            $k,
            "}, {p",
            $k,
            "}, {t1}
                ldr {w",
            $k,
            "}, [{p",
            $k,
            "}]
                orr {w",
            $k,
            "}, {w",
            $k,
            "}, #1
                and {t0}, {t0}, #7
                lsl {w",
            $k,
            "}, {w",
            $k,
            "}, {t0}
            "
        )
    };
}

/// A one-symbol lookup of stream `$k`, written at byte `$j` of its round. The cell holds the symbol above its code
/// length, and a shift by a register uses the low six bits of its count.
macro_rules! single {
    ($k:literal, $j:literal) => {
        concat!(
            "   lsr {t0}, {b",
            $k,
            "}, {shift}
                ldrh {t1:w}, [{table}, {t0}, lsl #1]
                lsl {b",
            $k,
            "}, {b",
            $k,
            "}, {t1}
                lsr {t1:w}, {t1:w}, #8
                strb {t1:w}, [{o",
            $k,
            "}, #",
            $j,
            "]
            "
        )
    };
}

/// The second lookup of a round: it reads the old word and shifts both words.
macro_rules! single_both {
    ($k:literal, $j:literal) => {
        concat!(
            "   lsr {t0}, {b",
            $k,
            "}, {shift}
                ldrh {t1:w}, [{table}, {t0}, lsl #1]
                lsl {b",
            $k,
            "}, {b",
            $k,
            "}, {t1}
                lsl {w",
            $k,
            "}, {w",
            $k,
            "}, {t1}
                lsr {t1:w}, {t1:w}, #8
                strb {t1:w}, [{o",
            $k,
            "}, #",
            $j,
            "]
            "
        )
    };
}

/// The last lookup of a round: it reads the old word, and the next word shifted by its bits becomes the word.
macro_rules! single_last {
    ($k:literal, $j:literal) => {
        concat!(
            "   lsr {t0}, {b",
            $k,
            "}, {shift}
                ldrh {t1:w}, [{table}, {t0}, lsl #1]
                lsl {b",
            $k,
            "}, {w",
            $k,
            "}, {t1}
                lsr {t1:w}, {t1:w}, #8
                strb {t1:w}, [{o",
            $k,
            "}, #",
            $j,
            "]
            "
        )
    };
}

/// One step of a round in the four streams, so that their chains overlap.
macro_rules! each {
    ($step:ident $(, $j:literal)?) => {
        concat!($step!("0" $(, $j)?), $step!("1" $(, $j)?), $step!("2" $(, $j)?), $step!("3" $(, $j)?))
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
    assert!((1..=11).contains(&log) && outs.iter().all(|out| out.len() >= ROUND * rounds));
    // A word that the portable loop or a kernel leaves has at most 29 bits read.
    assert!(lanes.bits.iter().all(|bits| bits.trailing_zeros() <= 29));
    assert!(
        lanes
            .sections
            .iter()
            .all(|section| core::ptr::eq(section.as_ptr(), base))
    );
    let [mut p0, mut p1, mut p2, mut p3] = lanes.words(0);
    let [mut b0, mut b1, mut b2, mut b3] = *lanes.bits;
    let [o0, o1, o2, o3] = outs.map(<[u8]>::as_mut_ptr);
    let mut left = rounds;
    // SAFETY: the shift of at least 53 keeps each index below 2048, the table's length. A round moves its word back
    // once, by the whole bytes of the bits read after its first lookup, and the three-bit field keeps that step at
    // most 7 bytes for any table. `Lanes::words` checked that the section holds the 8 bytes of each word, and a word
    // only moves back. A pass starts with each word at the section start or above it, and takes one round for each 8
    // bytes between the lowest word and that start, so each word stays there and each load lies in the section. A
    // round writes the 3 bytes at the round's offset of each output. The passes run at most `rounds` rounds, and each
    // output has `ROUND * rounds` bytes.
    unsafe {
        asm!(
            "2:",
            "   cmp {p0}, {p1}",
            "   csel {t0}, {p0}, {p1}, lo",
            "   cmp {t0}, {p2}",
            "   csel {t0}, {t0}, {p2}, lo",
            "   cmp {t0}, {p3}",
            "   csel {t0}, {t0}, {p3}, lo",
            "   sub {t0}, {t0}, {base}",
            "   lsr {t0}, {t0}, #3",
            "   cmp {t0}, {left}",
            "   csel {rounds}, {t0}, {left}, lo",
            "   cbz {rounds}, 9f",
            "   sub {left}, {left}, {rounds}",
            "3:",
            each!(single, "0"),
            each!(ahead),
            each!(single_both, "1"),
            each!(single_last, "2"),
            "   add {o0}, {o0}, #3",
            "   add {o1}, {o1}, #3",
            "   add {o2}, {o2}, #3",
            "   add {o3}, {o3}, #3",
            "   subs {rounds}, {rounds}, #1",
            "   b.ne 3b",
            "   b 2b",
            "9:",
            b0 = inout(reg) b0,
            b1 = inout(reg) b1,
            b2 = inout(reg) b2,
            b3 = inout(reg) b3,
            p0 = inout(reg) p0,
            p1 = inout(reg) p1,
            p2 = inout(reg) p2,
            p3 = inout(reg) p3,
            o0 = inout(reg) o0 => _,
            o1 = inout(reg) o1 => _,
            o2 = inout(reg) o2 => _,
            o3 = inout(reg) o3 => _,
            w0 = out(reg) _,
            w1 = out(reg) _,
            w2 = out(reg) _,
            w3 = out(reg) _,
            left = inout(reg) left,
            rounds = out(reg) _,
            base = in(reg) base,
            table = in(reg) table.as_ptr(),
            shift = in(reg) 64 - u64::from(log),
            t0 = out(reg) _,
            t1 = out(reg) _,
            options(nostack),
        );
    }
    lanes.set([p0, p1, p2, p3], [b0, b1, b2, b3]);
    rounds - left
}

/// Lookup `$j` of stream `$k` in a round of the two-symbol loop: two bytes written at `$j` after the output position,
/// which then moves by the symbols after the first, 0 or 1. The cell holds the bits of its codes in byte 0, the symbols
/// in bytes 1 and 2, and bit 31 for two symbols.
macro_rules! pair {
    ($k:literal, $j:literal) => {
        concat!(
            "   lsr {t0}, {b",
            $k,
            "}, #53
                ldr {t1:w}, [{table}, {t0}, lsl #2]
                lsl {b",
            $k,
            "}, {b",
            $k,
            "}, {t1}
                lsr {t0:w}, {t1:w}, #8
                sturh {t0:w}, [{o",
            $k,
            "}, #",
            $j,
            "]
                add {o",
            $k,
            "}, {o",
            $k,
            "}, {t1}, lsr #31
            "
        )
    };
}

/// The second lookup of a round of the two-symbol loop: it reads the old word and shifts both words.
macro_rules! pair_both {
    ($k:literal, $j:literal) => {
        concat!(
            "   lsr {t0}, {b",
            $k,
            "}, #53
                ldr {t1:w}, [{table}, {t0}, lsl #2]
                lsl {b",
            $k,
            "}, {b",
            $k,
            "}, {t1}
                lsl {w",
            $k,
            "}, {w",
            $k,
            "}, {t1}
                lsr {t0:w}, {t1:w}, #8
                sturh {t0:w}, [{o",
            $k,
            "}, #",
            $j,
            "]
                add {o",
            $k,
            "}, {o",
            $k,
            "}, {t1}, lsr #31
            "
        )
    };
}

/// The last lookup of a round of the two-symbol loop: the next word shifted by its bits becomes the word.
macro_rules! pair_last {
    ($k:literal, $j:literal) => {
        concat!(
            "   lsr {t0}, {b",
            $k,
            "}, #53
                ldr {t1:w}, [{table}, {t0}, lsl #2]
                lsl {b",
            $k,
            "}, {w",
            $k,
            "}, {t1}
                lsr {t0:w}, {t1:w}, #8
                sturh {t0:w}, [{o",
            $k,
            "}, #",
            $j,
            "]
                add {o",
            $k,
            "}, {o",
            $k,
            "}, {t1}, lsr #31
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
    table: &[u32; 2048],
    mut lanes: Lanes<'_, '_>,
    outs: [&mut [u8]; 4],
    ops: &mut [usize; 4],
    rounds: usize,
) {
    assert!(rounds > 0 && outs.iter().all(|out| out.len() >= PAIRS_ROOM * rounds));
    // A word that the portable loop or a kernel leaves has at most 29 bits read.
    assert!(lanes.bits.iter().all(|bits| bits.trailing_zeros() <= 29));
    let [mut p0, mut p1, mut p2, mut p3] = lanes.words(rounds);
    let [mut b0, mut b1, mut b2, mut b3] = *lanes.bits;
    let starts = outs.map(<[u8]>::as_mut_ptr);
    let [mut o0, mut o1, mut o2, mut o3] = starts;
    // SAFETY: the shift of 53 keeps each index below 2048, the table's length. The streams move as in `singles`, and
    // `Lanes::words` checked 7 bytes for each round below each word. Lookup `j` of a round writes 2 bytes at `j` after
    // its output position, which each earlier lookup moved by 0 or 1 for any cell. So a round writes at most to its
    // byte `2 + 2 + 2`, inside the 6 bytes of each round, and then moves the position by 3: at most 6 bytes.
    unsafe {
        asm!(
            "2:",
            each!(pair, "0"),
            each!(ahead),
            each!(pair_both, "1"),
            each!(pair_last, "2"),
            "   add {o0}, {o0}, #3",
            "   add {o1}, {o1}, #3",
            "   add {o2}, {o2}, #3",
            "   add {o3}, {o3}, #3",
            "   subs {rounds}, {rounds}, #1",
            "   b.ne 2b",
            b0 = inout(reg) b0,
            b1 = inout(reg) b1,
            b2 = inout(reg) b2,
            b3 = inout(reg) b3,
            p0 = inout(reg) p0,
            p1 = inout(reg) p1,
            p2 = inout(reg) p2,
            p3 = inout(reg) p3,
            o0 = inout(reg) o0,
            o1 = inout(reg) o1,
            o2 = inout(reg) o2,
            o3 = inout(reg) o3,
            w0 = out(reg) _,
            w1 = out(reg) _,
            w2 = out(reg) _,
            w3 = out(reg) _,
            rounds = inout(reg) rounds => _,
            table = in(reg) table.as_ptr(),
            t0 = out(reg) _,
            t1 = out(reg) _,
            options(nostack),
        );
    }
    lanes.set([p0, p1, p2, p3], [b0, b1, b2, b3]);
    for ((op, end), start) in ops.iter_mut().zip([o0, o1, o2, o3]).zip(starts) {
        *op += end.addr() - start.addr();
    }
}
