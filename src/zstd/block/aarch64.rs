//! The AArch64 kernel of the Zstd sequence loop. It decodes and copies the sequences of the portable loop in the same
//! order, with the same tables, repeat offsets, and fixed-width copies, while each sequence has 16 block bytes below
//! the reader and passes the checks of `wild::Cursor`. It stops before any other sequence and before the last one, and
//! the portable loop continues from the same state.
//!
//! The loop waits on the chain of the offset state. The chain is the load of the offset cell, the shifts of the word
//! through the fields before the offset state, and that state. On a Neoverse V2 core, the loop is faster when this
//! chain comes before the reads of the fields in program order. Each field takes its bits later, from a copy of the
//! word that the chain leaves before the field.

use core::{arch::asm, mem::offset_of};

use super::super::entropy::Reverse;
use super::wild::Cursor;
use super::{Exit, Seat, Tables, WILD};

/// The values that the kernel reads from memory, because the registers hold the hot values.
#[repr(C)]
struct Frame {
    window: usize,
    /// The output start. One load reads it with the window.
    base: *const u8,
    floor: *const u8,
    /// libzstd's spread of a short match: what the source moves before its second four bytes, at 0, and what it
    /// moves back after them, at 16, for distances 0 to 8. Distances from 8 on take the row of a plain copy.
    spread: [u8; 32],
}

const SPREAD: [u8; 32] = [
    0, 1, 2, 1, 4, 4, 4, 4, 4, 0, 0, 0, 0, 0, 0, 0, //
    8, 8, 8, 7, 8, 9, 10, 11, 4, 0, 0, 0, 0, 0, 0, 0,
];

