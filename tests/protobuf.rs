//! The Protocol Buffers codec against the messages of `protoc`, the binary cases of the official conformance suite, and
//! an encoder that builds each nested message in its own vector.

#![cfg(feature = "protobuf")]

use core::{cmp::Reverse, fmt::Write as _};
use std::collections::BTreeMap;

use rscodec::protobuf::{self, Error, ErrorKind, Field, Message, Session, Writer};

const FIXTURES: &[u8] = include_bytes!("data/protobuf/fixtures.binpb");
const TEXT: &str = include_str!("data/protobuf/fixtures.txtpb");
const DESCRIPTORS: &[u8] = include_bytes!("data/protobuf/fixtures.desc");
const ROOT: &str = ".rscodec.Fixtures";

const VARINT: u32 = 0;
const FIXED64: u32 = 1;
const LEN: u32 = 2;
const START: u32 = 3;
const END: u32 = 4;
const FIXED32: u32 = 5;

/// `value` in seven-bit groups, with `extra` groups more than it needs.
fn long_varint(mut value: u64, extra: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 0x80 {
        out.push(value.to_le_bytes()[0] | 0x80);
        value >>= 7;
    }
    out.push(value.to_le_bytes()[0]);
    for _ in 0..extra {
        *out.last_mut().unwrap() |= 0x80;
        out.push(0);
    }
    out
}

fn varint(value: u64) -> Vec<u8> {
    long_varint(value, 0)
}

fn field(number: u32, wire: u32, value: &[u8]) -> Vec<u8> {
    [&varint(u64::from(number << 3 | wire)), value].concat()
}

fn len(number: u32, content: &[u8]) -> Vec<u8> {
    field(number, LEN, &[&varint(content.len() as u64), content].concat())
}

fn group(number: u32, content: &[u8]) -> Vec<u8> {
    [field(number, START, content), field(number, END, b"")].concat()
}

/// A field without its declared type.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Varint(u64),
    Fixed64(u64),
    Fixed32(u32),
    Bytes(Vec<u8>),
}

fn encode(number: u32, value: &Value) -> Vec<u8> {
    match value {
        Value::Varint(value) => field(number, VARINT, &varint(*value)),
        Value::Fixed64(value) => field(number, FIXED64, &value.to_le_bytes()),
        Value::Fixed32(value) => field(number, FIXED32, &value.to_le_bytes()),
        Value::Bytes(value) => len(number, value),
    }
}

/// The fields of a message before its refusal, and that refusal.
type Fields = (Vec<(u32, Value)>, Result<(), Error>);

/// The next field, with the method that its wire type permits. A group has no value.
fn next(message: &mut Message<'_>) -> Result<Option<(u32, Option<Value>)>, Error> {
    for wire in [VARINT, FIXED64, LEN, FIXED32] {
        let mut attempt = message.clone();
        let Some(field) = attempt.next()? else {
            return Ok(None);
        };
        let number = field.number();
        let value = match wire {
            VARINT => field.uint64().map(Value::Varint),
            FIXED64 => field.fixed64().map(Value::Fixed64),
            LEN => field.bytes().map(|bytes| Value::Bytes(bytes.to_vec())),
            _ => field.fixed32().map(Value::Fixed32),
        };
        if !value.as_ref().is_err_and(|error| error.kind() == ErrorKind::Type) {
            *message = attempt;
            return value.map(|value| Some((number, Some(value))));
        }
    }
    Ok(message.next()?.map(|field| (field.number(), None)))
}

fn fields(mut message: Message<'_>) -> Fields {
    let mut fields = Vec::new();
    loop {
        match next(&mut message) {
            Ok(Some((number, value))) => fields.extend(value.map(|value| (number, value))),
            Ok(None) => return (fields, Ok(())),
            Err(error) => {
                assert_eq!(next(&mut message), Err(error), "the same call gives the same refusal");
                return (fields, Err(error));
            }
        }
    }
}

/// [`fields`] of a message of `len` bytes that arrives in pieces.
fn session_fields<'a>(len: usize, pieces: impl IntoIterator<Item = &'a [u8]>) -> Fields {
    let mut session = Session::new(len);
    let mut fields = Vec::new();
    let mut left = 0;
    for mut piece in pieces {
        loop {
            let part = match session.next(&mut piece) {
                Ok(Some(part)) => part,
                Ok(None) => break,
                Err(error) => return (fields, Err(error)),
            };
            let value = (part.bytes().map(|bytes| Value::Bytes(bytes.to_vec())))
                .or_else(|_| part.uint64().map(Value::Varint))
                .or_else(|_| part.fixed64().map(Value::Fixed64))
                .or_else(|_| part.fixed32().map(Value::Fixed32))
                .unwrap();
            match (value, fields.last_mut()) {
                (Value::Bytes(bytes), Some((_, Value::Bytes(start)))) if left > 0 => {
                    assert_eq!(bytes.len() + part.left(), left);
                    start.extend(bytes);
                }
                (value, _) => fields.push((part.number(), value)),
            }
            left = part.left();
        }
    }
    (fields, session.finish())
}

/// Checks that each split in two pieces and the split in single bytes give the result of one call. A body that stops
/// after the first piece gives that refusal, or the count of its bytes.
#[track_caller]
fn check_splits(input: &[u8]) {
    let expected = fields(protobuf::read(input));
    for at in 0..=input.len() {
        let (first, second) = input.split_at(at);
        assert_eq!(
            session_fields(input.len(), [first, second]),
            expected,
            "{input:02x?} at {at}"
        );
        let (_, stopped) = session_fields(input.len(), [first]);
        assert!(
            stopped == expected.1 || refusal(stopped) == Some((ErrorKind::End, at)),
            "{input:02x?} stops at {at} with {stopped:?}"
        );
    }
    assert_eq!(session_fields(input.len(), input.chunks(1)), expected, "{input:02x?}");
}

/// The field or the enum value of a descriptor.
#[derive(Default)]
struct Declaration {
    name: &'static str,
    number: u32,
    repeated: bool,
    kind: i32,
    of: &'static str,
}

/// The declarations of each message and enum.
type Schema = BTreeMap<String, BTreeMap<u32, Declaration>>;

