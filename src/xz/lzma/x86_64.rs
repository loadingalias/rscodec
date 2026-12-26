//! The x86-64 kernel of the LZMA symbol loop. It decodes the symbols of the portable loop in the same order, with the
//! same probabilities and the same output, while each symbol has its input and its longest copy. It uses only the
//! instructions of the x86-64 baseline, and only its operands: the allocator can give a `reg` operand `rbx`. Its
//! fourteen operands take each register but `rbp` and `rsp`.

use core::{arch::asm, mem::offset_of, ptr};

use super::{LITERAL_CONTEXT_WORDS, LOOKAHEAD, Length, Model, Range, STATES, Symbols};

/// The values that the kernel keeps in memory, because the registers hold the hot values.
#[repr(C)]
struct Context {
    reps: [usize; 4],
    /// The address of the window, for the position of a byte. The kernel reads the window through `op`.
    window: usize,
    size: usize,
    /// The address of the window less the low position bits at its start: an address less this gives the position.
    offset_base: usize,
    /// As in the LZMA SDK: the low five bits shift a literal context to bit 9, and the bits from 9 select it.
    literal: usize,
    pb: usize,
    ip_end: usize,
    op_end: usize,
    model: *mut Model,
    literals: *mut u16,
    /// The match byte of a literal after a match, with bit 8 set. The bits left of a reverse tree.
    matched: usize,
    /// The length of a match, less 2, while the kernel decodes its distance.
    length: usize,
    /// The probabilities of the literal after a plain literal. The first four bits of its byte give them.
    next: usize,
}

/// After the fourth bit of a literal, the probabilities of a literal after it into the context. A literal context has
/// at most four bits, so the first four bits of the byte give them, and that literal does not wait for the last bit.
/// The bit above them in `{sym}` adds one to the position.
macro_rules! early {
    () => {
        "   mov ecx, dword ptr [{ctx} + {literal}]
            mov {len}, {op}
            sub {len}, qword ptr [{ctx} + {offset_base}]
            shl {len:e}, 4
            add {len:e}, {sym:e}
            shl {len:e}, 4
            shl {len:e}, cl
            and {len:e}, ecx
            lea {len}, [{len} + {len}*2]
            add {len}, qword ptr [{ctx} + {literals}]
            mov qword ptr [{ctx} + {next}], {len}
        "
    };
}

/// The position state into `{c1}`, and its index with the state into `{c0}`.
macro_rules! position {
    () => {
        "   mov {c1}, {op}
            sub {c1}, qword ptr [{ctx} + {offset_base}]
            and {c1}, qword ptr [{ctx} + {pb}]
            mov {c0}, {state}
            shl {c0}, 4
            add {c0}, {c1}
        "
    };
}

