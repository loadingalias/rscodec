//! Reads each message in three ways: one call, a session in pieces, and the decoding functions of prost. All give the
//! same fields. One call, a walk that skips each value, and the session give the same refusal at the same offset. Each
//! byte field is also read as a string, as a list of each width, and as a nested message.
//!
//! The first two bytes give the sizes of the pieces. The rest is the message.

#![no_main]

use core::{iter, str};
use std::borrow::Cow;

use libfuzzer_sys::fuzz_target;
use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, skip_field};
use rscodec::protobuf::{self, Error, ErrorKind, Field, Message, Session};

/// A field without its declared type.
#[derive(Clone, Debug, PartialEq)]
enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Bytes(Cow<'a, [u8]>),
}

/// The fields of a message before its refusal, and that refusal.
type Fields<'a> = (Vec<(u32, Value<'a>)>, Result<(), Error>);

fuzz_target!(|input: &[u8]| {
    let Some((&sizes, input)) = input.split_first_chunk() else {
        return;
    };
    let expected = fields(input, protobuf::read(input), input);
    assert_eq!(
        in_pieces(input, sizes),
        expected,
        "a session gives the result of one call"
    );
});

/// Reads `message`, whose bytes are `bytes`, and compares it with prost. `input` is the outermost message.
fn fields<'a>(input: &'a [u8], mut message: Message<'a>, bytes: &'a [u8]) -> Fields<'a> {
    let (mut walk, mut fields) = (message.clone(), Vec::new());
    let result = loop {
        let before = message.clone();
        match next(&mut message) {
            Ok(Some((number, value))) => {
                if let Some(Value::Bytes(Cow::Borrowed(bytes))) = value {
                    check_bytes(input, &before, bytes);
                }
                fields.extend(value.map(|value| (number, value)));
            }
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    let skipped = iter::from_fn(|| walk.next().map(|field| field.map(drop)).transpose()).collect();
    assert_eq!(
        result, skipped,
        "a skipped value gives the refusal of a value that is read"
    );

    let oracle = prost_fields(bytes);
    match result {
        Ok(()) => assert_eq!(oracle.as_ref(), Some(&fields), "prost gives the same fields"),
        // prost takes a tag with more bytes than it needs, and this build of it has no limit of the depth.
        Err(error) if matches!(error.kind(), ErrorKind::Tag | ErrorKind::Depth) => {}
        Err(error) => assert_eq!(oracle, None, "prost refuses a message with {error:?}"),
    }
    (fields, result)
}

/// The next field, with the method that its wire type permits. A group has no value.
fn next<'a>(message: &mut Message<'a>) -> Result<Option<(u32, Option<Value<'a>>)>, Error> {
    let reads: [fn(Field<'_, 'a>) -> Result<Value<'a>, Error>; 4] = [
        |field| field.uint64().map(Value::Varint),
        |field| field.fixed64().map(Value::Fixed64),
        |field| field.fixed32().map(Value::Fixed32),
        |field| field.bytes().map(|bytes| Value::Bytes(bytes.into())),
    ];
    for read in reads {
        let mut attempt = message.clone();
        let Some(field) = attempt.next()? else {
            return Ok(None);
        };
        let number = field.number();
        match read(field) {
            Err(error) if error.kind() == ErrorKind::Type => {}
            value => {
                *message = attempt;
                return value.map(|value| Some((number, Some(value))));
            }
        }
    }
    Ok(message.next()?.map(|field| (field.number(), None)))
}

/// Reads the byte field after `before`, whose content is `bytes`, as a string, as lists, and as a message.
fn check_bytes<'a>(input: &'a [u8], before: &Message<'a>, bytes: &'a [u8]) {
    let range = input.subslice_range(bytes).expect("the content is a part of the input");
    let text = str::from_utf8(bytes).map_err(|error| (ErrorKind::Utf8, range.start + error.valid_up_to()));
    assert_eq!(again(before, |field| field.string()), text);

    let (mut rest, mut numbers) = (bytes, Vec::new());
    let numbers = loop {
        let left = rest.len();
        if left == 0 {
            break Ok(numbers);
        }
        match decode_varint(&mut rest) {
            Ok(number) => numbers.push(number),
            Err(_) if left < 10 => break Err((ErrorKind::End, range.end - left)),
            Err(_) => break Err((ErrorKind::Varint, range.end - left)),
        }
    };
    assert_eq!(again(before, |field| field.repeated_uint64().map(collect)), numbers);

    let fixed64 = again(before, |field| {
        Ok(collect(field.repeated_fixed64()?.map(u64::to_le_bytes)))
    });
    assert_eq!(fixed64, chunks(bytes, range.end));
    let fixed32 = again(before, |field| {
        Ok(collect(field.repeated_fixed32()?.map(u32::to_le_bytes)))
    });
    assert_eq!(fixed32, chunks(bytes, range.end));

    match again(before, |field| field.message()) {
        Ok(message) => drop(fields(input, message, bytes)),
        Err((kind, _)) => assert_eq!(kind, ErrorKind::Depth),
    }
}

