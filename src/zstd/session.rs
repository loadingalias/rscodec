use super::{
    Block, Decoder, Dictionary, Error, ErrorKind, FrameHeader, Limits, Work,
    block::{Output, Room, WILD},
    le, padded, take,
};
use crate::stream::{Progress, Status};
use core::hash::Hasher;
use rscrypto::Xxh64Hasher;

impl FrameHeader {
    /// Workspace for fragmented input and output, including history and one pending block.
    /// An output limit below the declared window reduces the history requirement.
    pub fn session_bytes(self, output_bytes_max: u64) -> Result<usize, ErrorKind> {
        self.session_layout(output_bytes_max).map(|(_, bytes)| bytes)
    }

    /// History length and total workspace. Only a block that can cross the window needs extra history space.
    fn session_layout(self, output_bytes_max: u64) -> Result<(usize, usize), ErrorKind> {
        let Self::Data {
            window_bytes,
            content_bytes,
            ..
        } = self
        else {
            return Ok((0, 0));
        };
        let block = self.literal_bytes_max();
        let output = output_bytes_max.min(content_bytes.unwrap_or(u64::MAX));
        // A fixed-width copy can change `WILD` bytes after its sequence. The ring holds that many bytes more than the
        // window, so the changed bytes are older than each valid distance.
        let history = window_bytes.saturating_add(WILD as u64);
        let arena = usize::try_from(output.min(history.saturating_add(block as u64))).map_err(|_| ErrorKind::Window)?;
        let ring = arena.min(usize::try_from(history).unwrap_or(usize::MAX));
        let bytes = arena.checked_add(block + block.max(1)).ok_or(ErrorKind::Window)?;
        Ok((ring, bytes))
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Header,
    Skip(u32),
    Block,
    Body(Block, u64),
    Drain { next: usize, end: usize, last: bool },
    Checksum,
    Done,
    Failed(Error),
}

/// Decode a frame from fragmented input into replaceable output slices.
/// Drop the session to reuse its decoder and workspace after a refusal or cancellation.
#[derive(Debug)]
pub struct Session<'a> {
    decoder: &'a mut Decoder,
    workspace: &'a mut [u8],
    dictionary: Dictionary<'a>,
    history: &'a [u8],
    limits: Limits,
    output_max: u64,
    phase: Phase,
    field: [u8; 18], // Longest frame header in RFC 8878.
    filled: usize,
    input_at: u64,
    produced: u64,
    declared: Option<u64>,
    window: u64,
    block_max: usize,
    ring: usize,
    cursor: usize,
    hash: Option<Xxh64Hasher>,
}

impl Decoder {
    /// Start a session at a frame boundary. Use [`FrameHeader::session_bytes`] to size the workspace.
    /// Header admission occurs before the decoder uses the dictionary or workspace.
    pub fn session<'a>(
        &'a mut self,
        workspace: &'a mut [u8],
        dictionary: Dictionary<'a>,
        output_bytes_max: u64,
        limits: Limits,
    ) -> Session<'a> {
        Session {
            decoder: self,
            workspace,
            dictionary,
            history: &[],
            limits,
            output_max: output_bytes_max,
            phase: Phase::Header,
            field: [0; 18],
            filled: 0,
            input_at: 0,
            produced: 0,
            declared: None,
            window: 0,
            block_max: 0,
            ring: 0,
            cursor: 0,
            hash: None,
        }
    }
}

