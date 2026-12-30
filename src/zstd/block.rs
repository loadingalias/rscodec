use super::entropy::{Codes, Fse, Huffman, Reverse, Streams, choose_pairs};

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
#[path = "block/aarch64.rs"]
mod kernel;
#[cfg(target_arch = "x86_64")]
#[path = "block/x86_64.rs"]
mod kernel;
use super::{ErrorKind, Work, byte, le, padded, take};

#[cfg(target_has_atomic = "64")]
pub(super) mod stage;

type Result<T> = core::result::Result<T, ErrorKind>;

/// The predefined distributions of RFC 8878, section 3.1.1.3.2.2.
pub(super) const LL_COUNTS: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1,
];
pub(super) const ML_COUNTS: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
pub(super) const OF_COUNTS: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];
const LL: Fse<64> = Fse::predefined(&LL_COUNTS, &LL_CODES);
const ML: Fse<64> = Fse::predefined(&ML_COUNTS, &ML_CODES);
const OF: Fse<32> = Fse::predefined(&OF_COUNTS, &OF_CODES);

/// Room after a sequence for the fixed-width copies, which can write past its end.
pub(super) const WILD: usize = 32;

/// The longest run of raw literals that moves to the scratch to get room for the fixed-width copies. A longer run
/// costs more to copy than the exact path of its last sequences.
const RAW_MOVE_MAX: usize = 1024;

/// zefiro's choice: when at least 32 of 256 offset cells have codes 2 to 4, distances 1 to 28 come often enough that a
/// branch on the distance mispredicts, and matches copy their first 16 bytes on one path.
const SHORT_SHARE: usize = 32;

#[derive(Debug)]
pub(super) struct Tables {
    huff: Huffman,
    ll: Fse<512>,
    ml: Fse<512>,
    of: Fse<256>,
    repeats: [usize; 3],
    /// The offset table gives distances below 29 often enough that matches copy on one straight path.
    straight: bool,
}

/// The count of the sequences of a compressed block and the byte of their table modes, after its literals. A block
/// with no sequence ends after its count. A block holds at most a third of its maximum as sequences, and the two low
/// bits of the modes are reserved. One call and stage 1 of the stages read each block with these rules.
pub(super) fn sequence_header(input: &mut &[u8], maximum: usize) -> Result<Option<(usize, u8)>> {
    let count = match byte(input)? {
        0 => 0,
        v @ 1..128 => usize::from(v),
        255 => usize::from(u16::from_le_bytes(padded(take(input, 2)?))) + 0x7f00,
        v => (usize::from(v - 128) << 8) + usize::from(byte(input)?),
    };
    if count == 0 {
        return if input.is_empty() {
            Ok(None)
        } else {
            Err(ErrorKind::Data)
        };
    }
    if count > maximum / 3 {
        return Err(ErrorKind::Data);
    }
    let mode = byte(input)?;
    if mode & 3 != 0 {
        return Err(ErrorKind::Data);
    }
    Ok(Some((count, mode)))
}

/// The last three distances that a dictionary has after its tables. The content after them holds each one.
pub(super) fn dictionary_offsets(input: &mut &[u8]) -> Result<[usize; 3]> {
    let mut offsets = [0; 3];
    for (offset, field) in offsets.iter_mut().zip(take(input, 12)?.as_chunks::<4>().0) {
        *offset = u32::from_le_bytes(*field) as usize;
        if *offset == 0 || *offset > input.len() {
            return Err(ErrorKind::Data);
        }
    }
    Ok(offsets)
}

impl Tables {
    pub(super) const EMPTY: Self = Self {
        huff: Huffman::EMPTY,
        ll: Fse::EMPTY,
        ml: Fse::EMPTY,
        of: Fse::EMPTY,
        repeats: [1, 4, 8],
        straight: false,
    };

    pub(super) fn reset(&mut self) {
        self.huff.reset();
        self.ll.log = u8::MAX;
        self.ml.log = u8::MAX;
        self.of.log = u8::MAX;
        self.repeats = [1, 4, 8];
    }

