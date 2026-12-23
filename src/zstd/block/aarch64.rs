//! The AArch64 kernels of the Zstd sequence loop. `sequences` decodes and copies the sequences of the portable loop
//! in the same order, with the same tables, repeat offsets, and fixed-width copies, while each sequence has 16 block
//! bytes below the reader and passes the checks of `wild::Cursor`. It stops before any other sequence and before the
//! last one, and the portable loop continues from the same state.
//!
//! The stages of a frame use the two halves of that kernel. `decode` runs the same decode and stores each sequence,
//! and `copies` loads each sequence and runs the same copies. The three kernels share the text of each half.
//!
//! The loop waits on the chain of the offset state. The chain is the load of the offset cell, the shifts of the word
//! through the fields before the offset state, and that state. On a Neoverse V2 core, the loop is faster when this
//! chain comes before the reads of the fields in program order. Each field takes its bits later, from a copy of the
//! word that the chain leaves before the field.

use core::{arch::asm, mem::offset_of};

use super::super::entropy::Reverse;
use super::stage::{Bounds, LESS_MAX, Sequence};
use super::wild::Cursor;
use super::{Exit, Seat, Tables, WILD};

/// The values that a kernel reads from memory, because the registers hold the hot values.
#[repr(C)]
struct Frame {
    window: usize,
    /// The output start. One load reads it with the window.
    base: *const u8,
    floor: *const u8,
    /// libzstd's spread of a short match: what the source moves before its second four bytes, at 0, and what it
    /// moves back after them, at 16, for distances 0 to 8. Distances from 8 on take the row of a plain copy.
    spread: [u8; 32],
    /// The repeat offsets at the start of the block, for `copies`, and a zero for a symbol with no offset.
    entry: [usize; 4],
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

/// Decodes one sequence at `2:` and moves to the next: the literal length in `{n}`, the match length in `{len}`,
/// and the offset value in `{val}`. Label `3:` is where `reload_literals` returns.
macro_rules! fields {
    () => {
        concat!(
            "2:\n",
            "   ldr {c0}, [{llt}, {ls}, lsl #3]\n",
            "   ldr {c1}, [{oft}, {os}, lsl #3]\n",
            "   ldr {c2}, [{mlt}, {ms}, lsl #3]\n",
            // The sum of the three cells and the bits read: its byte 0 is the bits read through the literal length,
            // and its byte 1 the bits of the three states, which stay in `{t4}`. A reload before the literal length
            // when the word cannot also hold the 26 bits of the states.
            "   add {t4}, {c0}, {c1}\n",
            "   add {used}, {used}, {c2}\n",
            "   add {used}, {used}, {t4}\n",
            "   ubfx {t4}, {used}, #8, #8\n",
            "   and {used}, {used}, #0xff\n",
            "   cmp {used}, #38\n",
            "   b.hi 70f\n",
            // The chain. `{bits}` holds the word shifted left by the bits read, and a shift by a register uses the
            // low six bits of its count: byte 0 of a cell is its extra bits, and byte 1 its state bits. Before each
            // field, the register of the field takes the word shifted right by one.
            "   lsr {val}, {bits}, #1\n",
            "   lsl {bits}, {bits}, {c1}\n",
            "   lsr {len}, {bits}, #1\n",
            "   lsl {bits}, {bits}, {c2}\n",
            "3:\n",
            "   lsr {n}, {bits}, #1\n",
            "   lsl {bits}, {bits}, {c0}\n",
            "   ubfx {t1}, {c0}, #8, #24\n",
            "   lsr {ls}, {bits}, #1\n",
            "   lsl {bits}, {bits}, {t1}\n",
            "   ubfx {t2}, {c2}, #8, #24\n",
            "   lsr {ms}, {bits}, #1\n",
            "   lsl {bits}, {bits}, {t2}\n",
            // The offset state: bits 8 to 31 of a cell are its state bits, then its next state.
            "   ubfx {os}, {c1}, #8, #24\n",
            "   lsr {bits}, {bits}, #1\n",
            "   mvn {t3}, {os}\n",
            "   lsr {bits}, {bits}, {t3}\n",
            "   lsr {os}, {os}, #8\n",
            "   add {os}, {bits}, {os}\n",
            "   add {used}, {used}, {t4}\n",
            reload!("{t4}"),
            // The fields: the top bits of each copy of the word, by the count of the field, plus the base. A count
            // of zero reads zero bits, because the copy lost its low bit. The base of a code is its high word.
            "   mvn {t3}, {t1}\n",
            "   lsr {ls}, {ls}, {t3}\n",
            "   lsr {t1}, {t1}, #8\n",
            "   add {ls}, {ls}, {t1}\n",
            "   mvn {t3}, {t2}\n",
            "   lsr {ms}, {ms}, {t3}\n",
            "   lsr {t2}, {t2}, #8\n",
            "   add {ms}, {ms}, {t2}\n",
            "   mvn {t3}, {c1}\n",
            "   lsr {val}, {val}, {t3}\n",
            "   lsr {t4}, {c1}, #32\n",
            "   add {val}, {val}, {t4}\n",
            "   mvn {t3}, {c2}\n",
            "   lsr {len}, {len}, {t3}\n",
            "   lsr {t4}, {c2}, #32\n",
            "   add {len}, {len}, {t4}\n",
            "   mvn {t3}, {c0}\n",
            "   lsr {n}, {n}, {t3}\n",
            "   lsr {t4}, {c0}, #32\n",
            "   add {n}, {n}, {t4}\n",
            "   sub {left}, {left}, #1\n",
        )
    };
}

/// The distance of the offset value in `{val}`, with the repeat offsets of `repeat`, at `15:`.
macro_rules! repeat {
    () => {
        concat!(
            "   cmp {val}, #3\n",
            "   b.ls 10f\n",
            "   sub {val}, {val}, #3\n",
            "   mov {r2}, {r1}\n",
            "   mov {r1}, {r0}\n",
            "   mov {r0}, {val}\n",
            "15:\n",
        )
    };
}

/// The repeat offsets: the offset value less one, plus one after no literals, selects the first, the second, the
/// third, or the first less one. An invalid offset goes to `83:`.
macro_rules! repeat_cases {
    () => {
        concat!(
            "10:\n",
            "   cmp {n}, #0\n",
            "   cset {t1}, eq\n",
            "   add {t1}, {t1}, {val}\n",
            "   sub {t1}, {t1}, #1\n",
            "   cbz {t1}, 11f\n",
            "   cmp {t1}, #2\n",
            "   b.lo 12f\n",
            "   b.eq 13f\n",
            "   subs {val}, {r0}, #1\n",
            "   b.eq 83f\n",
            "   mov {r2}, {r1}\n",
            "   mov {r1}, {r0}\n",
            "   mov {r0}, {val}\n",
            "   b 15b\n",
            "11:\n",
            "   mov {val}, {r0}\n",
            "   b 15b\n",
            "12:\n",
            "   mov {val}, {r1}\n",
            "   mov {r1}, {r0}\n",
            "   mov {r0}, {val}\n",
            "   b 15b\n",
            "13:\n",
            "   mov {val}, {r2}\n",
            "   mov {r2}, {r1}\n",
            "   mov {r1}, {r0}\n",
            "   mov {r0}, {val}\n",
            "   b 15b\n",
        )
    };
}

/// The reload before the literal length: the offset value and the match length take their copies of the word, the
/// count goes back to the bits through the match length, and it takes the bits of the literal length again after
/// the reload.
macro_rules! reload_literals {
    () => {
        concat!(
            "70:\n",
            "   lsr {val}, {bits}, #1\n",
            "   lsl {bits}, {bits}, {c1}\n",
            "   lsr {len}, {bits}, #1\n",
            "   and {t3}, {c0}, #0xff\n",
            "   sub {used}, {used}, {t3}\n",
            reload!("{t3}"),
            "   and {t3}, {c0}, #0xff\n",
            "   add {used}, {used}, {t3}\n",
            "   b 3b\n",
        )
    };
}

/// The checks of `Cursor::sequence` and the window, and the copies of a sequence that has at most 32 literals and
/// a match of at most 32 bytes from 32 bytes back or more. The literals copy first: their 32 bytes are in the room
/// of both buffers for any sequence. `{c0}` is the match start and `{t2}` the match source. The output and the
/// literals move before their checks, and a sequence that fails one puts them back. A done sequence reaches `39:`.
macro_rules! copy {
    () => {
        concat!(
            "   .if {CHECKED}\n",
            "   ldp {t1}, {t3}, [{frame}, #{WINDOW}]\n",
            "   cmp {val}, {t1}\n",
            "   b.hi 82f\n",
            "   .endif\n",
            "   ldp q0, q1, [{lit}]\n",
            "   stp q0, q1, [{op}]\n",
            "   add {c0}, {op}, {n}\n",
            "   add {op}, {c0}, {len}\n",
            "   .if {CHECKED}\n",
            "   cmp {op}, {limit}\n",
            "   b.hi 84f\n",
            "   .endif\n",
            "   add {lit}, {lit}, {n}\n",
            "   .if {CHECKED}\n",
            "   cmp {lit}, {lend}\n",
            "   b.hi 85f\n",
            "   .endif\n",
            "   sub {t2}, {c0}, {val}\n",
            "   .if {CHECKED}\n",
            "   cmp {t2}, {t3}\n",
            "   b.lt 85f\n",
            "   .endif\n",
            "   cmp {n}, #32\n",
            "   b.hi 60f\n",
            "20:\n",
            "   .if {STRAIGHT}\n",
            "   b 30f\n",
            "   .endif\n",
            "   cmp {val}, #32\n",
            "   b.lo 25f\n",
            // A distance of 32 or more: 32 bytes on one path.
            "   ldp q0, q1, [{t2}]\n",
            "   stp q0, q1, [{c0}]\n",
            "   cmp {len}, #32\n",
            "   b.hi 21f\n",
        )
    };
}

/// The other copies of a match: more than 32 bytes, or from less than 32 bytes back.
macro_rules! match_paths {
    () => {
        concat!(
            // More than 32 bytes of a match from 32 bytes back or more, in 32-byte steps. A step of 16 gives the
            // loop twice as many lengths to predict.
            "21:\n",
            "   add {t2}, {t2}, #32\n",
            "   add {t1}, {c0}, #32\n",
            "22:\n",
            "   ldp q0, q1, [{t2}], #32\n",
            "   stp q0, q1, [{t1}], #32\n",
            "   cmp {t1}, {op}\n",
            "   b.lo 22b\n",
            "   b 39b\n",
            "25:\n",
            "   cmp {val}, #16\n",
            "   b.lo 30f\n",
            "   mov {t1}, {c0}\n",
            "26:\n",
            "   ldr q0, [{t2}], #16\n",
            "   str q0, [{t1}], #16\n",
            "   cmp {t1}, {op}\n",
            "   b.lo 26b\n",
            "   b 39b\n",
            // Any distance: the spread of the first 8 bytes, 8 more, then steps that read written bytes.
            "30:\n",
            "   mov {t1}, #8\n",
            "   cmp {val}, #8\n",
            "   csel {t1}, {val}, {t1}, lo\n",
            "   ldrb {c1:w}, [{t2}]\n",
            "   strb {c1:w}, [{c0}]\n",
            "   ldrb {c1:w}, [{t2}, #1]\n",
            "   strb {c1:w}, [{c0}, #1]\n",
            "   ldrb {c1:w}, [{t2}, #2]\n",
            "   strb {c1:w}, [{c0}, #2]\n",
            "   ldrb {c1:w}, [{t2}, #3]\n",
            "   strb {c1:w}, [{c0}, #3]\n",
            "   add {c2}, {frame}, {t1}\n",
            "   ldrb {c1:w}, [{c2}, #{ADD}]\n",
            "   add {t2}, {t2}, {c1}\n",
            "   ldr {c1:w}, [{t2}]\n",
            "   str {c1:w}, [{c0}, #4]\n",
            "   ldrb {c1:w}, [{c2}, #{SUB}]\n",
            "   add {t2}, {t2}, #8\n",
            "   sub {t2}, {t2}, {c1}\n",
            "   ldr {c1}, [{t2}], #8\n",
            "   str {c1}, [{c0}, #8]\n",
            "   add {t1}, {c0}, #16\n",
            "   cmp {t1}, {op}\n",
            "   b.hs 39b\n",
            "   cmp {val}, #16\n",
            "   b.hs 32f\n",
            "31:\n",
            "   ldr {c1}, [{t2}], #8\n",
            "   str {c1}, [{t1}], #8\n",
            "   cmp {t1}, {op}\n",
            "   b.lo 31b\n",
            "   b 39b\n",
            "32:\n",
            "   ldr q0, [{t2}], #16\n",
            "   str q0, [{t1}], #16\n",
            "   cmp {t1}, {op}\n",
            "   b.lo 32b\n",
            "   b 39b\n",
        )
    };
}

/// More than 32 literals, and the exit of a decoded sequence for the exact path: `{n}`, `{len}`, and the distance
/// in `{val}`. The literals and the output go back to its start.
macro_rules! literal_paths {
    () => {
        concat!(
            // More than 32 literals, in 32-byte steps: `{lit}` and `{c0}` are the ends of the literals and of
            // their copy.
            "60:\n",
            "   sub {c1}, {lit}, {n}\n",
            "   sub {c2}, {c0}, {n}\n",
            "   add {c1}, {c1}, #32\n",
            "   add {c2}, {c2}, #32\n",
            "61:\n",
            "   ldp q0, q1, [{c1}], #32\n",
            "   stp q0, q1, [{c2}], #32\n",
            "   cmp {c2}, {c0}\n",
            "   b.lo 61b\n",
            "   b 20b\n",
            // A decoded sequence for the exact path: `{n}`, `{len}`, and the distance in `{val}`. The literals and
            // the output go back to its start.
            "85:\n",
            "   sub {lit}, {lit}, {n}\n",
            "84:\n",
            "   sub {op}, {c0}, {n}\n",
            "82:\n",
            "   mov {c0}, #2\n",
            "   b 99f\n",
        )
    };
}

/// Runs sequences until the stream start is near, no sequence is left, or a decoded sequence needs the exact path.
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
        entry: [0; 4],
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
            #[cfg(not(windows))]
            "   .p2align 6",
            fields!(),
            repeat!(),
            copy!(),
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
            repeat_cases!(),
            match_paths!(),
            reload_literals!(),
            literal_paths!(),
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
            CHECKED = const 1,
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
    if *left < 2 || out.len() < *left {
        return Exit::Near;
    }
    let Some(seat) = Seat::new(bits, block, start) else {
        return Exit::Near;
    };
    assert!(
        states[0] < tables.ll.cells.len() && states[1] < tables.ml.cells.len() && states[2] < tables.of.cells.len()
    );
    let [mut ls, mut ms, mut os] = *states;
    let [mut r0, mut r1, mut r2] = *repeats;
    let mut used = u64::from(seat.used);
    let mut ip = seat.ip;
    // The sequences left, less one.
    let mut sequences = *left - 1;
    let exit: usize;
    // SAFETY: the stream and the tables have the bounds of `sequences`, with the same text. The kernel stores one
    // sequence of 12 bytes for each one that it decodes, at most `left - 1` of them, and `out` holds `left`.
    unsafe {
        asm!(
            "   ldr {bits}, [{ip}]",
            "   lsl {bits}, {bits}, {used}",
            #[cfg(not(windows))]
            "   .p2align 6",
            fields!(),
            repeat!(),
            "   stp {n:w}, {len:w}, [{seq}], #8",
            "   str {val:w}, [{seq}], #4",
            // The next sequence starts with 16 stream bytes below the word, and is not the last.
            "   cbz {left}, 80f",
            "   cmp {ip}, {floor}",
            "   b.hs 2b",
            // Near the stream start, or one sequence left.
            "80:",
            "   mov {c0}, #0",
            "   b 99f",
            repeat_cases!(),
            reload_literals!(),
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
            seq = inout(reg) out.as_mut_ptr() => _,
            llt = in(reg) tables.ll.cells.as_ptr(),
            mlt = in(reg) tables.ml.cells.as_ptr(),
            oft = in(reg) tables.of.cells.as_ptr(),
            floor = in(reg) seat.floor,
            t1 = out(reg) _,
            t2 = out(reg) _,
            t3 = out(reg) _,
            t4 = out(reg) _,
            c0 = out(reg) exit,
            c1 = out(reg) _,
            c2 = out(reg) _,
            val = out(reg) _,
            len = out(reg) _,
            n = out(reg) _,
            options(nostack),
        );
    }
    // A position past the first bit of the stream is an error of the stream, as in the portable loop.
    if exit != 0 || !bits.place(seat.offset(ip), u32::try_from(used).unwrap_or(u32::MAX)) {
        return Exit::Corrupt;
    }
    *states = [ls, ms, os];
    *repeats = [r0, r1, r2];
    *left = sequences + 1;
    Exit::Near
}