impl Session<'_> {
    /// Decode until input or output runs out, or the frame ends. A work refusal is terminal.
    /// The call charges encoded bytes, block work, checksums, and copies to caller output.
    pub fn decode(&mut self, input: &[u8], output: &mut [u8], work_max: u64) -> Result<Progress, Error> {
        if let Phase::Failed(error) = self.phase {
            return Err(error);
        }
        let available = work_max.min(self.limits.work_max);
        let mut work = Work(available);
        let result = self.drive(input, output, &mut work);
        self.limits.work_max -= available - work.0;
        if let Err(error) = result {
            self.phase = Phase::Failed(error);
        }
        result
    }

    /// Call after [`Status::Input`] at the end of the enclosing input. A short frame fails permanently.
    pub fn finish(&mut self) -> Result<(), Error> {
        match self.phase {
            Phase::Done => Ok(()),
            Phase::Failed(error) => Err(error),
            _ => {
                let error = Error {
                    kind: ErrorKind::Truncated,
                    offset: self.input_at,
                };
                self.phase = Phase::Failed(error);
                Err(error)
            }
        }
    }

    fn drive(&mut self, input: &[u8], output: &mut [u8], work: &mut Work) -> Result<Progress, Error> {
        let mut rest = input;
        let mut written = 0;
        // The content size, when this call decodes all of the content in its output. The first block that the call
        // decodes gives the answer, so the call searches the end of the content one time.
        let mut whole = None;
        let status = loop {
            let offset = self.input_at - self.filled as u64;
            let here = |kind| Error { kind, offset };
            match self.phase {
                Phase::Header => {
                    // A header that the input holds whole is read in place. Any other header, also an invalid one,
                    // takes one byte for each turn, which finds the first byte that refuses it.
                    let header = if self.filled == 0
                        && let Ok(header) = FrameHeader::parse(rest, self.limits.window_bytes_max)
                    {
                        let n = match header {
                            FrameHeader::Data { header_bytes, .. } => header_bytes,
                            FrameHeader::Skippable { .. } => 8,
                        };
                        work.charge(n).map_err(here)?;
                        self.input_at += n as u64;
                        rest = &rest[n..];
                        header
                    } else {
                        let Some((&b, tail)) = rest.split_first() else {
                            break Status::Input;
                        };
                        work.charge(1).map_err(here)?;
                        self.field[self.filled] = b;
                        self.filled += 1;
                        self.input_at += 1;
                        rest = tail;
                        match FrameHeader::read(&self.field[..self.filled], self.limits.window_bytes_max) {
                            Err(Error {
                                kind: ErrorKind::Truncated,
                                ..
                            }) => continue,
                            Err(error) => return Err(error),
                            Ok(header) => header,
                        }
                    };
                    self.admit(header, work)?;
                    self.filled = 0;
                }
                Phase::Skip(left) => {
                    let n = rest.len().min(left as usize);
                    work.charge(n).map_err(here)?;
                    self.input_at += n as u64;
                    rest = &rest[n..];
                    if n == left as usize {
                        self.phase = Phase::Done;
                    } else {
                        self.phase = Phase::Skip(left - u32::try_from(n).expect("the payload bounds this piece"));
                        break Status::Input;
                    }
                }
                Phase::Block | Phase::Checksum => {
                    let check = matches!(self.phase, Phase::Checksum);
                    let need = if check { 4 } else { 3 };
                    // A field that the input holds whole is read in place.
                    let field = if self.filled == 0
                        && rest.len() >= need
                        && let Some(field) = le(rest, need)
                    {
                        work.charge(need).map_err(here)?;
                        self.input_at += need as u64;
                        rest = &rest[need..];
                        field
                    } else {
                        let n = rest.len().min(need - self.filled);
                        work.charge(n).map_err(here)?;
                        self.field[self.filled..self.filled + n].copy_from_slice(&rest[..n]);
                        self.filled += n;
                        self.input_at += n as u64;
                        rest = &rest[n..];
                        if self.filled < need {
                            break Status::Input;
                        }
                        self.filled = 0;
                        u64::from(u32::from_le_bytes(padded(&self.field[..need])))
                    };
                    let field = u32::try_from(field).unwrap_or(u32::MAX);
                    if check {
                        let hash = self.hash.as_ref().expect("the checksum phase has a hasher");
                        if hash.finish().to_le_bytes()[..4] != field.to_le_bytes() {
                            return Err(here(ErrorKind::Checksum));
                        }
                        self.phase = Phase::Done;
                    } else {
                        let block = Block::read(field, self.block_max).map_err(here)?;
                        self.phase = Phase::Body(block, offset);
                    }
                }
                Phase::Body(block, at) => {
                    let err = |kind| Error { kind, offset: at };
                    let need = block.encoded();
                    let n = rest.len().min(need - self.filled);
                    work.charge(n).map_err(err)?;
                    let (bytes, tail) = rest.split_at(n);
                    self.input_at += n as u64;
                    rest = tail;
                    let body = if self.filled == 0 && n == need {
                        Some(bytes)
                    } else {
                        self.workspace[self.filled..self.filled + n].copy_from_slice(bytes);
                        self.filled += n;
                        if self.filled < need {
                            break Status::Input;
                        }
                        None
                    };
                    self.filled = 0;
                    let size = *whole.get_or_insert_with(|| self.whole(block, rest, output.len(), work));
                    let place = size.map(|size| (&mut output[..size], written));
                    self.decode_block(block, body, place, work).map_err(err)?;
                }
                Phase::Drain { next, end, last } => {
                    let n = (output.len() - written).min(end - next);
                    let arena = &mut self.workspace[self.block_max.max(1) + self.block_max..];
                    let (piece, out) = (&arena[next..next + n], &mut output[written..written + n]);
                    let in_place = whole.flatten().is_some();
                    // A block that is in the output also pays for its copies, so each split of a frame costs the same.
                    work.charge(if self.hash.is_some() { 2 * n } else { n }).map_err(here)?;
                    // Hash each piece just before its copy so the copy reads it from the cache.
                    if let Some(hash) = &mut self.hash {
                        hash.write(if in_place { out } else { piece });
                    }
                    if !in_place {
                        out.copy_from_slice(piece);
                    }
                    written += n;
                    if next + n < end {
                        self.phase = Phase::Drain {
                            next: next + n,
                            end,
                            last,
                        };
                        break Status::Output;
                    }
                    if last {
                        self.phase = if self.hash.is_some() {
                            Phase::Checksum
                        } else {
                            Phase::Done
                        };
                    } else {
                        self.cursor = end;
                        if end >= self.ring {
                            self.cursor -= self.ring;
                            work.charge(self.cursor).map_err(here)?;
                            if !in_place {
                                arena.copy_within(self.ring..end, 0);
                            }
                        }
                        self.phase = Phase::Block;
                    }
                }
                Phase::Done => break Status::Done,
                Phase::Failed(error) => return Err(error),
            }
        };
        Ok(Progress {
            read: input.len() - rest.len(),
            written,
            status,
        })
    }

    #[inline(always)]
    fn admit(&mut self, header: FrameHeader, work: &mut Work) -> Result<(), Error> {
        let here = |kind| Error { kind, offset: 4 };
        match header {
            FrameHeader::Skippable { payload_bytes } => self.phase = Phase::Skip(payload_bytes),
            FrameHeader::Data {
                window_bytes,
                content_bytes,
                dictionary_id,
                checksum,
                ..
            } => {
                if content_bytes.is_some_and(|n| n > self.output_max) {
                    return Err(here(ErrorKind::Output));
                }
                let (ring, required) = header.session_layout(self.output_max).map_err(here)?;
                if required > self.workspace.len() {
                    return Err(here(ErrorKind::Workspace { required }));
                }
                self.decoder.tables.reset();
                self.history = self
                    .decoder
                    .history(self.dictionary, dictionary_id, work)
                    .map_err(here)?;
                self.block_max = header.literal_bytes_max();
                self.ring = ring;
                self.window = window_bytes;
                self.declared = content_bytes;
                self.hash = checksum.then(Xxh64Hasher::new);
                self.phase = Phase::Block;
            }
        }
        Ok(())
    }

    /// The content size, when `block` and the blocks in `rest` are all of the content, and `room` holds it.
    /// This call then ends the content or refuses the frame, so no later call needs the history.
    fn whole(&self, block: Block, rest: &[u8], room: usize, work: &Work) -> Option<usize> {
        let size = usize::try_from(self.declared?).ok()?;
        if self.produced != 0 || size > room {
            return None;
        }
        // Each byte of a block costs work, so the search ends where the budget of the call does.
        let mut rest = &rest[..rest.len().min(usize::try_from(work.0).unwrap_or(usize::MAX))];
        let mut last = block.last;
        while !last {
            let field = u32::from_le_bytes(padded(take(&mut rest, 3).ok()?));
            let next = Block::read(field, self.block_max).ok()?;
            take(&mut rest, next.encoded()).ok()?;
            last = next.last;
        }
        Some(size)
    }

    /// Decodes a block in `place`, the output and the length of the content before the block, or in the workspace.
    fn decode_block(
        &mut self,
        block: Block,
        body: Option<&[u8]>,
        place: Option<(&mut [u8], usize)>,
        work: &mut Work,
    ) -> Result<(), ErrorKind> {
        let (encoded, rest) = self.workspace.split_at_mut(self.block_max.max(1));
        let (literals, arena) = rest.split_at_mut(self.block_max);
        let (buf, start) = place.unwrap_or((arena, self.cursor));
        let prior = self.produced - start as u64;
        let limit = usize::try_from(self.output_max - prior)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let mut out = Output {
            limit,
            buf: Room::new(buf),
            pos: start,
            start,
            maximum: self.block_max,
            prior,
            ring: self.ring,
            declared: self.declared.unwrap_or(u64::MAX) - prior,
            window: self.window,
            dictionary: self.history,
        };
        block.decode(
            body.unwrap_or_else(|| &encoded[..block.encoded()]),
            literals,
            &mut self.decoder.tables,
            &mut out,
            work,
        )?;
        let len = out.pos - start;
        self.produced += len as u64;
        if block.last && self.declared.is_some_and(|n| n != self.produced) {
            return Err(ErrorKind::ContentSize);
        }
        self.phase = Phase::Drain {
            next: self.cursor,
            end: self.cursor + len,
            last: block.last,
        };
        Ok(())
    }
}