    pub(super) fn dictionary<'a>(&mut self, mut input: &'a [u8], work: &mut Work) -> Result<&'a [u8]> {
        self.huff.load(&mut input, work, false)?;
        self.of.load(&mut input, &OF_CODES, work)?;
        self.straight = self.of.short_share() >= SHORT_SHARE;
        self.ml.load(&mut input, &ML_CODES, work)?;
        self.ll.load(&mut input, &LL_CODES, work)?;
        self.repeats = dictionary_offsets(&mut input)?;
        Ok(input)
    }

    /// One block.
    pub(super) fn decode<'a>(
        &mut self,
        mut input: &'a [u8],
        scratch: &'a mut [u8],
        out: &mut Output<'_>,
        work: &mut Work,
    ) -> Result<()> {
        let block = input;
        let mut literals = self.literals(&mut input, scratch, out.maximum, work)?;
        if let Some((count, mode)) = sequence_header(&mut input, out.maximum)? {
            self.ll.select(mode >> 6, &mut input, &LL, &LL_CODES, work)?;
            self.of.select((mode >> 4) & 3, &mut input, &OF, &OF_CODES, work)?;
            if (mode >> 4) & 3 != 3 {
                self.straight = self.of.short_share() >= SHORT_SHARE;
            }
            self.ml.select((mode >> 2) & 3, &mut input, &ML, &ML_CODES, work)?;
            // The stream ends the block, and a kernel can read the block bytes before it.
            let stream = (block, block.len() - input.len());
            if self.straight {
                self.sequences::<true>(stream, count, &mut literals, out, work)?;
            } else {
                self.sequences::<false>(stream, count, &mut literals, out, work)?;
            }
        }
        let end = out.end(literals.len(), work)?;
        literals.copy(out.buf.range_mut(out.pos..end))?;
        out.pos = end;
        Ok(())
    }

    /// Decode and run each sequence. A sequence away from every limit takes fixed-width copies.
    /// Any other sequence takes the exact path, which charges work and finds the error of each limit.
    fn sequences<const STRAIGHT: bool>(
        &mut self,
        (block, start): (&[u8], usize),
        count: usize,
        literals: &mut Literals<'_>,
        out: &mut Output<'_>,
        work: &mut Work,
    ) -> Result<()> {
        let mut bits = Reverse::new(&block[start..])?;
        let mut ls = bits.read(self.ll.log) as usize;
        let mut os = bits.read(self.of.log) as usize;
        let mut ms = bits.read(self.ml.log) as usize;
        bits.reload();
        let window = usize::try_from(out.window).unwrap_or(usize::MAX);
        let mut repeats = self.repeats;
        // A fixed-width path reads up to `WILD` bytes past its literals, and a run has no bytes for it. A sequence
        // takes that path only when `WILD` bytes of this slice follow its literals, so its literals end in the section.
        let (lits, mut at) = match *literals {
            Literals::Bytes { src, at, end } => (&src[..(end + WILD).min(src.len())], at),
            Literals::Run { .. } => (&[][..], 0),
        };
        let mut fast = Fast::new(out, work);
        let mut left = count;
        // Decode one sequence and advance the states, except after the last.
        macro_rules! decode {
            () => {{
                left -= 1;
                let ll = self.ll.cell(ls);
                let of = self.of.cell(os);
                let ml = self.ml.cell(ms);
                // Each base leaves room for its extra bits below 2^32.
                let value = of.base().wrapping_add(bits.read(of.extra()));
                let length = ml.base().wrapping_add(bits.read(ml.extra()));
                // After a reload, the fields and three states of a sequence fit 57 bits unless the extra bits
                // exceed 31.
                if u32::from(of.extra()) + u32::from(ml.extra()) + u32::from(ll.extra()) > 31 {
                    bits.reload();
                }
                let n = ll.base().wrapping_add(bits.read(ll.extra()));
                if left != 0 {
                    ls = ll.state(&mut bits);
                    ms = ml.state(&mut bits);
                    os = of.state(&mut bits);
                    bits.reload();
                }
                if bits.overflow() {
                    return Err(ErrorKind::Data);
                }
                (n, length, repeat(&mut repeats, value as usize, n as usize)?)
            }};
        }
        // The fixed-width path, while the output and the literals have its room. Each end of that room is final for
        // the block.
        while left != 0 {
            let Some(mut cursor) = wild::Cursor::new(&mut out.buf, fast.end, out.pos, lits, at) else {
                break;
            };
            let mut pending = None;
            #[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
            {
                let mut states = [ls, ms, os];
                let exit = kernel::sequences::<STRAIGHT>(
                    &mut cursor,
                    (&mut bits, block, start),
                    self,
                    &mut states,
                    &mut repeats,
                    &mut left,
                    window,
                );
                [ls, ms, os] = states;
                match exit {
                    Exit::Near => {}
                    Exit::Pending(sequence) => pending = Some(sequence),
                    Exit::Corrupt => return Err(ErrorKind::Data),
                }
            }
            if pending.is_none() {
                while left != 0 {
                    let (n, length, distance) = decode!();
                    if distance > window || !cursor.sequence::<STRAIGHT>(n, distance, length) {
                        pending = Some([n as usize, length as usize, distance]);
                        break;
                    }
                }
            }
            (out.pos, at) = cursor.positions();
            if let Some(sequence) = pending {
                (at, fast) = exact(literals, out, work, fast, at, sequence)?;
            }
        }
        literals.seek(at);
        fast.charge(out.pos, work)?;
        // The last sequences of the block, each with a check of each limit and with copies of its exact length.
        while left != 0 {
            let (n, length, distance) = decode!();
            let end = out.end(n as usize + length as usize, work)?;
            let after_literals = end - length as usize;
            literals.copy(out.buf.range_mut(out.pos..after_literals))?;
            out.pos = after_literals;
            out.copy(distance, end)?;
        }
        self.repeats = repeats;
        if bits.finished() { Ok(()) } else { Err(ErrorKind::Data) }
    }

    /// The literals of a block. Inside its caller the fields stay in registers, as those of a header do.
    #[inline(always)]
    fn literals<'a>(
        &mut self,
        input: &mut &'a [u8],
        scratch: &'a mut [u8],
        maximum: usize,
        work: &mut Work,
    ) -> Result<Literals<'a>> {
        let first = *input.first().ok_or(ErrorKind::Data)?;
        let kind = first & 3;
        let format = (first >> 2) & 3;
        let compressed = kind >= 2;
        let (bytes, shift, width) = if compressed {
            let n = usize::from(format.saturating_sub(1));
            (3 + n, 4, 10 + 4 * n)
        } else if format & 1 == 0 {
            (1, 3, 5)
        } else {
            let bytes = 2 + usize::from(format == 3);
            (bytes, 4, bytes * 8 - 4)
        };
        let fields = le(input, bytes).ok_or(ErrorKind::Data)? >> shift;
        *input = &input[bytes..];
        let n = usize::try_from(fields & ((1 << width) - 1)).map_err(|_| ErrorKind::Data)?;
        if n > maximum {
            return Err(ErrorKind::Data);
        }
        match kind {
            0 => {
                let src = *input;
                let raw = take(input, n)?;
                // A short block ends less than `WILD` bytes after its raw literals, so its last sequences have no
                // room to read. The scratch gives that room.
                if input.len() < WILD
                    && n <= RAW_MOVE_MAX
                    && let Some(room) = scratch.get_mut(..n + WILD)
                {
                    room[..n].copy_from_slice(raw);
                    let src: &'a [u8] = scratch;
                    return Ok(Literals::Bytes { src, at: 0, end: n });
                }
                return Ok(Literals::Bytes { src, at: 0, end: n });
            }
            1 => {
                return Ok(Literals::Run {
                    value: byte(input)?,
                    left: n,
                });
            }
            _ => {}
        }
        let dst = scratch.get_mut(..n).ok_or(ErrorKind::Workspace { required: n })?;
        work.charge(n)?;
        let section = take(input, usize::try_from(fields >> width).map_err(|_| ErrorKind::Data)?)?;
        let mut streams = section;
        if kind == 2 {
            // Four streams can take the two-symbol table. The choice uses the compressed size with the tree.
            let double = format != 0 && choose_pairs(n, streams.len());
            self.huff.load(&mut streams, work, double)?;
        }
        if format == 0 {
            self.huff.decode1(section, section.len() - streams.len(), dst)?;
        } else {
            let jumps = take(&mut streams, 6)?.as_chunks::<2>().0;
            // Each stream follows the one before it, and the last ends the section.
            let mut bounds = [section.len() - streams.len(); 5];
            for k in 0..3 {
                bounds[k + 1] = bounds[k] + usize::from(u16::from_le_bytes(jumps[k]));
            }
            bounds[4] = section.len();
            if bounds[3] > bounds[4] {
                return Err(ErrorKind::Data);
            }
            let width = n.div_ceil(4);
            let mut tail = &mut *dst;
            let mut part = || tail.split_off_mut(..width).ok_or(ErrorKind::Data);
            let [a, b, c] = [part()?, part()?, part()?];
            self.huff.decode4(&Streams { section, bounds }, [a, b, c, tail])?;
        }
        // The bytes after the literals give the fixed-width copies room to read.
        let src: &'a [u8] = scratch;
        Ok(Literals::Bytes { src, at: 0, end: n })
    }
}

