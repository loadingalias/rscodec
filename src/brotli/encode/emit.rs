//! The data of a closed meta-block: each call writes the steps that its output has room for, and the next call goes
//! on from there. A step is the symbol of a command with its extra bits, one literal, or one distance.

use super::super::tables::{COMMANDS, LUT2};
use super::bits::Bits;
use super::code::ALPHABET_MAX;
use super::history::InputBytes;
use super::literal::{Mode, context};
use super::meta::{Closed, View};
use super::parse::Command;
use super::store::{Switches, put_code};

/// The most bytes that one step writes: a block switch of 54 bits, a symbol of 15 bits with 48 extra bits, and the
/// bits that wait for a whole word.
pub(super) const STEP: usize = 24;

/// The part of a command that comes next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Symbol,
    /// The literals written. After the last literal comes the copy.
    Literals(u32),
}

/// Where the data of a compressed meta-block is.
pub(super) struct Data {
    command: usize,
    part: Part,
    /// The stream position of the next literal or copy, and the two bytes before it.
    at: usize,
    p1: u8,
    p2: u8,
    switches: [Switches; 3],
}

impl Data {
    pub(super) const EMPTY: Self = Self {
        command: 0,
        part: Part::Symbol,
        at: 0,
        p1: 0,
        p2: 0,
        switches: [Switches::EMPTY; 3],
    };

    pub(super) fn new(closed: &Closed, p1: u8, p2: u8) -> Self {
        Self {
            command: 0,
            part: Part::Symbol,
            at: closed.start,
            p1,
            p2,
            switches: closed.switches,
        }
    }

    /// Writes the steps that `w` has room for. Gives whether the data is complete. `data` holds the stream from the
    /// position `base`.
    pub(super) fn emit(
        &mut self,
        view: &View<'_>,
        data: impl InputBytes,
        base: usize,
        closed: &Closed,
        w: &mut Bits<'_>,
    ) -> bool {
        while self.command < view.commands.len() {
            let cmd = Command::unpack(view.commands[self.command]);
            // With room for the whole command, no step checks the room.
            let whole = STEP * (cmd.insert as usize + 2);
            if self.part == Part::Symbol && w.room() >= whole {
                self.symbol(view, cmd, w);
                if cmd.insert > 0 {
                    self.literals(view, data, base, cmd.insert, w);
                }
                self.copy(view, data, base, closed, cmd, w);
                self.command += 1;
                continue;
            }
            if w.room() < STEP {
                return false;
            }
            match self.part {
                Part::Symbol => {
                    self.symbol(view, cmd, w);
                    self.part = Part::Literals(0);
                }
                Part::Literals(done) if done < cmd.insert => {
                    // Each literal takes at most a step, so the room holds this many.
                    #[expect(clippy::cast_possible_truncation, reason = "at most the literals of the command")]
                    let n = (w.room() / STEP).min((cmd.insert - done) as usize) as u32;
                    self.literals(view, data, base, n, w);
                    self.part = Part::Literals(done + n);
                }
                Part::Literals(_) => {
                    self.copy(view, data, base, closed, cmd, w);
                    self.command += 1;
                    self.part = Part::Symbol;
                }
            }
        }
        true
    }

    // Inlined with `copy`: one call for each command in place of three. The literal step stays out of line, because
    // its loop compiled worse inside `emit`, and `x-ray` took 24% to 28% more time on Graviton4.
    #[inline(always)]
    fn symbol(&mut self, view: &View<'_>, cmd: Command, w: &mut Bits<'_>) {
        let kind = self.switches[1].next(&view.command, w);
        put_code(w, view.command_codes[kind * ALPHABET_MAX + usize::from(cmd.symbol)]);
        let lengths = COMMANDS[usize::from(cmd.symbol)];
        let extra = (u64::from(cmd.copy_code - lengths.entry.copy_base()) << lengths.insert_bits)
            | u64::from(cmd.insert - u32::from(lengths.insert_base));
        w.put_wide(lengths.extra_bits(), extra);
    }

