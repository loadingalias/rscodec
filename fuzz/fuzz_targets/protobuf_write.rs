//! Runs a program of calls on the writer. The encoder of prost gives the expected bytes, with a vector for each nested
//! message. A call that the buffer cannot hold, or whose field number is wrong, adds nothing, and the program goes on.
//!
//! The first two bytes give half of the buffer length. The rest is the program: a call and its operand in two bytes, and
//! one more byte for each number of a list.

#![no_main]

use libfuzzer_sys::fuzz_target;
use prost::encoding::{bytes, encoded_len_varint, fixed32, fixed64, key_len, uint64};
use rscodec::protobuf::{self, Error, ErrorKind, Writer};

fuzz_target!(|input: &[u8]| {
    let Some((&half, program)) = input.split_first_chunk() else {
        return;
    };
    let mut out = vec![0; 2 * usize::from(u16::from_le_bytes(half))];
    let mut run = Run {
        program,
        room: out.len(),
    };
    let mut expected = Vec::new();
    let len = protobuf::write(&mut out, |out| run.message(out, 0, &mut expected, &|len| len));
    assert_eq!(len, Ok(expected.len()));
    assert_eq!(out[..expected.len()], expected);
});

/// The refusal of a message by the program, which the writer does not give.
const REFUSAL: Error = Error::new(ErrorKind::Type, 0);

struct Run<'p> {
    program: &'p [u8],
    /// The length of the buffer.
    room: usize,
}

impl Run<'_> {
    /// Runs the calls of one message inside `depth` others, and appends its accepted fields to `content`. `total` gives
    /// the length of the output when this message has a given length and ends there.
    fn message(
        &mut self,
        out: &mut Writer<'_>,
        depth: u32,
        content: &mut Vec<u8>,
        total: &dyn Fn(usize) -> usize,
    ) -> Result<(), Error> {
        while let Some((&[call, operand], rest)) = self.program.split_first_chunk() {
            self.program = rest;
            let number = [1, 16, (1 << 29) - 1, 0][usize::from(call >> 6)];
            // The writer refuses the number 0. The encoder of prost does not take it.
            let tag = number.max(1);
            let (mut field, mut open) = (Vec::new(), false);
            let written = match call % 16 {
                0 => {
                    if value(operand) != 0 {
                        uint64::encode(tag, &value(operand), &mut field);
                    }
                    out.uint64(number, value(operand))
                }
                1 => {
                    uint64::encode(tag, &value(operand), &mut field);
                    out.optional_uint64(number, Some(value(operand)))
                }
                2 => {
                    fixed32::encode(tag, &u32::from(operand), &mut field);
                    out.optional_fixed32(number, Some(u32::from(operand)))
                }
                3 => {
                    fixed64::encode(tag, &value(operand), &mut field);
                    out.optional_fixed64(number, Some(value(operand)))
                }
                // The long lengths are on both sides of 16,383.
                long @ (4 | 5) => {
                    let value = vec![operand; usize::from(operand) * if long == 5 { 129 } else { 1 }];
                    bytes::encode(tag, &value, &mut field);
                    out.optional_bytes(number, Some(&value))
                }
                list @ 6..=8 => {
                    let count = usize::from(operand).min(self.program.len());
                    let values: Vec<u64> = self.program[..count].iter().copied().map(value).collect();
                    self.program = &self.program[count..];
                    match list {
                        6 => {
                            uint64::encode_packed(tag, &values, &mut field);
                            out.repeated_uint64(number, &values)
                        }
                        7 => {
                            fixed64::encode_packed(tag, &values, &mut field);
                            out.repeated_fixed64(number, &values)
                        }
                        _ => {
                            let values: Vec<u32> = values.iter().map(|value| *value as u32).collect();
                            fixed32::encode_packed(tag, &values, &mut field);
                            out.repeated_fixed32(number, &values)
                        }
                    }
                }
                9 if depth > 0 => return Ok(()),
                10 if depth > 0 => return Err(REFUSAL),
                9 | 10 => continue,
                _ => {
                    open = true;
                    let mut inner = None;
                    let around = |len| total(content.len() + key_len(tag) + encoded_len_varint(len as u64) + len);
                    let written = out.message(number, |out| {
                        self.message(out, depth + 1, inner.insert(Vec::new()), &around)
                    });
                    if written == Err(REFUSAL) {
                        continue;
                    }
                    bytes::encode(tag, &inner.unwrap_or_default(), &mut field);
                    written
                }
            };
            let refusal = if open && depth == 100 {
                Some(ErrorKind::Depth)
            } else if number == 0 && !field.is_empty() {
                Some(ErrorKind::Tag)
            } else if total(content.len() + field.len()) > self.room {
                Some(ErrorKind::Full)
            } else {
                None
            };
            assert_eq!(written.err().map(|error| error.kind()), refusal);
            match written {
                Ok(()) => content.append(&mut field),
                // The lengths of the open messages can have more bytes than these messages need yet.
                Err(error) => assert!((total(content.len())..=self.room).contains(&error.offset())),
            }
        }
        Ok(())
    }
}

/// A number near a power of two, which gives a varint of each width.
fn value(operand: u8) -> u64 {
    (1_u64 << (operand % 64)).wrapping_sub(u64::from(operand >> 6))
}