/// Where a sequence kernel reads its stream in the block: the address of the stream start, the lowest word address
/// that a sequence may start at, and the word that the reader gives, with the bits read from it.
/// A sequence steps back at most 16 bytes, so it starts 16 bytes or more above the block start. When the block has
/// 24 bytes before the stream, a sequence can start up to 8 bytes below the stream start, and the kernel runs to the
/// first bit. A word more than 8 bytes below the start is past that bit.
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
struct Seat {
    origin: *const u8,
    floor: *const u8,
    ip: *const u8,
    used: u32,
}

#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
impl Seat {
    /// Gives `None` unless the word lies at the floor or above it, with its eight bytes inside the block.
    fn new(bits: &Reverse<'_>, block: &[u8], start: usize) -> Option<Self> {
        let (at, used) = bits.spot();
        let floor = start.saturating_sub(8).max(16);
        let ip = start.checked_add_signed(at)?;
        let fits = ip >= floor && ip.checked_add(8)? <= block.len();
        fits.then(|| Self {
            origin: block.as_ptr().wrapping_add(start),
            floor: block.as_ptr().wrapping_add(floor),
            ip: block.as_ptr().wrapping_add(ip),
            used,
        })
    }

    /// The offset of a word from the stream start.
    fn offset(&self, ip: *const u8) -> isize {
        ip.addr().cast_signed() - self.origin.addr().cast_signed()
    }
}

