# XML

```toml
[dependencies]
rscodec = { git = "https://github.com/loadingalias/rscodec", branch = "main", features = ["xml"] }
```

The `xml` feature reads one XML 1.0 (Fifth Edition) document from a slice, and writes one in UTF-8 into a slice. It allocates nothing.
The reader reads UTF-8, UTF-16, US-ASCII, ISO-8859-1 to 16, and windows-1250 to 1258, and it resolves namespaces.
It reads the internal subset of a document type definition (DTD) within your limits. It loads no external resources and does no validation against the DTD.
Each SIMD path gives the output, errors, and offsets of the portable reference.
[Run evidence](support.md#xml-reader-and-writer)

These examples use `main`. Version 0.2.2 refuses a DTD and keeps names as written.
To migrate, add `bindings_max`, `expansion_bytes_max`, and `entity_depth_max` to each `Limits` value.
Replace checks for `ErrorKind::Doctype` with [limits on expansion](#read-an-internal-dtd). Zero limits still allow a DOCTYPE.

## Read a Document

Pass one document, its limits, scratch slots, a conversion buffer, and a closure to `xml::read`. Call `reader.root()?` for the root element.
For UTF-8 without a DTD, lend `&mut []`. [Conversion](#read-other-encodings) and [rewritten text](#read-an-internal-dtd) share the buffer.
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

`text.raw()` gives the UTF-8 spelling. For a value that the DTD reader rewrites, it gives the normalized value.
Use `text.decode(&mut buf)?` for the characters.

- Each of `&lt;`, `&gt;`, `&amp;`, `&apos;`, and `&quot;`, and each numeric reference, gives its character.
- Each CR LF and each lone CR gives one line feed.
- In an attribute value, each tab, line feed, and carriage return as written gives one space. A reference such as `&#9;` keeps its character.

Text that needs no change borrows the input. Other text decodes into `buf`, which needs at most the length of the raw text.

## Resolve Namespaces

A declaration binds a prefix or the default namespace to a URI: `xmlns:p="urn:x"` or `xmlns="urn:x"`.
It applies to its own start tag, also to an attribute before it, and to the content of its element. A child can declare the prefix again.

- An element name with no prefix is in the default namespace. `xmlns=""` removes the default namespace.
- An attribute name with no prefix is in no namespace.
- The prefix `xml` is bound to `http://www.w3.org/XML/1998/namespace`.
- A declaration is an `Attribute` token in `http://www.w3.org/2000/xmlns/`.
- URIs compare by their decoded characters: `urn:&#x71;` equals `urn:q`.

The reader reads a whole start tag before its `Start` token, because a declaration can follow the attributes that it binds.

```rust
use rscodec::xml::{self, Limits, Slot, Token};

fn main() -> Result<(), xml::Error> {
    let input = br#"<feed xmlns="http://www.w3.org/2005/Atom"><link thr:count="5" xmlns:thr="http://purl.org/syndication/thread/1.0"/></feed>"#;
    let limits = Limits {
        input_bytes_max: 1024, depth_max: 8, name_bytes_max: 64, attributes_max: 8,
        text_bytes_max: 1024, bindings_max: 8, expansion_bytes_max: 0, entity_depth_max: 0,
    };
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

The reader refuses each break of a rule of Namespaces in XML 1.0:

| Kind | Cause |
| --- | --- |
| `Prefix` | No declaration in scope binds the prefix of the name, or an element name has the prefix `xmlns`. |
| `Binding` | The declaration declares `xmlns`, binds `xml` to another URI, binds another prefix or the default namespace to the URI of `xml` or `xmlns`, or binds a prefix to an empty URI. |
| `Name` | A colon is the first or last character of a name, a second colon, before a character that cannot start a name, or in an instruction target. |
| `Duplicate` | Two attributes of a tag have the same namespace and local name, with different prefixes. |

In one start tag, a refusal of XML 1.0 comes first. Then come an unbound element prefix, an unbound attribute prefix, and a repeated attribute.

## Read an Internal DTD

The reader checks element, notation, entity, and attribute-list declarations. The declarations give no tokens.
An internal parameter entity can supply complete declarations between declarations.
An internal general entity can supply text or balanced markup. Each token and error in that replacement gives the input offset of the outer reference.

A written attribute takes precedence. Defaults follow the written attributes in declaration order, at the offset of the start tag.
A default `xmlns` declaration binds names in that tag and its children. For a type other than `CDATA`, the reader also trims and combines spaces.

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
    xml::read(input, &limits, &mut [Slot::EMPTY; 8], &mut buf, |reader| {
        let item = reader.root()?;
        assert!(item.is("urn:shop", "item"));
        assert_eq!(item.attribute("tags").unwrap().decode(&mut [])?, "new large");
        Ok(())
    })
}
```

- `expansion_bytes_max` counts UTF-8 bytes before each replacement, including nested references, parameter entities, and each default supplied. An empty replacement costs one byte.
- `entity_depth_max` counts open entities. A first reference has depth one. Set both limits to zero to refuse expansion and defaults.
- The five predefined entities and numeric references need no expansion budget.
- An unused external identifier needs no data. A reference that needs an external resource gives `External`.
  After a parameter reference, a non-standalone document can lack a general entity declaration. Without an external subset, the reader keeps that reference in content as text.

A replacement that borrows its spelling needs no extra bytes.
For a rewrite, leave space after conversion for the UTF-8 document and each rewritten string. Tokens can borrow these strings after the call.
If the buffer fills, `Buffer` gives the offset. Increase the buffer within your memory budget and read the document again.

## Read Other Encodings

The reader finds the encoding as XML 1.0 section 4.3.3 and appendix F require:

1. A byte-order mark selects UTF-8 or UTF-16 in its byte order.
2. Without a mark, `<?` in UTF-16 selects UTF-16. Its declaration must then name `UTF-16`, `UTF-16LE`, or `UTF-16BE`.
3. Otherwise the `encoding` of the declaration selects the encoding. No declaration and no mark select UTF-8.

The reader accepts the IANA names and aliases of each encoding, in any case, for example `ISO-8859-1`, `latin1`, and `windows-1252`.
The byte tables are the mapping files of unicode.org. So ISO-8859-1 maps each byte to the character of its value, and windows-1252 does not map 0x81.

A document in UTF-16, or a single-byte document with a byte outside ASCII, converts to UTF-8 in the buffer. Tokens then borrow the buffer.
Three times the input length suffices for conversion. UTF-8 and ASCII need no conversion.
Each offset counts bytes of the input as written. The limits of names and text count bytes of the UTF-8 text that the tokens hold.

```rust
use rscodec::xml::{self, Limits, Slot, Token};

fn main() -> Result<(), xml::Error> {
    let input = b"<?xml version='1.0' encoding='ISO-8859-1'?><a>caf\xe9</a>";
    let limits = Limits {
        input_bytes_max: 1024, depth_max: 8, name_bytes_max: 64, attributes_max: 8,
        text_bytes_max: 1024, bindings_max: 8, expansion_bytes_max: 0, entity_depth_max: 0,
    };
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

Lend one `Slot` for each open element, for each attribute of one tag, and for each namespace declaration in scope: the largest sum of the three at one tag.
An S3 list page declares its namespace on the root, so it needs one slot more than its depth.
Count default attributes and namespace declarations too.
Add one slot per entity and declared attribute, plus the smaller of the entity count and `entity_depth_max`.
During DTD parsing, each open entity and each nested content group also needs a slot. These can reuse the slots for tags.
Initialize each slot with `Slot::EMPTY`. Too few slots give `ErrorKind::Scratch`.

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
They also write 1,823 W3C documents and read each back to the same elements, attributes, and text.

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
| `Entity` | An undeclared or unparsed entity, an external entity in an attribute, or an invalid predefined declaration. |
| `Recursive` | A reference leads back to an open entity. |
| `External` | The reference needs data outside the document. |
| `Encoding` | The declaration names an encoding that the reader does not read, or one that contradicts the byte-order mark. |
| `Unmapped` | The byte has no character in the encoding: an unmapped byte, a UTF-16 surrogate without its pair, or an odd last byte. |
| `Buffer` | The buffer has no room for the conversion or for a [DTD rewrite](#read-an-internal-dtd). |
| `Limit`, `Scratch`, `Output`, `Type` | A limit, the scratch, the buffer of a decode, or the type that the call reads. The writer gives `Type` for content in the wrong place. |
| `Full` | The writer has no room for the next bytes and the end tags of the open elements. |

## Conformance

The [test](../../tests/xml.rs) runs 1,965 cases of the [W3C XML Conformance Test Suite](https://www.w3.org/XML/Test/).
Of these, 1,867 give the catalog outcome, including all 48 namespace cases. Eighteen namespace cases have a DOCTYPE.
Of the cases with external files, 53 give `External` and 45 have an error in data the reader does not load.
The test excludes 270 XML 1.1 cases, 9 for a reader without namespaces, 309 for earlier editions, and 33 optional errors.

The encoding test starts with 3,078 XML files and the S3 page. For each UTF-8 source it can convert, it compares tokens, errors, and input offsets.
It checks 71,578 inputs in UTF-16 with and without a byte-order mark and in single-byte encodings that have the source characters.
Each byte of each single-byte encoding gave the character of its unicode.org mapping file.