/// Reads the `FileDescriptorSet` of the fixtures.
fn schema() -> Result<Schema, Error> {
    let mut schema = Schema::new();
    let mut files = protobuf::read(DESCRIPTORS);
    while let Some(file) = files.next()? {
        let mut file = file.message()?;
        let mut package = String::new();
        while let Some(field) = file.next()? {
            match field.number() {
                2 => package = format!(".{}", field.string()?),
                4 | 5 => declare(&mut schema, &package, field.message()?)?,
                _ => {}
            }
        }
    }
    Ok(schema)
}

/// Reads a `DescriptorProto` or an `EnumDescriptorProto`. Their fields have the same numbers.
fn declare(schema: &mut Schema, scope: &str, mut message: Message<'static>) -> Result<(), Error> {
    let mut name = String::new();
    let mut declarations = BTreeMap::new();
    while let Some(field) = message.next()? {
        match field.number() {
            1 => name = format!("{scope}.{}", field.string()?),
            2 => {
                let mut declaration = Declaration::default();
                let mut message = field.message()?;
                while let Some(field) = message.next()? {
                    match field.number() {
                        1 => declaration.name = field.string()?,
                        2 | 3 => declaration.number = field.uint32()?,
                        4 => declaration.repeated = field.int32()? == 3,
                        5 => declaration.kind = field.int32()?,
                        6 => declaration.of = field.string()?,
                        _ => {}
                    }
                }
                declarations.insert(declaration.number, declaration);
            }
            3 | 4 => declare(schema, &name, field.message()?)?,
            _ => {}
        }
    }
    schema.insert(name, declarations);
    Ok(())
}

/// Applies a macro to the methods of the scalar type that a descriptor gives as a number.
macro_rules! scalar {
    ($kind:expr, $apply:ident) => {
        match $kind {
            1 => $apply!(double repeated_double),
            2 => $apply!(float repeated_float),
            3 => $apply!(int64 repeated_int64),
            4 => $apply!(uint64 repeated_uint64),
            5 | 14 => $apply!(int32 repeated_int32),
            6 => $apply!(fixed64 repeated_fixed64),
            7 => $apply!(fixed32 repeated_fixed32),
            8 => $apply!(bool repeated_bool),
            13 => $apply!(uint32 repeated_uint32),
            15 => $apply!(sfixed32 repeated_sfixed32),
            16 => $apply!(sfixed64 repeated_sfixed64),
            17 => $apply!(sint32 repeated_sint32),
            18 => $apply!(sint64 repeated_sint64),
            kind => panic!("no scalar type has the number {kind}"),
        }
    };
}

/// The text that `protoc --decode` prints, with the fields in the order of their numbers.
fn text(schema: &Schema, of: &str, mut message: Message<'_>, indent: &str) -> Result<String, Error> {
    let mut lines = BTreeMap::<u32, String>::new();
    while let Some(field) = message.next()? {
        let number = field.number();
        let Some(declaration) = schema[of].get(&number) else {
            continue;
        };
        let mut values = Vec::new();
        macro_rules! numbers {
            ($method:ident $repeated:ident) => {
                if declaration.repeated {
                    values.extend(field.$repeated()?.map(|value| value.to_string()));
                } else {
                    values.push(field.$method()?.to_string());
                }
            };
        }
        match declaration.kind {
            9 => values.push(quoted(field.string()?.as_bytes())),
            12 => values.push(quoted(field.bytes()?)),
            11 => {
                let nested = text(schema, declaration.of, field.message()?, &format!("{indent}  "))?;
                values.push(format!("{{\n{nested}{indent}}}"));
            }
            kind => scalar!(kind, numbers),
        }
        for value in values {
            let (colon, value) = match declaration.kind {
                11 => ("", &*value),
                14 => (":", schema[declaration.of][&value.parse().unwrap()].name),
                _ => (":", &*value),
            };
            writeln!(
                lines.entry(number).or_default(),
                "{indent}{}{colon} {value}",
                declaration.name
            )
            .unwrap();
        }
    }
    Ok(lines.into_values().collect())
}

fn quoted(bytes: &[u8]) -> String {
    let mut out = String::from('"');
    for &byte in bytes {
        match byte {
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            b'"' | b'\'' | b'\\' => out.extend(['\\', char::from(byte)]),
            b' '..=b'~' => out.push(char::from(byte)),
            _ => write!(out, "\\{byte:03o}").unwrap(),
        }
    }
    out.push('"');
    out
}

/// Writes each field of `message` with the method of its declared type.
fn copy(schema: &Schema, of: &str, mut message: Message<'_>, out: &mut Writer<'_>) -> Result<(), Error> {
    while let Some(field) = message.next()? {
        let number = field.number();
        let declaration = &schema[of][&number];
        macro_rules! numbers {
            ($method:ident $repeated:ident) => {
                if declaration.repeated {
                    out.$repeated(number, field.$repeated()?)?;
                } else {
                    out.$method(number, field.$method()?)?;
                }
            };
        }
        match declaration.kind {
            9 => out.string(number, field.string()?)?,
            12 => out.bytes(number, field.bytes()?)?,
            11 => {
                let nested = field.message()?;
                out.message(number, |out| copy(schema, declaration.of, nested, out))?;
            }
            kind => scalar!(kind, numbers),
        }
    }
    Ok(())
}

#[test]
fn the_messages_of_protoc_read_to_their_text_and_write_back_to_their_bytes() {
    let schema = schema().unwrap();
    assert_eq!(text(&schema, ROOT, protobuf::read(FIXTURES), "").as_deref(), Ok(TEXT));
    let mut out = vec![0; FIXTURES.len()];
    let len = protobuf::write(&mut out, |out| copy(&schema, ROOT, protobuf::read(FIXTURES), out));
    assert_eq!((len, &*out), (Ok(FIXTURES.len()), FIXTURES));
}

/// The unknown field of the official suite with each wire type. The group holds them too, and a group of its number.
fn unknown() -> Vec<u8> {
    let end = field(666, END, b"");
    let values = [
        Value::Varint(u64::MAX),
        Value::Fixed64(u64::MAX),
        Value::Fixed32(u32::MAX),
        Value::Bytes(end),
    ];
    let values = values.map(|value| encode(666, &value)).concat();
    [&*values, &group(666, &[&*values, &group(666, &values)].concat())].concat()
}