/// Stage 3 of a block: runs the copies of `sequences` as `sequences` runs them, until none is left or one needs the
/// exact path. `entry` holds the repeat offsets at the start of the block, for the symbols of stage 2. Gives the
/// count of the sequences that it ran.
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
    let frame = Frame {
        window,
        base: cursor.base.cast_const(),
        floor: core::ptr::null(),
        spread: SPREAD,
        entry: [entry[0], entry[1], entry[2], 0],
    };
    let range = sequences.as_ptr_range();
    let mut next = range.start;
    let mut op = cursor.base.wrapping_add(cursor.op);
    let mut lit = cursor.lits.wrapping_add(cursor.at);
    let exit: usize;
    let (n, length, distance): (usize, usize, usize);
    // SAFETY: the kernel loads sequences of 12 bytes from `next < end`, inside the slice. With its checks, the copies
    // have the bounds of `sequences`, with the same text, for each value of a sequence: a literal copy and a match
    // copy check their ends against `lend` and `limit` before a step past the first 32 bytes, and a match reads from
    // `start - distance >= base`. Without them, the caller gives the same bounds for the last sequence, each
    // sequence ends at or before the last one, and each match starts at or after `cursor.op`, so a distance of at
    // most `cursor.op` reads from the output. The kernel checks the distance of each symbol against the window and
    // the output start. A match that starts at its source copies bytes of the output room. A symbol reads one of the
    // four words of `entry`.
    unsafe {
        asm!(
            #[cfg(not(windows))]
            "   .p2align 6",
            "2:",
            "   ldp {n:w}, {len:w}, [{seq}]",
            "   ldr {val:w}, [{seq}, #8]",
            "   tbnz {val:w}, #31, 90f",
            "15:",
            copy!(),
            "39:",
            "   add {seq}, {seq}, #12",
            "   cmp {seq}, {end}",
            "   b.lo 2b",
            "   mov {c0}, #0",
            "   b 99f",
            match_paths!(),
            literal_paths!(),
            // A symbol: the repeat offset of its number at the start of the block, less its count. A distance of
            // zero or less is an error of the stream.
            "90:",
            "   ubfx {t1}, {val}, #24, #2",
            "   add {t1}, {frame}, {t1}, lsl #3",
            "   ldr {t1}, [{t1}, #{ENTRY}]",
            "   and {t2}, {val}, #0xffffff",
            "   mov {t3}, #{LESS_MAX}",
            "   sub {t2}, {t3}, {t2}",
            "   subs {val}, {t1}, {t2}",
            "   b.ls 83f",
            // The checks of the window and of the match source, which a block does not make for a symbol. Their
            // exit `82:` is in `literal_paths!` above: `82f` would name a label of a later kernel.
            "   ldp {t1}, {t3}, [{frame}, #{WINDOW}]",
            "   cmp {val}, {t1}",
            "   b.hi 82b",
            "   add {t2}, {op}, {n}",
            "   sub {t2}, {t2}, {val}",
            "   cmp {t2}, {t3}",
            "   b.ge 15b",
            "   b 82b",
            "83:",
            "   mov {c0}, #3",
            "99:",
            seq = inout(reg) next,
            end = in(reg) range.end,
            op = inout(reg) op,
            lit = inout(reg) lit,
            limit = in(reg) cursor.base.wrapping_add(cursor.limit),
            lend = in(reg) cursor.lits.wrapping_add(cursor.lits_len - WILD),
            frame = in(reg) &raw const frame,
            t1 = out(reg) _,
            t2 = out(reg) _,
            t3 = out(reg) _,
            c0 = out(reg) exit,
            c1 = out(reg) _,
            c2 = out(reg) _,
            val = out(reg) distance,
            len = out(reg) length,
            n = out(reg) n,
            out("v0") _,
            out("v1") _,
            STRAIGHT = const STRAIGHT as usize,
            CHECKED = const CHECKED as usize,
            WINDOW = const offset_of!(Frame, window),
            ADD = const offset_of!(Frame, spread),
            SUB = const offset_of!(Frame, spread) + 16,
            ENTRY = const offset_of!(Frame, entry),
            LESS_MAX = const LESS_MAX,
            options(nostack),
        );
    }
    cursor.op = op.addr() - cursor.base.addr();
    cursor.at = lit.addr() - cursor.lits.addr();
    let done = (next.addr() - range.start.addr()) / size_of::<Sequence>();
    match exit {
        0 => (done, Exit::Near),
        2 => (done, Exit::Pending([n, length, distance])),
        _ => (done, Exit::Corrupt),
    }
}

const _: () = assert!(WILD >= 32);
// One `ldp` reads the window and the output start.
const _: () = assert!(offset_of!(Frame, base) == offset_of!(Frame, window) + 8);
// A kernel stores and loads a sequence as two words and one word.
const _: () = assert!(size_of::<Sequence>() == 12 && align_of::<Sequence>() == 4);