/// How a sequence kernel ends: the portable loop continues, a decoded sequence needs the exact path, or the stream
/// or a repeat offset is invalid.
#[cfg(any(all(target_arch = "aarch64", target_endian = "little"), target_arch = "x86_64"))]
enum Exit {
    Near,
    Pending([usize; 3]),
    Corrupt,
}

/// Run one sequence with a check of each limit, outside the loop so that the loop keeps its values in registers.
/// Returns the next literal position and the new fixed-width bounds.
#[cold]
#[inline(never)]
fn exact(
    literals: &mut Literals<'_>,
    out: &mut Output<'_>,
    work: &mut Work,
    mut fast: Fast,
    at: usize,
    [n, length, distance]: [usize; 3],
) -> Result<(usize, Fast)> {
    literals.seek(at);
    fast.charge(out.pos, work)?;
    let end = out.end(n + length, work)?;
    let after_literals = end - length;
    literals.copy(out.buf.range_mut(out.pos..after_literals))?;
    out.pos = after_literals;
    out.copy(distance, end)?;
    Ok((literals.position().unwrap_or(at), Fast::new(out, work)))
}

/// The match distance of an offset value, with the repeat offsets of RFC 8878, section 3.1.1.5.
#[inline(always)]
fn repeat(repeats: &mut [usize; 3], value: usize, literals: usize) -> Result<usize> {
    let [a, b, c] = *repeats;
    let (distance, older) = if value > 3 {
        (value - 3, b)
    } else {
        match value - 1 + usize::from(literals == 0) {
            0 => return Ok(a),
            1 => (b, c),
            2 => (c, b),
            _ if a > 1 => (a - 1, b),
            _ => return Err(ErrorKind::Data),
        }
    };
    *repeats = [distance, a, older];
    Ok(distance)
}

/// The end that a sequence on the fixed-width path cannot pass, and the output that its work has not charged.
struct Fast {
    end: usize,
    base: usize,
}

impl Fast {
    /// The block maximum, the declared size, the output limit, the work budget, and the copy room.
    fn new(out: &Output<'_>, work: &Work) -> Self {
        let end = (out.start.saturating_add(out.maximum))
            .min(out.limit)
            .min(out.buf.len().saturating_sub(WILD))
            .min(usize::try_from(out.declared).unwrap_or(usize::MAX))
            .min(out.pos.saturating_add(usize::try_from(work.0).unwrap_or(usize::MAX)));
        Self { end, base: out.pos }
    }

    /// Charge the output of the fixed-width path. Its end keeps the charge within the budget.
    fn charge(&mut self, pos: usize, work: &mut Work) -> Result<()> {
        work.charge(pos - self.base)?;
        self.base = pos;
        Ok(())
    }
}

/// Fixed-width copies of the sequence loop. A sequence checks its bounds once, then copies in steps without checks.
#[expect(
    unsafe_code,
    reason = "each copy checks that its last step stays inside its slices before the first step"
)]
mod wild {
    use super::{Room, WILD};
    use core::marker::PhantomData;
    use core::ptr;

