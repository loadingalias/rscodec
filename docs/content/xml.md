# XML

Read one XML 1.0 document or write one in UTF-8. Both operations use caller storage and allocate nothing.
The examples use `main` for namespaces and internal document type definitions (DTDs).

```toml
[dependencies]
rscodec = { git = "https://github.com/loadingalias/rscodec", branch = "main", features = ["xml"] }
```

[Read](#read-a-document) · [Write](#write-a-document) · [Limits](#set-the-limits) · [Errors](#errors) · [Platform support](support.md#xml-reader-and-writer)

## Migrate From 0.2.2

1. Add `bindings_max`, `expansion_bytes_max`, and `entity_depth_max` to `Limits`. [Size the scratch](#size-the-scratch) for namespace declarations and DTDs.
2. Use `name.is(uri, local)` to match a token by namespace. Use `name.as_str()` for the original spelling.
3. Remove checks for `ErrorKind::Doctype`. Zero expansion limits reject entity expansion and defaults. They still allow a DOCTYPE.

## Read a Document

Run the [S3 list example](../../examples/s3_list.rs) from the repository root. It checks that two objects total 434,246 bytes and the page has more results.

```sh
cargo run --locked --example s3_list --features xml
```

1. Call `xml::read(input, &limits, scratch, buf, |reader| ...)`. For UTF-8 without a DTD, pass `&mut []` as `buf`.
2. Call `reader.root()?`. Use `element.is(uri, local)` to match a name and `element.attribute("name")` to look up an attribute.
3. Call `element.children()` to visit child elements or `element.text(&mut out)?` to decode a leaf.

`children` skips text, comments, and instructions. `text` gives `Type` at the first child element.
`element.skip()?` checks the element and moves past it. After the closure succeeds, the reader checks the rest of the document.
Use `xml::Error::new(kind, element.offset())` to report an application error.

## Read the Tokens

`xml::visit` gives each token and its input byte offset. The callback can see tokens before a later error.
Each element gives `Start`, its `Attribute` tokens, its content, and `End`. Other tokens are `Text`, `Cdata`, `Comment`, and `Instruction`.

`Start`, `End`, and `Attribute` carry a `Name`. Use `prefix()`, `local()`, and `namespace()` to inspect it.
`namespace()` returns `Option<Text>`. Match a name without a namespace with `name.is("", local)`.

`text.raw()` gives the UTF-8 spelling, or the normalized value after a DTD rewrite.
`text.decode(&mut out)?` borrows unchanged text. Otherwise, `text.raw().len()` bytes suffice for `out`.
It decodes predefined and numeric references and normalizes physical line endings to a line feed.
In attributes, literal tabs and line endings become spaces. A character reference such as `&#9;` keeps its value.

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

The reader checks XML syntax before unbound prefixes, then checks for duplicate expanded names.
Two attributes with the same namespace URI and local name conflict even if their prefixes differ.

## Read an Internal DTD

The reader checks element, notation, entity, and attribute-list declarations. It emits no DTD tokens and does no DTD validation.
It loads no external resources. An unused external identifier is allowed. A reference that needs external data gives `External`.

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
    xml::read(input, &limits, &mut [Slot::EMPTY; 8], &mut buf, |reader| {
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

After a parameter reference, a non-standalone document can omit a general entity declaration.
Without an external subset, the reader keeps that unresolved reference in content as text.

The first rewrite copies the UTF-8 document into the space left after conversion. Reserve additional space for every rewritten string.
Tokens can borrow these strings after the call. A document that needs neither conversion nor rewriting needs no buffer.

## Read Other Encodings

The reader accepts UTF-8 and both byte orders of UTF-16.
It also accepts US-ASCII, ISO-8859-1 through 11 and 13 through 16, and windows-1250 through 1258.
Names and aliases ignore case. For example, `latin1` selects ISO-8859-1.

1. A byte-order mark selects UTF-8 or UTF-16.
2. Without a mark, `<?` in UTF-16 requires a matching encoding declaration.
3. Otherwise the declaration selects the encoding. The default is UTF-8.

UTF-16 and non-ASCII single-byte inputs convert to UTF-8 in `buf`. Three times the input length suffices for conversion.
The converted document must fit in `u32::MAX` bytes. The same bound applies to the document copy plus any [DTD rewrites](#read-an-internal-dtd).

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

| `Limits` field | What it counts |
| --- | --- |
| `input_bytes_max` | Input bytes before conversion. The reader checks this first. |
| `depth_max` | Open elements, including the root. |
| `name_bytes_max` | UTF-8 bytes in one name. |
| `attributes_max` | Attributes on one tag, including defaults and namespace declarations. |
| `text_bytes_max` | UTF-8 bytes in one text token, written value, CDATA section, comment, or instruction. |
| `bindings_max` | Namespace declarations in scope. |
| `expansion_bytes_max` | Total [replacement bytes](#read-an-internal-dtd) for the document. |
| `entity_depth_max` | Open entities. The first reference has depth one. |

## Size the Scratch

Initialize the scratch with `Slot::EMPTY`. Count the maximum simultaneous use.

- At each start tag, add open elements, attributes on that tag, and namespace declarations in scope. Count defaults too.
- Add one slot per entity and declared attribute. Reserve `min(entity_count, entity_depth_max)` slots for expansion.
- During DTD parsing, each open entity and nested content group needs a slot. These can reuse slots for tags.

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

The writer escapes `<`, `&`, `>`, and carriage return. In attributes it also escapes `"`, tab, and line feed.
It checks XML names and characters. Declare each prefix yourself. The writer does not check namespace bindings.
Each element reserves room for its end tag. If the element fails, the writer restores the previous length.

## Errors

Use `error.kind()` and `error.offset()`. Reader offsets count original input bytes, including after conversion.
Invalid UTF-8 takes precedence over syntax at the same byte.

| Kind | Cause or recovery |
| --- | --- |
| `Syntax`, `End` | Invalid XML syntax or an incomplete document or entity. |
| `Utf8`, `Character` | Invalid UTF-8 or a character outside XML 1.0, including through a reference. |
| `Name`, `EndTag` | Invalid name or a closing name that differs from the open element. |
| `Duplicate` | Two attributes have the same written or expanded name. |
| `Prefix`, `Binding` | Undeclared prefix, reserved namespace misuse, or an empty URI for a prefix. [Namespace rules](#resolve-namespaces) |
| `Entity` | Undeclared or unparsed entity, external entity in an attribute, or invalid predefined declaration. |
| `Recursive`, `External` | A reference leads back to an open entity or needs external data. |
| `Encoding`, `Unmapped` | Unsupported or contradictory encoding, unmapped byte, unpaired surrogate, or odd UTF-16 length. |
| `Limit` | Inspect the [limit](#set-the-limits) before increasing it. |
| `Scratch` | Lend more [slots](#size-the-scratch). |
| `Buffer` | Check the [conversion and rewrite sizes](#read-other-encodings) before retrying with a larger buffer. |
| `Output` | For decoded text, `offset()` gives the required buffer length. |
| `Type` | A child element interrupts leaf text, or the writer received content in the wrong place. |
| `Full` | The writer needs more space for the next bytes and all open end tags. |

## Conformance

The [test](../../tests/xml.rs) runs 1,965 cases of the [W3C XML Conformance Test Suite](https://www.w3.org/XML/Test/).
Of these, 1,867 give the catalog outcome, including all 48 namespace cases. Eighteen namespace cases have a DOCTYPE.
Of the cases with external files, 53 give `External` and 45 have an error in data the reader does not load.
The test excludes 270 XML 1.1 cases, 9 for a reader without namespaces, 309 for earlier editions, and 33 optional errors.

The tests compare 71,578 encoded inputs with their UTF-8 sources and check all 24 single-byte mappings.
The writer round-trips 1,823 documents with the same elements, attributes, and text.
