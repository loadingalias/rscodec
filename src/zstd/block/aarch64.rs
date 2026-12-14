//! The AArch64 kernel of the Zstd sequence loop. It decodes and copies the sequences of the portable loop in the same
//! order, with the same tables, repeat offsets, and fixed-width copies, while each sequence has 16 block bytes below
//! the reader and passes the checks of `wild::Cursor`. It stops before any other sequence, and the portable loop
//! continues from the same state.

use core::{arch::asm, mem::offset_of};

use super::super::entropy::Reverse;
use super::wild::Cursor;
use super::{Exit, Seat, Tables, WILD};

/// The values that the kernel reads from memory, because the registers hold the hot values.
#[repr(C)]
struct Frame {
    /// The highest literal position after a sequence's literals: 32 bytes before the end of the literal slice.
    lend: usize,
    window: usize,
    /// The third repeat offset.
    r2: usize,
    /// libzstd's spread of a short match: what the source moves before its second four bytes, at 0, and what it
    /// moves back after them, at 16, for distances 0 to 8. Distances from 8 on take the row of a plain copy.
    spread: [u8; 32],
}

const SPREAD: [u8; 32] = [
    0, 1, 2, 1, 4, 4, 4, 4, 4, 0, 0, 0, 0, 0, 0, 0, //
    8, 8, 8, 7, 8, 9, 10, 11, 4, 0, 0, 0, 0, 0, 0, 0,
];

/// `{dst}` = the next `n` bits of the stream, as `Reverse::read` gives them, where the low six bits of `$shift` are `n`.
/// `{bits}` holds the word shifted left by the bits read, so a value waits two operations on it and the next read one.
/// A shift by a register uses the low six bits of its count. `$dst` may be `$shift`. The caller counts the bits.
macro_rules! read {
    ($dst:literal, $shift:literal) => {
        concat!(
            "   lsr {t3}, {bits}, #1
                mvn {t2}, ",
            $shift,
            "
                lsl {bits}, {bits}, ",
            $shift,
            "
                lsr ",
            $dst,
            ", {t3}, {t2}\n"
        )
    };
}

/// `Reverse::reload` far from the stream start: move back by the whole bytes read.
macro_rules! reload {
    () => {
        "   lsr {t3}, {used}, #3
            sub {ip}, {ip}, {t3}
            and {used}, {used}, #7
            ldr {bits}, [{ip}]
            lsl {bits}, {bits}, {used}
        "
    };
}