    /// The output and literal positions of the fixed-width path. `new` checks the room once, so a sequence checks
    /// only its own end, its literals, and its distance.
    pub(super) struct Cursor<'a> {
        pub(super) base: *mut u8,
        pub(super) op: usize,
        pub(super) limit: usize,
        pub(super) lits: *const u8,
        pub(super) at: usize,
        pub(super) lits_len: usize,
        _borrows: PhantomData<(&'a mut [u8], &'a [u8])>,
    }

    impl<'a> Cursor<'a> {
        /// Gives `None` unless `op <= limit`, `buf` has `WILD` bytes after `limit`, and `lits` has `WILD` bytes after
        /// `at`. Without those bytes no sequence can take this path.
        pub(super) fn new(buf: &'a mut Room<'_>, limit: usize, op: usize, lits: &'a [u8], at: usize) -> Option<Self> {
            let fits = op <= limit
                && buf.len().checked_sub(limit).is_some_and(|room| room >= WILD)
                && lits.len().checked_sub(at).is_some_and(|room| room >= WILD);
            fits.then_some(Self {
                base: buf.as_mut_ptr(),
                op,
                limit,
                lits: lits.as_ptr(),
                at,
                lits_len: lits.len(),
                _borrows: PhantomData,
            })
        }

        /// The next output position and literal position.
        pub(super) fn positions(&self) -> (usize, usize) {
            (self.op, self.at)
        }

        /// Copy `n` literals, then a match of `length` bytes from `distance` back. Returns false and copies nothing
        /// unless the sequence ends by `limit`, `WILD` bytes follow its literals, and the match starts in the output.
        /// The copies can change the `WILD` bytes after the sequence.
        #[inline(always)]
        pub(super) fn sequence<const STRAIGHT: bool>(&mut self, n: u32, distance: usize, length: u32) -> bool {
            // `op <= limit` and `at <= lits_len` are slice positions below 2^63, so sums with a u32 do not wrap.
            let (n, length) = (n as usize, length as usize);
            let start = self.op.wrapping_add(n);
            let end = start.wrapping_add(length);
            if end > self.limit || self.at.wrapping_add(n + WILD) > self.lits_len || distance.wrapping_sub(1) >= start {
                return false;
            }
            // SAFETY: `new` checked `limit + WILD <= buf.len()`, and `end <= limit`. The literal steps read
            // `lits[at..at + n + 15]`, inside `at + n + WILD <= lits_len`, and write `buf[op..op + n + 15]`. The two
            // slices do not overlap. `1 <= distance <= op + n`, so the match reads only `buf[op + n - distance..]`.
            // Its steps write at most `max(length + 15, 32)` bytes from `op + n`, inside the `WILD` room because
            // `length >= 3`, and each step reads bytes before its write.
            unsafe {
                let mut from = self.lits.add(self.at);
                let mut to = self.base.add(self.op);
                let stop = to.add(n);
                loop {
                    ptr::copy_nonoverlapping(from, to, 16);
                    from = from.add(16);
                    to = to.add(16);
                    if to >= stop {
                        break;
                    }
                }
                let to = self.base.add(start);
                if STRAIGHT {
                    straight(to.sub(distance), to, distance, length);
                } else if distance >= 32 {
                    // Most matches are at most 32 bytes: two copies on one path, then the rest.
                    ptr::copy_nonoverlapping(to.sub(distance), to, 16);
                    ptr::copy_nonoverlapping(to.sub(distance).add(16), to.add(16), 16);
                    if length > 32 {
                        far(to.sub(distance).add(32), to.add(32), length - 32);
                    }
                } else if distance >= 16 {
                    far(to.sub(distance), to, length);
                } else {
                    near(to.sub(distance), to, distance, length);
                }
            }
            self.op = end;
            self.at = self.at.wrapping_add(n);
            true
        }
    }

    /// A distance of at least 16: each 16-byte step reads output that is already written.
    ///
    /// # Safety
    ///
    /// `to - from >= 16`, and both ranges of `length + 15` bytes are inside one allocation.
    #[inline(always)]
    unsafe fn far(mut from: *const u8, mut to: *mut u8, length: usize) {
        // SAFETY: the caller's bounds. A step of 16 bytes does not overlap a source 16 bytes back.
        unsafe {
            let stop = to.add(length);
            loop {
                ptr::copy_nonoverlapping(from, to, 16);
                from = from.add(16);
                to = to.add(16);
                if to >= stop {
                    break;
                }
            }
        }
    }

    /// Any distance: the first 16 bytes take one path, the 8-byte spread of `near` with distances from 8 on in the row
    /// of a plain copy. Only a longer match branches on the distance.
    ///
    /// # Safety
    ///
    /// `to - from == distance` with `distance >= 1`, and `length + 15` bytes from `to` are inside the allocation.
    #[inline(always)]
    unsafe fn straight(mut from: *const u8, mut to: *mut u8, distance: usize, length: usize) {
        const ADD: [usize; 9] = [0, 1, 2, 1, 4, 4, 4, 4, 4];
        const SUB: [usize; 9] = [8, 8, 8, 7, 8, 9, 10, 11, 4];
        let row = distance.min(8);
        // SAFETY: the caller's bounds, and those of `near`. After the spread the source is at least 8 bytes back.
        unsafe {
            let stop = to.add(length);
            for k in 0..4 {
                *to.add(k) = *from.add(k);
            }
            from = from.add(ADD[row]);
            ptr::copy_nonoverlapping(from, to.add(4), 4);
            from = from.add(8).sub(SUB[row]);
            ptr::copy_nonoverlapping(from, to.add(8), 8);
            from = from.add(8);
            to = to.add(16);
            if to < stop {
                if distance >= 16 {
                    far(from, to, stop.offset_from_unsigned(to));
                } else {
                    while to < stop {
                        ptr::copy_nonoverlapping(from, to, 8);
                        from = from.add(8);
                        to = to.add(8);
                    }
                }
            }
        }
    }

    /// A distance below 16 in 8-byte steps. A distance below 8 first spreads its pattern to a distance of at least 8
    /// that is a multiple of it, as libzstd's `ZSTD_overlapCopy8` does.
    ///
    /// # Safety
    ///
    /// `to - from == distance` with `1 <= distance < 16`, and `length + 15` bytes from `to` are inside the allocation.
    #[inline(always)]
    unsafe fn near(mut from: *const u8, mut to: *mut u8, distance: usize, length: usize) {
        const ADD: [usize; 8] = [0, 1, 2, 1, 4, 4, 4, 4];
        const SUB: [usize; 8] = [8, 8, 8, 7, 8, 9, 10, 11];
        // SAFETY: the caller's bounds. Each byte copy reads a byte before it. After the spread, the source is at
        // least 8 bytes back and at most `distance` bytes back plus 8, so each 8-byte step reads written bytes.
        unsafe {
            let stop = to.add(length);
            if distance < 8 {
                for k in 0..4 {
                    *to.add(k) = *from.add(k);
                }
                from = from.add(ADD[distance]);
                ptr::copy_nonoverlapping(from, to.add(4), 4);
                from = from.add(8).sub(SUB[distance]);
            } else {
                ptr::copy_nonoverlapping(from, to, 8);
                from = from.add(8);
            }
            to = to.add(8);
            while to < stop {
                ptr::copy_nonoverlapping(from, to, 8);
                from = from.add(8);
                to = to.add(8);
            }
        }
    }
}

