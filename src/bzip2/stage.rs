//! The stages of a file on threads of the caller. A scan finds each place at which a block can start, a job decodes a
//! block on any thread, and the decoder takes the jobs in order.

use core::fmt;

use rscrypto::checksum::{Checksum, Crc32Bzip2};

use super::{
    BLOCK, Decoder, LEVEL_BYTES, PIECE, Reader, Step, Stop,
    block::{self, Block},
};
use crate::stream::word_bytes;

/// The bytes before the last byte of the 48 bits that can have some of them.
const REACH: usize = 6;

/// The bytes that the scan skips at one time.
const STEP: usize = 32;

/// For the first and for the second byte of a pair: its places in the 48 bits, from their first bit on, one bit for each.
const PAIRS: [[u32; 256]; 2] = {
    let mut pairs = [[0; 256]; 2];
    let mut at = 0;
    while at < 32 {
        pairs[0][(BLOCK >> (40 - at) & 255) as usize] |= 1 << at;
        pairs[1][(BLOCK >> (32 - at) & 255) as usize] |= 1 << at;
        at += 1;
    }
    pairs
};

/// The places of two bytes in the 48 bits. Only the last eight bits of each number count.
#[inline(always)]
fn pair(first: u64, second: u64) -> u32 {
    PAIRS[0][(first & 255) as usize] & PAIRS[1][(second & 255) as usize]
}

/// A place in a file at which a block can start, because the 48 bits before a block are there.
///
/// These bits can also occur inside a block. [`Decoder::take`] accepts only the blocks of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    bit: u64,
}

impl Start {
    /// The offset in the file of the byte with the first bit. A block can start inside this byte.
    #[must_use]
    pub const fn offset(self) -> u64 {
        self.bit / 8
    }
}

/// Finds each place at which a block can start, while the file arrives.
#[derive(Debug)]
pub struct Scan {
    /// The last eight bytes, and the count of all bytes.
    last: u64,
    read: u64,
}

impl Default for Scan {
    fn default() -> Self {
        Self::new()
    }
}

impl Scan {
    /// Starts at the first byte of a file.
    #[must_use]
    pub const fn new() -> Self {
        // The 48 bits start with a zero, so they cannot start before the file.
        Self {
            last: u64::MAX,
            read: 0,
        }
    }

    /// Reads the next bytes of the file up to the next start, with the byte in which its 48 bits end. The input then has
    /// the bytes after it. `None` means that the scan read the whole input.
    pub fn next(&mut self, input: &mut &[u8]) -> Option<Start> {
        let bytes = *input;
        let (mut at, mut single) = (0, REACH);
        loop {
            for _ in 0..single {
                let Some(&byte) = bytes.get(at) else {
                    *input = &[];
                    return None;
                };
                at += 1;
                self.read += 1;
                self.last = self.last << 8 | u64::from(byte);
                // If the 48 bits end in this byte, the two bytes before it are 24 to 31 bits after their first one.
                if pair(self.last >> 16, self.last >> 8) >> 24 != 0
                    && let Some(after) = (0..8).find(|after| self.last >> after << 16 == BLOCK << 16)
                {
                    *input = &bytes[at..];
                    return Some(Start {
                        bit: 8 * self.read - 48 - after,
                    });
                }
            }
            // The 48 bits have five whole bytes in a row, so they have one of the pairs at each fourth byte.
            let from = at - REACH;
            let is_clean = |step: &&[u8; STEP]| {
                let pairs = step.as_chunks::<4>().0.iter();
                pairs.fold(0, |any, pair| any | self::pair(pair[0].into(), pair[1].into())) == 0
            };
            let clean = STEP * bytes[from..].as_chunks().0.iter().take_while(is_clean).count();
            if let Some(last) = bytes[..from + clean].last_chunk().filter(|_| clean > 0) {
                self.last = u64::from_be_bytes(*last);
                self.read += (clean - REACH) as u64;
                at = from + clean;
            }
            single = STEP + REACH;
        }
    }
}

/// The memory of one thread. Keep it for each job of the thread, also for other files.
pub struct Worker<W> {
    workspace: W,
    block: Block,
}

impl<W> fmt::Debug for Worker<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Worker")
            .field("block_bytes_max", &self.block.limit)
            .finish_non_exhaustive()
    }
}

impl<W: AsMut<[u32]>> Worker<W> {
    /// Lends the memory of one block, as for [`Decoder::new`]. With less than a block needs, the decoder decodes it.
    #[must_use]
    pub fn new(mut workspace: W) -> Self {
        let words = workspace.as_mut().len();
        let mut block = Block::new();
        let limits = (1..=9).map(|level| level * LEVEL_BYTES);
        block.limit = limits.rev().find(|&limit| block::words(limit) <= words).unwrap_or(0);
        Self { workspace, block }
    }