/// Runs sequences until the stream start is near, no sequence is left, or a decoded sequence needs the exact path.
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
    // buffer.
    let room = cursor.lits_len.checked_sub(WILD).is_some_and(|end| cursor.at <= end);
    if *left == 0 || !room {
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
    let mut frame = Frame {
        lend: cursor.lits.addr() + cursor.lits_len - WILD,
        window,
        r2: repeats[2],
        spread: SPREAD,
    };
    let [mut ls, mut ms, mut os] = *states;
    let [mut r0, mut r1, _] = *repeats;
    let mut used = u64::from(seat.used);
    let mut ip = seat.ip;
    let mut op = cursor.base.wrapping_add(cursor.op);
    let mut lit = cursor.lits.wrapping_add(cursor.at);
    let limit = cursor.base.wrapping_add(cursor.limit);
    let mut sequences = *left;
    let exit: usize;
    let (n, length, distance): (usize, usize, usize);
    // SAFETY: each state indexes its table: the assert holds at entry, and `Fse::fill` gives each cell a next state
    // `next` and state bits `b` with `next + 2^b <= size`, so the next state stays below the table size. `Seat::new` gives a
    // word of 8 bytes in the block and a floor with 16 block bytes below it. A sequence starts with `ip >= floor`,
    // and its two reloads move back at most 8 bytes each, so each stream load lies in the block, and `ip` only falls. At most 7 bits are
    // read at a word's load, and a sequence reads at most 57 bits between loads. A literal copy reads 32-byte steps
    // up to `lit + n + 31 < lits + lits_len`, because `lit + n <= lend`. The output steps write up to 32 bytes past
    // the output position or a match start, or 31 past a match start or end, inside the `WILD` room after `limit`,
    // which `Cursor::new` checked against the buffer, because `end <= limit` and a match has at least 3 bytes. A match reads from `start - distance >= base`.
    // Each copy step reads bytes before its write, as in `wild`. The frame is a local.
    unsafe {
        asm!(
            "   ldr {bits}, [{ip}]",
            "   lsl {bits}, {bits}, {used}",
            "   .p2align 6",
            "2:",
            // A sequence starts with 16 stream bytes below the word.
            "   cmp {ip}, {floor}",
            "   b.lo 80f",
            "   cbz {left}, 80f",
            "   ldr {c0}, [{llt}, {ls}, lsl #3]",
            "   ldr {c1}, [{oft}, {os}, lsl #3]",
            "   ldr {c2}, [{mlt}, {ms}, lsl #3]",
            // The offset value and the match length. The extra bits are byte 0 of a cell, and the base its high word.
            read!("{val}", "{c1}"),
            "   add {val}, {val}, {c1}, lsr #32",
            read!("{len}", "{c2}"),
            "   add {len}, {len}, {c2}, lsr #32",
            // The count of the bits read adds partial sums, so the reload waits four additions, not one for each
            // field. A reload before the literal length when the extra bits pass 31.
            "   and {t0}, {c1}, #0xff",
            "   add {used}, {used}, {t0}",
            "   and {t1}, {c2}, #0xff",
            "   and {t2}, {c0}, #0xff",
            "   add {t1}, {t1}, {t2}",
            "   add {t0}, {t0}, {t1}",
            "   cmp {t0}, #31",
            "   b.hi 70f",
            "   add {used}, {used}, {t1}",
            "3:",
            read!("{n}", "{c0}"),
            "   add {n}, {n}, {c0}, lsr #32",
            // The next states, except after the last sequence. The state bits are byte 1 and the next state bytes 2 and 3.
            // The address of the next word needs only the count of the state bits.
            "   subs {left}, {left}, #1",
            "   b.eq 4f",
            "   ubfx {t0}, {c0}, #8, #8",
            "   ubfx {t1}, {c2}, #8, #8",
            "   add {t0}, {t0}, {t1}",
            "   ubfx {t1}, {c1}, #8, #8",
            "   add {t0}, {t0}, {t1}",
            "   add {used}, {used}, {t0}",
            "   lsr {t3}, {used}, #3",
            "   sub {ip}, {ip}, {t3}",
            "   and {used}, {used}, #7",
            "   lsr {t0}, {c0}, #8",
            read!("{t0}", "{t0}"),
            "   ubfx {t1}, {c0}, #16, #16",
            "   add {ls}, {t0}, {t1}",
            "   lsr {t0}, {c2}, #8",
            read!("{t0}", "{t0}"),
            "   ubfx {t1}, {c2}, #16, #16",
            "   add {ms}, {t0}, {t1}",
            "   lsr {t0}, {c1}, #8",
            read!("{t0}", "{t0}"),
            "   ubfx {t1}, {c1}, #16, #16",
            "   add {os}, {t0}, {t1}",
            "   ldr {bits}, [{ip}]",
            "   lsl {bits}, {bits}, {used}",
            "4:",
            // The distance, with the repeat offsets of `repeat`.
            "   cmp {val}, #3",
            "   b.ls 10f",
            "   sub {val}, {val}, #3",
            "   str {r1}, [{frame}, #{R2}]",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "   b 15f",
            "10:",
            "   cmp {n}, #0",
            "   cset {t0}, eq",
            "   add {t0}, {t0}, {val}",
            "   sub {t0}, {t0}, #1",
            "   cbz {t0}, 11f",
            "   cmp {t0}, #2",
            "   b.lo 12f",
            "   b.eq 13f",
            "   subs {val}, {r0}, #1",
            "   b.eq 83f",
            "   str {r1}, [{frame}, #{R2}]",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "   b 15f",
            "11:",
            "   mov {val}, {r0}",
            "   b 15f",
            "12:",
            "   mov {val}, {r1}",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "   b 15f",
            "13:",
            "   ldr {val}, [{frame}, #{R2}]",
            "   str {r1}, [{frame}, #{R2}]",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "15:",
            // The checks of `Cursor::sequence` and the window.
            "   ldr {t0}, [{frame}, #{WINDOW}]",
            "   cmp {val}, {t0}",
            "   b.hi 82f",
            "   add {t0}, {op}, {n}",
            "   add {t1}, {t0}, {len}",
            "   cmp {t1}, {limit}",
            "   b.hi 82f",
            "   add {t2}, {lit}, {n}",
            "   ldr {t3}, [{frame}, #{LEND}]",
            "   cmp {t2}, {t3}",
            "   b.hi 82f",
            "   sub {t2}, {t0}, {base}",
            "   sub {t3}, {val}, #1",
            "   cmp {t3}, {t2}",
            "   b.hs 82f",
            // The first 32 literals on one path, as zefiro copies them on AArch64: a branch at 16 mispredicts on
            // literal runs near that length. `{t0}` is the match start and `{t1}` its end.
            "   ldp q0, q1, [{lit}]",
            "   stp q0, q1, [{op}]",
            "   cmp {n}, #32",
            "   b.hi 60f",
            "20:",
            "   sub {t2}, {t0}, {val}",
            "   .if {STRAIGHT}",
            "   b 30f",
            "   .endif",
            "   cmp {val}, #32",
            "   b.lo 25f",
            // A distance of 32 or more: 32 bytes on one path, then 32-byte steps. A step of 16 gives the loop twice
            // as many lengths to predict.
            "   ldp q0, q1, [{t2}]",
            "   stp q0, q1, [{t0}]",
            "   cmp {len}, #32",
            "   b.ls 39f",
            "   add {t2}, {t2}, #32",
            "   add {t3}, {t0}, #32",
            "21:",
            "   ldp q0, q1, [{t2}], #32",
            "   stp q0, q1, [{t3}], #32",
            "   cmp {t3}, {t1}",
            "   b.lo 21b",
            "   b 39f",
            "25:",
            "   cmp {val}, #16",
            "   b.lo 30f",
            "   mov {t3}, {t0}",
            "26:",
            "   ldr q0, [{t2}], #16",
            "   str q0, [{t3}], #16",
            "   cmp {t3}, {t1}",
            "   b.lo 26b",
            "   b 39f",
            // Any distance: the spread of the first 8 bytes, 8 more, then steps that read written bytes.
            "30:",
            "   mov {t3}, #8",
            "   cmp {val}, #8",
            "   csel {t3}, {val}, {t3}, lo",
            "   ldrb {c0:w}, [{t2}]",
            "   strb {c0:w}, [{t0}]",
            "   ldrb {c0:w}, [{t2}, #1]",
            "   strb {c0:w}, [{t0}, #1]",
            "   ldrb {c0:w}, [{t2}, #2]",
            "   strb {c0:w}, [{t0}, #2]",
            "   ldrb {c0:w}, [{t2}, #3]",
            "   strb {c0:w}, [{t0}, #3]",
            "   add {c1}, {frame}, {t3}",
            "   ldrb {c2:w}, [{c1}, #{ADD}]",
            "   add {t2}, {t2}, {c2}",
            "   ldr {c0:w}, [{t2}]",
            "   str {c0:w}, [{t0}, #4]",
            "   ldrb {c2:w}, [{c1}, #{SUB}]",
            "   add {t2}, {t2}, #8",
            "   sub {t2}, {t2}, {c2}",
            "   ldr {c0}, [{t2}], #8",
            "   str {c0}, [{t0}, #8]",
            "   add {t3}, {t0}, #16",
            "   cmp {t3}, {t1}",
            "   b.hs 39f",
            "   cmp {val}, #16",
            "   b.hs 32f",
            "31:",
            "   ldr {c0}, [{t2}], #8",
            "   str {c0}, [{t3}], #8",
            "   cmp {t3}, {t1}",
            "   b.lo 31b",
            "   b 39f",
            "32:",
            "   ldr q0, [{t2}], #16",
            "   str q0, [{t3}], #16",
            "   cmp {t3}, {t1}",
            "   b.lo 32b",
            "39:",
            "   mov {op}, {t1}",
            "   add {lit}, {lit}, {n}",
            "   b 2b",
            // The reload before the literal length: the count holds the offset bits, `{t1}` the bits of both lengths,
            // and `{t2}` those of the literal length.
            "70:",
            "   add {used}, {used}, {t1}",
            "   sub {used}, {used}, {t2}",
            reload!(),
            "   add {used}, {used}, {t2}",
            "   b 3b",
            // More than 32 literals, in 32-byte steps.
            "60:",
            "   add {t2}, {lit}, #32",
            "   add {t3}, {op}, #32",
            "61:",
            "   ldp q0, q1, [{t2}], #32",
            "   stp q0, q1, [{t3}], #32",
            "   cmp {t3}, {t0}",
            "   b.lo 61b",
            "   b 20b",
            // Near the stream start, or no sequence left.
            "80:",
            "   mov {t0}, #0",
            "   b 99f",
            // A decoded sequence for the exact path: `{n}`, `{len}`, and the distance in `{val}`.
            "82:",
            "   mov {t0}, #2",
            "   b 99f",
            // An invalid repeat offset.
            "83:",
            "   mov {t0}, #3",
            "99:",
            bits = out(reg) _,
            used = inout(reg) used,
            ip = inout(reg) ip,
            ls = inout(reg) ls,
            ms = inout(reg) ms,
            os = inout(reg) os,
            r0 = inout(reg) r0,
            r1 = inout(reg) r1,
            left = inout(reg) sequences,
            op = inout(reg) op,
            lit = inout(reg) lit,
            llt = in(reg) tables.ll.cells.as_ptr(),
            mlt = in(reg) tables.ml.cells.as_ptr(),
            oft = in(reg) tables.of.cells.as_ptr(),
            base = in(reg) cursor.base,
            limit = in(reg) limit,
            frame = in(reg) &raw mut frame,
            floor = in(reg) seat.floor,
            t0 = out(reg) exit,
            t1 = out(reg) _,
            t2 = out(reg) _,
            t3 = out(reg) _,
            c0 = out(reg) _,
            c1 = out(reg) _,
            c2 = out(reg) _,
            val = out(reg) distance,
            len = out(reg) length,
            n = out(reg) n,
            out("v0") _,
            out("v1") _,
            STRAIGHT = const STRAIGHT as usize,
            LEND = const offset_of!(Frame, lend),
            WINDOW = const offset_of!(Frame, window),
            R2 = const offset_of!(Frame, r2),
            ADD = const offset_of!(Frame, spread),
            SUB = const offset_of!(Frame, spread) + 16,
            options(nostack),
        );
    }
    // A position past the first bit of the stream is an error of the stream, as in the portable loop.
    if !bits.place(seat.offset(ip), u32::try_from(used).unwrap_or(u32::MAX)) {
        return Exit::Corrupt;
    }

    *states = [ls, ms, os];
    *repeats = [r0, r1, frame.r2];
    *left = sequences;
    cursor.op = op.addr() - cursor.base.addr();
    cursor.at = lit.addr() - cursor.lits.addr();
    match exit {
        0 => Exit::Near,
        2 => Exit::Pending([n, length, distance]),
        _ => Exit::Corrupt,
    }
}

const _: () = assert!(WILD >= 32);
