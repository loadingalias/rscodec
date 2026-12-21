# XML

```toml
[dependencies]
rscodec = { version = "0.2.2", features = ["xml"] }
```

The `xml` feature reads one XML 1.0 (Fifth Edition) document from a slice, and writes one in UTF-8 into a slice. It allocates nothing.
The reader reads UTF-8, UTF-16, US-ASCII, ISO-8859-1 to 16, and windows-1250 to 1258.
It checks each well-formedness constraint that applies without a DTD, and it refuses a DTD. So no entity expands and no external resource loads.
It resolves namespaces as Namespaces in XML 1.0 requires. [Resolve Namespaces](#resolve-namespaces)

Namespaces are on `main` and are not in a release yet. They change the tokens, `Limits`, and the scratch size of version 0.2.2, which keeps names as written.
The reader and writer use SIMD instructions where available. Each path gives the same output, errors, and offsets.
On Xeon and Graviton4, each read and write of UTF-8 took 0.14 to 0.84 times the time of the fastest rival that the comparison measured, also with namespaces. [Support](support.md#xml-reader-and-writer)

## Read a Document

Pass one document, its limits, scratch slots, a conversion buffer, and a closure to `xml::read`. Call `reader.root()?` for the root element.
A caller that reads only UTF-8 lends `&mut []` as the buffer. [Read Other Encodings](#read-other-encodings) gives its size.
Then `element.children()` gives each child element, and `element.text(&mut buf)?` gives the text of a leaf.
`element.is(namespace, local)` tells whether the element has that namespace URI and local name. `element.name()` gives the name as written.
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

`Start`, `End`, and `Attribute` give a `Name`. `name.as_str()` gives the name as written, `name.prefix()` its prefix, and `name.local()` its local name.
`name.namespace()` gives the namespace URI as a `Text`, or `None`. `name.is(namespace, local)` compares both, and an empty `namespace` matches no namespace.

A `Text` holds the text as written. `text.decode(&mut buf)?` gives its characters:

- Each of `&lt;`, `&gt;`, `&amp;`, `&apos;`, and `&quot;`, and each numeric reference, gives its character.
- Each CR LF and each lone CR gives one line feed.
- In an attribute value, each tab, line feed, and carriage return as written gives one space. A reference such as `&#9;` keeps its character.

Text that needs no change borrows the input. Other text decodes into `buf`, which needs at most the length of the raw text.

## Resolve Namespaces

A declaration binds a prefix, or the default namespace, to a URI: `xmlns:p="urn:x"` or `xmlns="urn:x"`.
The declaration is in scope in its own start tag, also for an attribute before it, and in the content of its element. A declaration in a child element hides it there.

- An element name with no prefix is in the default namespace in scope. `xmlns=""` takes the default namespace away.
- An attribute name with no prefix is in no namespace.
- The prefix `xml` is in `http://www.w3.org/XML/1998/namespace`, with no declaration.
- A declaration is also an `Attribute` token. `xmlns` and `xmlns:p` are in `http://www.w3.org/2000/xmlns/`.
- Two URIs are equal when their characters are equal after decoding. So `urn:&#x71;` and `urn:q` are one namespace.

A declaration can follow the attributes that it binds, so the reader reads a whole start tag before it gives its `Start` token.

```rust
use rscodec::xml::{self, Limits, Slot, Token};

fn main() -> Result<(), xml::Error> {
    let input = br#"<feed xmlns="http://www.w3.org/2005/Atom"><link thr:count="5" xmlns:thr="http://purl.org/syndication/thread/1.0"/></feed>"#;
    let limits = Limits { input_bytes_max: 1024, depth_max: 8, name_bytes_max: 64, attributes_max: 8, text_bytes_max: 1024, bindings_max: 8 };
    // In the tag of `link`: two open elements, two attributes, and two declarations.
    xml::visit(input, &limits, &mut [Slot::EMPTY; 6], &mut [], |_, token| {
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

The reader refuses a document that breaks a rule of Namespaces in XML 1.0:

| Kind | Cause |
| --- | --- |
| `Prefix` | No declaration in scope binds the prefix of the name, or an element name has the prefix `xmlns`. |
| `Binding` | The declaration declares `xmlns`, binds `xml` to another URI, binds another prefix or the default namespace to the URI of `xml` or `xmlns`, or binds a prefix to an empty URI. |
| `Name` | A colon is the first or last character of a name, a second colon, before a character that cannot start a name, or in an instruction target. |
| `Duplicate` | Two attributes of a tag have the same namespace and local name, with different prefixes. |

In a start tag, a refusal of XML 1.0 comes first. Then come an unbound prefix of the element, the first unbound prefix of an attribute, and a repeated attribute.
A document that uses a prefix with no declaration, such as `<CLF:host>`, gives `Prefix`. Version 0.2.2 reads it with names as written.

## Read Other Encodings

The reader finds the encoding as XML 1.0 section 4.3.3 and appendix F require:

1. A byte-order mark selects UTF-8 or UTF-16 in its byte order.
2. Without a mark, `<?` in UTF-16 selects UTF-16. Its declaration must then name `UTF-16`, `UTF-16LE`, or `UTF-16BE`.
3. Otherwise the `encoding` of the declaration selects the encoding. No declaration and no mark select UTF-8.

The reader accepts the IANA names and aliases of each encoding, in any case, for example `ISO-8859-1`, `latin1`, and `windows-1252`.
The byte tables are the mapping files of unicode.org. So ISO-8859-1 maps each byte to the character of its value, and windows-1252 does not map 0x81.

A document in UTF-16, or a single-byte document with a byte outside ASCII, converts to UTF-8 in the buffer. Tokens then borrow the buffer.
A buffer of three times the input length holds each document. A UTF-8 document and an ASCII document need no buffer.
Each offset counts bytes of the input as written. The limits of names and text count bytes of the UTF-8 text that the tokens hold.

```rust
use rscodec::xml::{self, Limits, Slot, Token};

fn main() -> Result<(), xml::Error> {
    let input = b"<?xml version='1.0' encoding='ISO-8859-1'?><a>caf\xe9</a>";
    let limits = Limits { input_bytes_max: 1024, depth_max: 8, name_bytes_max: 64, attributes_max: 8, text_bytes_max: 1024, bindings_max: 8 };
    let mut buf = vec![0; input.len() * 3];
    xml::visit(input, &limits, &mut [Slot::EMPTY; 1], &mut buf, |at, token| {
        if let Token::Text(text) = token {
            assert_eq!((at, text.raw()), (46, "café"));
        }
        Ok(())
    })
}
```

## Set the Limits

`Limits` bounds the input bytes, the open elements, the bytes of one name, the attributes of one tag, and the raw bytes of one text, value, CDATA section, comment, or instruction.
`bindings_max` bounds the namespace declarations in scope at one time: the `xmlns` attributes of the open elements.
A limit gives `ErrorKind::Limit` at the first byte past it. An input over `input_bytes_max` is refused before parsing.

## Size the Scratch

Lend one `Slot` for each open element, for each attribute of one tag, and for each namespace declaration in scope. That is the largest sum of the three at one tag.
For example, an S3 list page declares its namespace on the root, so it needs one slot more than its depth.
Initialize each slot with `Slot::EMPTY`. Too few slots give `ErrorKind::Scratch` at the start tag, the attribute, or the declaration.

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
The writer checks no namespace rule. Write the `xmlns` attribute of each prefix that you use, or the reader gives `Prefix`.
An element reserves room for its end tag. A short output gives `ErrorKind::Full`. A failed element restores the length from before it.
The [tests](../../tests/xml.rs) write this body, a `DeleteObjects` body of 1,000 keys, and an Azure `Put Block List` body of 50,000 IDs, and read each back.
They also write the 539 documents of the W3C suite that the reader accepts, and read each back to the same elements, attributes, and text.

## Errors

Each `xml::Error` has a kind and a byte offset. At the same offset, invalid UTF-8 comes before a syntax error.
From version 0.2.1, a byte after the root element that is not UTF-8, or not a character of XML, gives `Utf8` or `Character`. Version 0.2.0 accepted it.

| Kind | Cause |
| --- | --- |
| `Syntax` | The grammar does not allow the byte there: a second root, text outside the root, or `]]>` in text. |
| `End` | The input ends before the root element ends. |
| `Utf8` | The bytes are not UTF-8. |
| `Character` | A control character other than tab, line feed, and carriage return, U+FFFE, or U+FFFF, also through a reference. |
| `Name` | No name starts there, or a colon breaks a rule of namespaces. |
| `EndTag` | The end tag does not name the open element. |
| `Duplicate` | The attribute repeats a name of its tag, or its namespace and local name. |
| `Prefix`, `Binding` | A prefix with no declaration in scope, or a declaration that breaks a rule of namespaces. [Resolve Namespaces](#resolve-namespaces) |
| `Entity` | The reference names an entity other than the five that XML defines. |
| `Doctype` | The document has a document type declaration. |
| `Encoding` | The declaration names an encoding that the reader does not read, or one that contradicts the byte-order mark. |
| `Unmapped` | The byte has no character in the encoding: an unmapped byte, a UTF-16 surrogate without its pair, or an odd last byte. |
| `Buffer` | The conversion buffer cannot hold the UTF-8 form of the character. It comes before the first token. |
| `Limit`, `Scratch`, `Output`, `Type` | A limit, the scratch, the buffer of a decode, or the type that the call reads. The writer gives `Type` for content in the wrong place. |
| `Full` | The writer has no room for the next bytes and the end tags of the open elements. |

## Conformance

On 2026-12-20, the 1,965 tests of the [W3C XML Conformance Test Suite](https://www.w3.org/XML/Test/) that apply to this reader gave the outcome of their catalog.
They include 42 documents in UTF-16, one in ISO-8859-1, and the 48 tests of Namespaces in XML 1.0 and its errata.
The test leaves out 270 tests of XML 1.1, 9 for a reader without namespaces, 309 of editions before the fifth, and 33 optional errors.
A document with a DOCTYPE gives a refusal, also 18 of the namespace tests. [Test](../../tests/xml.rs)

Each of the 3,079 documents of the suite and the S3 page also gave the tokens and the refusal of its UTF-8 form, at the offsets of the input.
The test wrote each one in UTF-16 with and without a byte-order mark, and in each single-byte encoding that has its characters: 71,578 inputs.
Each byte of each single-byte encoding gave the character of its unicode.org mapping file.