    /// Writes the next `n` literals, a block at a time, with the context mode chosen once for each block.
    fn literals(&mut self, view: &View<'_>, data: impl InputBytes, base: usize, n: u32, w: &mut Bits<'_>) {
        let mut left = n;
        while left > 0 {
            let (kind, k) = self.switches[0].span(&view.literal, w, left);
            left -= k;
            let at = self.at - base;
            let (mut p1, mut p2) = (self.p1, self.p2);
            for bytes in data.parts(at, k as usize) {
                match &view.map {
                    None => {
                        let codes = &view.literal_codes[kind * 256..kind * 256 + 256];
                        let (pairs, tail) = bytes.as_chunks::<2>();
                        for &[a, b] in pairs {
                            let a = codes[usize::from(a)];
                            let b = codes[usize::from(b)];
                            // Two literal codes use at most 30 bits and fit one write.
                            let bits = (a & 0xFFFF) | ((b & 0xFFFF) << (a >> 16));
                            w.put((a >> 16) + (b >> 16), u64::from(bits));
                        }
                        if let [b] = tail {
                            put_code(w, codes[usize::from(*b)]);
                        }
                        if let [.., x, y] = bytes {
                            (p2, p1) = (*x, *y);
                        } else if let [y] = bytes {
                            (p2, p1) = (p1, *y);
                        }
                    }
                    Some(map) => {
                        let first = kind * map.count;
                        let mut write = |mode, b: u8, p1: u8, p2: u8| {
                            let h = first + usize::from(map.codes[context(mode, p1, p2)]);
                            put_code(w, view.literal_codes[h * 256 + usize::from(b)]);
                        };
                        match map.mode {
                            Mode::Utf8 => {
                                for &b in bytes {
                                    write(Mode::Utf8, b, p1, p2);
                                    (p2, p1) = (p1, b);
                                }
                            }
                            Mode::Signed => {
                                // The signed context of the next literal is the class of this one above the class of
                                // the one before, so a literal takes one lookup of its class.
                                let rows = view.literal_codes[first * 256..].as_chunks::<256>().0;
                                let mut c =
                                    (usize::from(LUT2[usize::from(p1)]) << 3) | usize::from(LUT2[usize::from(p2)]);
                                let mut next = bytes.iter();
                                w.put_codes(bytes.len(), || {
                                    let b = usize::from(*next.next().expect("a literal for each code"));
                                    let code = rows[usize::from(map.codes[c & 63])][b];
                                    c = (usize::from(LUT2[b]) << 3) | (c >> 3);
                                    code
                                });
                                if let [.., x, y] = bytes {
                                    (p2, p1) = (*x, *y);
                                } else if let [y] = bytes {
                                    (p2, p1) = (p1, *y);
                                }
                            }
                        }
                    }
                }
            }
            (self.p1, self.p2) = (p1, p2);
            self.at += k as usize;
        }
    }

    /// Writes the distance of a copy that has one, and moves past the copy.
    #[inline(always)]
    fn copy(
        &mut self,
        view: &View<'_>,
        data: impl InputBytes,
        base: usize,
        closed: &Closed,
        cmd: Command,
        w: &mut Bits<'_>,
    ) {
        if cmd.copy == 0 {
            return;
        }
        self.at += cmd.copy as usize;
        self.p2 = data.byte(self.at - 2 - base);
        self.p1 = data.byte(self.at - 1 - base);
        if cmd.symbol >= 128 {
            let kind = self.switches[2].next(&view.distance, w);
            let (symbol, bits, extra) = closed.params.symbol(cmd.code);
            put_code(
                w,
                view.distance_codes[kind * view.distance_stride + usize::from(symbol)],
            );
            w.put(bits, u64::from(extra));
        }
    }
}
