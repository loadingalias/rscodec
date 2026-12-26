//! The AArch64 kernel of the LZMA symbol loop. It decodes the symbols of the portable loop in the same order, with
//! the same probabilities and the same output, while each symbol has its input and its longest copy.

use core::{arch::asm, mem::offset_of, ptr};

use super::{LITERAL_CONTEXT_WORDS, LOOKAHEAD, Length, Model, Range, STATES, Symbols};

/// The values that the kernel reads from memory, because the registers hold the hot values.
#[repr(C)]
struct Frame {
    /// The address of the window, for the position of a byte. The kernel reads the window through `op`.
    window: usize,
    size: usize,
    rep2: usize,
    rep3: usize,
}

/// After the fourth bit of a literal, the probabilities of a literal after it into `{len}`. A literal context has at
/// most four bits, so the first four bits of the byte give them, and that literal does not wait for the last bit. The
/// bit above them in `{sym}` adds one to the position.
macro_rules! early {
    () => {
        "   sub {t0}, {op}, {offset_base}
            add {t0:w}, {sym:w}, {t0:w}, lsl #4
            lsl {t0:w}, {t0:w}, #4
            lsl {t0:w}, {t0:w}, {literal:w}
            and {t0:w}, {t0:w}, {literal:w}
            add {len}, {literals}, {t0}
            add {len}, {len}, {t0}, lsl #1
        "
    };
}

/// The offset of the position into `{t0}`, the position state into `{pos}`, and the address of the bit of a match into
/// `{c0}`.
macro_rules! position {
    () => {
        "   sub {t0}, {op}, {offset_base}
            and {pos}, {t0}, {pb}
            add {c0}, {pos}, {state}, lsl #4
            add {c0}, {model}, {c0}, lsl #1
        "
    };
}

/// Normalizes the range: takes the next input byte while the range is below 2^24.
macro_rules! norm {
    () => {
        "   tst {rng:w}, #0xff000000
            b.ne 5f
            ldrb {t1:w}, [{ip}], #1
            lsl {rng:w}, {rng:w}, #8
            orr {code:w}, {t1:w}, {code:w}, lsl #8
        5:
            lsr {bnd:w}, {rng:w}, #11
            mul {bnd:w}, {bnd:w}, {p:w}
        "
    };
}

/// Decodes a bit with the probability `p` of the slot at `$slot` without a branch on the bit. The carry holds the bit,
/// and the slot holds the moved probability.
macro_rules! decide {
    ($slot:literal) => {
        concat!(
            norm!(),
            "   subs {t1:w}, {code:w}, {bnd:w}
                sub {t2:w}, {rng:w}, {bnd:w}
                csel {rng:w}, {t2:w}, {bnd:w}, hs
                csel {code:w}, {t1:w}, {code:w}, hs
                sub {t2:w}, {p:w}, #2017
                csel {t2:w}, {p:w}, {t2:w}, hs
                sub {t2:w}, {p:w}, {t2:w}, asr #5
                strh {t2:w}, ",
            $slot,
            "\n"
        )
    };
}

