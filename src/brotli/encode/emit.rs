//! The data of a closed meta-block: each call writes the steps that its output has room for, and the next call goes
//! on from there. A step is the symbol of a command with its extra bits, one literal, or one distance.

use super::super::tables::{COPY, INSERT};
use super::bits::Bits;
use super::code::ALPHABET_MAX;
use super::meta::{Closed, View};
use super::parse::Command;
use super::split::utf8_context;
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
#[derive(Clone, Copy)]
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
        data: &[u8],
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
                for _ in 0..cmd.insert {
                    self.literal(view, data, base, w);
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
                    self.literal(view, data, base, w);
                    self.part = Part::Literals(done + 1);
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

    fn symbol(&mut self, view: &View<'_>, cmd: Command, w: &mut Bits<'_>) {
        let kind = self.switches[1].next(&view.command, w);
        put_code(w, view.command_codes[kind * ALPHABET_MAX + usize::from(cmd.symbol)]);
        let (insert_code, copy_code) = cmd.codes();
        let (insert_base, insert_bits) = INSERT[insert_code];
        let (copy_base, copy_bits) = COPY[copy_code];
        let extra = (u64::from(cmd.copy_code - copy_base) << insert_bits) | u64::from(cmd.insert - insert_base);
        w.put_wide(insert_bits + copy_bits, extra);
    }

    #[inline]
    fn literal(&mut self, view: &View<'_>, data: &[u8], base: usize, w: &mut Bits<'_>) {
        let literal = data[self.at - base];
        let kind = self.switches[0].next(&view.literal, w);
        let h = match view.map {
            None => kind,
            Some((map, contexts)) => kind * contexts + usize::from(map[utf8_context(self.p1, self.p2)]),
        };
        put_code(w, view.literal_codes[h * 256 + usize::from(literal)]);
        self.p2 = self.p1;
        self.p1 = literal;
        self.at += 1;
    }

    /// Writes the distance of a copy that has one, and moves past the copy.
    fn copy(&mut self, view: &View<'_>, data: &[u8], base: usize, closed: &Closed, cmd: Command, w: &mut Bits<'_>) {
        if cmd.copy == 0 {
            return;
        }
        self.at += cmd.copy as usize;
        self.p2 = data[self.at - 2 - base];
        self.p1 = data[self.at - 1 - base];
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
