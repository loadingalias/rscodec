extern crate std;

use std::{vec, vec::Vec};

use super::{LITERAL_CONTEXT_WORDS, LOOKAHEAD, Lzma, Model, STATES};

/// The generator of the test states: xorshift64*.
struct Generator(u64);

impl Generator {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, limit: usize) -> usize {
        let limit = u64::try_from(limit).expect("a size fits 64 bits");
        usize::try_from(self.next() % limit).expect("the remainder is below a size")
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }

    fn word(&mut self) -> u32 {
        let [a, b, c, d, ..] = self.next().to_le_bytes();
        u32::from_le_bytes([a, b, c, d])
    }

    /// A probability at one of its two limits, or between them.
    fn probability(&mut self) -> u16 {
        match self.below(4) {
            0 => 31,
            1 => 2017,
            _ => 31 + u16::try_from(self.below(1987)).expect("the value is below 1987"),
        }
    }
}

/// Each probability of the model, in one order.
fn probabilities(model: &mut Model) -> Vec<&mut u16> {
    let mut all = Vec::new();
    all.extend(model.is_match.as_flattened_mut());
    all.extend(&mut model.is_rep);
    all.extend(&mut model.is_rep0);
    all.extend(&mut model.is_rep1);
    all.extend(&mut model.is_rep2);
    all.extend(model.is_rep0_long.as_flattened_mut());
    all.extend(model.slot.as_flattened_mut());
    all.extend(&mut model.special);
    all.extend(&mut model.align);
    for length in [&mut model.length, &mut model.rep_length] {
        all.extend(&mut length.choice);
        all.extend(length.low.as_flattened_mut());
        all.extend(length.middle.as_flattened_mut());
        all.extend(&mut length.high);
    }
    all
}

fn values(model: &mut Model) -> Vec<u16> {
    probabilities(model)
        .into_iter()
        .map(|probability| *probability)
        .collect()
}

/// A decoder between two symbols, with its literal tables, its input, its output limit, and the end-of-chunk flag.
struct Case {
    lzma: Lzma,
    literals: Vec<u16>,
    data: Vec<u8>,
    end: usize,
    last: bool,
}

/// The same seed gives the same case. A `near` case keeps most new distances small, so that a short ring decodes many
/// symbols before a refusal.
fn case(seed: u64, size: usize, near: bool) -> Case {
    let mut g = Generator(seed);
    let mut lzma = Lzma::new();
    // One case in eight is LZMA1, whose literal context can have more bits than a kernel takes.
    lzma.lzma1 = g.below(8) == 0;
    let bits = if lzma.lzma1 { 8 } else { 4 };
    let lc = g.below(bits + 1);
    let lp = g.below((bits - lc).min(4) + 1);
    for probability in probabilities(&mut lzma.model) {
        *probability = g.probability();
    }
    if near {
        for tree in &mut lzma.model.slot {
            (tree[1], tree[2]) = (2017, 2000);
        }
    }
    lzma.lc = u32::try_from(lc).expect("a literal context has at most 8 bits");
    (lzma.lp, lzma.pb) = ((1 << lp) - 1, (1 << g.below(5)) - 1);
    (lzma.needs_dictionary, lzma.needs_properties) = (false, false);
    lzma.full = !near || g.below(2) == 1;
    lzma.at = g.below(size);
    lzma.position_base = g.below(16);
    lzma.state = g.below(STATES);
    // A ring that is not full refuses a distance at or past the position. One case in eight has such a distance.
    let limit = if lzma.full || g.below(8) == 0 {
        size
    } else {
        lzma.at.max(1)
    };
    lzma.reps = [g.below(limit), g.below(limit), g.below(limit), g.below(limit)];
    // A range coder keeps its range at or above 2^24 * 31 / 2048 between two symbols.
    lzma.range = 0x3e000 + g.word() % (u32::MAX - 0x3e000 + 1);
    // One case in four has a code at or past the range, as a corrupt stream gives.
    lzma.code = if g.below(4) == 0 {
        g.word()
    } else {
        g.word() % lzma.range
    };
    let end = lzma.at + 1 + g.below((size - lzma.at).min(70_000));
    let mut literals = vec![0; (1 << (lc + lp)) * LITERAL_CONTEXT_WORDS];
    for probability in &mut literals {
        *probability = g.probability();
    }
    let mut data = vec![0; LOOKAHEAD + g.below(3000)];
    for byte in &mut data {
        *byte = g.byte();
    }
    Case {
        lzma,
        literals,
        data,
        end,
        last: g.below(2) == 1,
    }
}

/// The contract of each kernel: the output, the error, and the state of the portable loop, for every input.
#[test]
fn a_kernel_gives_the_result_the_window_the_model_and_the_state_of_the_portable_loop() {
    // The short rings wrap and refuse often. The long ring accepts distances of 22 bits, which have 17 direct bits.
    for (size, cases, near) in [
        (257, 5000_u64, true),
        (4096, 5000, true),
        (4099, 5000, true),
        (1 << 22, 1000, false),
    ] {
        let ring = u64::try_from(size).expect("a size fits 64 bits");
        let mut fill = Generator(ring);
        let mut with_kernel: Vec<u8> = (0..size).map(|_| fill.byte()).collect();
        let mut reference = with_kernel.clone();
        let (mut accepted, mut refused, mut bytes) = (0, 0, 0);
        for n in 1..=cases {
            let seed = (n.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ ring) | 1;
            let (mut a, mut b) = (case(seed, size, near), case(seed, size, near));
            let start = a.lzma.at;
            let got = a.lzma.run(&a.data, a.last, &mut with_kernel, a.end, &mut a.literals);
            let expected = b.lzma.portable(&b.data, b.last, &mut reference, b.end, &mut b.literals);
            assert_eq!(got, expected, "ring {size}, case {n}: the result");
            assert!(with_kernel == reference, "ring {size}, case {n}: the window");
            assert!(
                values(&mut a.lzma.model) == values(&mut b.lzma.model),
                "ring {size}, case {n}: the model"
            );
            assert!(a.literals == b.literals, "ring {size}, case {n}: the literal tables");
            if got.is_ok() {
                let state = |l: &Lzma| (l.at, l.state, l.reps, l.range, l.code, l.pending, l.marked);
                assert_eq!(state(&a.lzma), state(&b.lzma), "ring {size}, case {n}: the saved state");
                accepted += 1;
                bytes += a.lzma.at - start;
            } else {
                refused += 1;
            }
        }
        // The cases must reach both ends of a run, and decode more than a few symbols.
        assert!(
            accepted > 0 && refused > 0 && bytes > 100_000,
            "ring {size}: {accepted} accepted, {refused} refused, {bytes} bytes"
        );
    }
}