/// One bit of a probability tree at `{base}`, most significant first. Both children load before the bit is known.
macro_rules! tree_bit {
    () => {
        concat!(
            "   add {t0}, {base}, {sym}, lsl #2
                ldrh {c0:w}, [{t0}]
                ldrh {c1:w}, [{t0}, #2]
            ",
            decide!("[{base}, {sym}, lsl #1]"),
            "   adc {sym:w}, {sym:w}, {sym:w}
                csel {p:w}, {c1:w}, {c0:w}, hs
            "
        )
    };
}

/// The last bit of a probability tree.
macro_rules! tree_last {
    () => {
        concat!(decide!("[{base}, {sym}, lsl #1]"), "   adc {sym:w}, {sym:w}, {sym:w}\n")
    };
}

/// A tree of `2^n` probabilities at `{base}`: `{sym}` ends at its symbol plus `2^n`.
macro_rules! tree {
    (3) => {
        concat!(
            "   mov {sym:w}, #1\n   ldrh {p:w}, [{base}, #2]\n",
            tree_bit!(),
            tree_bit!(),
            tree_last!()
        )
    };
    (6) => {
        concat!(
            "   mov {sym:w}, #1\n   ldrh {p:w}, [{base}, #2]\n",
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_last!()
        )
    };
    (8) => {
        concat!(
            "   mov {sym:w}, #1\n   ldrh {p:w}, [{base}, #2]\n",
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_last!()
        )
    };
}

/// Decodes a bit with the probability at `$slot` and branches to `$one` on a one. The target applies `update_one!`.
macro_rules! branch {
    ($slot:literal, $one:expr) => {
        concat!(
            "   ldrh {p:w}, ",
            $slot,
            "\n",
            norm!(),
            "   cmp {code:w}, {bnd:w}
                b.hs ",
            $one,
            "
                mov {rng:w}, {bnd:w}
                sub {t2:w}, {p:w}, #2017
                sub {p:w}, {p:w}, {t2:w}, asr #5
                strh {p:w}, ",
            $slot,
            "\n"
        )
    };
}

/// The range, the code, and the probability at `$slot` after a one from `branch!`.
macro_rules! update_one {
    ($slot:literal) => {
        concat!(
            "   sub {rng:w}, {rng:w}, {bnd:w}
                sub {code:w}, {code:w}, {bnd:w}
                sub {p:w}, {p:w}, {p:w}, lsr #5
                strh {p:w}, ",
            $slot,
            "\n"
        )
    };
}

/// A bit of the literal after a match while each bit has equaled the bit of the match byte. `{c0}` holds the address of
/// its probability, which `{p}` holds, and `{pos}` the match byte with bit 8 set. While the bits stay equal, the symbol
/// is the match byte shifted right by `$right` and the next address is known before the bit, so its load starts early.
/// The first bit that differs goes to the tree bit `$tree` with offset zero.
macro_rules! matched_bit {
    ($right:literal, $left:literal, $tree:literal) => {
        concat!(
            "   lsr {c1:w}, {pos:w}, #",
            $right,
            "
                lsl {t0:w}, {pos:w}, #",
            $left,
            "
                and {t0:w}, {t0:w}, #0x100
                add {c1:w}, {c1:w}, {t0:w}
                add {c1}, {base}, {c1:w}, uxtw #1
                add {c1}, {c1}, #0x200
                ldrh {t0:w}, [{c1}]
            ",
            decide!("[{c0}]"),
            "   adc {sym:w}, {sym:w}, {sym:w}
                ldrh {p:w}, [{base}, {sym}, lsl #1]
                lsr {t1:w}, {pos:w}, #",
            $right,
            "
                cmp {sym:w}, {t1:w}
                b.ne ",
            $tree,
            "
                mov {c0}, {c1}
                mov {p:w}, {t0:w}
            "
        )
    };
}

/// The last bit of the literal after a match while each bit has equaled the bit of the match byte.
macro_rules! matched_last {
    () => {
        concat!(decide!("[{c0}]"), "   adc {sym:w}, {sym:w}, {sym:w}\n")
    };
}

/// The length of a match, less 2, into `{len}`, from the probabilities of a length at `$at` in the model. `{c0}` gets
/// the address of the low tree before the choice, so a wrong prediction of the choice does not wait for it.
macro_rules! length {
    ($choice:literal, $second:literal, $low:literal, $middle:literal, $high:literal, $l1:literal, $l2:literal, $done:literal) => {
        concat!(
            "   add {c0}, {model}, {pos}, lsl #4\n   add {c0}, {c0}, #",
            $low,
            "\n",
            branch!($choice, concat!($l1, "f")),
            "   mov {base}, {c0}\n",
            tree!(3),
            "   sub {len}, {sym}, #8\n   b ",
            $done,
            "f\n",
            $l1,
            ":\n",
            update_one!($choice),
            branch!($second, concat!($l2, "f")),
            "   add {base}, {c0}, #(",
            $middle,
            " - ",
            $low,
            ")\n",
            tree!(3),
            "   mov {len}, {sym}\n   b ",
            $done,
            "f\n",
            $l2,
            ":\n",
            update_one!($second),
            "   add {base}, {model}, #",
            $high,
            "\n",
            tree!(8),
            "   sub {len}, {sym}, #240\n",
            $done,
            ":\n"
        )
    };
}

/// The bits of a reverse tree at `{base}`, least significant first, into `{t0}`. `{pos}` holds the count. A reverse
/// tree indexes its probabilities as a tree does, so its bits load both children early. Only the symbol reverses.
macro_rules! reverse {
    () => {
        concat!(
            "   mov {sym:w}, #1
                ldrh {p:w}, [{base}, #2]
                subs {pos}, {pos}, #1
                b.eq 39f
            38:
            ",
            tree_bit!(),
            "   subs {pos}, {pos}, #1
                b.ne 38b
            39:
            ",
            tree_last!(),
            "   rbit {t0:w}, {sym:w}
                clz {t2:w}, {sym:w}
                add {t2:w}, {t2:w}, #1
                lsr {t0:w}, {t0:w}, {t2:w}
            "
        )
    };
}

/// A direct bit of a distance into `{c1}`, without a normalization. `{pos}` counts the bits left.
macro_rules! direct_bit {
    () => {
        "   lsr {rng:w}, {rng:w}, #1
            subs {t1:w}, {code:w}, {rng:w}
            csel {code:w}, {t1:w}, {code:w}, hs
            adc {c1:w}, {c1:w}, {c1:w}
            subs {pos}, {pos}, #1
            b.eq 37f
        "
    };
}

/// A direct bit before the first normalization of the direct bits, which branches to it when the range needs it.
macro_rules! direct_first {
    () => {
        concat!("   tst {rng:w}, #0xff000000\n   b.eq 36f\n", direct_bit!())
    };
}

/// Decodes symbols until the input of the next symbol may end or the room ends, or until a copy needs the distance check
/// and the ring copy of the portable loop or passes the room. Returns the length of that copy, or zero.
#[expect(
    unsafe_code,
    reason = "the kernel reads and writes only the input, the model, the literals, and the window"
)]
#[inline(always)]
pub(super) fn symbols(
    range: &mut Range<'_>,
    model: &mut Model,
    literals: &mut [[u16; LITERAL_CONTEXT_WORDS]],
    bytes: &mut [u8],
    s: &mut Symbols,
) -> usize {
    let size = bytes.len();
    assert!(range.at <= range.data.len() && range.data.len() - range.at >= LOOKAHEAD);
    assert!(s.at < s.end && s.end <= size);
    assert!(s.state < STATES && s.reps.iter().all(|&rep| rep < size));
    // A plain literal takes the context of the next literal from the first four bits of its byte.
    assert!(s.lc <= 4 && s.lp < 16 && s.pb < 16 && literals.len() >= (s.lp + 1) << s.lc);
    let data = range.data.as_ptr();
    let window = bytes.as_mut_ptr();
    let mut frame = Frame {
        window: window.addr(),
        size,
        rep2: s.reps[2],
        rep3: s.reps[3],
    };
    // As in the LZMA SDK: the low five bits shift a literal context to bit 9, and the bits from 9 select it.
    let literal = ((0x200 << (s.lp + 1).trailing_zeros()) << s.lc) - 0x1ff + s.lc as usize;
    let mut ip = data.wrapping_add(range.at);
    let mut op = window.wrapping_add(s.at);
    let [mut rep0, mut rep1, ..] = s.reps;
    let mut previous = usize::from(s.previous);
    let length: usize;
    // SAFETY: each symbol starts with at least `LOOKAHEAD` input bytes, and a symbol reads at most that many, so each
    // input read lies in `range.data`. Each symbol starts with room for a byte before `s.end`, and it writes one byte or a
    // copy that fits the room. A copy that moves 16 bytes at a time has room for 16 bytes after it. So each write lies in
    // `bytes`. A probability index lies in its array of the model: the state is below `STATES`, the position is below 16,
    // and each tree index is below the size of its tree. A literal context is below `(lp + 1) << lc`, the count of
    // `literals`. A copy reads from `at - rep0 - 1` only when `rep0 < at`. The byte at the last distance, which each symbol
    // reads, lies in the ring, because each repeated distance is below `size`: the asserts check them at entry, and the
    // kernel keeps a new distance only when it is below `at`.
    unsafe {
        asm!(
            #[cfg(not(windows))]
            "   .p2align 6",
            // `{t0}` gets the offset of the position, `{pos}` the position state, and `{c0}` the address of the bit of a
            // match.
            "2:",
            position!(),
            // A symbol needs its input and room for a byte.
            "   cmp {ip}, {ip_end}",
            "   ccmp {op}, {op_end}, #2, ls",
            "   b.hs 90f",
            // The probabilities of a literal: its context selects 0x300 of them. They take their address before the bit
            // of a match, so a wrong prediction of that bit does not wait for it.
            "   add {t0:w}, {previous:w}, {t0:w}, lsl #8",
            "   lsl {t0:w}, {t0:w}, {literal:w}",
            "   and {t0:w}, {t0:w}, {literal:w}",
            "   add {base}, {literals}, {t0}",
            "   add {base}, {base}, {t0}, lsl #1",
            // The byte at the last distance, which a literal after a match reads, also loads before the bit.
            "   ldr {t2}, [{frame}, #{window}]",
            "   sub {t0}, {op}, {t2}",
            "   cmp {t0}, {rep0}",
            "   sub {t1}, {op}, {rep0}",
            "   ldr {t2}, [{frame}, #{size}]",
            "   add {t2}, {t1}, {t2}",
            "   csel {t1}, {t1}, {t2}, hi",
            "   ldurb {c1:w}, [{t1}, #-1]",
            // After a match, the bit of a match has its own copy, and a literal is a literal after a match. Only at the
            // entry of the kernel can the state follow a literal.
            "   cmp {state}, #7",
            "   b.lo 9f",
            branch!("[{c0}, #{is_match}]", "6f"),
            // A literal after a match takes the probabilities of the byte at the last distance until a bit differs.
            "   orr {pos:w}, {c1:w}, #0x100",
            "   lsl {t0:w}, {pos:w}, #1",
            "   and {t0:w}, {t0:w}, #0x100",
            "   add {c0}, {base}, {t0:w}, uxtw #1",
            "   add {c0}, {c0}, #0x202",
            "   ldrh {p:w}, [{c0}]",
            "   mov {sym:w}, #1",
            matched_bit!("7", "2", "61f"),
            matched_bit!("6", "3", "62f"),
            matched_bit!("5", "4", "63f"),
            matched_bit!("4", "5", "64f"),
            early!(),
            matched_bit!("3", "6", "65f"),
            matched_bit!("2", "7", "66f"),
            matched_bit!("1", "8", "67f"),
            matched_last!(),
            "   b 41f",
            // After the first bit that differs from the match byte, the offset is zero: the bits of a plain tree.
            "61:",
            tree_bit!(),
            "62:",
            tree_bit!(),
            "63:",
            tree_bit!(),
            "64:",
            early!(),
            tree_bit!(),
            "65:",
            tree_bit!(),
            "66:",
            tree_bit!(),
            "67:",
            tree_last!(),
            // The state after a literal after a match: 3 less from 7, 8, or 9, and 6 less from 10 or 11.
            "41:",
            "   sub {t0}, {state}, #3",
            "   sub {t2}, {state}, #6",
            "   cmp {state}, #10",
            "   csel {state}, {t2}, {t0}, hs",
            "   b 3f",
            // After a literal: the bit of a match, then a plain literal.
            "9:",
            branch!("[{c0}, #{is_match}]", "6f"),
            "   mov {sym:w}, #1",
            "   ldrh {p:w}, [{base}, #2]",
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            early!(),
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_last!(),
            // The state after a plain literal: 0 from a state below 4, else 3 less.
            "   subs {t0}, {state}, #3",
            "   csel {state}, xzr, {t0}, lo",
            // The end of a literal: its byte, then the symbol after it, with the probabilities of `early!`. A literal
            // after a literal is plain, so it needs no byte at the last distance.
            "3:",
            "   strb {sym:w}, [{op}], #1",
            "   and {previous}, {sym}, #0xff",
            position!(),
            "   cmp {ip}, {ip_end}",
            "   ccmp {op}, {op_end}, #2, ls",
            "   b.hs 90f",
            "   mov {base}, {len}",
            "   b 9b",
            // A match.
            "6:",
            update_one!("[{c0}, #{is_match}]"),
            "   add {t0}, {model}, {state}, lsl #1",
            branch!("[{t0}, #{is_rep}]", "12f"),
            length!(
                "[{model}, #{len_choice}]",
                "[{model}, #{len_second}]",
                "{len_low}",
                "{len_middle}",
                "{len_high}",
                "20",
                "21",
                "22"
            ),
            "   ldr {t0}, [{frame}, #{rep2}]",
            "   str {t0}, [{frame}, #{rep3}]",
            "   str {rep1}, [{frame}, #{rep2}]",
            "   mov {rep1}, {rep0}",
            "   cmp {state}, #7",
            "   mov {t0}, #7",
            "   mov {t2}, #10",
            "   csel {state}, {t0}, {t2}, lo",
            // The distance: a slot, then reverse-tree bits or direct bits and four align bits.
            "   cmp {len}, #3",
            "   mov {t0}, #3",
            "   csel {t0}, {len}, {t0}, lo",
            "   add {base}, {model}, {t0}, lsl #7",
            "   add {base}, {base}, #{slot}",
            tree!(6),
            "   sub {rep0}, {sym}, #64",
            "   cmp {rep0}, #4",
            "   b.lo 18f",
            "   lsr {pos}, {rep0}, #1",
            "   sub {pos}, {pos}, #1",
            "   and {c0}, {rep0}, #1",
            "   orr {c0}, {c0}, #2",
            "   lsl {c0}, {c0}, {pos}",
            "   cmp {rep0}, #14",
            "   b.hs 31f",
            "   sub {t0}, {c0}, {rep0}",
            "   add {base}, {model}, {t0}, lsl #1",
            "   add {base}, {base}, #{special}",
            "   mov {rep0}, {c0}",
            reverse!(),
            "   add {rep0}, {rep0}, {t0}",
            "   b 18f",
            // The align tree and its first probability load before the direct bits, whose last bit a branch can
            // mispredict.
            "31:",
            "   add {base}, {model}, #{align}",
            "   ldrh {p:w}, [{base}, #2]",
            // After a normalization the range has eight low zero bits, so eight halvings are exact. While the code is
            // below the range, the portable loop then normalizes once in each eight bits and takes the same bits, so
            // the kernel normalizes before each eight. The first eight bits check the range before each bit.
            "   sub {pos}, {pos}, #4",
            "   mov {c1:w}, #0",
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            "36:",
            "   ldrb {t1:w}, [{ip}], #1",
            "   lsl {rng:w}, {rng:w}, #8",
            "   orr {code:w}, {t1:w}, {code:w}, lsl #8",
            "   cmp {code:w}, {rng:w}",
            "   b.hs 33f",
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            "   b 36b",
            // A code at or past the range comes only from a corrupt stream. It takes the bits of the portable loop.
            "32:",
            "   tst {rng:w}, #0xff000000",
            "   b.ne 33f",
            "   ldrb {t1:w}, [{ip}], #1",
            "   lsl {rng:w}, {rng:w}, #8",
            "   orr {code:w}, {t1:w}, {code:w}, lsl #8",
            "33:",
            "   lsr {rng:w}, {rng:w}, #1",
            "   subs {t1:w}, {code:w}, {rng:w}",
            "   csel {code:w}, {t1:w}, {code:w}, hs",
            "   adc {c1:w}, {c1:w}, {c1:w}",
            "   subs {pos}, {pos}, #1",
            "   b.ne 32b",
            "37:",
            "   add {rep0}, {c0}, {c1}, lsl #4",
            "   mov {sym:w}, #1",
            tree_bit!(),
            tree_bit!(),
            tree_bit!(),
            tree_last!(),
            "   rbit {t0:w}, {sym:w}",
            "   lsr {t0:w}, {t0:w}, #28",
            "   add {rep0}, {rep0}, {t0}",
            "   b 18f",
            // A match at one of the last four distances.
            "12:",
            update_one!("[{t0}, #{is_rep}]"),
            branch!("[{t0}, #{is_rep0}]", "13f"),
            branch!("[{c0}, #{is_rep0_long}]", "14f"),
            // One byte at the last distance.
            "   cmp {state}, #7",
            "   mov {t0}, #9",
            "   mov {t2}, #11",
            "   csel {state}, {t0}, {t2}, lo",
            "   ldr {t1}, [{frame}, #{window}]",
            "   sub {t0}, {op}, {t1}",
            "   cmp {rep0}, {t0}",
            "   b.hs 81f",
            "   sub {t1}, {op}, {rep0}",
            "   ldurb {previous:w}, [{t1}, #-1]",
            "   strb {previous:w}, [{op}], #1",
            "   b 2b",
            "81:",
            "   mov {len}, #1",
            "   b 91f",
            "13:",
            update_one!("[{t0}, #{is_rep0}]"),
            branch!("[{t0}, #{is_rep1}]", "15f"),
            "   mov {t2}, {rep1}",
            "   mov {rep1}, {rep0}",
            "   mov {rep0}, {t2}",
            "   b 17f",
            "14:",
            update_one!("[{c0}, #{is_rep0_long}]"),
            "   b 17f",
            "15:",
            update_one!("[{t0}, #{is_rep1}]"),
            branch!("[{t0}, #{is_rep2}]", "16f"),
            "   ldr {t2}, [{frame}, #{rep2}]",
            "   str {rep1}, [{frame}, #{rep2}]",
            "   mov {rep1}, {rep0}",
            "   mov {rep0}, {t2}",
            "   b 17f",
            "16:",
            update_one!("[{t0}, #{is_rep2}]"),
            "   ldr {t2}, [{frame}, #{rep3}]",
            "   ldr {t1}, [{frame}, #{rep2}]",
            "   str {t1}, [{frame}, #{rep3}]",
            "   str {rep1}, [{frame}, #{rep2}]",
            "   mov {rep1}, {rep0}",
            "   mov {rep0}, {t2}",
            "17:",
            "   cmp {state}, #7",
            "   mov {t0}, #8",
            "   mov {t2}, #11",
            "   csel {state}, {t0}, {t2}, lo",
            length!(
                "[{model}, #{rep_choice}]",
                "[{model}, #{rep_second}]",
                "{rep_low}",
                "{rep_middle}",
                "{rep_high}",
                "24",
                "25",
                "26"
            ),
            // The copy of a match. A distance at or past `at` needs the check and the ring copy of the portable loop, and
            // a copy past the room needs its pending bytes.
            "18:",
            "   add {len}, {len}, #2",
            "   ldr {t1}, [{frame}, #{window}]",
            "   sub {t0}, {op}, {t1}",
            "   cmp {rep0}, {t0}",
            "   b.hs 91f",
            // A copy whose source ends before `{op}` moves 16 bytes at a time. One move holds most copies of text, and
            // the exit of a byte loop is a wrong prediction for each new length. The last move can pass the end of the
            // copy, where the ring still holds the dictionary, so the kernel puts those bytes back.
            "   cmp {rep0}, {len}",
            "   b.lo 71f",
            "   add {t2}, {op}, {len}",
            "   sub {t0}, {op_end}, {t2}",
            "   cmp {t0}, #16",
            "   b.lt 71f",
            "   mvn {t1}, {rep0}",
            "   add {t1}, {op}, {t1}",
            "   ldp {c0}, {c1}, [{t2}]",
            "70:",
            "   ldp {base}, {sym}, [{t1}], #16",
            "   stp {base}, {sym}, [{op}], #16",
            "   cmp {op}, {t2}",
            "   b.lo 70b",
            "   stp {c0}, {c1}, [{t2}]",
            "   mov {op}, {t2}",
            "   ldurb {previous:w}, [{op}, #-1]",
            "   b 2b",
            // A copy that reads its own output, or that ends near the end of the room: one byte at a time.
            "71:",
            "   sub {t0}, {op_end}, {op}",
            "   cmp {len}, {t0}",
            "   b.hi 91f",
            "   cbz {rep0}, 72f",
            "   mvn {t1}, {rep0}",
            "75:",
            "   ldrb {previous:w}, [{op}, {t1}]",
            "   strb {previous:w}, [{op}], #1",
            "   subs {len}, {len}, #1",
            "   b.ne 75b",
            "   b 2b",
            // At distance one, the previous byte repeats: eight copies at a time, and a last store that ends at the
            // end of the match.
            "72:",
            "   cmp {len}, #8",
            "   b.lo 74f",
            "   mov {t0}, #0x0101010101010101",
            "   mul {t0}, {previous}, {t0}",
            "   add {t2}, {op}, {len}",
            "   sub {t2}, {t2}, #8",
            "73:",
            "   str {t0}, [{op}], #8",
            "   cmp {op}, {t2}",
            "   b.lo 73b",
            "   str {t0}, [{t2}]",
            "   add {op}, {t2}, #8",
            "   b 2b",
            "74:",
            "   strb {previous:w}, [{op}], #1",
            "   subs {len}, {len}, #1",
            "   b.ne 74b",
            "   b 2b",
            "90:",
            "   mov {len}, #0",
            "91:",
            ip = inout(reg) ip,
            op = inout(reg) op,
            rng = inout(reg) range.range,
            code = inout(reg) range.code,
            state = inout(reg) s.state,
            rep0 = inout(reg) rep0,
            rep1 = inout(reg) rep1,
            previous = inout(reg) previous,
            len = out(reg) length,
            ip_end = in(reg) data.wrapping_add(range.data.len() - LOOKAHEAD),
            op_end = in(reg) window.wrapping_add(s.end),
            offset_base = in(reg) window.addr().wrapping_sub(s.position_base),
            literal = in(reg) literal,
            model = in(reg) ptr::from_mut(model),
            literals = in(reg) literals.as_mut_ptr(),
            pb = in(reg) s.pb,
            frame = in(reg) &raw mut frame,
            p = out(reg) _,
            bnd = out(reg) _,
            t0 = out(reg) _,
            t1 = out(reg) _,
            t2 = out(reg) _,
            sym = out(reg) _,
            base = out(reg) _,
            c0 = out(reg) _,
            c1 = out(reg) _,
            pos = out(reg) _,
            window = const offset_of!(Frame, window),
            size = const offset_of!(Frame, size),
            rep2 = const offset_of!(Frame, rep2),
            rep3 = const offset_of!(Frame, rep3),
            is_match = const offset_of!(Model, is_match),
            is_rep = const offset_of!(Model, is_rep),
            is_rep0 = const offset_of!(Model, is_rep0),
            is_rep1 = const offset_of!(Model, is_rep1),
            is_rep2 = const offset_of!(Model, is_rep2),
            is_rep0_long = const offset_of!(Model, is_rep0_long),
            slot = const offset_of!(Model, slot),
            special = const offset_of!(Model, special),
            align = const offset_of!(Model, align),
            len_choice = const offset_of!(Model, length) + offset_of!(Length, choice),
            len_second = const offset_of!(Model, length) + offset_of!(Length, choice) + 2,
            len_low = const offset_of!(Model, length) + offset_of!(Length, low),
            len_middle = const offset_of!(Model, length) + offset_of!(Length, middle),
            len_high = const offset_of!(Model, length) + offset_of!(Length, high),
            rep_choice = const offset_of!(Model, rep_length) + offset_of!(Length, choice),
            rep_second = const offset_of!(Model, rep_length) + offset_of!(Length, choice) + 2,
            rep_low = const offset_of!(Model, rep_length) + offset_of!(Length, low),
            rep_middle = const offset_of!(Model, rep_length) + offset_of!(Length, middle),
            rep_high = const offset_of!(Model, rep_length) + offset_of!(Length, high),
            options(nostack),
        );
    }
    range.at = ip.addr() - data.addr();
    s.at = op.addr() - window.addr();
    s.reps = [rep0, rep1, frame.rep2, frame.rep3];
    s.previous = previous.to_le_bytes()[0];
    length
}