/// Normalizes the range: takes the next input byte while the range is below 2^24. Then the bound of the probability
/// in the operand `$p` in `{bnd}`.
macro_rules! norm {
    ($p:literal) => {
        concat!(
            "   cmp {rng:e}, 0x1000000
                jae 5f
                movzx {len:e}, byte ptr [{ip}]
                shl {code:e}, 8
                or {code:e}, {len:e}
                shl {rng:e}, 8
                inc {ip}
            5:
                mov {bnd:e}, {rng:e}
                shr {bnd:e}, 11
                imul {bnd:e}, {",
            $p,
            ":e}\n"
        )
    };
}

/// Decodes a bit with the probability in the operand `$p` without a branch on it. `$also` adds conditional moves on
/// the bit, with the carry set for a zero. Then `ecx` holds the bit and `{len}` the operand of the moved probability.
macro_rules! decide {
    ($p:literal, $also:expr) => {
        concat!(
            "   xor ecx, ecx\n",
            norm!($p),
            "   sub {rng:e}, {bnd:e}
                mov {len:e}, {code:e}
                sub {len:e}, {bnd:e}
                cmovb {rng:e}, {bnd:e}
                cmovae {code:e}, {len:e}
                lea {len:e}, [{",
            $p,
            "} - 2017]\n   cmovae {len:e}, {",
            $p,
            ":e}\n",
            $also,
            "   setae cl\n"
        )
    };
}

/// Stores the moved probability of the operand `$p` at `$slot` after `decide!`, and shifts the bit into `{sym}`.
macro_rules! settle {
    ($p:literal, $slot:literal) => {
        concat!(
            "   sar {len:e}, 5\n   sub {",
            $p,
            ":e}, {len:e}\n   mov word ptr ",
            $slot,
            ", {",
            $p,
            ":x}\n   lea {sym:e}, [rcx + {sym}*2]\n"
        )
    };
}

/// One bit of a probability tree at `{base}`, most significant first, with its probability in the operand `$p`. Both
/// children load before the bit is known, and the operand `$next` gets the probability of the next bit.
macro_rules! tree_bit {
    ($p:literal, $next:literal) => {
        concat!(
            "   movzx {",
            $next,
            ":e}, word ptr [{base} + {sym}*4]\n   movzx {c1:e}, word ptr [{base} + {sym}*4 + 2]\n",
            decide!($p, concat!("   cmovae {", $next, ":e}, {c1:e}\n")),
            settle!($p, "[{base} + {sym}*2]")
        )
    };
}

/// The last bit of a probability tree, with its probability in the operand `$p`.
macro_rules! tree_last {
    ($p:literal) => {
        concat!(decide!($p, ""), settle!($p, "[{base} + {sym}*2]"))
    };
}
/// A tree of `2^n` probabilities at `{base}`: `{sym}` ends at its symbol plus `2^n`. The probability of each bit
/// alternates between `{p}` and `{c0}`, so no bit moves it.
macro_rules! tree {
    (3) => {
        concat!(
            "   mov {sym:e}, 1\n   movzx {p:e}, word ptr [{base} + 2]\n",
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_last!("p")
        )
    };
    (6) => {
        concat!(
            "   mov {sym:e}, 1\n   movzx {p:e}, word ptr [{base} + 2]\n",
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_last!("c0")
        )
    };
    (8) => {
        concat!(
            "   mov {sym:e}, 1\n   movzx {p:e}, word ptr [{base} + 2]\n",
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_last!("c0")
        )
    };
}

/// Decodes a bit with the probability at `$slot` and branches to `$one` on a one. The target applies `update_one!`.
macro_rules! branch {
    ($slot:literal, $one:expr) => {
        concat!(
            "   movzx {p:e}, word ptr ",
            $slot,
            "\n",
            norm!("p"),
            "   cmp {code:e}, {bnd:e}
                jae ",
            $one,
            "
                mov {rng:e}, {bnd:e}
                mov ecx, 2048
                sub ecx, {p:e}
                shr ecx, 5
                add {p:e}, ecx
                mov word ptr ",
            $slot,
            ", {p:x}\n"
        )
    };
}

/// The range, the code, and the probability at `$slot` after a one from `branch!`.
macro_rules! update_one {
    ($slot:literal) => {
        concat!(
            "   sub {rng:e}, {bnd:e}
                sub {code:e}, {bnd:e}
                mov ecx, {p:e}
                shr ecx, 5
                sub {p:e}, ecx
                mov word ptr ",
            $slot,
            ", {p:x}\n"
        )
    };
}

/// A bit of the literal after a match while each bit has equaled the bit of the match byte. `{c0}` holds the address of
/// its probability, which `{p}` holds, and the context holds the match byte with bit 8 set. While the bits stay equal,
/// the symbol is the match byte shifted right by `$right` and the next address is known before the bit, so its load
/// starts early. The first bit that differs goes to the tree bit `$tree` with offset zero, with its probability in the
/// operand `$q` that the tree bit reads.
macro_rules! matched_bit {
    ($right:literal, $left:literal, $tree:literal, $q:literal) => {
        concat!(
            "   mov {c1:e}, dword ptr [{ctx} + {matched}]
                mov {len:e}, {c1:e}
                shr {c1:e}, ",
            $right,
            "
                shl {len:e}, ",
            $left,
            "
                and {len:e}, 0x100
                add {c1:e}, {len:e}
                lea {c1}, [{base} + {c1}*2 + 0x200]
            ",
            decide!("p", ""),
            settle!("p", "[{c0}]"),
            "   movzx {",
            $q,
            ":e}, word ptr [{base} + {sym}*2]
                mov {len:e}, dword ptr [{ctx} + {matched}]
                shr {len:e}, ",
            $right,
            "
                cmp {sym:e}, {len:e}
                jne ",
            $tree,
            "
                mov {c0}, {c1}
                movzx {p:e}, word ptr [{c0}]
            "
        )
    };
}

/// The length of a match, less 2, into `{len}`. `{base}` holds the model and `{c1}` the position state. `{c0}` gets the
/// address of the low tree before the choice, so a wrong prediction of the choice does not wait for it.
macro_rules! length {
    ($choice:literal, $second:literal, $low:literal, $middle:literal, $high:literal, $l1:literal, $l2:literal, $done:literal) => {
        concat!(
            "   mov {c0:e}, {c1:e}\n   shl {c0:e}, 4\n   lea {c0}, [{base} + {c0} + ",
            $low,
            "]\n",
            branch!($choice, concat!($l1, "f")),
            "   mov {base}, {c0}\n",
            tree!(3),
            "   lea {len}, [{sym} - 8]\n   jmp ",
            $done,
            "f\n",
            $l1,
            ":\n",
            update_one!($choice),
            branch!($second, concat!($l2, "f")),
            "   lea {base}, [{c0} + ",
            $middle,
            " - ",
            $low,
            "]\n",
            tree!(3),
            "   mov {len}, {sym}\n   jmp ",
            $done,
            "f\n",
            $l2,
            ":\n",
            update_one!($second),
            "   add {base}, ",
            $high,
            "\n",
            tree!(8),
            "   lea {len}, [{sym} - 240]\n",
            $done,
            ":\n"
        )
    };
}

/// The bits of each index of a tree below its leading one, in reverse order: the value of a reverse tree, whose first
/// bit is its lowest. A reverse tree of the kernel has at most five bits.
static REVERSED: [u8; 64] = {
    let mut table = [0; 64];
    let mut index = 2_usize;
    while index < 64 {
        let bits = index.ilog2();
        table[index] = ((index - (1 << bits)).reverse_bits() >> (usize::BITS - bits)).to_le_bytes()[0];
        index += 1;
    }
    table
};

/// The value of the reverse tree whose index is in `{sym}`, into `{len}`.
macro_rules! reversed {
    () => {
        "   lea rcx, [rip + {reversed}]
            movzx {len:e}, byte ptr [rcx + {sym}]
        "
    };
}

/// A direct bit of a distance into `{sym}`, without a normalization. `ecx` counts the bits left.
macro_rules! direct_bit {
    () => {
        "   shr {rng:e}, 1
            mov {len:e}, {code:e}
            sub {len:e}, {rng:e}
            cmovae {code:e}, {len:e}
            cmc
            adc {sym:e}, {sym:e}
            dec ecx
            jz 37f
        "
    };
}

/// A direct bit before the first normalization of the direct bits, which branches to it when the range needs it.
macro_rules! direct_first {
    () => {
        concat!("   cmp {rng:e}, 0x1000000\n   jb 36f\n", direct_bit!())
    };
}

/// Decodes symbols until the input of the next symbol may end or the room ends, or until a copy needs the distance check
/// and the ring copy of the portable loop or passes the room. Returns the length of that copy, or zero.
#[expect(
    unsafe_code,
    reason = "the kernel reads and writes only the input, the model, the literals, the window, and its context"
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
    let mut context = Context {
        reps: s.reps,
        window: window.addr(),
        size,
        offset_base: window.addr().wrapping_sub(s.position_base),
        literal: ((0x200 << (s.lp + 1).trailing_zeros()) << s.lc) - 0x1ff + s.lc as usize,
        pb: s.pb,
        ip_end: data.addr() + range.data.len() - LOOKAHEAD,
        op_end: window.addr() + s.end,
        model: ptr::from_mut(model),
        literals: literals.as_mut_ptr().cast(),
        matched: 0,
        length: 0,
        next: 0,
    };
    let mut ip = data.wrapping_add(range.at);
    let mut op = window.wrapping_add(s.at);
    let (length, previous): (usize, usize);
    // SAFETY: each symbol starts with at least `LOOKAHEAD` input bytes, and a symbol reads at most that many, so each
    // input read lies in `range.data`. Each symbol starts with room for a byte before `s.end`, and it writes one byte or a
    // copy that fits the room. A copy that moves 16 bytes at a time has room for 16 bytes after it. So each write lies in
    // `bytes`. A probability index lies in its array of the model: the state is below `STATES`, the position is below 16,
    // and each tree index is below the size of its tree. A literal context is below `(lp + 1) << lc`, the count of
    // `literals`. The index of `REVERSED` is a reverse tree index of at most five bits, below 64. A copy, and a fill at
    // distance one that reads the byte before `op`, read from `at - rep0 - 1` only when `rep0 < at`. The byte before a
    // matched literal lies in the ring, because each repeated distance is below `size`: the asserts check them at entry,
    // and the kernel keeps a new distance only when it is below `at`.
    unsafe {
        asm!(
            "   .p2align 6",
            // `{c1}` gets the position state, and `{c0}` its index with the state.
            "2:",
            position!(),
            // A symbol needs its input and room for a byte.
            "   cmp {ip}, qword ptr [{ctx} + {ip_end}]",
            "   ja 90f",
            "   cmp {op}, qword ptr [{ctx} + {op_end}]",
            "   jae 90f",
            // The probabilities of a literal: its context, from the byte before `{op}` in `{sym}`, selects 0x300 of
            // them. `{sym}` gets their address before the bit of a match, so a wrong prediction of that bit does not
            // wait for it.
            "   mov ecx, dword ptr [{ctx} + {literal}]",
            "   mov {len}, {op}",
            "   sub {len}, qword ptr [{ctx} + {offset_base}]",
            "   shl {len:e}, 8",
            "   add {len:e}, {sym:e}",
            "   shl {len:e}, cl",
            "   and {len:e}, ecx",
            "   lea {len}, [{len} + {len}*2]",
            "   add {len}, qword ptr [{ctx} + {literals}]",
            "   mov {sym}, {len}",
            // After a match, the bit of a match has its own copy, and a literal is a literal after a match. Only at the
            // entry of the kernel can the state follow a literal.
            "   cmp {state}, 7",
            "   jb 9f",
            "   mov {base}, qword ptr [{ctx} + {model}]",
            branch!("[{base} + {c0}*2 + {is_match}]", "6f"),
            "   mov {base}, {sym}",
            // A literal after a match takes the probabilities of the byte at the last distance until a bit differs.
            "   mov {len}, {op}",
            "   sub {len}, qword ptr [{ctx} + {reps}]",
            "   mov rcx, qword ptr [{ctx} + {size}]",
            "   add rcx, {len}",
            "   mov {p}, {op}",
            "   sub {p}, qword ptr [{ctx} + {window}]",
            "   cmp {p}, qword ptr [{ctx} + {reps}]",
            "   cmovbe {len}, rcx",
            "   movzx {len:e}, byte ptr [{len} - 1]",
            "   or {len:e}, 0x100",
            "   mov qword ptr [{ctx} + {matched}], {len}",
            "   add {len:e}, {len:e}",
            "   and {len:e}, 0x100",
            "   lea {c0}, [{base} + {len}*2 + 0x202]",
            "   movzx {p:e}, word ptr [{c0}]",
            "   mov {sym:e}, 1",
            matched_bit!("7", "2", "61f", "p"),
            matched_bit!("6", "3", "62f", "c0"),
            matched_bit!("5", "4", "63f", "p"),
            matched_bit!("4", "5", "64f", "c0"),
            early!(),
            matched_bit!("3", "6", "65f", "p"),
            matched_bit!("2", "7", "66f", "c0"),
            matched_bit!("1", "8", "67f", "p"),
            decide!("p", ""),
            settle!("p", "[{c0}]"),
            "   jmp 41f",
            // After the first bit that differs from the match byte, the offset is zero: the bits of a plain tree.
            "61:",
            tree_bit!("p", "c0"),
            "62:",
            tree_bit!("c0", "p"),
            "63:",
            tree_bit!("p", "c0"),
            "64:",
            early!(),
            tree_bit!("c0", "p"),
            "65:",
            tree_bit!("p", "c0"),
            "66:",
            tree_bit!("c0", "p"),
            "67:",
            tree_last!("p"),
            // The state after a literal after a match: 3 less from 7, 8, or 9, and 6 less from 10 or 11.
            "41:",
            "   lea rcx, [{state} - 6]",
            "   sub {state}, 3",
            "   cmp {state}, 7",
            "   cmovae {state}, rcx",
            "   jmp 3f",
            // After a literal: the bit of a match, then a plain literal.
            "9:",
            "   mov {base}, qword ptr [{ctx} + {model}]",
            branch!("[{base} + {c0}*2 + {is_match}]", "6f"),
            "   mov {base}, {sym}",
            "   mov {sym:e}, 1",
            "   movzx {p:e}, word ptr [{base} + 2]",
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            early!(),
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_last!("c0"),
            // The state after a plain literal: 0 from a state below 4, else 3 less.
            "   xor ecx, ecx",
            "   sub {state}, 3",
            "   cmovb {state}, rcx",
            // The end of a literal: its byte, then the symbol after it, with the probabilities of `early!`.
            "3:",
            "   mov byte ptr [{op}], {sym:l}",
            "   inc {op}",
            "   movzx {sym:e}, {sym:l}",
            position!(),
            "   cmp {ip}, qword ptr [{ctx} + {ip_end}]",
            "   ja 90f",
            "   cmp {op}, qword ptr [{ctx} + {op_end}]",
            "   jae 90f",
            "   mov {sym}, qword ptr [{ctx} + {next}]",
            "   jmp 9b",
            // A match.
            "6:",
            update_one!("[{base} + {c0}*2 + {is_match}]"),
            branch!("[{base} + {state}*2 + {is_rep}]", "12f"),
            length!(
                "[{base} + {len_choice}]",
                "[{base} + {len_second}]",
                "{len_low}",
                "{len_middle}",
                "{len_high}",
                "20",
                "21",
                "22"
            ),
            "   mov qword ptr [{ctx} + {length}], {len}",
            "   mov rcx, qword ptr [{ctx} + {reps} + 16]",
            "   mov qword ptr [{ctx} + {reps} + 24], rcx",
            "   mov rcx, qword ptr [{ctx} + {reps} + 8]",
            "   mov qword ptr [{ctx} + {reps} + 16], rcx",
            "   mov rcx, qword ptr [{ctx} + {reps}]",
            "   mov qword ptr [{ctx} + {reps} + 8], rcx",
            "   mov ecx, 10",
            "   cmp {state}, 7",
            "   mov {state:e}, 7",
            "   cmovae {state:e}, ecx",
            // The distance: a slot, then reverse-tree bits or direct bits and four align bits. The kernel adds them
            // in `reps[0]`, because the tree bits use each register.
            "   mov ecx, 3",
            "   cmp {len}, 3",
            "   cmovb ecx, {len:e}",
            "   shl ecx, 7",
            "   mov {base}, qword ptr [{ctx} + {model}]",
            "   lea {base}, [{base} + rcx + {slot}]",
            tree!(6),
            // `{c1}` keeps the model for the trees after the slot, and it loads before the branches on the slot.
            "   mov {c1}, qword ptr [{ctx} + {model}]",
            "   lea {len}, [{sym} - 64]",
            "   mov qword ptr [{ctx} + {reps}], {len}",
            "   mov {p}, {len}",
            "   cmp {len}, 4",
            "   jb 35f",
            "   mov ecx, {len:e}",
            "   shr ecx, 1",
            "   dec ecx",
            "   mov {p:e}, {len:e}",
            "   and {p:e}, 1",
            "   or {p:e}, 2",
            "   shl {p:e}, cl",
            "   mov qword ptr [{ctx} + {reps}], {p}",
            // The reverse tree of a slot below 14 and its first probability load before the branch to the direct bits.
            // A slot of the direct bits loads from the model instead, so each load lies in the model.
            "   mov {c0}, {p}",
            "   sub {c0}, {len}",
            "   lea {c0}, [{c1} + {c0}*2 + {special}]",
            "   cmp {len}, 14",
            "   cmovae {c0}, {c1}",
            "   movzx {sym:e}, word ptr [{c0} + 2]",
            "   jae 31f",
            "   mov {base}, {c0}",
            // The bits before the last end when the index reaches `1 << (count - 1)`. The exit of the loop then waits
            // only on the index, not on a counter in memory.
            "   mov {bnd:e}, 1",
            "   shl {bnd:e}, cl",
            "   shr {bnd:e}, 1",
            "   mov qword ptr [{ctx} + {matched}], {bnd}",
            "   mov {p:e}, {sym:e}",
            "   mov {sym:e}, 1",
            "   cmp {sym}, qword ptr [{ctx} + {matched}]",
            "   jae 39f",
            "34:",
            tree_bit!("p", "c0"),
            "   mov {p:e}, {c0:e}",
            "   cmp {sym}, qword ptr [{ctx} + {matched}]",
            "   jb 34b",
            "39:",
            tree_last!("p"),
            reversed!(),
            "   mov {p}, qword ptr [{ctx} + {reps}]",
            "   add {p}, {len}",
            "   mov qword ptr [{ctx} + {reps}], {p}",
            "   jmp 35f",
            // The align tree and its first probability load before the direct bits, whose last bit a branch can
            // mispredict.
            "31:",
            "   lea {base}, [{c1} + {align}]",
            "   movzx {p:e}, word ptr [{base} + 2]",
            // After a normalization the range has eight low zero bits, so eight halvings are exact. While the code is
            // below the range, the portable loop then normalizes once in each eight bits and takes the same bits, so
            // the kernel normalizes before each eight. The first eight bits check the range before each bit.
            "   sub ecx, 4",
            "   xor {sym:e}, {sym:e}",
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            direct_first!(),
            "36:",
            "   movzx {len:e}, byte ptr [{ip}]",
            "   shl {code:e}, 8",
            "   or {code:e}, {len:e}",
            "   shl {rng:e}, 8",
            "   inc {ip}",
            "   cmp {code:e}, {rng:e}",
            "   jae 33f",
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            direct_bit!(),
            "   jmp 36b",
            // A code at or past the range comes only from a corrupt stream. It takes the bits of the portable loop.
            "32:",
            "   cmp {rng:e}, 0x1000000",
            "   jae 33f",
            "   movzx {len:e}, byte ptr [{ip}]",
            "   shl {code:e}, 8",
            "   or {code:e}, {len:e}",
            "   shl {rng:e}, 8",
            "   inc {ip}",
            "33:",
            "   shr {rng:e}, 1",
            "   mov {len:e}, {code:e}",
            "   sub {len:e}, {rng:e}",
            "   cmovae {code:e}, {len:e}",
            "   cmc",
            "   adc {sym:e}, {sym:e}",
            "   dec ecx",
            "   jnz 32b",
            "37:",
            "   shl {sym}, 4",
            "   add qword ptr [{ctx} + {reps}], {sym}",
            "   mov {sym:e}, 1",
            tree_bit!("p", "c0"),
            tree_bit!("c0", "p"),
            tree_bit!("p", "c0"),
            tree_last!("c0"),
            reversed!(),
            "   mov {p}, qword ptr [{ctx} + {reps}]",
            "   add {p}, {len}",
            "   mov qword ptr [{ctx} + {reps}], {p}",
            // A new distance goes to the check in `{p}`: a load of the sum just stored would wait for it.
            "35:",
            "   mov {len}, qword ptr [{ctx} + {length}]",
            "   jmp 19f",
            // A match at one of the last four distances.
            "12:",
            update_one!("[{base} + {state}*2 + {is_rep}]"),
            branch!("[{base} + {state}*2 + {is_rep0}]", "13f"),
            branch!("[{base} + {c0}*2 + {is_rep0_long}]", "14f"),
            // One byte at the last distance.
            "   mov ecx, 11",
            "   cmp {state}, 7",
            "   mov {state:e}, 9",
            "   cmovae {state:e}, ecx",
            "   mov rcx, {op}",
            "   sub rcx, qword ptr [{ctx} + {window}]",
            "   mov {p}, qword ptr [{ctx} + {reps}]",
            "   cmp {p}, rcx",
            "   jae 81f",
            "   mov rcx, {op}",
            "   sub rcx, {p}",
            "   movzx {sym:e}, byte ptr [rcx - 1]",
            "   mov byte ptr [{op}], {sym:l}",
            "   inc {op}",
            "   jmp 2b",
            "81:",
            "   mov {len:e}, 1",
            "   jmp 91f",
            "13:",
            update_one!("[{base} + {state}*2 + {is_rep0}]"),
            branch!("[{base} + {state}*2 + {is_rep1}]", "15f"),
            "   mov rcx, qword ptr [{ctx} + {reps} + 8]",
            "   mov {p}, qword ptr [{ctx} + {reps}]",
            "   mov qword ptr [{ctx} + {reps} + 8], {p}",
            "   mov qword ptr [{ctx} + {reps}], rcx",
            "   jmp 17f",
            "14:",
            update_one!("[{base} + {c0}*2 + {is_rep0_long}]"),
            "   jmp 17f",
            "15:",
            update_one!("[{base} + {state}*2 + {is_rep1}]"),
            branch!("[{base} + {state}*2 + {is_rep2}]", "16f"),
            "   mov rcx, qword ptr [{ctx} + {reps} + 16]",
            "   mov {p}, qword ptr [{ctx} + {reps} + 8]",
            "   mov qword ptr [{ctx} + {reps} + 16], {p}",
            "   jmp 24f",
            "16:",
            update_one!("[{base} + {state}*2 + {is_rep2}]"),
            "   mov rcx, qword ptr [{ctx} + {reps} + 24]",
            "   mov {p}, qword ptr [{ctx} + {reps} + 16]",
            "   mov qword ptr [{ctx} + {reps} + 24], {p}",
            "   mov {p}, qword ptr [{ctx} + {reps} + 8]",
            "   mov qword ptr [{ctx} + {reps} + 16], {p}",
            "24:",
            "   mov {p}, qword ptr [{ctx} + {reps}]",
            "   mov qword ptr [{ctx} + {reps} + 8], {p}",
            "   mov qword ptr [{ctx} + {reps}], rcx",
            "17:",
            "   mov ecx, 11",
            "   cmp {state}, 7",
            "   mov {state:e}, 8",
            "   cmovae {state:e}, ecx",
            length!(
                "[{base} + {rep_choice}]",
                "[{base} + {rep_second}]",
                "{rep_low}",
                "{rep_middle}",
                "{rep_high}",
                "25",
                "26",
                "27"
            ),
            // The copy of a match. A distance at or past `at` needs the check and the ring copy of the portable loop, and
            // a copy past the room needs its pending bytes.
            "18:",
            "   mov {p}, qword ptr [{ctx} + {reps}]",
            "19:",
            "   add {len}, 2",
            "   mov rcx, {op}",
            "   sub rcx, qword ptr [{ctx} + {window}]",
            "   cmp {p}, rcx",
            "   jae 91f",
            // A copy whose source ends before `{op}` moves 16 bytes at a time. One move holds most copies of text, and
            // the exit of a byte loop is a wrong prediction for each new length. The last move can pass the end of the
            // copy, where the ring still holds the dictionary, so the kernel puts those bytes back.
            "   cmp {p}, {len}",
            "   jb 71f",
            "   lea {base}, [{op} + {len}]",
            "   lea rcx, [{base} + 16]",
            "   cmp rcx, qword ptr [{ctx} + {op_end}]",
            "   ja 71f",
            "   not {p}",
            "   mov {c0}, qword ptr [{base}]",
            "   mov {c1}, qword ptr [{base} + 8]",
            "70:",
            "   mov {bnd}, qword ptr [{op} + {p}]",
            "   mov {sym}, qword ptr [{op} + {p} + 8]",
            "   mov qword ptr [{op}], {bnd}",
            "   mov qword ptr [{op} + 8], {sym}",
            "   add {op}, 16",
            "   cmp {op}, {base}",
            "   jb 70b",
            "   mov qword ptr [{base}], {c0}",
            "   mov qword ptr [{base} + 8], {c1}",
            "   mov {op}, {base}",
            "   movzx {sym:e}, byte ptr [{op} - 1]",
            "   jmp 2b",
            // A copy that reads its own output, or that ends near the end of the room: one byte at a time.
            "71:",
            "   mov rcx, qword ptr [{ctx} + {op_end}]",
            "   sub rcx, {op}",
            "   cmp {len}, rcx",
            "   ja 91f",
            "   neg {p}",
            "   jz 72f",
            "75:",
            "   movzx {sym:e}, byte ptr [{op} + {p} - 1]",
            "   mov byte ptr [{op}], {sym:l}",
            "   inc {op}",
            "   dec {len}",
            "   jnz 75b",
            "   jmp 2b",
            // At distance one, the previous byte repeats: eight copies at a time, and a last store that ends at the
            // end of the match.
            "72:",
            "   movzx {bnd:e}, byte ptr [{op} - 1]",
            "   cmp {len}, 8",
            "   jb 74f",
            "   mov rcx, 0x0101010101010101",
            "   imul rcx, {bnd}",
            "   lea {sym}, [{op} + {len} - 8]",
            "73:",
            "   mov qword ptr [{op}], rcx",
            "   add {op}, 8",
            "   cmp {op}, {sym}",
            "   jb 73b",
            "   mov qword ptr [{sym}], rcx",
            "   lea {op}, [{sym} + 8]",
            "   mov {sym:e}, {bnd:e}",
            "   jmp 2b",
            "74:",
            "   mov byte ptr [{op}], {bnd:l}",
            "   inc {op}",
            "   dec {len}",
            "   jnz 74b",
            "   mov {sym:e}, {bnd:e}",
            "   jmp 2b",
            "90:",
            "   xor {len:e}, {len:e}",
            "91:",
            ip = inout(reg) ip,
            op = inout(reg) op,
            rng = inout(reg) range.range,
            code = inout(reg) range.code,
            state = inout(reg) s.state,
            len = out(reg) length,
            ctx = in(reg) &raw mut context,
            p = out(reg) _,
            bnd = out(reg) _,
            sym = inout(reg) usize::from(s.previous) => previous,
            base = out(reg) _,
            c0 = out(reg) _,
            c1 = out(reg) _,
            out("rcx") _,
            reps = const offset_of!(Context, reps),
            window = const offset_of!(Context, window),
            size = const offset_of!(Context, size),
            offset_base = const offset_of!(Context, offset_base),
            literal = const offset_of!(Context, literal),
            pb = const offset_of!(Context, pb),
            ip_end = const offset_of!(Context, ip_end),
            op_end = const offset_of!(Context, op_end),
            model = const offset_of!(Context, model),
            literals = const offset_of!(Context, literals),
            matched = const offset_of!(Context, matched),
            length = const offset_of!(Context, length),
            next = const offset_of!(Context, next),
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
            reversed = sym REVERSED,
            options(nostack),
        );
    }
    range.at = ip.addr() - data.addr();
    s.at = op.addr() - window.addr();
    s.reps = context.reps;
    s.previous = previous.to_le_bytes()[0];
    length
}