/// Encodes a message again with unknown fields around each field and with its field numbers in another order, also in
/// each nested message. Adds each of these messages to `messages`.
fn reorder(schema: &Schema, of: &str, input: &[u8], order: u32, messages: &mut Vec<Vec<u8>>) -> Vec<u8> {
    let (mut fields, result) = fields(protobuf::read(input));
    assert_eq!(result, Ok(()));
    fields.sort_by_key(|(number, _)| Reverse(number.wrapping_mul(order)));
    let mut out = unknown();
    for (number, mut value) in fields {
        let declaration = &schema[of][&number];
        if let (Value::Bytes(content), 11) = (&mut value, declaration.kind) {
            *content = reorder(schema, declaration.of, content, order, messages);
        }
        out.extend(encode(number, &value));
        out.extend(unknown());
    }
    messages.push(out.clone());
    out
}

#[test]
fn fields_in_another_order_with_unknown_fields_between_them_read_the_same() {
    let schema = schema().unwrap();
    for order in [1, 0x9E37_79B9, 0x85EB_CA6B, 0xC2B2_AE35, u32::MAX] {
        let input = reorder(&schema, ROOT, FIXTURES, order, &mut Vec::new());
        assert_eq!(text(&schema, ROOT, protobuf::read(&input), "").as_deref(), Ok(TEXT));
    }
}

/// The value that `read` gives for the last field of a message.
fn last<'a, T>(input: &'a [u8], mut read: impl FnMut(Field<'_, 'a>) -> Result<T, Error>) -> Result<Option<T>, Error> {
    let mut message = protobuf::read(input);
    let mut last = None;
    while let Some(field) = message.next()? {
        last = Some(read(field)?);
    }
    Ok(last)
}