enum Literals<'a> {
    /// The literals are `src[at..end]`.
    Bytes {
        src: &'a [u8],
        at: usize,
        end: usize,
    },
    Run {
        value: u8,
        left: usize,
    },
}

impl Literals<'_> {
    /// The position of the next literal in `src`.
    fn position(&self) -> Option<usize> {
        match self {
            Self::Bytes { at, .. } => Some(*at),
            Self::Run { .. } => None,
        }
    }

    fn seek(&mut self, position: usize) {
        if let Self::Bytes { at, .. } = self {
            *at = position;
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Bytes { at, end, .. } => end - at,
            Self::Run { left, .. } => *left,
        }
    }

    fn copy(&mut self, dst: &mut [u8]) -> Result<()> {
        if dst.is_empty() {
            return Ok(());
        }
        match self {
            Self::Bytes { src, at, end } => {
                let next = at
                    .checked_add(dst.len())
                    .filter(|&next| next <= *end)
                    .ok_or(ErrorKind::Data)?;
                copy_bytes(&src[*at..next], dst);
                *at = next;
            }
            Self::Run { value, left } => {
                *left = left.checked_sub(dst.len()).ok_or(ErrorKind::Data)?;
                dst.fill(*value);
            }
        }
        Ok(())
    }
}

// Each code follows the preceding range in RFC 8878, Tables 16 and 17.
pub(super) const LL_CODES: Codes = Codes::new(&lengths::<36>(
    0,
    &[1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
));
pub(super) const ML_CODES: Codes = Codes::new(&lengths::<53>(
    3,
    &[1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
));
/// Offset code `c` reads `c` extra bits above 2^c, the offset value of RFC 8878, section 3.1.1.3.2.1.1.
pub(super) const OF_CODES: Codes = Codes::new(&{
    let mut codes = [(0, 0); 32];
    let mut c = 0u8;
    while (c as usize) < codes.len() {
        codes[c as usize] = (1 << c, c);
        c += 1;
    }
    codes
});

const fn lengths<const N: usize>(mut base: u32, extra: &[u8]) -> [(u32, u8); N] {
    let mut table = [(0, 0); N];
    let first = N - extra.len();
    let mut i = 0;
    while i < N {
        let n = if i < first { 0 } else { extra[i - first] };
        table[i] = (base, n);
        base += 1 << n;
        i += 1;
    }
    table
}

/// The output of a decoder as an address and a length. A slice gives each use the whole output, and then no other
/// thread can read the part that stage 3 of a frame has left. Each method gives a slice of the bytes that it names.
#[expect(
    unsafe_code,
    reason = "each slice lies inside the output, and a slice for a write starts at the floor or after it"
)]
mod room {
    use core::marker::PhantomData;
    use core::ops::Range;
    use core::ptr::NonNull;
    use core::slice;

