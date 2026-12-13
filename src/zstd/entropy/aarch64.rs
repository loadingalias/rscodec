//! The AArch64 kernels of the four-stream Huffman loops. Each runs the rounds that the portable loop counted, with the
//! same reads and writes: each stream decodes five lookups, then moves back by the whole bytes that it read and loads
//! eight bytes. A set bit below the loaded bytes counts the bits read.

use core::arch::asm;

/// One stream of a kernel run: the position of its word in `stream`, its word with the counting bit, and its output.
pub(super) struct Lane<'a, 'b> {
    pub(super) stream: &'a [u8],
    pub(super) ip: &'b mut usize,
    pub(super) bits: &'b mut u64,
}

/// Checks the room of each lane and gives the address of its word.
fn words(lanes: &[Lane<'_, '_>; 4], rounds: usize) -> [*const u8; 4] {
    core::array::from_fn(|k| {
        let lane = &lanes[k];
        assert!(*lane.ip >= 7 * rounds && *lane.ip + 8 <= lane.stream.len());
        lane.stream.as_ptr().wrapping_add(*lane.ip)
    })
}

/// Writes back the position of each word.
fn positions(lanes: &mut [Lane<'_, '_>; 4], words: [*const u8; 4]) {
    for (lane, word) in lanes.iter_mut().zip(words) {
        *lane.ip = word.addr() - lane.stream.as_ptr().addr();
    }
}

/// Moves stream `$k` back by the whole bytes read, at most 7, and loads its word with the counting bit.
macro_rules! reload {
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
                ldr {b",
            $k,
            "}, [{p",
            $k,
            "}]
                orr {b",
            $k,
            "}, {b",
            $k,
            "}, #1
                and {t0}, {t0}, #7
                lsl {b",
            $k,
            "}, {b",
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

/// The lookups of one symbol position in the four streams, so that their chains overlap.
macro_rules! singles {
    ($j:literal) => {
        concat!(single!("0", $j), single!("1", $j), single!("2", $j), single!("3", $j))
    };
}

/// Runs `rounds` rounds of the one-symbol loop. Each output has `5 * rounds` bytes.
#[expect(
    unsafe_code,
    reason = "the kernel reads the streams and the table and writes the outputs, within the room it checks"
)]
pub(super) fn singles(table: &[u16; 2048], log: u8, mut lanes: [Lane<'_, '_>; 4], outs: [&mut [u8]; 4], rounds: usize) {
    assert!(rounds > 0 && (1..=11).contains(&log) && outs.iter().all(|out| out.len() >= 5 * rounds));
    let [mut p0, mut p1, mut p2, mut p3] = words(&lanes, rounds);
    let [mut b0, mut b1, mut b2, mut b3] = [0, 1, 2, 3].map(|k| *lanes[k].bits);
    let [o0, o1, o2, o3] = outs.map(<[u8]>::as_mut_ptr);
    // SAFETY: the shift of at least 53 keeps each index below 2048, the table's length. A round reads at most 55 bits
    // after at most 7, so it moves its word back at most 7 bytes, and the clamp of the step keeps that bound for any
    // table. The assert keeps 7 bytes per round below each word, so each load lies in its stream. A round writes the
    // 5 bytes at the round's offset of each output, which has `5 * rounds` bytes.
    unsafe {
        asm!(
            "2:",
            singles!("0"),
            singles!("1"),
            singles!("2"),
            singles!("3"),
            singles!("4"),
            reload!("0"),
            reload!("1"),
            reload!("2"),
            reload!("3"),
            "   add {o0}, {o0}, #5",
            "   add {o1}, {o1}, #5",
            "   add {o2}, {o2}, #5",
            "   add {o3}, {o3}, #5",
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
            o0 = inout(reg) o0 => _,
            o1 = inout(reg) o1 => _,
            o2 = inout(reg) o2 => _,
            o3 = inout(reg) o3 => _,
            rounds = inout(reg) rounds => _,
            table = in(reg) table.as_ptr(),
            shift = in(reg) 64 - u64::from(log),
            t0 = out(reg) _,
            t1 = out(reg) _,
            options(nostack),
        );
    }
    for (lane, bits) in lanes.iter_mut().zip([b0, b1, b2, b3]) {
        *lane.bits = bits;
    }
    positions(&mut lanes, [p0, p1, p2, p3]);
}

/// A two-symbol lookup of stream `$k`: two bytes written, and the output moved by the symbol count, 1 or 2. The cell
/// holds the bits of its codes in byte 0, the count in byte 1, and the symbols in bytes 2 and 3.
macro_rules! pair {
    ($k:literal) => {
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
                lsr {t0:w}, {t1:w}, #16
                strh {t0:w}, [{o",
            $k,
            "}]
                ubfx {t1}, {t1}, #8, #1
                add {o",
            $k,
            "}, {o",
            $k,
            "}, #2
                sub {o",
            $k,
            "}, {o",
            $k,
            "}, {t1}
            "
        )
    };
}

macro_rules! pairs {
    () => {
        concat!(pair!("0"), pair!("1"), pair!("2"), pair!("3"))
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
    mut lanes: [Lane<'_, '_>; 4],
    outs: [&mut [u8]; 4],
    ops: &mut [usize; 4],
    rounds: usize,
) {
    assert!(rounds > 0 && outs.iter().all(|out| out.len() >= 10 * rounds));
    let [mut p0, mut p1, mut p2, mut p3] = words(&lanes, rounds);
    let [mut b0, mut b1, mut b2, mut b3] = [0, 1, 2, 3].map(|k| *lanes[k].bits);
    let starts = outs.map(<[u8]>::as_mut_ptr);
    let [mut o0, mut o1, mut o2, mut o3] = starts;
    // SAFETY: the shift of 53 keeps each index below 2048, the table's length. The streams move as in `singles`. A
    // lookup moves its output by `2 - (count & 1)`, 1 or 2 for any cell, so a round moves it at most 10 bytes and
    // writes at most 2 bytes past its fourth move, inside the 10 bytes of each round.
    unsafe {
        asm!(
            "2:",
            pairs!(),
            pairs!(),
            pairs!(),
            pairs!(),
            pairs!(),
            reload!("0"),
            reload!("1"),
            reload!("2"),
            reload!("3"),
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
            rounds = inout(reg) rounds => _,
            table = in(reg) table.as_ptr(),
            t0 = out(reg) _,
            t1 = out(reg) _,
            options(nostack),
        );
    }
    for (lane, bits) in lanes.iter_mut().zip([b0, b1, b2, b3]) {
        *lane.bits = bits;
    }
    positions(&mut lanes, [p0, p1, p2, p3]);
    for ((op, end), start) in ops.iter_mut().zip([o0, o1, o2, o3]).zip(starts) {
        *op += end.addr() - start.addr();
    }
}