fn written(message: impl FnOnce(&mut Writer<'_>) -> Result<(), Error>) -> Vec<u8> {
    let mut out = vec![0; 256];
    let len = protobuf::write(&mut out, message).unwrap();
    out.truncate(len);
    out
}

/// The methods of a scalar type, for the field 1.
struct Scalar<T> {
    name: &'static str,
    wire: u32,
    read: fn(Field<'_, '_>) -> Result<T, Error>,
    read_repeated: fn(Field<'_, '_>) -> Result<Vec<T>, Error>,
    write: fn(&mut Writer<'_>, T) -> Result<(), Error>,
    write_optional: fn(&mut Writer<'_>, Option<T>) -> Result<(), Error>,
    write_repeated: fn(&mut Writer<'_>, &[T]) -> Result<(), Error>,
}

macro_rules! scalar_type {
    ($name:ident $repeated:ident $optional:ident $wire:ident) => {
        Scalar {
            name: stringify!($name),
            wire: $wire,
            read: |field| field.$name(),
            read_repeated: |field| Ok(field.$repeated()?.collect()),
            write: |out, value| out.$name(1, value),
            write_optional: |out, value| out.$optional(1, value),
            write_repeated: |out, values| out.$repeated(1, values),
        }
    };
}

impl<T: Copy + core::fmt::Debug + Default + PartialEq> Scalar<T> {
    /// Checks the values of the suite: `shortest` has the form that a writer gives, and `others` has other forms.
    fn check(&self, shortest: &[(Vec<u8>, T)], others: &[(Vec<u8>, T)]) {
        let name = self.name;
        let all = [shortest, others].concat();
        for (bytes, value) in &all {
            assert_eq!(
                last(&field(1, self.wire, bytes), self.read),
                Ok(Some(*value)),
                "ValidDataScalar.{name}"
            );
        }
        for (bytes, value) in shortest {
            let expected = field(1, self.wire, bytes);
            assert_eq!(
                written(|out| (self.write_optional)(out, Some(*value))),
                expected,
                "ValidDataOneofBinary.{name}"
            );
            let expected = if *value == T::default() { Vec::new() } else { expected };
            assert_eq!(
                written(|out| (self.write)(out, *value)),
                expected,
                "ValidDataScalarBinary.{name}"
            );
        }
        assert_eq!(written(|out| (self.write_optional)(out, None)), b"", "{name}");
        assert_eq!(written(|out| (self.write_repeated)(out, &[])), b"", "{name}");

        let packed = |values: &[(Vec<u8>, T)]| {
            len(
                1,
                &values.iter().flat_map(|(bytes, _)| bytes.clone()).collect::<Vec<_>>(),
            )
        };
        let values = |values: &[(Vec<u8>, T)]| values.iter().map(|(_, value)| *value).collect::<Vec<_>>();
        let separate: Vec<u8> = all.iter().flat_map(|(bytes, _)| field(1, self.wire, bytes)).collect();
        assert_eq!(
            last(&separate, self.read),
            Ok(values(&all).last().copied()),
            "RepeatedScalarSelectsLast.{name}"
        );
        assert_eq!(
            last(&packed(&all), self.read_repeated),
            Ok(Some(values(&all))),
            "ValidDataRepeated.{name}.PackedInput"
        );
        let mut message = protobuf::read(&separate);
        for value in values(&all) {
            let field = message.next().unwrap().unwrap();
            assert_eq!(
                (self.read_repeated)(field),
                Ok(vec![value]),
                "ValidDataRepeated.{name}.UnpackedInput"
            );
        }
        let actual = written(|out| (self.write_repeated)(out, &values(shortest)));
        assert_eq!(actual, packed(shortest), "ValidDataRepeated.{name}.PackedOutput");
    }
}

/// The value tables of `binary_json_conformance_suite.cc` at protobuf v37.0. An enum has the values of `int32`.
#[test]
fn each_scalar_value_of_the_official_suite_reads_and_writes() {
    const I64_MAX: u64 = i64::MAX.cast_unsigned();
    const I64_MIN: u64 = i64::MIN.cast_unsigned();
    let zigzag = |value: i64| varint(((value << 1) ^ (value >> 63)).cast_unsigned());
    let fixed32 = |value: u32| value.to_le_bytes().to_vec();
    let fixed64 = |value: u64| value.to_le_bytes().to_vec();
    let double = |value: f64| (value.to_le_bytes().to_vec(), value);
    let float = |value: f32| (value.to_le_bytes().to_vec(), value);
    scalar_type!(double repeated_double optional_double FIXED64)
        .check(&[0.0, 0.1, f64::MAX, f64::MIN_POSITIVE].map(double), &[]);
    scalar_type!(float repeated_float optional_float FIXED32).check(
        &[0.0, 0.1, 1.000_000_75e-36, 3.402_823e+38, f32::MIN_POSITIVE].map(float),
        &[],
    );
    scalar_type!(int64 repeated_int64 optional_int64 VARINT).check(
        &[
            (varint(0), 0),
            (varint(12345), 12345),
            (varint(I64_MAX), i64::MAX),
            (varint(I64_MIN), i64::MIN),
        ],
        &[],
    );
    scalar_type!(uint64 repeated_uint64 optional_uint64 VARINT)
        .check(&[0, 12345, u64::MAX].map(|value| (varint(value), value)), &[]);
    scalar_type!(int32 repeated_int32 optional_int32 VARINT).check(
        &[
            (varint(0), 0),
            (varint(12345), 12345),
            (varint(0x7FFF_FFFF), i32::MAX),
            (varint(0xFFFF_FFFF_8000_0000), i32::MIN),
            (varint(u64::MAX), -1),
        ],
        &[
            (long_varint(12345, 2), 12345),
            (long_varint(12345, 7), 12345),
            (varint(1 << 33), 0),
            (varint((1 << 33) - 1), -1),
            (varint(I64_MAX), -1),
            (varint(I64_MIN + 1), 1),
        ],
    );
    scalar_type!(uint32 repeated_uint32 optional_uint32 VARINT).check(
        &[(varint(0), 0), (varint(12345), 12345), (varint(0xFFFF_FFFF), u32::MAX)],
        &[
            (long_varint(12345, 2), 12345),
            (long_varint(12345, 7), 12345),
            (varint(1 << 33), 0),
            (varint((1 << 33) + 1), 1),
            (varint((1 << 33) - 1), u32::MAX),
            (varint(I64_MAX), u32::MAX),
            (varint(I64_MIN + 1), 1),
        ],
    );
    scalar_type!(fixed64 repeated_fixed64 optional_fixed64 FIXED64)
        .check(&[0, 12345, u64::MAX].map(|value| (fixed64(value), value)), &[]);
    scalar_type!(fixed32 repeated_fixed32 optional_fixed32 FIXED32)
        .check(&[0, 12345, u32::MAX].map(|value| (fixed32(value), value)), &[]);
    scalar_type!(sfixed64 repeated_sfixed64 optional_sfixed64 FIXED64).check(
        &[
            (fixed64(0), 0),
            (fixed64(12345), 12345),
            (fixed64(I64_MAX), i64::MAX),
            (fixed64(I64_MIN), i64::MIN),
        ],
        &[],
    );
    scalar_type!(sfixed32 repeated_sfixed32 optional_sfixed32 FIXED32).check(
        &[
            (fixed32(0), 0),
            (fixed32(12345), 12345),
            (fixed32(0x7FFF_FFFF), i32::MAX),
            (fixed32(0x8000_0000), i32::MIN),
        ],
        &[],
    );
    scalar_type!(bool repeated_bool optional_bool VARINT).check(
        &[(varint(0), false), (varint(1), true)],
        &[u64::MAX, 12_345_678, 1 << 33, I64_MAX, I64_MIN].map(|value| (varint(value), true)),
    );
    scalar_type!(sint32 repeated_sint32 optional_sint32 VARINT).check(
        &[0, 12345, i32::MAX, i32::MIN].map(|value| (zigzag(value.into()), value)),
        &[(zigzag(i64::from(i32::MAX) + 2), 1)],
    );
    scalar_type!(sint64 repeated_sint64 optional_sint64 VARINT)
        .check(&[0, 12345, i64::MAX, i64::MIN].map(|value| (zigzag(value), value)), &[]);
}

#[test]
fn each_byte_field_of_the_official_suite_reads_and_writes() {
    for value in ["", "Hello world!", "'\"?\\\x07\x08\x0c\n\r\t\x0b", "谷歌", "😁"] {
        let field = len(1, value.as_bytes());
        assert_eq!(last(&field, |field| field.string()), Ok(Some(value)));
        assert_eq!(written(|out| out.optional_string(1, Some(value))), field);
        assert_eq!(written(|out| out.repeated_string(1, [value])), field);
        assert_eq!(
            written(|out| out.string(1, value)),
            if value.is_empty() { b"" } else { &*field }
        );
    }
    for value in [&b""[..], b"Hello world!", b"\x01\x02", b"\xfb"] {
        let field = len(1, value);
        assert_eq!(last(&field, |field| field.bytes()), Ok(Some(value)));
        assert_eq!(written(|out| out.optional_bytes(1, Some(value))), field);
        assert_eq!(written(|out| out.repeated_bytes(1, [value])), field);
        assert_eq!(
            written(|out| out.bytes(1, value)),
            if value.is_empty() { b"" } else { &*field }
        );
    }
    assert_eq!(
        written(|out| out.optional_string(1, None).and_then(|()| out.optional_bytes(1, None))),
        b""
    );
}

/// The fields of `TestAllTypesProto3` that the next cases set, with a reader in the form of the guide.
#[derive(Debug, Default, PartialEq)]
struct AllTypes<'a> {
    optional_int32: i32,
    optional_int64: i64,
    nested: Option<Box<Self>>,
    repeated_int32: Vec<i32>,
    map: BTreeMap<&'a str, Self>,
    oneof: Option<Oneof<'a>>,
}

#[derive(Debug, PartialEq)]
enum Oneof<'a> {
    Uint32(u32),
    Message(Box<AllTypes<'a>>),
}

impl<'a> AllTypes<'a> {
    fn read(&mut self, mut message: Message<'a>) -> Result<(), Error> {
        while let Some(field) = message.next()? {
            match field.number() {
                1 => self.optional_int32 = field.int32()?,
                2 => self.optional_int64 = field.int64()?,
                18 => self.nested.get_or_insert_default().read(field.message()?)?,
                31 => self.repeated_int32.extend(field.repeated_int32()?),
                71 => {
                    let (mut key, mut value) = ("", Self::default());
                    let mut entry = field.message()?;
                    while let Some(field) = entry.next()? {
                        match field.number() {
                            1 => key = field.string()?,
                            2 => value.read(field.message()?)?,
                            _ => {}
                        }
                    }
                    self.map.insert(key, value);
                }
                111 => self.oneof = Some(Oneof::Uint32(field.uint32()?)),
                112 => {
                    let mut value = match self.oneof.take() {
                        Some(Oneof::Message(value)) => value,
                        _ => Box::default(),
                    };
                    value.read(field.message()?)?;
                    self.oneof = Some(Oneof::Message(value));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// The suite repeats the cases of a map and a `oneof` for more types. Each type has its own method, which the tests
/// above check, so one type stands for all here.
#[test]
fn the_reader_of_a_caller_gives_the_merge_map_and_oneof_rules_of_the_official_suite() {
    let int = |number, value| field(number, VARINT, &varint(value));
    let one = |optional_int32| AllTypes {
        optional_int32,
        ..AllTypes::default()
    };
    let entry = |fields: &[Vec<u8>]| len(71, &fields.concat());
    let map = |key, value| AllTypes {
        map: BTreeMap::from([(key, value)]),
        ..AllTypes::default()
    };
    let oneof = |value| AllTypes {
        oneof: Some(value),
        ..AllTypes::default()
    };
    let merged = AllTypes {
        optional_int32: 4321,
        optional_int64: 1234,
        repeated_int32: vec![1234, 4321],
        ..AllTypes::default()
    };
    let (key, value) = (len(1, b"a"), len(2, &int(1, 1)));
    let cases = [
        (
            "RepeatedScalarMessageMerge",
            [
                len(18, &[int(1, 1234), int(2, 1234), int(31, 1234)].concat()),
                len(18, &[int(1, 4321), int(31, 4321)].concat()),
            ]
            .concat(),
            AllTypes {
                nested: Some(Box::new(merged)),
                ..AllTypes::default()
            },
        ),
        (
            "ValidDataMap.Default",
            entry(&[len(1, b""), len(2, b"")]),
            map("", one(0)),
        ),
        ("ValidDataMap.MissingDefault", entry(&[]), map("", one(0))),
        (
            "ValidDataMap.NonDefault",
            entry(&[key.clone(), value.clone()]),
            map("a", one(1)),
        ),
        (
            "ValidDataMap.Unordered",
            entry(&[value.clone(), key.clone()]),
            map("a", one(1)),
        ),
        (
            "ValidDataMap.DuplicateKey",
            [
                entry(&[key.clone(), len(2, &int(2, 1))]),
                entry(&[key.clone(), value.clone()]),
            ]
            .concat(),
            map("a", one(1)),
        ),
        (
            "ValidDataMap.DuplicateKeyInMapEntry",
            entry(&[len(1, b""), key.clone(), value.clone()]),
            map("a", one(1)),
        ),
        (
            "ValidDataMap.DuplicateValueInMapEntry",
            entry(&[key, len(2, b""), value]),
            map("a", one(1)),
        ),
        ("ValidDataOneof.DefaultValue", int(111, 0), oneof(Oneof::Uint32(0))),
        (
            "ValidDataOneof.MultipleValuesForSameField",
            [int(111, 0), int(111, 1)].concat(),
            oneof(Oneof::Uint32(1)),
        ),
        (
            "ValidDataOneof.MultipleValuesForDifferentField",
            [len(112, b""), int(111, 1)].concat(),
            oneof(Oneof::Uint32(1)),
        ),
        (
            "ValidDataOneof.MESSAGE.Merge",
            [len(112, &int(1, 1)), len(112, &int(2, 1))].concat(),
            oneof(Oneof::Message(Box::new(AllTypes {
                optional_int64: 1,
                ..one(1)
            }))),
        ),
    ];
    for (name, input, expected) in cases {
        let mut actual = AllTypes::default();
        assert_eq!(actual.read(protobuf::read(&input)), Ok(()), "{name}");
        assert_eq!(actual, expected, "{name}");
    }
}

fn refusal<T>(result: Result<T, Error>) -> Option<(ErrorKind, usize)> {
    result.err().map(|error| (error.kind(), error.offset()))
}

/// The invalid messages of the suite, with the first byte of each defect. The last four messages are not in the suite.
fn invalid() -> Vec<(&'static str, Vec<u8>, ErrorKind, usize)> {
    let end = |number| field(number, END, b"");
    let start = |number| field(number, START, b"");
    let hello = len(2, b"hello world");
    let mut cases = vec![
        (
            "PrematureEofBeforeUnknownValue.INT32",
            field(1, VARINT, b""),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofBeforeUnknownValue.FIXED64",
            field(1, FIXED64, b""),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofBeforeUnknownValue.BYTES",
            field(1, LEN, b""),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofBeforeUnknownValue.FIXED32",
            field(1, FIXED32, b""),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofInsideUnknownValue.INT32",
            field(1, VARINT, b"\x80"),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofInsideUnknownValue.FIXED64",
            field(1, FIXED64, b"abcdefg"),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofInsideUnknownValue.BYTES",
            field(1, LEN, b"\x80"),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofInsideUnknownValue.FIXED32",
            field(1, FIXED32, b"abc"),
            ErrorKind::End,
            1,
        ),
        (
            "PrematureEofInDelimitedDataForUnknownValue.BYTES",
            field(1, LEN, b"\x01"),
            ErrorKind::End,
            1,
        ),
        (
            "IllegalZeroFieldNum_Case_0",
            b"\x01DEADBEEF".to_vec(),
            ErrorKind::Tag,
            0,
        ),
        (
            "IllegalZeroFieldNum_Case_1",
            b"\x02\x01\x01".to_vec(),
            ErrorKind::Tag,
            0,
        ),
        ("IllegalZeroFieldNum_Case_2", b"\x03\x04".to_vec(), ErrorKind::Tag, 0),
        ("IllegalZeroFieldNum_Case_3", b"\x05DEAD".to_vec(), ErrorKind::Tag, 0),
        (
            "BadTag_FieldNumberTooHigh",
            b"\x88\x80\x80\x80\x80\x80\x0f\xd2\x09".to_vec(),
            ErrorKind::Tag,
            0,
        ),
        (
            "BadTag_FieldNumberSlightlyTooHigh",
            b"\x88\x80\x80\x80\x40\xd2\x09".to_vec(),
            ErrorKind::Tag,
            0,
        ),
        (
            "BadTag_OverlongVarint",
            [&long_varint(8, 8)[..], b"\xd2\x09"].concat(),
            ErrorKind::Tag,
            0,
        ),
        (
            "BadTag_VarintMoreThanTenBytes",
            [&long_varint(8, 12)[..], b"\xd2\x09"].concat(),
            ErrorKind::Tag,
            0,
        ),
        (
            "BadLength_Varint32BitOverflow",
            field(14, LEN, b"\x80\x80\x80\x80\x10"),
            ErrorKind::Length,
            1,
        ),
        ("the end of a group with the number 0", end(0), ErrorKind::Tag, 0),
        ("UnmatchedEndGroup", end(201), ErrorKind::Group, 0),
        ("UnmatchedEndGroupNested", group(201, &end(202)), ErrorKind::Group, 2),
        (
            "UnmatchedEndGroupWithData",
            [end(1), hello.clone()].concat(),
            ErrorKind::Group,
            0,
        ),
        ("UnmatchedStartGroup", start(201), ErrorKind::End, 2),
        (
            "UnmatchedStartGroupNested",
            group(201, &start(202)),
            ErrorKind::Group,
            4,
        ),
        (
            "UnmatchedStartGroupWithData",
            [start(1), hello.clone()].concat(),
            ErrorKind::End,
            14,
        ),
        (
            "MismatchedGroupTags",
            [start(201), hello.clone(), end(202)].concat(),
            ErrorKind::Group,
            15,
        ),
        (
            "MismatchedNestedGroupTags",
            group(201, &[start(202), hello, end(203)].concat()),
            ErrorKind::Group,
            17,
        ),
        (
            "a number of 65 bits",
            field(1, VARINT, b"\xff\xff\xff\xff\xff\xff\xff\xff\xff\x02"),
            ErrorKind::Varint,
            1,
        ),
        (
            "a number of 11 bytes",
            field(1, VARINT, &long_varint(0, 10)),
            ErrorKind::Varint,
            1,
        ),
        (
            "a length of 2 GiB",
            field(1, LEN, &varint(1 << 31)),
            ErrorKind::Length,
            1,
        ),
        (
            "a length of 1 byte less",
            field(1, LEN, &varint((1 << 31) - 1)),
            ErrorKind::End,
            1,
        ),
    ];
    for wire in [6, 7] {
        for number in 0..4 {
            for version in 0..4 {
                cases.push(("UnknownWireType", vec![number << 3 | wire, version], ErrorKind::Tag, 0));
            }
        }
    }
    cases
}

#[test]
fn each_invalid_message_of_the_official_suite_is_refused_at_its_first_byte() {
    for (name, input, kind, offset) in invalid() {
        let (_, result) = fields(protobuf::read(&input));
        assert_eq!(refusal(result), Some((kind, offset)), "{name}");
        assert_eq!(
            refusal(last(&input, |_| Ok(()))),
            Some((kind, offset)),
            "{name} in a skipped field"
        );
        check_splits(&input);
    }
    let nested = [
        (
            "PrematureEofInSubmessageValue",
            field(5, VARINT, b"\x80"),
            ErrorKind::End,
            4,
        ),
        ("UnmatchedEndGroupNestedLen", field(1234, END, b""), ErrorKind::Group, 3),
        (
            "UnmatchedStartGroupNestedLen",
            field(1234, START, b""),
            ErrorKind::End,
            5,
        ),
    ];
    for (name, content, kind, offset) in nested {
        let input = len(18, &content);
        let read = |field: Field<'_, '_>| fields(field.message()?).1;
        assert_eq!(refusal(last(&input, read)), Some((kind, offset)), "{name}");
    }
}

/// The reader finds the ends of the numbers in words of eight bytes, so each number has each place in a word.
#[test]
fn a_packed_field_gives_its_numbers_or_the_refusal_of_the_first_wrong_one() {
    let read = |content: &[u8]| {
        last(&len(1, content), |field| {
            Ok(field.repeated_uint64()?.collect::<Vec<_>>())
        })
    };
    for before in 0..=16 {
        for after in 0..=16 {
            let around = |number: &[u8]| [&vec![1; before], number, &vec![2; after]].concat();
            for bits in 0..=64 {
                let value = u64::MAX.unbounded_shr(64 - bits) & 0xA5A5_5A5A_C3C3_3C3C;
                let expected = [vec![1; before], vec![value], vec![2; after]].concat();
                for extra in 0..=10 - varint(value).len() {
                    assert_eq!(read(&around(&long_varint(value, extra))), Ok(Some(expected.clone())));
                }
            }
            for number in [&long_varint(0, 10)[..], b"\xff\xff\xff\xff\xff\xff\xff\xff\xff\x02"] {
                assert_eq!(refusal(read(&around(number))), Some((ErrorKind::Varint, 2 + before)));
            }
        }
        for missing in 1..10 {
            let content = [vec![1; before], vec![0x80; missing]].concat();
            assert_eq!(refusal(read(&content)), Some((ErrorKind::End, 2 + before)));
        }
    }
}

#[test]
fn the_field_after_a_refused_value_reads() {
    type Read = fn(Field<'_, '_>) -> Result<(), Error>;
    let packed_end = "PrematureEofInPackedFieldValue";
    let cases: [(&str, Vec<u8>, Read, ErrorKind, usize); 7] = [
        (
            "another type",
            len(1, b"a"),
            |field| field.int32().map(drop),
            ErrorKind::Type,
            1,
        ),
        (
            "another type",
            field(1, FIXED32, &[0; 4]),
            |field| field.repeated_int32().map(drop),
            ErrorKind::Type,
            1,
        ),
        (
            "RejectInvalidUtf8.String",
            len(1, b"\xA0\xB0\xC0\xD0"),
            |field| field.string().map(drop),
            ErrorKind::Utf8,
            2,
        ),
        (
            "UTF-8 with no end",
            len(1, b"a long text before \xE8\xB0"),
            |field| field.string().map(drop),
            ErrorKind::Utf8,
            21,
        ),
        (
            packed_end,
            len(1, b"\x80"),
            |field| field.repeated_int32().map(drop),
            ErrorKind::End,
            2,
        ),
        (
            packed_end,
            len(1, b"abc"),
            |field| field.repeated_float().map(drop),
            ErrorKind::End,
            2,
        ),
        (
            packed_end,
            len(1, b"abcdefg"),
            |field| field.repeated_double().map(drop),
            ErrorKind::End,
            2,
        ),
    ];
    for (name, first, read, kind, offset) in cases {
        let input = [first, field(2, VARINT, &varint(5))].concat();
        let mut message = protobuf::read(&input);
        assert_eq!(
            refusal(read(message.next().unwrap().unwrap())),
            Some((kind, offset)),
            "{name}"
        );
        assert_eq!(message.next().unwrap().unwrap().int32(), Ok(5), "{name}");
        assert_eq!(message.next().map(|field| field.is_none()), Ok(true), "{name}");
    }
}

#[test]
fn a_message_or_a_group_at_depth_101_is_refused() {
    fn walk(mut message: Message<'_>) -> Result<(), Error> {
        while let Some(field) = message.next()? {
            match field.message() {
                Ok(message) => walk(message)?,
                Err(error) if error.kind() == ErrorKind::Type => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    fn nest(out: &mut Writer<'_>, refused: &mut Option<(ErrorKind, usize)>) -> Result<(), Error> {
        let result = out.message(1, |out| nest(out, refused));
        *refused = refused.or(refusal(result));
        Ok(())
    }
    let groups = |depth| (0..depth).fold(Vec::new(), |inner, _| group(1, &inner));
    let messages = |depth, inner: Vec<u8>| (0..depth).fold(inner, |inner, _| len(1, &inner));
    for messages in [messages(100, Vec::new()), groups(100), messages(60, groups(40))] {
        assert_eq!(walk(protobuf::read(&messages)), Ok(()));
    }
    let input = messages(101, Vec::new());
    assert_eq!(
        refusal(walk(protobuf::read(&input))),
        Some((ErrorKind::Depth, input.len() - 1))
    );
    let input = messages(60, groups(41));
    assert_eq!(
        refusal(walk(protobuf::read(&input))),
        Some((ErrorKind::Depth, input.len() - 41))
    );
    assert_eq!(
        refusal(walk(protobuf::read(&groups(101)))),
        Some((ErrorKind::Depth, 101))
    );
    check_splits(&groups(100));
    check_splits(&groups(101));
    let (mut refused, expected) = (None, messages(100, Vec::new()));
    assert_eq!(written(|out| nest(out, &mut refused)), expected);
    assert_eq!(refused, Some((ErrorKind::Depth, expected.len())));
}

fn random(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as usize
}

#[test]
fn a_session_gives_the_fields_and_the_refusal_of_one_call_for_each_split() {
    let schema = schema().unwrap();
    check_splits(FIXTURES);
    let mut messages = Vec::new();
    reorder(&schema, ROOT, FIXTURES, 1, &mut messages);
    let state = &mut 1;
    for mut message in messages.into_iter().filter(|message| message.len() < 1000) {
        check_splits(&message);
        for _ in 0..4 {
            let at = random(state) % message.len();
            message[at] = random(state).to_le_bytes()[0];
            check_splits(&message);
        }
        message.truncate(random(state) % message.len());
        check_splits(&message);
    }
}

#[test]
fn a_field_of_almost_2_gib_arrives_in_the_parts_of_its_pieces() {
    const LONG: usize = (1 << 31) - 64;
    let head = field(10, LEN, &varint(LONG as u64));
    let mut session = Session::new(head.len() + LONG);
    assert!(size_of_val(&session) <= 464);
    assert_eq!(session.next(&mut &*head).map(|part| part.is_none()), Ok(true));
    let bytes = vec![7; 1 << 20];
    let mut left = LONG;
    while left > 0 {
        let mut piece = &bytes[..];
        let part = session.next(&mut piece).unwrap().unwrap();
        let count = left.min(bytes.len());
        left -= count;
        assert_eq!(
            (part.number(), part.left(), piece.len()),
            (10, left, bytes.len() - count)
        );
        assert!(
            core::ptr::eq(part.bytes().unwrap(), &raw const bytes[..count]),
            "the part is the piece, not a copy"
        );
    }
    assert_eq!(session.finish(), Ok(()));
}

#[test]
fn a_second_session_reads_the_blobs_in_a_response_that_arrives_in_pieces() {
    let blobs = [vec![1; 300], Vec::new(), vec![2; 70_000]];
    let response = |blob: &Vec<u8>| len(1, &[len(1, &len(1, b"hash")), len(2, blob)].concat());
    let input: Vec<u8> = blobs.iter().flat_map(response).collect();
    for size in [1, 7, 4096, input.len()] {
        let mut session = Session::new(input.len());
        let mut response = Session::new(0);
        let mut actual: Vec<Vec<u8>> = Vec::new();
        let mut left = 0;
        for mut piece in input.chunks(size) {
            while let Some(part) = session.next(&mut piece).unwrap() {
                let mut bytes = part.bytes().unwrap();
                if left == 0 {
                    response = Session::new(bytes.len() + part.left());
                    actual.push(Vec::new());
                }
                left = part.left();
                while let Some(part) = response.next(&mut bytes).unwrap() {
                    if part.number() == 2 {
                        actual.last_mut().unwrap().extend(part.bytes().unwrap());
                    }
                }
            }
        }
        assert_eq!(session.finish(), Ok(()));
        assert_eq!(actual, blobs);
    }
}

/// A call of the writer.
#[derive(Debug)]
enum Call {
    Number(u64),
    Bytes(Vec<u8>),
    Packed(Vec<u64>),
    Message(Vec<Self>),
    /// A nested message whose last call is refused.
    Refused(Vec<Self>),
}

fn reference(calls: &[Call]) -> Vec<u8> {
    let encode = |call: &Call| match call {
        Call::Number(value) => field(1, VARINT, &varint(*value)),
        Call::Bytes(value) => len(2, value),
        Call::Packed(values) => len(3, &values.iter().flat_map(|value| varint(*value)).collect::<Vec<_>>()),
        Call::Message(calls) => len(4, &reference(calls)),
        Call::Refused(_) => Vec::new(),
    };
    calls.iter().flat_map(encode).collect()
}

fn write(calls: &[Call], out: &mut Writer<'_>) -> Result<(), Error> {
    for call in calls {
        match call {
            Call::Number(value) => out.optional_uint64(1, Some(*value))?,
            Call::Bytes(value) => out.repeated_bytes(2, [value])?,
            Call::Packed(values) => out.repeated_uint64(3, values)?,
            Call::Message(calls) => out.message(4, |out| write(calls, out))?,
            Call::Refused(calls) => {
                out.message(5, |out| write(calls, out).and_then(|()| out.bool(0, true)))
                    .expect_err("the field 0");
            }
        }
    }
    Ok(())
}

/// Checks a message in a buffer of its length, one byte less, and a longer one.
fn check_write(calls: &[Call]) {
    let expected = reference(calls);
    let mut out = vec![0xAA; expected.len() + 1000];
    for len in [expected.len(), out.len()] {
        assert_eq!(
            protobuf::write(&mut out[..len], |out| write(calls, out)),
            Ok(expected.len())
        );
        assert!(
            out[..expected.len()] == expected,
            "{} bytes in a buffer of {len}",
            expected.len()
        );
    }
    if let Some(short) = expected.len().checked_sub(1) {
        let result = protobuf::write(&mut out[..short], |out| write(calls, out));
        assert_eq!(result.map_err(|error| error.kind()), Err(ErrorKind::Full));
    }
}

#[test]
fn random_messages_equal_those_of_an_encoder_with_a_vector_for_each_message() {
    fn calls(state: &mut u64, depth: usize) -> Vec<Call> {
        let bytes = |state: &mut u64| {
            let (least, range) = [(0, 4), (20, 100), (120, 16), (1000, 50), (16_300, 200)][random(state) % 5];
            least + random(state) % range
        };
        let number = |state: &mut u64| {
            let bits = [random(state), random(state), random(state)];
            bits.iter().fold(0, |value, bits| value << 24 ^ *bits as u64) >> (random(state) % 64)
        };
        (0..random(state) % 5)
            .map(|_| match random(state) % if depth == 0 { 3 } else { 6 } {
                0 => Call::Number(number(state)),
                1 => Call::Bytes(vec![b'x'; bytes(state)]),
                2 => Call::Packed((0..1 + random(state) % 100).map(|_| number(state)).collect()),
                5 => Call::Refused(calls(state, depth - 1)),
                _ => Call::Message(calls(state, depth - 1)),
            })
            .collect()
    }
    let state = &mut 1;
    for _ in 0..3000 {
        check_write(&calls(state, 6));
    }
}

/// A length of 128 bytes, 16 KiB, or 2 MiB needs one more byte, which the length around it must count.
#[test]
fn a_length_that_needs_another_byte_moves_the_lengths_around_it() {
    let short = |len: usize| {
        (0..len / 64)
            .map(|_| Call::Bytes(vec![b'x'; 62]))
            .chain([Call::Bytes(vec![b'x'; len % 64])])
    };
    for (boundary, depths) in [
        (1 << 7, &[1, 2, 5, 100][..]),
        (1 << 14, &[1, 2, 5, 100]),
        (1 << 21, &[1, 3]),
    ] {
        for &depth in depths {
            for len in boundary - 5 * depth.min(5)..boundary + 2 {
                for calls in [vec![Call::Bytes(vec![b'x'; len])], short(len).collect()] {
                    check_write(&(0..depth).fold(calls, |calls, _| vec![Call::Message(calls)]));
                }
            }
        }
    }
}

#[test]
fn a_refused_call_of_the_writer_adds_nothing() {
    let mut out = [0; 16];
    let len = protobuf::write(&mut out, |out| {
        out.bool(1, true)?;
        assert_eq!(refusal(out.int32(0, 1)), Some((ErrorKind::Tag, 2)));
        assert_eq!(refusal(out.int32(1 << 29, 1)), Some((ErrorKind::Tag, 2)));
        assert_eq!(refusal(out.string(2, "fifteen bytes..")), Some((ErrorKind::Full, 2)));
        assert_eq!(refusal(out.repeated_fixed64(2, [1, 2])), Some((ErrorKind::Full, 2)));
        out.fixed64((1 << 29) - 1, 1)
    });
    assert_eq!(len, Ok(15));
    assert_eq!(out[..15], *b"\x08\x01\xf9\xff\xff\xff\x0f\x01\0\0\0\0\0\0\0");
}

#[test]
fn a_head_and_the_bytes_after_it_are_the_write_request_of_protoc() {
    let (fields, _) = fields(protobuf::read(FIXTURES));
    let Some(Value::Bytes(expected)) = fields
        .into_iter()
        .find_map(|(number, value)| (number == 14).then_some(value))
    else {
        panic!("the fixture has a `WriteRequest`");
    };
    let mut resource_name = "";
    last(&expected, |field| {
        let _: () = if field.number() == 1 {
            resource_name = field.string()?
        };
        Ok(())
    })
    .unwrap();
    let mut out = vec![0; expected.len()];
    let head = protobuf::write_head(&mut out, 10, 5, |out| {
        out.string(1, resource_name)?;
        out.int64(2, 1 << 32)?;
        out.bool(3, true)
    });
    out[head.unwrap()..].copy_from_slice(b"hello");
    assert_eq!(out, expected);
    let result = protobuf::write_head(&mut out, 10, 1 << 31, |_| Ok(()));
    assert_eq!(refusal(result), Some((ErrorKind::Length, 0)));
}