    pub(in super::super) struct Room<'a> {
        root: NonNull<u8>,
        len: usize,
        /// The first byte that this value can write. A `stage::Check` reads the bytes before it on another thread.
        floor: usize,
        output: PhantomData<&'a mut [u8]>,
    }

    // SAFETY: a room is a mutable slice with a floor.
    unsafe impl Send for Room<'_> {}
    // SAFETY: as above.
    unsafe impl Sync for Room<'_> {}

    impl<'a> Room<'a> {
        pub(in super::super) fn new(output: &'a mut [u8]) -> Self {
            Self {
                len: output.len(),
                root: NonNull::from_mut(output).cast(),
                floor: 0,
                output: PhantomData,
            }
        }

        pub(in super::super) const fn len(&self) -> usize {
            self.len
        }

        /// The address and the length of the output, for a reader of the bytes before the floor.
        pub(in super::super) const fn parts(&self) -> (NonNull<u8>, usize) {
            (self.root, self.len)
        }

        /// The address of the output, for a kernel that writes no byte before the floor.
        pub(in super::super) const fn as_mut_ptr(&mut self) -> *mut u8 {
            self.root.as_ptr()
        }

        /// Raises the floor: this value writes no byte before `floor` from now on.
        pub(in super::super) fn keep(&mut self, floor: usize) {
            self.floor = self.floor.max(floor.min(self.len));
        }

        /// The length of a range that lies inside the output.
        fn inside(&self, range: &Range<usize>) -> usize {
            assert!(range.end <= self.len);
            range
                .end
                .checked_sub(range.start)
                .expect("a range has its start before its end")
        }

        /// The bytes of `range`, to read.
        pub(in super::super) fn range(&self, range: Range<usize>) -> &[u8] {
            let len = self.inside(&range);
            // SAFETY: the range lies inside the output. A reader on another thread also only reads.
            unsafe { slice::from_raw_parts(self.root.as_ptr().add(range.start), len) }
        }

        /// The bytes of `range`, to write.
        pub(in super::super) fn range_mut(&mut self, range: Range<usize>) -> &mut [u8] {
            let len = self.inside(&range);
            assert!(self.floor <= range.start);
            // SAFETY: the range lies inside the output, at the floor or after it, where only this value has access.
            unsafe { slice::from_raw_parts_mut(self.root.as_ptr().add(range.start), len) }
        }

        /// The bytes before `mid`, to read, and the bytes from `mid` on, to write.
        pub(in super::super) fn split_at(&mut self, mid: usize) -> (&[u8], &mut [u8]) {
            assert!(self.floor <= mid && mid <= self.len);
            // SAFETY: the two ranges lie inside the output and do not overlap. The second starts at the floor or
            // after it, where only this value has access. A reader on another thread also only reads the first.
            unsafe {
                (
                    slice::from_raw_parts(self.root.as_ptr(), mid),
                    slice::from_raw_parts_mut(self.root.as_ptr().add(mid), self.len - mid),
                )
            }
        }

        /// Copies the bytes of `from` to `to`, as `<[u8]>::copy_within` does.
        pub(in super::super) fn copy_within(&mut self, from: Range<usize>, to: usize) {
            let len = self.inside(&from);
            assert!(self.floor <= to);
            assert!(to <= self.len - len);
            // SAFETY: both ranges lie inside the output, and the copy writes at the floor or after it.
            unsafe {
                self.root
                    .as_ptr()
                    .add(from.start)
                    .copy_to(self.root.as_ptr().add(to), len);
            }
        }

        /// The whole output again.
        ///
        /// # Safety
        ///
        /// No other thread reads the output from now on.
        pub(in super::super) unsafe fn into_slice(self) -> &'a mut [u8] {
            // SAFETY: `new` took this slice, and the caller holds that no reader is left.
            unsafe { slice::from_raw_parts_mut(self.root.as_ptr(), self.len) }
        }
    }
}
pub(super) use room::Room;

