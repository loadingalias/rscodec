# XML

Read or write one XML 1.0 document, whole or in pieces. The reader handles namespaces, document type definitions (DTDs), and external entities. The writer gives UTF-8.
Each operation uses caller storage and allocates nothing.

```toml
[dependencies]
rscodec = { version = "0.4.1", features = ["xml"] }
```

[Read](#read-a-document) · [Read a secret](#read-a-secret-text) · [Read in pieces](#read-a-document-in-pieces) · [External entities](#read-external-entities) · [Write](#write-a-document) · [Write namespaces](#write-namespaces) · [Write in pieces](#write-a-document-in-pieces) · [Limits](#set-the-limits) · [Errors](#errors) · [Platform support](support.md) · [Speed](../../benches/README.md#results)

## Migrate From 0.2.2

1. Add `bindings_max`, `expansion_bytes_max`, and `entity_depth_max` to `Limits`. [Size the scratch](#size-the-scratch) for namespace declarations and DTDs. A `Slot` now takes 24 bytes, not 8.
2. Use `name.is(uri, local)` to match a token by namespace. Use `name.as_str()` for the original spelling.
3. Remove checks for `ErrorKind::Doctype`. Zero expansion limits reject entity expansion and defaults. They still allow a DOCTYPE.
4. Pass `None` for `external`, the new argument of `visit` and `read` before the closure. The reader then reads no external data.
   `Reader`, `Element`, and `Children` hold this callback, so they are not `Send` now.
5. Declare each prefix that you write. The writer now refuses an undeclared one. [Write namespaces](#write-namespaces)
6. Expect no token for a text that the end of the input cuts. The reader now gives only the `End` error.

## Read a Document

Run the [S3 list example](../../examples/s3_list.rs) from the repository root. It checks that two objects total 434,246 bytes and the page has more results.

```sh
cargo run --locked --example s3_list --features xml
```

1. Call `xml::read(input, &limits, scratch, buf, None, |reader| ...)`. For UTF-8 without a DTD, pass `&mut []` as `buf`.
2. Call `reader.root()?`. Use `element.is(uri, local)` to match a name and `element.attribute("name")` to look up an attribute.
3. Call `element.children()` to visit child elements or `element.text(&mut out)?` to decode a leaf.

`children` skips text, comments, and instructions. `text` gives `Type` at the first child element.
`element.skip()?` checks the element and moves past it. After the closure succeeds, the reader checks the rest of the document.
Use `xml::Error::new(kind, element.offset())` to report an application error.

## Read a Secret Text

An S3 Express [`CreateSession` response](https://docs.aws.amazon.com/AmazonS3/latest/API/API_CreateSession.html) holds a secret key and a session token.
Inside `with_dit`, read such a document with `xml::read_secret`. Then take each secret with `Element::text_secret`. Both calls need rscodec 0.4.2.
A reader of `xml::read` refuses `text_secret` with `PublicReader`.

```rust
use rscodec::{
    with_dit,
    xml::{self, Limits, Slot},
};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let response = b"<CreateSessionResult><Credentials><AccessKeyId>AKIAIOSFODNN7EXAMPLE</AccessKeyId>\
        <SecretAccessKey>wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY</SecretAccessKey>\
        <SessionToken>AQoEXAMPLEH4aoAH0gNCAPy</SessionToken></Credentials></CreateSessionResult>";
    let limits = Limits {
        input_bytes_max: 8192, depth_max: 3, name_bytes_max: 64, attributes_max: 1,
        text_bytes_max: 4096, bindings_max: 1, expansion_bytes_max: 0, entity_depth_max: 0,
    };
    let mut scratch = [Slot::EMPTY; 5];
    let (key, token) = with_dit(|dit| {
        xml::read_secret(dit, response, &limits, &mut scratch, |reader| {
            let (mut key, mut token) = (None, None);
            let mut results = reader.root()?.children();
            while let Some(credentials) = results.next()? {
                let mut fields = credentials.children();
                while let Some(field) = fields.next()? {
                    match field.local() {
                        "SecretAccessKey" => key = Some(field.text_secret(dit)?),
                        "SessionToken" => token = Some(field.text_secret(dit)?),
                        _ => field.skip()?,
                    }
                }
            }
            Ok((key, token))
        })
    })??;
    assert_eq!(key, Some("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"));
    assert_eq!(token, Some("AQoEXAMPLEH4aoAH0gNCAPy"));
    Ok(())
}
```

- No branch and no address depends on the printable ASCII characters of the secret text. The rest of the document is public, and so are the place and the length of the text.
- Take each secret with `text_secret`, also one that you do not need. `text`, `skip`, and the check of the rest of the document read public data.
- The text borrows the input. Clear the input after use, also after a failure.
- The element holds only the secret, in ASCII, with no reference, `>`, or carriage return. Any other content gives `Type` at its offset.
- The call takes no conversion buffer and no callback. UTF-16, other encodings with a byte outside ASCII, and an expanded entity give `Buffer`.
- The reader uses the portable kernel. It is slower than `xml::read`, so use it only for a document with a secret.

The claim does not cover WebAssembly. [Timing evidence](base64-and-hex.md#timing-evidence)

## Read the Tokens

`xml::visit` gives each token and its input byte offset. The callback can see tokens before a later error.
Each element gives `Start`, its `Attribute` tokens, its content, and `End`. Other tokens are `Text`, `Cdata`, `Comment`, and `Instruction`.

`Start`, `End`, and `Attribute` carry a `Name`. Use `prefix()`, `local()`, and `namespace()` to inspect it.
`namespace()` returns `Option<Text>`. Match a name without a namespace with `name.is("", local)`.

`text.raw()` gives the UTF-8 spelling, or the normalized value after a DTD rewrite.
`text.decode(&mut out)?` borrows unchanged text. Otherwise, `text.raw().len()` bytes suffice for `out`.
It decodes predefined and numeric references and normalizes physical line endings to a line feed.
In attributes, literal tabs and line endings become spaces. A character reference such as `&#9;` keeps its value.

## Read a Document in Pieces

A `Session` reads a document while it arrives. Each split into pieces gives the tokens, the offsets, and the error of one `visit` call.
The buffer holds the longest token, not the document.

Run the [stream example](../../examples/xml_stream.rs) from the repository root. It prints each key of an S3 `ListObjectsV2` page from standard input. This page has the key `a.txt`.

```sh
echo '<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Contents><Key>a.txt</Key></Contents></ListBucketResult>' |
  cargo run --locked --example xml_stream --features xml
```

1. Call `Session::new(&limits, scratch, buf)`. The [scratch](#size-the-scratch) has the slots that one call needs. `buf` can start empty.
2. Declare one callback for all calls: `let mut each = |at: usize, token: Token<'_>| ...`. For each piece, call `session.visit(&mut piece, None, &mut each)`. The call moves `piece` past the bytes that it read.
3. When a call gives the error `Token`, lend a buffer of `error.offset()` bytes with `session.grow(buf)`. Then repeat the call, with the same `piece` for `visit`.
4. After the last piece, call `session.finish(None, &mut each)`. It gives the tokens that wait. The document is complete only when this call succeeds.

After `finish` succeeds, the session can read the next document. Each other error is final, and `session.reset()` starts the next document after it.
The session keeps its limits and storage.

- Set a maximum length for the buffer. The reader checks the limits of a token at its end. So a token with no end asks for more room up to `input_bytes_max`.
- The buffer also holds the names and the namespace declarations of the open elements, and the DOCTYPE. After a DOCTYPE, a token can use half of the remaining space.
- When this text is longer than 16 KiB, a token can wait for a later piece or for `finish`. The wait needs room for at most 1/8 of the text.
- `input_bytes_max` counts all pieces. Tokens of earlier pieces can come before its error.
- The session can call `external` more than one time for one [external entity](#read-external-entities).
- A session gives tokens only. `xml::read` needs the whole document.

## Resolve Namespaces

A declaration applies to its whole start tag and its descendants. A child can bind the prefix again.
The reader checks all attributes before `Start`, so `xmlns:thr` can follow `thr:count`.

- `xmlns="urn:x"` sets the default namespace for unprefixed elements. `xmlns=""` clears it. Unprefixed attributes have no namespace.
- `xml` always means `http://www.w3.org/XML/1998/namespace`. Namespace declarations are attributes in `http://www.w3.org/2000/xmlns/`.
- Only `xml` can bind its reserved URI. You cannot rebind `xml`, declare `xmlns`, or assign the `xmlns` URI.
- The reader compares decoded URIs. For example, `urn:&#x71;` equals `urn:q`.

```rust
use rscodec::xml::{self, Limits, Slot, Token};

fn main() -> Result<(), xml::Error> {
    let input = br#"<feed xmlns="http://www.w3.org/2005/Atom"><link thr:count="5" xmlns:thr="http://purl.org/syndication/thread/1.0"/></feed>"#;
    let limits = Limits {
        input_bytes_max: 1024, depth_max: 8, name_bytes_max: 64, attributes_max: 8,
        text_bytes_max: 1024, bindings_max: 8, expansion_bytes_max: 0, entity_depth_max: 0,
    };
    // Two open elements, two attributes, and two namespace declarations need six slots.
    xml::visit(input, &limits, &mut [Slot::EMPTY; 6], &mut [], None, |_, token| {
        match token {
            Token::Start(name) if name.local() == "link" => assert!(name.is("http://www.w3.org/2005/Atom", "link")),
            Token::Attribute(name, _) if name.prefix() == Some("thr") => {
                assert!(name.is("http://purl.org/syndication/thread/1.0", "count"));
            }
            _ => {}
        }
        Ok(())
    })
}
```

The reader checks XML syntax before unbound prefixes, then checks for duplicate expanded names.
Two attributes with the same namespace URI and local name conflict even if their prefixes differ.

## Read an Internal DTD

The reader checks element, notation, entity, and attribute-list declarations. It emits no DTD tokens and does no DTD validation.
With `None` for `external`, it reads no external data. An unused external identifier is allowed.
A reference that needs external data gives `External`. [Read external entities](#read-external-entities)

An internal parameter entity can supply complete declarations. A general entity can supply text or balanced markup.
Tokens and errors in a replacement point to the outer reference.

Written attributes take precedence. Defaults follow them in declaration order at the start tag offset.
A default `xmlns` declaration binds names in the same tag and its children. For non-`CDATA` attributes, the reader trims and combines spaces.

```rust
use rscodec::xml::{self, Limits, Slot};

fn main() -> Result<(), xml::Error> {
    let input = br#"<!DOCTYPE p:item [
        <!ENTITY size "large">
        <!ATTLIST p:item xmlns:p CDATA "urn:shop" tags NMTOKENS "  new  &size; ">
    ]><p:item/>"#;
    let limits = Limits {
        input_bytes_max: 256, depth_max: 1, name_bytes_max: 16, attributes_max: 2,
        text_bytes_max: 64, bindings_max: 1, expansion_bytes_max: 32, entity_depth_max: 1,
    };
    let mut buf = [0; 288];
    xml::read(input, &limits, &mut [Slot::EMPTY; 13], &mut buf, None, |reader| {
        let item = reader.root()?;
        assert!(item.is("urn:shop", "item"));
        assert_eq!(item.attribute("tags").unwrap().decode(&mut [])?, "new large");
        Ok(())
    })
}
```

Each replacement costs its UTF-8 length, with a minimum of one byte.
The reader charges each level before use, including parameter entities and supplied defaults.
The five predefined entities and numeric references need no expansion budget.
A DTD can hold many declarations. A search for one takes at most four steps for each byte of its name, and four for its end.

After a parameter reference or an external subset that the reader read, a non-standalone document can omit a general entity declaration.
The reader keeps that unresolved reference in content as text. If an external subset stays unread, the reference gives `External`.

The first rewrite copies the UTF-8 document into the space left after conversion. Reserve additional space for every rewritten string.
Tokens can borrow these strings after the call. A document that needs neither conversion nor rewriting needs no buffer.

## Read External Entities

The reader does no I/O. Your callback gives the bytes of the external subset and of each external parsed entity.
Pass `Some(&mut callback)` as `external`. The callback takes an `ExternalId` and returns `Option<&[u8]>`.
The reader calls it after the internal subset for the external subset, and at the first reference to each entity.

Run the [entity example](../../examples/xml_entities.rs) from the repository root. A function gives an external DTD and one ISO-8859-1 entity.

```sh
cargo run --locked --example xml_entities --features xml
```

1. Read `id.system()` and `id.public()`. Both are as written. The reader resolves no relative reference.
2. For a relative system identifier, use `id.base()`. It gives the identifier of the entity that holds the declaration, or `None` for the document.
3. Return `Some(bytes)` from a source that you trust, or `None`.

The reader copies the bytes into `buf` before the next call, so tokens borrow `buf`. It accepts each [encoding](#read-other-encodings) and a text declaration.
It converts the entity to UTF-8 and gives one line feed for each line end. A refusal in an entity has the offset of the outer reference.
In an external entity, the reader also reads conditional sections and parameter references inside declarations.

### Bound External Data

Only the bytes that the callback returns enter the document. Decide in the callback what a document can load.
Match each identifier against a list of known entities. Do not pass an identifier to a file system or a network without that check.

- `None` acts as no callback. A reference that needs the data gives `External`.
- Each reference to an external entity costs the UTF-8 length of its text after the text declaration. The external subset costs its length one time.
- The external subset is one open entity for `entity_depth_max` while the reader reads it. An entity that it references needs a depth of two.
- With an expansion limit of zero, the reader refuses before it calls the callback. No external data enters.
- The callback runs one time for each entity. A second reference costs the budget again and no buffer space.
- `buf` holds the document and then each entity in UTF-8, with its text declaration. A short `buf` gives `Buffer` at the reference.
- A document with `standalone="yes"` cannot use an entity that only the external subset or a parameter entity declares. The reference gives `Entity`.

## Read Other Encodings

The reader accepts UTF-8 and both byte orders of UTF-16.
It also accepts US-ASCII, ISO-8859-1 through 11 and 13 through 16, and windows-1250 through 1258.
Names and aliases ignore case. For example, `latin1` selects ISO-8859-1.

1. A byte-order mark selects UTF-8 or UTF-16.
2. Without a mark, `<?` in UTF-16 requires a matching encoding declaration.
3. Otherwise the declaration selects the encoding. The default is UTF-8.

UTF-16 and non-ASCII single-byte inputs convert to UTF-8 in `buf`. Three times the input length suffices for conversion.
The converted document must fit in `u32::MAX` bytes. The same bound applies to the document copy plus any [DTD rewrites](#read-an-internal-dtd).
A [session](#read-a-document-in-pieces) converts each piece, so these sizes do not apply to it.

```rust
use rscodec::xml::{self, Limits, Slot, Token};

fn main() -> Result<(), xml::Error> {
    let input = b"<?xml version='1.0' encoding='ISO-8859-1'?><a>caf\xe9</a>";
    let limits = Limits {
        input_bytes_max: 1024, depth_max: 8, name_bytes_max: 64, attributes_max: 8,
        text_bytes_max: 1024, bindings_max: 8, expansion_bytes_max: 0, entity_depth_max: 0,
    };
    let mut buf = vec![0; input.len() * 3];
    xml::visit(input, &limits, &mut [Slot::EMPTY; 1], &mut buf, None, |at, token| {
        if let Token::Text(text) = token {
            assert_eq!((at, text.raw()), (46, "café"));
        }
        Ok(())
    })
}
```

## Set the Limits

| `Limits` field | What it counts |
| --- | --- |
| `input_bytes_max` | Input bytes before conversion. The reader checks this first. |
| `depth_max` | Open elements, including the root. |
| `name_bytes_max` | UTF-8 bytes in one name. |
| `attributes_max` | Attributes on one tag, including defaults and namespace declarations. |
| `text_bytes_max` | UTF-8 bytes in one text token, written value, CDATA section, comment, or instruction. |
| `bindings_max` | Namespace declarations in scope. |
| `expansion_bytes_max` | Total [replacement bytes](#read-an-internal-dtd) for the document, with each [external entity](#bound-external-data). |
| `entity_depth_max` | Open entities. The first reference has depth one. The external subset is one open entity. |

## Size the Scratch

Initialize the scratch with `Slot::EMPTY`. Count the maximum simultaneous use.

- At each start tag, add open elements, attributes on that tag, and namespace declarations in scope. Count defaults too.
- With a DTD, add two slots for each entity, each declared attribute, and each element with an attribute list. Reserve `min(entity_count, entity_depth_max)` slots for expansion.
- With a callback, add one more slot for each external parsed entity.
- During DTD parsing, each open entity and nested content group needs a slot. These can reuse slots for tags.

## Write a Document

`xml::write(out, |doc| ...)` writes one compact document and returns its length. Call `doc.element(name, |element| ...)` for the root.
In the closure, call `attribute` first, then `text`, `u64`, or `element` for each child. An element with no content closes as `<name/>`.
`doc.declaration()` writes `<?xml version="1.0" encoding="UTF-8"?>` before the root.
To write a document that is longer than your buffer, [write it in pieces](#write-a-document-in-pieces).

```rust
use rscodec::xml;

fn main() -> Result<(), xml::Error> {
    let mut out = [0; 256];
    let len = xml::write(&mut out, |doc| {
        doc.element("CompleteMultipartUpload", |upload| {
            upload.attribute("xmlns", "http://s3.amazonaws.com/doc/2006-03-01/")?;
            upload.element("Part", |part| {
                part.element("ETag", |etag| etag.text("\"a54357aff0632cce46d942af68356b38\""))?;
                part.element("PartNumber", |number| number.u64(1))
            })
        })
    })?;
    assert!(out[..len].ends_with(b"<PartNumber>1</PartNumber></Part></CompleteMultipartUpload>"));
    Ok(())
}
```

The writer escapes `<`, `&`, `>`, and carriage return. In attributes it also escapes `"`, tab, and line feed.
It checks names, characters, and [namespaces](#write-namespaces). Each element reserves room for its end tag.
A failed call leaves the element as it was before the call. So your closure can handle a refused value and continue.

### Write Namespaces

Declare a namespace with an attribute: `xmlns:p` for the prefix `p`, or `xmlns` for the default namespace.
A declaration applies to its element and to the content of that element. It can follow the names that it binds.

```rust
use rscodec::xml::{self, ErrorKind};

fn main() -> Result<(), xml::Error> {
    let mut out = [0; 256];
    let len = xml::write(&mut out, |doc| {
        doc.element("Grantee", |grantee| {
            grantee.attribute("xmlns:xsi", "http://www.w3.org/2001/XMLSchema-instance")?;
            grantee.attribute("xsi:type", "CanonicalUser")?;
            grantee.element("ID", |id| id.text("79a59df900b949e5"))
        })
    })?;
    assert!(out[..len].ends_with(b" xsi:type=\"CanonicalUser\"><ID>79a59df900b949e5</ID></Grantee>"));

    let error = xml::write(&mut out, |doc| doc.element("d:multistatus", |_| Ok(()))).unwrap_err();
    assert_eq!((error.kind(), error.offset()), (ErrorKind::Prefix, 0));
    Ok(())
}
```

The writer applies the [rules of the reader](#resolve-namespaces). It needs no scratch and has no limit on declarations. Each open element takes about 350 bytes of stack.

- An undeclared prefix gives `Prefix` at the end of its start tag: at the next `text`, `u64`, or `element`, or when the element ends.
- Two attributes with one namespace URI and local name give `Duplicate`, also with different prefixes.
- A declaration that breaks a rule gives `Binding`.

## Write a Document in Pieces

A `WriteSession` writes a document that is longer than its buffer. The pieces are the bytes of one `xml::write` call.

```rust
use rscodec::xml::WriteSession;
use std::io::Write;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    // A socket or a file takes the pieces in the same way.
    let mut body = Vec::new();
    let mut doc = WriteSession::new([0; 4096]);
    doc.open("CompleteMultipartUpload")?;
    doc.write(|upload| upload.attribute("xmlns", "http://s3.amazonaws.com/doc/2006-03-01/"))?;
    for number in 1..=10_000 {
        // Each part takes at most 90 bytes.
        if doc.room() < 90 {
            body.write_all(doc.take())?;
        }
        doc.write(|upload| {
            upload.element("Part", |part| {
                part.element("ETag", |etag| etag.text("\"a54357aff0632cce46d942af68356b38\""))?;
                part.element("PartNumber", |n| n.u64(number))
            })
        })?;
    }
    doc.close()?;
    body.write_all(doc.finish()?)?;
    assert!(body.ends_with(b"<PartNumber>10000</PartNumber></Part></CompleteMultipartUpload>"));
    Ok(())
}
```

1. Call `WriteSession::new(buf)` with a `Vec`, a boxed slice, an array, or `&mut` of one.
2. Call `doc.open(name)` for the root. `doc.write(|root| ...)` gives the cursor of `xml::write`. Write the attributes first.
3. Write each child in one `write` call. When `doc.room()` is less than the longest child, send `doc.take()` before the call.
4. Call `doc.close()`, then send `doc.finish()`. The document is complete only when `finish` succeeds. The session is then at the start of the next document.

A refused call changes nothing in the document. After `Full`, send `doc.take()` and repeat the call. The call runs your closure again, so take the next item of an iterator before the call.
If the output is empty, the buffer is too short: `doc.swap(&mut longer)` moves the session to a longer one.
`swap` also gives the filled buffer to a send operation that must own it. It returns the length of the output in that buffer.

To change a document while you read it, give each token to one call. `open` and `close` nest to any depth.

| Token | Call |
| --- | --- |
| `Start(name)` | `doc.open(name.as_str())` |
| `Attribute(name, value)` | `doc.write(\|e\| e.attribute(name.as_str(), value.decode(&mut buf)?))` |
| `Text(text)`, `Cdata(text)` | `doc.write(\|e\| e.text(text.decode(&mut buf)?))` |
| `End(_)` | `doc.close()` |

In the callback of `xml::visit` or of a reader session, check `doc.room()` and send the output before the call. An error that the callback returns ends the read.

- The buffer holds the output that you did not take. A start tag stays in the buffer until its element has content or ends.
- For each open element, the buffer also holds the end tag and each `p="uri"` that the element declares, with a `usize` for each of them.
- An escaped character takes at most 5 bytes in text and 6 in an attribute value. For an empty element, reserve the room of an end tag.
- Some requests need the length or the hash of the body in a header. Write the document two times with one session: count or hash the pieces, then send them.

## Errors

Use `error.kind()` and `error.offset()`. Reader offsets count original input bytes, including after conversion.
Writer offsets count the output bytes before the refused name, character, or write. In a session, they count from the start of the document.
Invalid UTF-8 takes precedence over syntax at the same byte.

| Kind | Cause or recovery |
| --- | --- |
| `Syntax`, `End` | Invalid XML syntax or an incomplete document or entity. |
| `Utf8`, `Character` | Invalid UTF-8 or a character outside XML 1.0, including through a reference. |
| `Name`, `EndTag` | Invalid name or a closing name that differs from the open element. |
| `Duplicate` | Two attributes have the same written or expanded name. |
| `Prefix`, `Binding` | Undeclared prefix, reserved namespace misuse, or an empty URI for a prefix. [Namespace rules](#resolve-namespaces) |
| `Entity` | Undeclared or unparsed entity, external entity in an attribute, or invalid predefined declaration. |
| `Recursive`, `External` | A reference leads back to an open entity, or needs external data that no callback gives. |
| `Encoding`, `Unmapped` | Unsupported or contradictory encoding, unmapped byte, unpaired surrogate, or odd UTF-16 length. |
| `Limit` | Inspect the [limit](#set-the-limits) before increasing it. |
| `Scratch` | Lend more [slots](#size-the-scratch). |
| `Buffer` | Check the [conversion and rewrite sizes](#read-other-encodings) and the [entity sizes](#bound-external-data) before retrying with a larger buffer. |
| `Token` | Lend the [session](#read-a-document-in-pieces) a buffer of `offset()` bytes, then repeat the call. |
| `Output` | For decoded text, `offset()` gives the required buffer length. |
| `Type` | A child element interrupts leaf text, a [secret text](#read-a-secret-text) has another form, or the writer received content in the wrong place. At offset zero, the written document has no complete root element. |
| `PublicReader` | `Element::text_secret` ran in a reader of `xml::read`. Read the document with `xml::read_secret`. |
| `Full` | The writer needs more space for the next bytes and all open end tags. A [session](#write-a-document-in-pieces) can continue. |

## Conformance

The reader gives the catalog outcome for all 1,965 cases of the [W3C XML Conformance Test Suite](https://www.w3.org/XML/Test/) that apply to it. [Test](../../tests/xml.rs)
The other cases are for XML 1.1 (270), for readers without namespaces (9), for earlier editions (309), or for optional errors (33).
A session gives the tokens, the offsets, and the error of one call for each XML file of the suite. The writer gives back the content of 1,823 of its documents.