/// Reads the field after `before` with `read`.
fn again<'a, T>(
    before: &Message<'a>,
    read: impl FnOnce(Field<'_, 'a>) -> Result<T, Error>,
) -> Result<T, (ErrorKind, usize)> {
    let mut message = before.clone();
    let field = message.next().ok().flatten().expect("the field reads again");
    read(field).map_err(|error| (error.kind(), error.offset()))
}

/// The values of a list, which knows their count before the first one.
fn collect<T>(list: impl ExactSizeIterator<Item = T> + Clone) -> Vec<T> {
    assert_eq!(list.len(), list.clone().count());
    list.collect()
}

/// The values of `N` bytes in `bytes`, or the refusal of a partial one. `end` is the offset after `bytes`.
fn chunks<const N: usize>(bytes: &[u8], end: usize) -> Result<Vec<[u8; N]>, (ErrorKind, usize)> {
    match bytes.as_chunks() {
        (chunks, []) => Ok(chunks.to_vec()),
        (_, rest) => Err((ErrorKind::End, end - rest.len())),
    }
}

/// Reads `input` with a session. The first piece has `sizes[0]` bytes, the second one `sizes[1] + 1`, and so on.
fn in_pieces(mut input: &[u8], sizes: [u8; 2]) -> Fields<'_> {
    let mut sizes = [usize::from(sizes[0]), usize::from(sizes[1]) + 1];
    let (mut session, mut left) = (Session::new(input.len()), 0);
    let mut fields: Vec<(u32, Value<'_>)> = Vec::new();
    while !input.is_empty() {
        let (mut piece, rest) = input.split_at(sizes[0].min(input.len()));
        input = rest;
        sizes.reverse();
        loop {
            let part = match session.next(&mut piece) {
                Ok(Some(part)) => part,
                Ok(None) => break,
                Err(error) => return (fields, Err(error)),
            };
            let value = (part.bytes().map(|bytes| Value::Bytes(bytes.into())))
                .or_else(|_| part.uint64().map(Value::Varint))
                .or_else(|_| part.fixed64().map(Value::Fixed64))
                .or_else(|_| part.fixed32().map(Value::Fixed32));
            match (value.expect("a part has one type"), fields.last_mut()) {
                (Value::Bytes(bytes), Some((_, Value::Bytes(start)))) if left > 0 => {
                    start.to_mut().extend_from_slice(&bytes);
                }
                (value, _) => fields.push((part.number(), value)),
            }
            left = part.left();
        }
    }
    (fields, session.finish())
}

/// The fields that prost decodes, or `None` for a refusal. A group has no value.
fn prost_fields(mut input: &[u8]) -> Option<Vec<(u32, Value<'_>)>> {
    let mut fields = Vec::new();
    while !input.is_empty() {
        let (number, wire) = decode_key(&mut input).ok()?;
        let value = match wire {
            WireType::Varint => Value::Varint(decode_varint(&mut input).ok()?),
            WireType::SixtyFourBit => Value::Fixed64(u64::from_le_bytes(*input.split_off(..8)?.first_chunk()?)),
            WireType::ThirtyTwoBit => Value::Fixed32(u32::from_le_bytes(*input.split_off(..4)?.first_chunk()?)),
            WireType::LengthDelimited => {
                let len = decode_varint(&mut input).ok()?;
                Value::Bytes(input.split_off(..usize::try_from(len).ok()?)?.into())
            }
            WireType::StartGroup | WireType::EndGroup => {
                skip_field(wire, number, &mut input, DecodeContext::default()).ok()?;
                continue;
            }
        };
        fields.push((number, value));
    }
    Some(fields)
}