pub(super) struct Output<'a> {
    pub(super) buf: Room<'a>,
    pub(super) limit: usize,
    // Frame output before buffer index zero. A one-call destination always starts at zero.
    pub(super) prior: u64,
    pub(super) ring: usize,
    pub(super) pos: usize,
    pub(super) start: usize,
    pub(super) maximum: usize,
    pub(super) declared: u64,
    pub(super) window: u64,
    pub(super) dictionary: &'a [u8],
}

impl Output<'_> {
    fn end(&self, n: usize, work: &mut Work) -> Result<usize> {
        let end = self.pos.checked_add(n).ok_or(ErrorKind::Output)?;
        if end - self.start > self.maximum {
            return Err(ErrorKind::Data);
        }
        if end as u64 > self.declared {
            return Err(ErrorKind::ContentSize);
        }
        if end > self.limit {
            return Err(ErrorKind::Output);
        }
        work.charge(n)?;
        Ok(end)
    }

    pub(super) fn put(&mut self, bytes: &[u8], work: &mut Work) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let end = self.end(bytes.len(), work)?;
        copy_bytes(bytes, self.buf.range_mut(self.pos..end));
        self.pos = end;
        Ok(())
    }

    pub(super) fn fill(&mut self, value: u8, n: usize, work: &mut Work) -> Result<()> {
        let end = self.end(n, work)?;
        self.buf.range_mut(self.pos..end).fill(value);
        self.pos = end;
        Ok(())
    }

    fn copy(&mut self, distance: usize, end: usize) -> Result<()> {
        if distance > self.pos {
            let absolute = self.prior + self.pos as u64;
            if distance as u64 > absolute {
                let back = distance - usize::try_from(absolute).map_err(|_| ErrorKind::Data)?;
                if absolute > self.window || back > self.dictionary.len() {
                    return Err(ErrorKind::Data);
                }
                let from = self.dictionary.len() - back;
                let count = (end - self.pos).min(back);
                self.buf
                    .range_mut(self.pos..self.pos + count)
                    .copy_from_slice(&self.dictionary[from..from + count]);
                self.pos += count;
            } else if distance as u64 > self.window {
                return Err(ErrorKind::Data);
            }
            if self.pos < end && distance > self.pos {
                let back = distance - self.pos;
                let from = self.ring.checked_sub(back).ok_or(ErrorKind::Data)?;
                let count = (end - self.pos).min(back);
                self.buf.copy_within(from..from + count, self.pos);
                self.pos += count;
            }
            if self.pos == end {
                return Ok(());
            }
        } else if distance as u64 > self.window {
            return Err(ErrorKind::Data);
        }
        let from = self.pos - distance;
        if distance == 1 {
            let (history, rest) = self.buf.split_at(self.pos);
            rest[..end - self.pos].fill(history[from]);
            self.pos = end;
            return Ok(());
        }
        while self.pos < end {
            let count = (self.pos - from).min(end - self.pos);
            let (history, rest) = self.buf.split_at(self.pos);
            copy_bytes(&history[from..from + count], &mut rest[..count]);
            self.pos += count;
        }
        Ok(())
    }
}

// A pair of fixed-width copies covers both ends without changing bytes after the match.
#[inline(always)]
fn copy_bytes(src: &[u8], dst: &mut [u8]) {
    #[inline(always)]
    fn ends<const N: usize>(src: &[u8], dst: &mut [u8]) {
        let tail = src.len() - N;
        dst[..N].copy_from_slice(&src[..N]);
        dst[tail..tail + N].copy_from_slice(&src[tail..tail + N]);
    }
    match src.len() {
        0 => {}
        1 => dst[0] = src[0],
        2..4 => ends::<2>(src, dst),
        4..8 => ends::<4>(src, dst),
        8..16 => ends::<8>(src, dst),
        16..32 => ends::<16>(src, dst),
        _ => dst.copy_from_slice(src),
    }
}