    /// Decodes a block into the output, and leaves there what does not fit after its runs expand.
    fn decode(&mut self, start: Start, input: &[u8], output: &mut [u8]) -> Result<State, Stop> {
        let (block, workspace) = (&mut self.block, self.workspace.as_mut());
        let mut reader = Reader {
            input,
            read: 0,
            bits: 0,
            have: 0,
        };
        // The bits before the block.
        let before = (start.bit % 8) as u32;
        reader.fill(before)?;
        reader.skip(before);
        if reader.magic()? != BLOCK || block.limit == 0 {
            return Err(Stop::Input);
        }
        block.begin();
        block.read(&mut reader, workspace)?;
        reader.give_back();
        block.invert(workspace);
        let (mut check, mut written) = (Crc32Bzip2::new(), 0);
        let (copies, byte, at) = loop {
            let rest @ (.., at) = block.runs.rest();
            // The rest of the text must fit after the expanded bytes.
            let room = output
                .len()
                .checked_sub(written + block.len() - at)
                .ok_or(Stop::Input)?;
            let piece = &mut output[written..][..room.min(PIECE)];
            // The decoder finds the incomplete run at the end of a text again.
            let Ok((count @ 1.., _)) = block.write(workspace, piece) else {
                break rest;
            };
            check.update(&piece[..count]);
            written += count;
        };
        let rest = &word_bytes(&mut workspace[1..])[at..block.len()];
        output[written..][..rest.len()].copy_from_slice(rest);
        Ok(State {
            start,
            end: start.offset() + reader.read as u64,
            bits: reader.bits,
            have: reader.have,
            len: block.len(),
            expected: block.check,
            check,
            written,
            rest: rest.len(),
            copies,
            byte,
        })
    }
}

/// One block on its way from a [`Worker`] to the decoder, with the output that the caller lends.
///
/// The output needs the bytes of the block before its runs expand: at most 100,000 for each level. More room lets the job
/// expand more of them. 1 MiB is enough for almost each block. What does not fit, the decoder expands.
pub struct Job<O> {
    output: O,
    state: Option<State>,
}

/// The place in a block at which the decoder goes on.
struct State {
    start: Start,
    /// The offset after the last byte of the block, and the bits of this byte that belong to the next field.
    end: u64,
    bits: u64,
    have: u32,
    /// The bytes of the block before its runs expand.
    len: usize,
    /// The CRC-32 of the block, and that of the expanded bytes.
    expected: u32,
    check: Crc32Bzip2,
    /// The expanded bytes in the output, and after them the rest of the text. `copies` of `byte` go between them.
    written: usize,
    rest: usize,
    copies: usize,
    byte: u8,
}

impl<O> fmt::Debug for Job<O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("start", &self.state.as_ref().map(|state| state.start))
            .finish_non_exhaustive()
    }
}

impl<O: AsMut<[u8]>> Job<O> {
    /// A job with the output that it can use. The contents of the output do not matter.
    #[must_use]
    pub const fn new(output: O) -> Self {
        Self { output, state: None }
    }

    /// Decodes the block at `start`, on any thread. The input is the file from [`Start::offset`] on, at least up to the end
    /// of the block.
    ///
    /// A job without a complete and correct block stays empty, and the decoder then finds the cause.
    pub fn decode<W: AsMut<[u32]>>(&mut self, worker: &mut Worker<W>, start: Start, input: &[u8]) {
        self.state = worker.decode(start, input, self.output.as_mut()).ok();
    }
}

impl<W: AsMut<[u32]>> Decoder<W> {
    /// The offset in the file of the next byte that [`Self::decode`] reads.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.read
    }

    /// Takes the block of a job, and gives its expanded bytes. First, call [`Self::decode`] with the input up to the byte at
    /// [`Start::offset`], and with this byte. After it, go on with the input from [`Self::position`] on.
    ///
    /// `None` means that the job is empty, that its block is not the next one of the file, or that it exceeds a limit. The
    /// decoder then decodes the same input itself. So the bytes and the refusals are those of a file without jobs.
    pub fn take<'j, O: AsMut<[u8]>>(&mut self, job: &'j mut Job<O>) -> Option<&'j [u8]> {
        let state = job.state.take()?;
        let expanded = self.expanded + state.written as u64;
        if self.failed.is_some()
            || self.step != Step::Magic
            || state.start.bit != 8 * self.read - u64::from(self.have)
            || state.len > self.block.limit
            || state.end > self.limits.input_bytes
            || expanded > self.limits.output_bytes
        {
            return None;
        }
        let (bytes, rest) = job.output.as_mut().split_at(state.written);
        word_bytes(&mut self.workspace.as_mut()[1..])[..state.rest].copy_from_slice(&rest[..state.rest]);
        self.block.go_on(state.rest, state.expected, state.copies, state.byte);
        self.check = state.check;
        (self.read, self.bits, self.have) = (state.end, state.bits, state.have);
        self.expanded = expanded;
        self.step = Step::Text;
        Some(bytes)
    }
}
