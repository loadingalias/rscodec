# XML

```toml
[dependencies]
rscodec = { version = "0.2.1", features = ["xml"] }
```

The `xml` feature reads one XML 1.0 (Fifth Edition) document in UTF-8 from a slice, and writes one into a slice. It allocates nothing.
It checks each well-formedness constraint that applies without a DTD, and it refuses a DTD. So no entity expands and no external resource loads.
The reader and writer use SIMD instructions where available. Each path gives the same output, errors, and offsets.
On Xeon and Graviton4, each read and write took 0.14 to 0.86 times the time of the fastest rival that the comparison measured. [Support](support.md#xml-reader-and-writer)

## Read a Document

Pass one document, its limits, scratch slots, and a closure to `xml::read`. Call `reader.root()?` for the root element.
Then `element.children()` gives each child element by name, and `element.text(&mut buf)?` gives the text of a leaf.
Text, comments, and instructions between child elements give nothing to `children`. An element that you do not read is checked and skipped.
After the closure succeeds, the reader checks the rest of the document.

The [S3 list example](../../examples/s3_list.rs) reads the sizes and the truncation flag of an S3 `ListObjectsV2` page:

```sh
cargo run --locked --example s3_list --features xml
```

`element.attribute("name")` gives the value of one attribute of the start tag. `element.skip()?` checks an element and moves past it.
`text` refuses an element that holds an element, with `ErrorKind::Type` at the child.
A decoder that refuses a valid document gives its own `xml::Error::new(kind, offset)`, for example at `element.offset()`.

An S3 error response has the root `Error`, with the children `Code`, `Message`, and `RequestId`.
An Azure `List Blobs` page can start with a byte-order mark, which the reader accepts. Its root `EnumerationResults` names the container in its attribute `ContainerName`.
The [tests](../../tests/xml.rs) read the published S3 list, an S3 error, and an Azure page.

## Read the Tokens

`xml::visit` calls a closure with each token and its byte offset, in input order:
`Start` and `End` with the element name, `Attribute`, `Text`, `Cdata`, `Comment`, and `Instruction`.
An empty-element tag gives `Start`, its attributes, and `End`. The closure can see tokens before a later error.

A `Text` holds the text as written. `text.decode(&mut buf)?` gives its characters:

- Each of `&lt;`, `&gt;`, `&amp;`, `&apos;`, and `&quot;`, and each numeric reference, gives its character.
- Each CR LF and each lone CR gives one line feed.
- In an attribute value, each tab, line feed, and carriage return as written gives one space. A reference such as `&#9;` keeps its character.

Text that needs no change borrows the input. Other text decodes into `buf`, which needs at most the length of the raw text.
Names stay as written. The reader resolves no namespace, so compare the local name, or the whole name with its prefix.

## Set the Limits

`Limits` bounds the input bytes, the open elements, the bytes of one name, the attributes of one tag, and the raw bytes of one text, value, CDATA section, comment, or instruction.
A limit gives `ErrorKind::Limit` at the first byte past it. An input over `input_bytes_max` is refused before parsing.

## Size the Scratch

Lend one `Slot` for each open element and for each attribute of one tag: the largest sum of the depth and the attributes of one tag.
Initialize each slot with `Slot::EMPTY`. Too few slots give `ErrorKind::Scratch` at the start tag or the attribute.

## Write a Document

`xml::write(out, |doc| ...)` writes one compact document and returns its length. Call `doc.element(name, |element| ...)` for the root.
In the closure, call `attribute` first, then `text`, `u64`, or `element` for each child. An element with no content closes as `<name/>`.
`doc.declaration()` writes `<?xml version="1.0" encoding="UTF-8"?>` before the root.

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

The writer escapes `<`, `&`, `>`, and carriage return in text and in values, and also `"`, tab, and line feed in values. So the reader gives each text and value back.
It refuses a bad name, a character outside XML 1.0, a repeated attribute, and content in the wrong place.
An element reserves room for its end tag. A short output gives `ErrorKind::Full`. A failed element restores the length from before it.
The [tests](../../tests/xml.rs) write this body, a `DeleteObjects` body of 1,000 keys, and an Azure `Put Block List` body of 50,000 IDs, and read each back.
They also write the 555 documents of the W3C suite that the reader accepts, and read each back to the same elements, attributes, and text.

## Errors

Each `xml::Error` has a kind and a byte offset. At the same offset, invalid UTF-8 comes before a syntax error.
From version 0.2.1, a byte after the root element that is not UTF-8, or not a character of XML, gives `Utf8` or `Character`. Version 0.2.0 accepted it.

| Kind | Cause |
| --- | --- |
| `Syntax` | The grammar does not allow the byte there: a second root, text outside the root, or `]]>` in text. |
| `End` | The input ends before the root element ends. |
| `Utf8` | The bytes are not UTF-8. |
| `Character` | A control character other than tab, line feed, and carriage return, U+FFFE, or U+FFFF, also through a reference. |
| `Name` | No name starts there. |
| `EndTag` | The end tag does not name the open element. |
| `Duplicate` | The attribute repeats a name of its tag. |
| `Entity` | The reference names an entity other than the five that XML defines. |
| `Doctype` | The document has a document type declaration. |
| `Encoding` | The declaration names an encoding other than UTF-8. |
| `Limit`, `Scratch`, `Output`, `Type` | A limit, the scratch, the buffer of a decode, or the type that the call reads. The writer gives `Type` for content in the wrong place. |
| `Full` | The writer has no room for the next bytes and the end tags of the open elements. |

## Conformance

On 2026-12-18, the 1,926 tests of the [W3C XML Conformance Test Suite](https://www.w3.org/XML/Test/) that apply to this reader gave the outcome of their catalog.
The test leaves out 270 tests of XML 1.1, 48 of namespaces, 309 of editions before the fifth, and 33 optional errors.
A document with a DOCTYPE, or in an encoding other than UTF-8, gives a refusal. [Test](../../tests/xml.rs)