/// `Reverse::reload` far from the stream start: move back by the whole bytes read. `$t` is a scratch register.
macro_rules! reload {
    ($t:literal) => {
        concat!(
            "   lsr ",
            $t,
            ", {used}, #3
                sub {ip}, {ip}, ",
            $t,
            "
                and {used}, {used}, #7
                ldr {bits}, [{ip}]
                lsl {bits}, {bits}, {used}\n"
        )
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
    // buffer. The kernel leaves the last sequence, which reads no state.
    let room = cursor.lits_len.checked_sub(WILD).is_some_and(|end| cursor.at <= end);
    if *left < 2 || !room {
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
    // A distance of zero would copy a match from its own bytes. The stream gives none: `repeat` refuses it.
    assert!(repeats.iter().all(|&distance| distance != 0));
    let frame = Frame {
        window,
        base: cursor.base.cast_const(),
        floor: seat.floor,
        spread: SPREAD,
    };
    let [mut ls, mut ms, mut os] = *states;
    let [mut r0, mut r1, mut r2] = *repeats;
    let mut used = u64::from(seat.used);
    let mut ip = seat.ip;
    let mut op = cursor.base.wrapping_add(cursor.op);
    let mut lit = cursor.lits.wrapping_add(cursor.at);
    // The sequences left, less one.
    let mut sequences = *left - 1;
    let exit: usize;
    let (n, length, distance): (usize, usize, usize);
    // SAFETY: each state indexes its table: the assert holds at entry, and `Fse::fill` gives each cell a next state
    // `next` and state bits `b` with `next + 2^b <= size`, so the next state stays below the table size. A code has
    // at most 31 extra bits, a length code at most 16, and the three states at most 26 bits. So each of the two low
    // bytes of the sum of three cells and a count of at most 7 is the sum of that byte, and each shift count is the
    // byte that it reads. `Seat::new` gives a word of 8 bytes in the block and a floor with 16 block bytes below it.
    // A sequence starts with `ip >= floor` and at most 7 bits read from its word. The offset and the match length read
    // at most 47 bits more. The literal length and the states follow in the same word only when the count with the
    // literal length is at most 38, and after a reload they read at most 42 bits. So each field lies in the word,
    // each of the two reloads moves back at most 8 bytes, each stream load lies in the block, and `ip` only falls. A
    // literal copy reads 32 bytes at `lit <= lend`, then 32-byte steps up to `lit + n + 31 < lits + lits_len` after
    // the check of `lit + n <= lend`. The output steps write up to 32 bytes past the output position or a match start,
    // or 31 past a match start or end, inside the `WILD` room after `limit`, which `Cursor::new` checked against the
    // buffer, because `op <= limit`, `end <= limit`, and a match has at least 3 bytes. A match reads from
    // `start - distance >= base`: the distance is at most the window, so the signed comparison of the source also
    // refuses a distance above the address of the start. Each copy step reads bytes before its write, as in `wild`.
    unsafe {
        asm!(
            "   ldr {bits}, [{ip}]",
            "   lsl {bits}, {bits}, {used}",
            "   .p2align 6",
            "2:",
            "   ldr {c0}, [{llt}, {ls}, lsl #3]",
            "   ldr {c1}, [{oft}, {os}, lsl #3]",
            "   ldr {c2}, [{mlt}, {ms}, lsl #3]",
            // The sum of the three cells and the bits read: its byte 0 is the bits read through the literal length,
            // and its byte 1 the bits of the three states, which stay in `{t4}`. A reload before the literal length
            // when the word cannot also hold the 26 bits of the states.
            "   add {t4}, {c0}, {c1}",
            "   add {used}, {used}, {c2}",
            "   add {used}, {used}, {t4}",
            "   ubfx {t4}, {used}, #8, #8",
            "   and {used}, {used}, #0xff",
            "   cmp {used}, #38",
            "   b.hi 70f",
            // The chain. `{bits}` holds the word shifted left by the bits read, and a shift by a register uses the
            // low six bits of its count: byte 0 of a cell is its extra bits, and byte 1 its state bits. Before each
            // field, the register of the field takes the word shifted right by one.
            "   lsr {val}, {bits}, #1",
            "   lsl {bits}, {bits}, {c1}",
            "   lsr {len}, {bits}, #1",
            "   lsl {bits}, {bits}, {c2}",
            "3:",
            "   lsr {n}, {bits}, #1",
            "   lsl {bits}, {bits}, {c0}",
            "   ubfx {t1}, {c0}, #8, #24",
            "   lsr {ls}, {bits}, #1",
            "   lsl {bits}, {bits}, {t1}",
            "   ubfx {t2}, {c2}, #8, #24",
            "   lsr {ms}, {bits}, #1",
            "   lsl {bits}, {bits}, {t2}",
            // The offset state: bits 8 to 31 of a cell are its state bits, then its next state.
            "   ubfx {os}, {c1}, #8, #24",
            "   lsr {bits}, {bits}, #1",
            "   mvn {t3}, {os}",
            "   lsr {bits}, {bits}, {t3}",
            "   lsr {os}, {os}, #8",
            "   add {os}, {bits}, {os}",
            "   add {used}, {used}, {t4}",
            reload!("{t4}"),
            // The fields: the top bits of each copy of the word, by the count of the field, plus the base. A count
            // of zero reads zero bits, because the copy lost its low bit. The base of a code is its high word.
            "   mvn {t3}, {t1}",
            "   lsr {ls}, {ls}, {t3}",
            "   lsr {t1}, {t1}, #8",
            "   add {ls}, {ls}, {t1}",
            "   mvn {t3}, {t2}",
            "   lsr {ms}, {ms}, {t3}",
            "   lsr {t2}, {t2}, #8",
            "   add {ms}, {ms}, {t2}",
            "   mvn {t3}, {c1}",
            "   lsr {val}, {val}, {t3}",
            "   lsr {t4}, {c1}, #32",
            "   add {val}, {val}, {t4}",
            "   mvn {t3}, {c2}",
            "   lsr {len}, {len}, {t3}",
            "   lsr {t4}, {c2}, #32",
            "   add {len}, {len}, {t4}",
            "   mvn {t3}, {c0}",
            "   lsr {n}, {n}, {t3}",
            "   lsr {t4}, {c0}, #32",
            "   add {n}, {n}, {t4}",
            "   sub {left}, {left}, #1",
            // The distance, with the repeat offsets of `repeat`.
            "   cmp {val}, #3",
            "   b.ls 10f",
            "   sub {val}, {val}, #3",
            "   mov {r2}, {r1}",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "15:",
            // The checks of `Cursor::sequence` and the window. The literals copy first: their 32 bytes are in the
            // room of both buffers for any sequence. `{c0}` is the match start and `{t2}` the match source. The
            // output and the literals move before their checks, and a sequence that fails one puts them back.
            "   ldp {t1}, {t3}, [{frame}, #{WINDOW}]",
            "   cmp {val}, {t1}",
            "   b.hi 82f",
            "   ldp q0, q1, [{lit}]",
            "   stp q0, q1, [{op}]",
            "   add {c0}, {op}, {n}",
            "   add {op}, {c0}, {len}",
            "   cmp {op}, {limit}",
            "   b.hi 84f",
            "   add {lit}, {lit}, {n}",
            "   cmp {lit}, {lend}",
            "   b.hi 85f",
            "   sub {t2}, {c0}, {val}",
            "   cmp {t2}, {t3}",
            "   b.lt 85f",
            "   cmp {n}, #32",
            "   b.hi 60f",
            "20:",
            "   .if {STRAIGHT}",
            "   b 30f",
            "   .endif",
            "   cmp {val}, #32",
            "   b.lo 25f",
            // A distance of 32 or more: 32 bytes on one path.
            "   ldp q0, q1, [{t2}]",
            "   stp q0, q1, [{c0}]",
            "   cmp {len}, #32",
            "   b.hi 21f",
            "39:",
            // The next sequence starts with 16 stream bytes below the word, and is not the last.
            "   cbz {left}, 80f",
            "   ldr {t1}, [{frame}, #{FLOOR}]",
            "   cmp {ip}, {t1}",
            "   b.hs 2b",
            // Near the stream start, or one sequence left.
            "80:",
            "   mov {c0}, #0",
            "   b 99f",
            // The repeat offsets: the offset value less one, plus one after no literals, selects the first, the
            // second, the third, or the first less one.
            "10:",
            "   cmp {n}, #0",
            "   cset {t1}, eq",
            "   add {t1}, {t1}, {val}",
            "   sub {t1}, {t1}, #1",
            "   cbz {t1}, 11f",
            "   cmp {t1}, #2",
            "   b.lo 12f",
            "   b.eq 13f",
            "   subs {val}, {r0}, #1",
            "   b.eq 83f",
            "   mov {r2}, {r1}",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "   b 15b",
            "11:",
            "   mov {val}, {r0}",
            "   b 15b",
            "12:",
            "   mov {val}, {r1}",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "   b 15b",
            "13:",
            "   mov {val}, {r2}",
            "   mov {r2}, {r1}",
            "   mov {r1}, {r0}",
            "   mov {r0}, {val}",
            "   b 15b",
            // More than 32 bytes of a match from 32 bytes back or more, in 32-byte steps. A step of 16 gives the
            // loop twice as many lengths to predict.
            "21:",
            "   add {t2}, {t2}, #32",
            "   add {t1}, {c0}, #32",
            "22:",
            "   ldp q0, q1, [{t2}], #32",
            "   stp q0, q1, [{t1}], #32",
            "   cmp {t1}, {op}",
            "   b.lo 22b",
            "   b 39b",
            "25:",
            "   cmp {val}, #16",
            "   b.lo 30f",
            "   mov {t1}, {c0}",
            "26:",
            "   ldr q0, [{t2}], #16",
            "   str q0, [{t1}], #16",
            "   cmp {t1}, {op}",
            "   b.lo 26b",
            "   b 39b",
            // Any distance: the spread of the first 8 bytes, 8 more, then steps that read written bytes.
            "30:",
            "   mov {t1}, #8",
            "   cmp {val}, #8",
            "   csel {t1}, {val}, {t1}, lo",
            "   ldrb {c1:w}, [{t2}]",
            "   strb {c1:w}, [{c0}]",
            "   ldrb {c1:w}, [{t2}, #1]",
            "   strb {c1:w}, [{c0}, #1]",
            "   ldrb {c1:w}, [{t2}, #2]",
            "   strb {c1:w}, [{c0}, #2]",
            "   ldrb {c1:w}, [{t2}, #3]",
            "   strb {c1:w}, [{c0}, #3]",
            "   add {c2}, {frame}, {t1}",
            "   ldrb {c1:w}, [{c2}, #{ADD}]",
            "   add {t2}, {t2}, {c1}",
            "   ldr {c1:w}, [{t2}]",
            "   str {c1:w}, [{c0}, #4]",
            "   ldrb {c1:w}, [{c2}, #{SUB}]",
            "   add {t2}, {t2}, #8",
            "   sub {t2}, {t2}, {c1}",
            "   ldr {c1}, [{t2}], #8",
            "   str {c1}, [{c0}, #8]",
            "   add {t1}, {c0}, #16",
            "   cmp {t1}, {op}",
            "   b.hs 39b",
            "   cmp {val}, #16",
            "   b.hs 32f",
            "31:",
            "   ldr {c1}, [{t2}], #8",
            "   str {c1}, [{t1}], #8",
            "   cmp {t1}, {op}",
            "   b.lo 31b",
            "   b 39b",
            "32:",
            "   ldr q0, [{t2}], #16",
            "   str q0, [{t1}], #16",
            "   cmp {t1}, {op}",
            "   b.lo 32b",
            "   b 39b",
            // The reload before the literal length: the offset value and the match length take their copies of the
            // word, the count goes back to the bits through the match length, and it takes the bits of the literal
            // length again after the reload.
            "70:",
            "   lsr {val}, {bits}, #1",
            "   lsl {bits}, {bits}, {c1}",
            "   lsr {len}, {bits}, #1",
            "   and {t3}, {c0}, #0xff",
            "   sub {used}, {used}, {t3}",
            reload!("{t3}"),
            "   and {t3}, {c0}, #0xff",
            "   add {used}, {used}, {t3}",
            "   b 3b",
            // More than 32 literals, in 32-byte steps: `{lit}` and `{c0}` are the ends of the literals and of
            // their copy.
            "60:",
            "   sub {c1}, {lit}, {n}",
            "   sub {c2}, {c0}, {n}",
            "   add {c1}, {c1}, #32",
            "   add {c2}, {c2}, #32",
            "61:",
            "   ldp q0, q1, [{c1}], #32",
            "   stp q0, q1, [{c2}], #32",
            "   cmp {c2}, {c0}",
            "   b.lo 61b",
            "   b 20b",
            // A decoded sequence for the exact path: `{n}`, `{len}`, and the distance in `{val}`. The literals and
            // the output go back to its start.
            "85:",
            "   sub {lit}, {lit}, {n}",
            "84:",
            "   sub {op}, {c0}, {n}",
            "82:",
            "   mov {c0}, #2",
            "   b 99f",
            // An invalid repeat offset.
            "83:",
            "   mov {c0}, #3",
            "99:",
            bits = out(reg) _,
            used = inout(reg) used,
            ip = inout(reg) ip,
            ls = inout(reg) ls,
            ms = inout(reg) ms,
            os = inout(reg) os,
            r0 = inout(reg) r0,
            r1 = inout(reg) r1,
            r2 = inout(reg) r2,
            left = inout(reg) sequences,
            op = inout(reg) op,
            lit = inout(reg) lit,
            llt = in(reg) tables.ll.cells.as_ptr(),
            mlt = in(reg) tables.ml.cells.as_ptr(),
            oft = in(reg) tables.of.cells.as_ptr(),
            limit = in(reg) cursor.base.wrapping_add(cursor.limit),
            lend = in(reg) cursor.lits.wrapping_add(cursor.lits_len - WILD),
            frame = in(reg) &raw const frame,
            t1 = out(reg) _,
            t2 = out(reg) _,
            t3 = out(reg) _,
            t4 = out(reg) _,
            c0 = out(reg) exit,
            c1 = out(reg) _,
            c2 = out(reg) _,
            val = out(reg) distance,
            len = out(reg) length,
            n = out(reg) n,
            out("v0") _,
            out("v1") _,
            STRAIGHT = const STRAIGHT as usize,
            WINDOW = const offset_of!(Frame, window),
            FLOOR = const offset_of!(Frame, floor),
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
    *repeats = [r0, r1, r2];
    *left = sequences + 1;
    cursor.op = op.addr() - cursor.base.addr();
    cursor.at = lit.addr() - cursor.lits.addr();
    match exit {
        0 => Exit::Near,
        2 => Exit::Pending([n, length, distance]),
        _ => Exit::Corrupt,
    }
}

const _: () = assert!(WILD >= 32);
// One `ldp` reads the window and the output start.
const _: () = assert!(offset_of!(Frame, base) == offset_of!(Frame, window) + 8);
