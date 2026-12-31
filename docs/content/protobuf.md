# Protocol Buffers

Read or write the binary encoding of one Protocol Buffers message. You write one struct and two short functions for each message, with no code generation and no build step.
The codec allocates nothing. Strings and bytes borrow the input, and the writer fills your buffer.

```toml
[dependencies]
rscodec = { version = "0.4.1", features = ["protobuf"] }
```

With stable Rust, `protobuf` needs rscodec 0.4.2.

[Declarations](#translate-a-declaration) · [Read](#read-a-message) · [Write](#write-a-message) · [Read in pieces](#read-a-message-in-pieces) · [Long last field](#write-a-long-last-field) · [Limits](#set-the-limits) · [Errors](#errors) · [Migrate from prost or buffa](#migrate-from-prost-or-buffa) · [Platform support](support.md) · [Speed](../../benches/README.md#results)

## Translate a Declaration

The method names are the type names of the `.proto` file. Read each field in a `match` on its number, and write the fields in the order of their numbers:

| Declaration | Read | Write |
| --- | --- | --- |
| `int64 size = 2;` | `self.size = field.int64()?` | `out.int64(2, self.size)?` |
| `optional int64 size = 2;`, or a member of a `oneof` | `self.size = Some(field.int64()?)` | `out.optional_int64(2, self.size)?` |
| `repeated int64 sizes = 2;` | `self.sizes.extend(field.repeated_int64()?)` | `out.repeated_int64(2, &self.sizes)?` |
| `string name = 1;` | `self.name = field.string()?` | `out.string(1, self.name)?` |
| `repeated string names = 1;` | `self.names.push(field.string()?)` | `out.repeated_string(1, &self.names)?` |
| `Digest digest = 3;` | `self.digest.get_or_insert_default().read(field.message()?)?` | `out.message(3, \|out\| digest.write(out))?`, when it is set |
| `repeated Digest digests = 3;` | `self.digests.push_mut(Digest::default()).read(field.message()?)?` | `out.message(3, \|out\| digest.write(out))?` for each one |
| An enum | As `int32` | As `int32` |
| `map<string, int64> sizes = 4;` | `field.message()?`, with the key in field 1 and the value in field 2 | `out.message(4, …)`, with the `optional_` methods for both fields |

The method names of the other types have the same form. `bytes` works as `string`.
Use the method of the declared type. A `sint64` that you read as `int64` gives a wrong number and no error, because the encoding does not name the type.

## Read a Message

Run the [REAPI example](../../examples/reapi_digests.rs) from the repository root. It writes a `FindMissingBlobsRequest` of 146 bytes and reads it back.

```sh
cargo run --locked --example reapi_digests --features protobuf
```

1. Give each message a `read(&mut self, message)` function that starts from the default value.
2. Call `message.next()?` until it gives `None`, and match `field.number()`.
3. Take the value with the method of its type. Leave the field out of the `match` to skip it.
4. Pass `protobuf::read(input)` to the `read` function of the outermost message.

This form gives the rules of the encoding. The last value of a field wins, a nested message that occurs again merges, and an absent field keeps its default.
Use the struct only after `read` succeeds, because a late error leaves the earlier values in it. The function can return your own error type, if that type converts from `protobuf::Error`.

A `repeated_` method takes a packed field or one separate value, as each parser must. It checks the whole field first.
So the values need no `?`, and `len()` gives their count before you store one.

The reader checks a skipped byte field only for its length: not its text, and not the fields of a nested message.
It skips each group. No method reads the fields of a group, which proto2 and the `DELIMITED` fields of editions use.

## Write a Message

`protobuf::write(&mut buffer, |out| ...)` gives the length of the message. Use only that prefix of the buffer.

| Method | What it writes |
| --- | --- |
| `int64(2, value)` | Nothing for the default value, as proto3 requires for a field with no label |
| `optional_int64(2, value)` | Each `Some`, also with the default value |
| `repeated_int64(2, values)` | One packed field. No values write nothing |
| `repeated_string(1, values)` | One field for each value, also an empty one |
| `message(3, ...)` | The nested message, also an empty one |

With the fields in the order of their numbers, the bytes are those of `protoc --deterministic_output`. A REAPI digest needs this form.
Sort the entries of a `map` by key for the same bytes on each run.

A buffer of the exact length is enough. A number takes at most 15 bytes. A string, a byte field, a nested message, or a packed field takes at most 10 bytes and its content.
A shorter buffer gives `Full`. If you do not know the length, keep one buffer for many messages and let it grow:

```rust
use rscodec::protobuf::{self, ErrorKind};

fn main() -> Result<(), protobuf::Error> {
    let text = "x".repeat(5000);
    let mut buffer = vec![0; 4096];
    let len = loop {
        match protobuf::write(&mut buffer, |out| out.string(1, &text)) {
            Err(error) if error.kind() == ErrorKind::Full => buffer.resize(2 * buffer.len(), 0),
            result => break result?,
        }
    };
    // One byte of tag, two bytes of length, and the text.
    assert_eq!(len, 5003);
    Ok(())
}
```

A refused call adds nothing to the message. So you can fill a batch until `Full`, and send what the buffer holds.

## Read a Message in Pieces

A `Session` reads a message that arrives in pieces of any size. It gives each number whole, and each byte field in parts, with no copy.
So a field of almost 2 GiB needs no buffer. The session takes at most 464 bytes.

Run the [stream example](../../examples/protobuf_stream.rs) from the repository root. It prints `hello`, the `data` of a ByteStream `ReadResponse` in a gRPC body.

```sh
printf '\0\0\0\0\7\x52\5hello' | cargo run --locked --example protobuf_stream --features protobuf
```

1. Call `Session::new(len)` with the length of the message. The framing gives it, for example the prefix of a gRPC message.
2. For each piece, call `session.next(&mut piece)?` until it gives `None`. The call moves `piece` past the bytes that it read.
3. Match `part.number()`. Take `part.bytes()?`, or a number with the method of its type. `part.left()` counts the bytes of the field that are still to come.
4. After the last piece, call `session.finish()?`. The message is complete only when this call succeeds.

Each split gives the fields, the errors, and the offsets of one call.
The first part of a field gives its whole length, `part.bytes()?.len() + part.left()`, before you store a byte.

A nested message, a string, and a packed field are byte fields here. Read a long nested message with a second session. Collect a short one, and use `protobuf::read`.
A session does not check that a string is UTF-8.

## Write a Long Last Field

`protobuf::write_head` writes a message up to the content of its last field. Then put the content after it, for example directly from a file:

```rust
use std::{fs::File, io::Read as _};

use rscodec::protobuf;

/// `message WriteRequest { string resource_name = 1; int64 write_offset = 2; bool finish_write = 3; bytes data = 10; }`
fn write_request(name: &str, offset: i64, count: usize, file: &mut File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let head = protobuf::write_head(buffer, 10, count, |out| {
        out.string(1, name)?;
        out.int64(2, offset)
    })
    .map_err(std::io::Error::other)?;
    let data = buffer.get_mut(head..head + count).ok_or(std::io::ErrorKind::InvalidInput)?;
    file.read_exact(data)?;
    Ok(head + count)
}
```

You can also send the head and the content from two buffers. The result is one valid message.

## Set the Limits

- **Input:** bound the length of each message before you read it. gRPC refuses more than 4 MiB by default.
- **Lists:** bound each list that you keep. Two bytes of input can add one element, and its struct can take hundreds of bytes. Check `len()` of a `repeated_` method before you extend a list.
- **Depth:** the reader and the writer refuse the 101st nested message with `Depth`, as the C++ and Java parsers do. Your `read` functions use one stack frame for each level.
- **Length:** each length is less than 2 GiB, as in each official parser.

The codec branches on the data. Do not use it for a secret whose timing an attacker can measure.

## Errors

`error.kind()` gives the cause, and `error.offset()` its byte offset in the outermost message. An error holds no byte of the input.

| Kind | Meaning |
| --- | --- |
| `Tag` | A field number of 0, a wire type of 6 or 7, or a tag of more than 32 bits. The writer: a field number of 0 or above 536,870,911. |
| `Varint` | A number of more than 64 bits |
| `Length` | A length of 2 GiB or more |
| `End` | The message ends before a tag, a number, a byte field, or a group is complete. |
| `Group` | The end of a group that did not start in this message |
| `Utf8` | A string that is not UTF-8. The offset is that of its first wrong byte. |
| `Depth` | The 101st nested message or group |
| `Type` | The value has another wire type than the method. The field stays unread, so you can continue as for an unknown field. |
| `Full` | The writer needs a longer buffer. The offset is the length that it wrote, with its room for the lengths of the open messages. |

After an error, the reader is as it was before the call. A session gives the same error again.

The reader gives the results of the binary cases in the official [conformance suite](https://github.com/protocolbuffers/protobuf/tree/v37.0/conformance) at v37.0.
The cases that write unknown fields back are not among them, because your struct does not hold these fields.

## Migrate From prost or buffa

1. Write a struct with the fields that you use. Leave out the other fields, because the reader skips them.
2. Replace `Message::decode(bytes)` with `value.read(protobuf::read(&bytes))`. The strings and the bytes now borrow the input.
3. Replace `encode_to_vec()` with `protobuf::write` into a buffer that you keep. It returns the length, so there is no `encoded_len`.
4. Remove `prost-build` or `buffa-build`, `protoc`, and the generated files.
5. Compare the bytes of both encoders for your messages. They are equal when you write the fields in the order of their numbers.

Keep the generator if you need the JSON or text form, extensions by name, or the unknown fields of a message that you pass on.
