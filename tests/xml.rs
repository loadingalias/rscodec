//! The XML reader against XML 1.0 (Fifth Edition) and the published S3 and Azure responses. Each
//! expected value comes from a production of the specification or from the published example.

#![cfg(feature = "xml")]

use rscodec::xml::{self, Error, ErrorKind, Limit, Limits, Name, Slot, Token};

const LIMITS: Limits = Limits {
    input_bytes_max: 1 << 20,
    depth_max: 64,
    name_bytes_max: 64,
    attributes_max: 16,
    text_bytes_max: 1 << 16,
    bindings_max: 16,
};

/// A name as written, then its decoded namespace URI in parentheses.
fn named(name: Name<'_>, buf: &mut [u8]) -> Result<String, Error> {
    Ok(match name.namespace() {
        Some(uri) => format!("{} ({})", name.as_str(), uri.decode(buf)?),
        None => name.as_str().to_owned(),
    })
}

/// Each token with its offset, as `offset kind name text`, with text decoded.
fn tokens(input: &[u8], limits: &Limits, scratch: &mut [Slot]) -> Result<Vec<String>, Error> {
    let mut out = Vec::new();
    let mut buf = [0; 256];
    xml::visit(input, limits, scratch, &mut vec![0; input.len() * 3], |at, token| {
        out.push(match token {
            Token::Start(name) => format!("{at} start {}", named(name, &mut buf)?),
            Token::Attribute(name, value) => {
                format!("{at} attribute {} {}", named(name, &mut buf)?, value.decode(&mut buf)?)
            }
            Token::End(name) => format!("{at} end {}", named(name, &mut buf)?),
            Token::Text(text) => format!("{at} text {}", text.decode(&mut buf)?),
            Token::Cdata(text) => format!("{at} cdata {}", text.decode(&mut buf)?),
            Token::Comment(text) => format!("{at} comment {text}"),
            Token::Instruction(target, data) => format!("{at} instruction {target} {data}"),
        });
        Ok(())
    })?;
    Ok(out)
}

fn refusal(input: &[u8], limits: &Limits, slots: usize) -> (ErrorKind, usize) {
    let error = tokens(input, limits, &mut vec![Slot::EMPTY; slots]).expect_err("the document is refused");
    (error.kind(), error.offset())
}

#[test]
fn each_token_has_its_offset_and_its_decoded_text() {
    let input = br#"<?xml version="1.0"?><a x="1" y='&lt;'>t&amp;u<b/><![CDATA[c]]><!--k--><?p d?></a>"#;
    let expected = [
        "21 start a",
        "24 attribute x 1",
        "30 attribute y <",
        "39 text t&u",
        "46 start b",
        "48 end b",
        "50 cdata c",
        "63 comment k",
        "71 instruction p d",
        "78 end a",
    ];
    assert_eq!(
        tokens(input, &LIMITS, &mut [Slot::EMPTY; 4]),
        Ok(expected.map(String::from).to_vec())
    );
}

#[test]
fn line_ends_and_attribute_whitespace_decode_as_xml_requires() {
    // Section 2.11 turns CR LF and a lone CR into LF. Section 3.3.3 turns each whitespace character
    // of a value into a space, but not one that a reference gives.
    let input = b"<a v=\"x\ty\r\nz&#9;\">p\r\nq\rr</a>";
    let expected = ["0 start a", "3 attribute v x y z\t", "18 text p\nq\nr", "24 end a"];
    assert_eq!(
        tokens(input, &LIMITS, &mut [Slot::EMPTY; 2]),
        Ok(expected.map(String::from).to_vec())
    );
}

#[test]
fn each_well_formedness_constraint_refuses_at_its_offset() {
    let cases: &[(&[u8], ErrorKind, usize)] = &[
        (b"<a></b>", ErrorKind::EndTag, 3),
        // A check of the length alone accepts this end tag.
        (b"<ab></ba>", ErrorKind::EndTag, 4),
        (b"<a b=\"1\" b=\"2\"/>", ErrorKind::Duplicate, 9),
        (b"<a c=\"1\" b=\"2\" a=\"3\" b=\"4\"/>", ErrorKind::Duplicate, 21),
        (b"<a b=\"1\"c=\"2\"/>", ErrorKind::Syntax, 8),
        (b"<a b=\"<\"/>", ErrorKind::Syntax, 6),
        (b"<a>&foo;</a>", ErrorKind::Entity, 3),
        (b"<a>&amp</a>", ErrorKind::Syntax, 3),
        (b"<a>&#0;</a>", ErrorKind::Character, 3),
        (b"<a>&#xD800;</a>", ErrorKind::Character, 3),
        (b"<a>&#x110000;</a>", ErrorKind::Character, 3),
        (b"<a>]]></a>", ErrorKind::Syntax, 3),
        (b"<a>\x01</a>", ErrorKind::Character, 3),
        (b"<a>\xef\xbf\xbe</a>", ErrorKind::Character, 3),
        (b"<a>\xff</a>", ErrorKind::Utf8, 3),
        (b"<a/>\xff", ErrorKind::Utf8, 4),
        (b"<a/> \x01", ErrorKind::Character, 5),
        (b"<!-- a -- b --><a/>", ErrorKind::Syntax, 9),
        (b"<!-- a ---><a/>", ErrorKind::Syntax, 9),
        (b"<!DOCTYPE a><a/>", ErrorKind::Doctype, 0),
        (
            b"<?xml version=\"1.0\" encoding=\"Shift_JIS\"?><a/>",
            ErrorKind::Encoding,
            30,
        ),
        (b"<?xml version=\"2.0\"?><a/>", ErrorKind::Syntax, 15),
        (b"<?xml encoding=\"UTF-8\"?><a/>", ErrorKind::Syntax, 6),
        (
            b"<?xml version=\"1.0\" standalone=\"yes\" encoding=\"UTF-8\"?><a/>",
            ErrorKind::Syntax,
            37,
        ),
        (b" <?xml version=\"1.0\"?><a/>", ErrorKind::Syntax, 3),
        (b"<?XML version=\"1.0\"?><a/>", ErrorKind::Syntax, 2),
        (b"<a/><b/>", ErrorKind::Syntax, 4),
        (b"x<a/>", ErrorKind::Syntax, 0),
        (b"<a/>x", ErrorKind::Syntax, 4),
        (b"<1/>", ErrorKind::Name, 1),
        (b"<a>", ErrorKind::End, 3),
        (b"", ErrorKind::End, 0),
        (b"<a><![CDATA[x</a>", ErrorKind::End, 17),
    ];
    for &(input, kind, offset) in cases {
        assert_eq!(
            refusal(input, &LIMITS, 8),
            (kind, offset),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
}

#[test]
fn each_limit_refuses_at_the_first_byte_past_it() {
    let limits = |change: fn(&mut Limits)| {
        let mut limits = LIMITS;
        change(&mut limits);
        limits
    };
    let cases: &[(&[u8], Limits, ErrorKind, usize)] = &[
        (
            b"<a/>",
            limits(|l| l.input_bytes_max = 3),
            ErrorKind::Limit(Limit::InputBytes),
            3,
        ),
        (
            b"<a><b/></a>",
            limits(|l| l.depth_max = 1),
            ErrorKind::Limit(Limit::Depth),
            3,
        ),
        (
            b"<abc/>",
            limits(|l| l.name_bytes_max = 2),
            ErrorKind::Limit(Limit::NameBytes),
            3,
        ),
        (
            b"<a x=\"1\" y=\"2\"/>",
            limits(|l| l.attributes_max = 1),
            ErrorKind::Limit(Limit::Attributes),
            9,
        ),
        (
            b"<a>abc</a>",
            limits(|l| l.text_bytes_max = 2),
            ErrorKind::Limit(Limit::TextBytes),
            5,
        ),
        (
            b"<a><!--abc",
            limits(|l| l.text_bytes_max = 2),
            ErrorKind::Limit(Limit::TextBytes),
            9,
        ),
        (
            b"<a xmlns:p=\"u\" xmlns:q=\"v\"/>",
            limits(|l| l.bindings_max = 1),
            ErrorKind::Limit(Limit::Bindings),
            15,
        ),
    ];
    for (input, limits, kind, offset) in cases {
        assert_eq!(
            refusal(input, limits, 8),
            (*kind, *offset),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
    // A document at each limit, with the scratch that it needs, passes.
    let at_limits = Limits {
        input_bytes_max: 29,
        depth_max: 2,
        name_bytes_max: 3,
        attributes_max: 1,
        text_bytes_max: 3,
        bindings_max: 0,
    };
    tokens(b"<abc x=\"123\"><b>abc</b></abc>", &at_limits, &mut [Slot::EMPTY; 2]).unwrap();
    // One slot for the element, and none for its attribute.
    assert_eq!(refusal(b"<a x=\"1\"/>", &LIMITS, 1), (ErrorKind::Scratch, 3));
    // A declaration needs a slot of its own while its element is open: three for this document.
    let declared = b"<a xmlns:p=\"u\"><p:b/></a>";
    assert_eq!(refusal(declared, &LIMITS, 2), (ErrorKind::Scratch, 3));
    tokens(declared, &LIMITS, &mut [Slot::EMPTY; 3]).unwrap();
}

#[test]
fn each_name_takes_the_namespace_of_its_scope() {
    // A declaration binds its element, each attribute of its tag also before it, and the content, until the end tag.
    // `xmlns=""` takes the default away. An attribute with no prefix is in no namespace.
    let input = br#"<r xmlns="urn:d" xmlns:p="urn:p"><p:a p:x="1" y="2"/><b xmlns="" xml:lang="en"><c/></b><d q:z="3" xmlns:p="urn:q" xmlns:q="urn:&#x71;"><p:e/></d><p:f/></r>"#;
    let expected = [
        "0 start r (urn:d)",
        "3 attribute xmlns (http://www.w3.org/2000/xmlns/) urn:d",
        "17 attribute xmlns:p (http://www.w3.org/2000/xmlns/) urn:p",
        "33 start p:a (urn:p)",
        "38 attribute p:x (urn:p) 1",
        "46 attribute y 2",
        "51 end p:a (urn:p)",
        "53 start b",
        "56 attribute xmlns (http://www.w3.org/2000/xmlns/) ",
        "65 attribute xml:lang (http://www.w3.org/XML/1998/namespace) en",
        "79 start c",
        "81 end c",
        "83 end b",
        "87 start d (urn:d)",
        "90 attribute q:z (urn:q) 3",
        "98 attribute xmlns:p (http://www.w3.org/2000/xmlns/) urn:q",
        "114 attribute xmlns:q (http://www.w3.org/2000/xmlns/) urn:q",
        "135 start p:e (urn:q)",
        "139 end p:e (urn:q)",
        "141 end d (urn:d)",
        "145 start p:f (urn:p)",
        "149 end p:f (urn:p)",
        "151 end r (urn:d)",
    ];
    // In the tag of `d`: two open elements, three attributes, and four declarations.
    assert_eq!(
        tokens(input, &LIMITS, &mut [Slot::EMPTY; 9]),
        Ok(expected.map(String::from).to_vec())
    );
}

#[test]
fn each_namespace_constraint_refuses_at_its_offset() {
    const XML: &str = "http://www.w3.org/XML/1998/namespace";
    const XMLNS: &str = "http://www.w3.org/2000/xmlns/";
    let cases: Vec<(String, Option<(ErrorKind, usize)>)> = vec![
        // A prefix needs a declaration in scope. A declaration of a sibling is out of scope.
        ("<p:a/>".into(), Some((ErrorKind::Prefix, 1))),
        ("<a p:x='1'/>".into(), Some((ErrorKind::Prefix, 3))),
        ("<r><a xmlns:p='u'/><p:b/></r>".into(), Some((ErrorKind::Prefix, 20))),
        ("<xmlns:a/>".into(), Some((ErrorKind::Prefix, 1))),
        // A name with a colon is two names with no colon, and an instruction target has none.
        ("<a:b:c/>".into(), Some((ErrorKind::Name, 4))),
        ("<:a/>".into(), Some((ErrorKind::Name, 1))),
        ("<a:/>".into(), Some((ErrorKind::Name, 2))),
        ("<a:1/>".into(), Some((ErrorKind::Name, 2))),
        ("<a b:c:d='1'/>".into(), Some((ErrorKind::Name, 6))),
        ("<a xmlns:='u'/>".into(), Some((ErrorKind::Name, 8))),
        ("<?a:b c?><a/>".into(), Some((ErrorKind::Name, 3))),
        // `xml` binds only its own URI, `xmlns` none, and no other prefix binds either URI or an empty one.
        (format!("<a xmlns:xml='{XML}'/>"), None),
        ("<a xmlns:xml='urn:x'/>".into(), Some((ErrorKind::Binding, 3))),
        (format!("<a xmlns:xmlns='{XMLNS}'/>"), Some((ErrorKind::Binding, 3))),
        (format!("<a xmlns:p='{XML}'/>"), Some((ErrorKind::Binding, 3))),
        (format!("<a xmlns:p='{XMLNS}'/>"), Some((ErrorKind::Binding, 3))),
        (format!("<a xmlns='{XML}'/>"), Some((ErrorKind::Binding, 3))),
        (format!("<a xmlns='{XMLNS}'/>"), Some((ErrorKind::Binding, 3))),
        ("<a xmlns:p=''/>".into(), Some((ErrorKind::Binding, 3))),
        // A URI compares by its characters after references decode.
        (
            "<a xmlns:p='http://www.w3.org/XML/1998/namespac&#x65;'/>".into(),
            Some((ErrorKind::Binding, 3)),
        ),
        // Two attributes cannot have one namespace and local part, also with declarations after them.
        (
            "<a xmlns:p='u' xmlns:q='u' p:x='1' q:x='2'/>".into(),
            Some((ErrorKind::Duplicate, 35)),
        ),
        (
            "<a p:x='1' q:x='2' xmlns:p='u' xmlns:q='&#x75;'/>".into(),
            Some((ErrorKind::Duplicate, 11)),
        ),
        ("<a xmlns:p='u' xmlns:q='v' p:x='1' q:x='2'/>".into(), None),
        ("<a xmlns='u' xmlns:p='u' x='1' p:x='2'/>".into(), None),
        // A tag with no declaration takes each namespace from the scope of its parent, with the same refusals.
        (
            "<r xmlns:p='u' xmlns:q='u'><a p:x='1' q:x='2'/></r>".into(),
            Some((ErrorKind::Duplicate, 38)),
        ),
        ("<p:a b='1'/>".into(), Some((ErrorKind::Prefix, 1))),
        // The rules of XML 1.0 in a tag come before its namespaces.
        ("<p:a b='1'c/>".into(), Some((ErrorKind::Syntax, 10))),
        ("<a p:x='1' b='2'c/>".into(), Some((ErrorKind::Syntax, 16))),
    ];
    for (input, expected) in cases {
        let outcome = tokens(input.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 8]);
        assert_eq!(
            outcome
                .map(|_| ())
                .map_err(|error| (error.kind(), error.offset()))
                .err(),
            expected,
            "{input}"
        );
    }
}

#[test]
fn a_tag_with_many_attributes_gives_them_in_input_order_and_refuses_a_repeat() {
    // From the ninth attribute, the reader keeps the names sorted to check each one. The tokens stay in input order.
    let names = ["j", "i", "h", "g", "f", "e", "d", "c", "b", "a"];
    let input = format!("<t {}/>", names.map(|name| format!("{name}='{name}'")).join(" "));
    let tokens = tokens(input.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 11]).expect("the tag is well-formed");
    let attributes: Vec<_> = tokens
        .iter()
        .filter_map(|token| token.split_once(" attribute "))
        .map(|(_, rest)| rest)
        .collect();
    assert_eq!(attributes, names.map(|name| format!("{name} {name}")));
    let repeated = format!("<t {} e='x'/>", names.map(|name| format!("{name}='{name}'")).join(" "));
    let at = repeated.rfind(" e=").expect("the repeated name") + 1;
    assert_eq!(refusal(repeated.as_bytes(), &LIMITS, 12), (ErrorKind::Duplicate, at));
}

#[test]
fn a_byte_order_mark_and_a_declaration_of_utf8_are_accepted() {
    for input in [
        &b"\xef\xbb\xbf<a/>"[..],
        b"<?xml version='1.1' encoding='utf-8' standalone='no' ?>\n<a/>",
    ] {
        assert!(
            tokens(input, &LIMITS, &mut [Slot::EMPTY; 1]).is_ok(),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
}

const S3_LIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
    <Name>bucket</Name>
    <Prefix/>
    <KeyCount>205</KeyCount>
    <MaxKeys>1000</MaxKeys>
    <IsTruncated>false</IsTruncated>
    <Contents>
        <Key>my-image.jpg</Key>
        <LastModified>2009-10-12T17:50:30.000Z</LastModified>
        <ETag>&quot;fba9dede5f27731c9771645a39863328&quot;</ETag>
        <Size>434234</Size>
        <StorageClass>STANDARD</StorageClass>
    </Contents>
</ListBucketResult>"#;

const S3: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// The key, ETag, size, and truncation flag of `S3_LIST`. `is` chooses each element by its local part.
fn s3_page(is: fn(&xml::Element<'_, '_, '_>, &str) -> bool) -> Result<(String, String, u64, bool), Error> {
    let (mut key, mut etag, mut size, mut truncated) = (String::new(), String::new(), 0, true);
    // Three open elements, and the declaration of the root.
    xml::read(S3_LIST, &LIMITS, &mut [Slot::EMPTY; 4], &mut [], |reader| {
        let mut fields = reader.root()?.children();
        while let Some(field) = fields.next()? {
            if is(&field, "IsTruncated") {
                truncated = field.text(&mut [0; 8])? == "true";
            } else if is(&field, "Contents") {
                let mut contents = field.children();
                while let Some(field) = contents.next()? {
                    if is(&field, "Key") {
                        key = field.text(&mut [0; 64])?.to_owned();
                    } else if is(&field, "ETag") {
                        etag = field.text(&mut [0; 64])?.to_owned();
                    } else if is(&field, "Size") {
                        size = field.text(&mut [0; 20])?.parse().expect("a number");
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok((key, etag, size, truncated))
}

#[test]
fn the_typed_walk_reads_the_published_s3_list_by_name_and_by_namespace() {
    let page = (
        "my-image.jpg".to_owned(),
        "\"fba9dede5f27731c9771645a39863328\"".to_owned(),
        434_234,
        false,
    );
    // The names as written, as C401 reads them, and the namespace with the local part give one page.
    assert_eq!(s3_page(|field, local| field.name() == local), Ok(page.clone()));
    assert_eq!(s3_page(|field, local| field.is(S3, local)), Ok(page));
    // The elements are in the S3 namespace, so a walk for names in no namespace finds none.
    assert_eq!(
        s3_page(|field, local| field.is("", local)),
        Ok((String::new(), String::new(), 0, true))
    );
}

#[test]
fn the_typed_walk_reads_the_s3_error_and_the_azure_list() {
    let error = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error>
  <Code>NoSuchKey</Code>
  <Message>The resource you requested does not exist</Message>
  <Resource>/mybucket/myfoto.jpg</Resource>
  <RequestId>4442587FB7D0A2F9</RequestId>
</Error>"#;
    let code = xml::read(error, &LIMITS, &mut [Slot::EMPTY; 2], &mut [], |reader| {
        let mut fields = reader.root()?.children();
        let first = fields.next()?.expect("a field");
        Ok((first.name() == "Code", first.text(&mut [0; 16])? == "NoSuchKey"))
    });
    assert_eq!(code, Ok((true, true)));

    let azure = b"\xef\xbb\xbf<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<EnumerationResults ServiceEndpoint=\"https://myaccount.blob.core.windows.net/\" ContainerName=\"mycontainer\">\
<Blobs><Blob><Name>a b.txt</Name><Properties><Content-Length>12</Content-Length></Properties></Blob></Blobs>\
<NextMarker /></EnumerationResults>";
    // Five open elements: `EnumerationResults` to `Content-Length`. Each element is in no namespace.
    let read = xml::read(azure, &LIMITS, &mut [Slot::EMPTY; 5], &mut [], |reader| {
        let root = reader.root()?;
        let container = root
            .attribute("ContainerName")
            .map(|value| value.raw() == "mycontainer");
        let none = root.is("", "EnumerationResults") && root.namespace().is_none();
        let mut blobs = root.children();
        let mut blob = blobs
            .next()?
            .filter(|blobs| blobs.is("", "Blobs"))
            .expect("Blobs")
            .children();
        let mut fields = blob
            .next()?
            .filter(|blob| blob.is("", "Blob"))
            .expect("Blob")
            .children();
        let name = fields.next()?.filter(|name| name.is("", "Name")).expect("Name");
        Ok((container, none, name.text(&mut [0; 16])? == "a b.txt"))
    });
    assert_eq!(read, Ok((Some(true), true, true)));
}

#[test]
fn the_typed_walk_refuses_a_child_in_text_and_a_short_buffer() {
    let child = xml::read(b"<a><b/></a>", &LIMITS, &mut [Slot::EMPTY; 2], &mut [], |reader| {
        reader.root()?.text(&mut [0; 8]).map(|_| ())
    });
    assert_eq!(
        child.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Type, 3))
    );
    let short = xml::read(
        b"<a>&amp;&amp;</a>",
        &LIMITS,
        &mut [Slot::EMPTY; 1],
        &mut [],
        |reader| reader.root()?.text(&mut [0; 1]).map(|_| ()),
    );
    assert_eq!(
        short.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Output, 2))
    );
    // After the walk, the reader checks the rest of the document.
    let rest = xml::read(b"<a><b/></a><c/>", &LIMITS, &mut [Slot::EMPTY; 2], &mut [], |reader| {
        reader.root().map(|_| ())
    });
    assert_eq!(
        rest.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Syntax, 11))
    );
}

/// The W3C XML Conformance Test Suite, which `tests/data/README.md` fetches. Each test leaves out its
/// reason: an optional error, XML 1.1, a reader without namespaces, or a rule of an edition before the fifth.
/// A document with a DOCTYPE gives a refusal. Without a DTD, a valid and an invalid document are both
/// well-formed, so each is accepted, and each not-wf document refused. The tests of Namespaces in XML 1.0
/// and its errata run by the same rule. The documents in UTF-16 and ISO-8859-1 are counted.
#[cfg(not(target_family = "wasm"))]
#[test]
fn the_w3c_conformance_suite_gives_the_outcome_of_its_catalog() {
    use std::{collections::BTreeMap, fs, path::Path};
    let root = Path::new("tests/data/fetched/xmlconf");
    let read = |path: &Path| fs::read(path).expect("fetch the XML suite of tests/data/README.md");
    let catalog = String::from_utf8(read(&root.join("xmlconf.xml"))).expect("UTF-8");
    let attribute = |tag: &str, name: &str| -> Option<String> {
        let tag = tag.replace(char::is_whitespace, " ");
        let (_, value) = tag.split_once(&format!(" {name}="))?;
        let quote = value.chars().next()?;
        Some(value.get(1..)?.split_once(quote)?.0.to_owned())
    };
    let (mut left_out, mut ran, mut wrong, mut encoded) = (BTreeMap::new(), 0, Vec::new(), BTreeMap::new());
    for line in catalog.lines().filter(|line| line.contains("<!ENTITY")) {
        let path = root.join(line.split('"').nth(1).expect("a catalog path"));
        let tests = String::from_utf8(read(&path)).expect("UTF-8");
        for (start, _) in tests.match_indices("<TEST") {
            let Some((tag, _)) = tests.get(start..).and_then(|rest| rest.split_once('>')) else {
                continue;
            };
            if !tag.get(5..).is_some_and(|rest| rest.starts_with(char::is_whitespace)) {
                continue;
            }
            let get = |name| attribute(tag, name).unwrap_or_default();
            let reason = match (get("TYPE"), get("RECOMMENDATION"), get("EDITION")) {
                (kind, ..) if kind == "error" => Some("an optional error"),
                (_, recommendation, _) if recommendation.starts_with("XML1.1") || get("VERSION") == "1.1" => {
                    Some("XML 1.1")
                }
                _ if get("NAMESPACE") == "no" => Some("a reader without namespaces"),
                (.., edition) if !edition.is_empty() && !edition.contains('5') => Some("an edition before the fifth"),
                _ => None,
            };
            if let Some(reason) = reason {
                *left_out.entry(reason).or_insert(0) += 1;
                continue;
            }
            let input = read(&path.parent().expect("a directory").join(get("URI")));
            let text = utf16(&input).unwrap_or_else(|| String::from_utf8_lossy(&input).into_owned());
            let encoding = attribute(text.split("?>").next().unwrap_or_default(), "encoding").unwrap_or_default();
            if utf16(&input).is_some() || encoding.eq_ignore_ascii_case("ISO-8859-1") {
                *encoded
                    .entry(if utf16(&input).is_some() {
                        "UTF-16"
                    } else {
                        "ISO-8859-1"
                    })
                    .or_insert(0) += 1;
            }
            // A DOCTYPE can follow only comments and instructions in the prolog.
            let mut prolog = text.trim_start_matches('\u{feff}');
            while let Some(close) = [("<!--", "-->"), ("<?", "?>")]
                .into_iter()
                .find_map(|(open, close)| prolog.trim_start().starts_with(open).then_some(close))
            {
                prolog = prolog.split_once(close).map_or("", |(_, rest)| rest);
            }
            let doctype = prolog.trim_start().starts_with("<!DOCTYPE");
            let accepted = !doctype && get("TYPE") != "not-wf";
            let outcome = tokens(&input, &LIMITS, &mut [Slot::EMPTY; 64]);
            if outcome.is_ok() != accepted {
                wrong.push(format!("{} {}: {:?}", get("ID"), get("URI"), outcome.err()));
            }
            ran += 1;
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {ran} tests:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    let left_out: Vec<_> = left_out.into_iter().collect();
    let expected = vec![
        ("XML 1.1", 270),
        ("a reader without namespaces", 9),
        ("an edition before the fifth", 309),
        ("an optional error", 33),
    ];
    assert_eq!((ran, left_out), (1965, expected), "the counts of the suite");
    assert_eq!(
        encoded.into_iter().collect::<Vec<_>>(),
        [("ISO-8859-1", 1), ("UTF-16", 42)]
    );
}

/// The characters of a document in UTF-16 with a byte-order mark or a declaration, by XML 1.0 appendix F.
#[cfg(not(target_family = "wasm"))]
fn utf16(input: &[u8]) -> Option<String> {
    let unit: fn([u8; 2]) -> u16 = match input {
        [0xfe, 0xff, ..] | [0, b'<', 0, b'?', ..] => u16::from_be_bytes,
        [0xff, 0xfe, ..] | [b'<', 0, b'?', 0, ..] => u16::from_le_bytes,
        _ => return None,
    };
    Some(String::from_utf16_lossy(
        &input.as_chunks().0.iter().map(|&pair| unit(pair)).collect::<Vec<_>>(),
    ))
}

/// The unicode.org mapping file of each single-byte encoding, which `tests/data/README.md` fetches.
#[cfg(not(target_family = "wasm"))]
const SINGLE_BYTE: [(&str, &str); 24] = [
    ("ISO-8859-1", "8859-1"),
    ("ISO-8859-2", "8859-2"),
    ("ISO-8859-3", "8859-3"),
    ("ISO-8859-4", "8859-4"),
    ("ISO-8859-5", "8859-5"),
    ("ISO-8859-6", "8859-6"),
    ("ISO-8859-7", "8859-7"),
    ("ISO-8859-8", "8859-8"),
    ("ISO-8859-9", "8859-9"),
    ("ISO-8859-10", "8859-10"),
    ("ISO-8859-11", "8859-11"),
    ("ISO-8859-13", "8859-13"),
    ("ISO-8859-14", "8859-14"),
    ("ISO-8859-15", "8859-15"),
    ("ISO-8859-16", "8859-16"),
    ("windows-1250", "CP1250"),
    ("windows-1251", "CP1251"),
    ("windows-1252", "CP1252"),
    ("windows-1253", "CP1253"),
    ("windows-1254", "CP1254"),
    ("windows-1255", "CP1255"),
    ("windows-1256", "CP1256"),
    ("windows-1257", "CP1257"),
    ("windows-1258", "CP1258"),
];

/// The character of each byte from 0x80 that the mapping file maps. US-ASCII maps none.
#[cfg(not(target_family = "wasm"))]
fn mapping(file: &str) -> std::collections::BTreeMap<u8, char> {
    let path = format!("tests/data/fetched/unicode/{file}.TXT");
    let text = std::fs::read_to_string(path).expect("fetch the mapping files of tests/data/README.md");
    let hex = |field: &str| u32::from_str_radix(field.strip_prefix("0x")?, 16).ok();
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('#').next()?.split_whitespace();
            let byte = u8::try_from(hex(fields.next()?)?).ok().filter(|&byte| byte >= 0x80)?;
            Some((byte, char::from_u32(hex(fields.next()?)?)?))
        })
        .collect()
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn each_byte_of_each_single_byte_encoding_reads_as_its_mapping_file() {
    for (name, file) in SINGLE_BYTE.into_iter().chain([("US-ASCII", "")]) {
        let table = if file.is_empty() {
            Default::default()
        } else {
            mapping(file)
        };
        for byte in 0x80..=0xff {
            let mut input = format!("<?xml version='1.0' encoding='{name}'?><a>").into_bytes();
            let at = input.len();
            input.extend([byte, b'<', b'/', b'a', b'>']);
            let expected = match table.get(&byte) {
                Some(c) => Ok([
                    format!("{} start a", at - 3),
                    format!("{at} text {c}"),
                    format!("{} end a", at + 1),
                ]
                .to_vec()),
                None => Err((ErrorKind::Unmapped, at)),
            };
            let outcome =
                tokens(&input, &LIMITS, &mut [Slot::EMPTY; 1]).map_err(|error| (error.kind(), error.offset()));
            assert_eq!(outcome, expected, "{name} {byte:#x}");
        }
    }
}

/// A refusal and its offset.
type Refusal = (ErrorKind, usize);

/// Each token of a visit with its offset, then the refusal. No limit applies.
#[cfg(not(target_family = "wasm"))]
fn outcome(input: &[u8]) -> (Vec<(usize, String)>, Option<Refusal>) {
    let wide = Limits {
        input_bytes_max: u32::MAX,
        depth_max: u16::MAX,
        name_bytes_max: u32::MAX,
        attributes_max: u16::MAX,
        text_bytes_max: u32::MAX,
        bindings_max: u16::MAX,
    };
    let mut tokens = Vec::new();
    let mut scratch = vec![Slot::EMPTY; 1 << 16];
    let result = xml::visit(
        input,
        &wide,
        &mut scratch,
        &mut vec![0; input.len() * 3],
        |at, token| {
            tokens.push((at, format!("{token:?}")));
            Ok(())
        },
    );
    (tokens, result.err().map(|error| (error.kind(), error.offset())))
}

/// Each document of the suite and the S3 page, without its declaration, in UTF-16 with and without a byte-order mark
/// and in each single-byte encoding that has its characters, gives the tokens and the refusal of its UTF-8 form. Each
/// offset is the offset in the encoded input of the same character, from the encoder of the test.
#[cfg(not(target_family = "wasm"))]
#[test]
fn each_document_in_each_encoding_gives_the_tokens_of_its_utf8_form_at_its_offsets() {
    type Encode = Box<dyn Fn(char) -> Option<Vec<u8>>>;
    let utf16 = |be: bool| -> Encode {
        Box::new(move |c: char| {
            let units = c.encode_utf16(&mut [0; 2]).to_vec();
            Some(
                units
                    .into_iter()
                    .flat_map(|unit| if be { unit.to_be_bytes() } else { unit.to_le_bytes() })
                    .collect(),
            )
        })
    };
    let mut encodings: Vec<(Option<&str>, &[u8], Encode)> = vec![
        (Some("UTF-16"), &[0xff, 0xfe], utf16(false)),
        (Some("UTF-16"), &[0xfe, 0xff], utf16(true)),
        (None, &[0xff, 0xfe], utf16(false)),
        (None, &[0xfe, 0xff], utf16(true)),
        (Some("UTF-16LE"), &[], utf16(false)),
        (Some("UTF-16BE"), &[], utf16(true)),
    ];
    for (name, file) in SINGLE_BYTE.into_iter().chain([("US-ASCII", "")]) {
        let bytes: std::collections::BTreeMap<char, u8> = if file.is_empty() {
            Default::default()
        } else {
            mapping(file).into_iter().map(|(byte, c)| (c, byte)).collect()
        };
        let encode: Encode = Box::new(move |c| {
            if c.is_ascii() {
                Some(vec![c as u8])
            } else {
                Some(vec![*bytes.get(&c)?])
            }
        });
        encodings.push((Some(name), &[], encode));
    }
    let (mut documents, mut directories) = (
        vec![S3_LIST.to_vec()],
        vec![std::path::PathBuf::from("tests/data/fetched/xmlconf")],
    );
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).expect("fetch the XML suite of tests/data/README.md") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|extension| extension == "xml") {
                documents.push(std::fs::read(path).expect("a document"));
            }
        }
    }
    let (mut compared, mut converted) = (0, 0);
    for document in &documents {
        let Ok(text) = core::str::from_utf8(document) else {
            continue;
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let body = match text.strip_prefix("<?xml") {
            Some(rest) if rest.starts_with(char::is_whitespace) => rest.split_once("?>").map_or("", |(_, body)| body),
            _ => text,
        };
        if body.starts_with('\u{feff}') {
            continue;
        }
        let (tokens, refusal) = outcome(body.as_bytes());
        'encodings: for (name, bom, encode) in &encodings {
            let mut input = bom.to_vec();
            let declaration = name.map(|name| format!("<?xml version=\"1.0\" encoding=\"{name}\"?>"));
            for c in declaration.unwrap_or_default().chars() {
                input.extend(encode(c).expect("an ASCII character"));
            }
            let mut offsets = vec![usize::MAX; body.len() + 1];
            for (at, c) in body.char_indices() {
                offsets[at] = input.len();
                let Some(bytes) = encode(c) else { continue 'encodings };
                input.extend(bytes);
            }
            offsets[body.len()] = input.len();
            let expected = (
                tokens
                    .iter()
                    .map(|(at, token)| (offsets[*at], token.clone()))
                    .collect::<Vec<_>>(),
                refusal.map(|(kind, at)| (kind, offsets[at])),
            );
            assert_eq!(
                outcome(&input),
                expected,
                "{name:?} {:?}",
                String::from_utf8_lossy(&body.as_bytes()[..body.len().min(80)])
            );
            compared += 1;
            converted += usize::from(!input.is_ascii() && bom.is_empty() && name != &Some("US-ASCII"));
        }
    }
    assert_eq!(
        (documents.len(), compared, converted),
        (3079, 71578, 2050),
        "the documents, the comparisons, and the conversions"
    );
}

#[test]
fn the_writer_escapes_what_the_reader_would_change() {
    let mut out = [0; 128];
    let len = xml::write(&mut out, |doc| {
        doc.element("a", |a| {
            a.attribute("v", "\"\t\n\r<&>")?;
            // A writer that escapes only `<` and `&` writes `]]>`, which text cannot hold.
            a.text("x<y&z>]]>\rw")
        })
    });
    assert_eq!(
        len.map(|len| &out[..len]),
        Ok(&b"<a v=\"&quot;&#9;&#10;&#13;&lt;&amp;&gt;\">x&lt;y&amp;z&gt;]]&gt;&#13;w</a>"[..])
    );
}

/// The S3 `CompleteMultipartUpload` body of the published example.
fn complete(doc: &mut xml::Writer<'_>, parts: u64) -> Result<(), Error> {
    doc.element("CompleteMultipartUpload", |upload| {
        upload.attribute("xmlns", "http://s3.amazonaws.com/doc/2006-03-01/")?;
        (1..=parts).try_for_each(|number| {
            upload.element("Part", |part| {
                part.element("ETag", |etag| etag.text("\"a54357aff0632cce46d942af68356b38\""))?;
                part.element("PartNumber", |n| n.u64(number))
            })
        })
    })
}

#[test]
fn the_writer_gives_the_published_s3_body_and_short_outputs_refuse() {
    let expected: &[u8] = b"<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Part>\
<ETag>\"a54357aff0632cce46d942af68356b38\"</ETag><PartNumber>1</PartNumber></Part></CompleteMultipartUpload>";
    let mut out = vec![0; expected.len()];
    assert_eq!(xml::write(&mut out, |doc| complete(doc, 1)), Ok(expected.len()));
    assert_eq!(out, expected);
    for len in 0..expected.len() {
        let error = xml::write(&mut out[..len], |doc| complete(doc, 1)).expect_err("the output is short");
        assert!(
            error.kind() == ErrorKind::Full && error.offset() <= len,
            "{len}: {error}"
        );
    }
}

#[test]
fn the_three_request_bodies_read_back_at_their_largest_sizes() {
    let limits = Limits {
        input_bytes_max: 1 << 21,
        ..LIMITS
    };
    let count = |body: &[u8], name: &str| {
        xml::read(body, &limits, &mut [Slot::EMPTY; 4], &mut [], |reader| {
            let (mut children, mut found) = (reader.root()?.children(), 0);
            while let Some(child) = children.next()? {
                found += usize::from(child.name() == name);
            }
            Ok(found)
        })
    };
    let mut out = vec![0; 1 << 21];
    let len = xml::write(&mut out, |doc| complete(doc, 10_000)).expect("the body fits");
    assert_eq!(count(&out[..len], "Part"), Ok(10_000));
    let len = xml::write(&mut out, |doc| {
        doc.element("Delete", |delete| {
            delete.element("Quiet", |quiet| quiet.text("true"))?;
            (0..1_000_u64)
                .try_for_each(|key| delete.element("Object", |object| object.element("Key", |name| name.u64(key))))
        })
    });
    assert_eq!(count(&out[..len.expect("the body fits")], "Object"), Ok(1_000));
    let len = xml::write(&mut out, |doc| {
        doc.declaration()?;
        doc.element("BlockList", |list| {
            (0..50_000).try_for_each(|_| list.element("Latest", |id| id.text("QmxvY2tJZDAwMDAx")))
        })
    });
    assert_eq!(count(&out[..len.expect("the body fits")], "Latest"), Ok(50_000));
}

#[test]
fn the_writer_refuses_each_document_that_a_reader_would_refuse() {
    let mut out = [0; 64];
    let mut refuse = |document: fn(&mut xml::Writer<'_>) -> Result<(), Error>| {
        xml::write(&mut out, document).map_err(|error| (error.kind(), error.offset()))
    };
    assert_eq!(refuse(|doc| doc.element("1a", |_| Ok(()))), Err((ErrorKind::Name, 0)));
    assert_eq!(
        refuse(|doc| doc.element("a", |a| a.text("\u{1}"))),
        Err((ErrorKind::Character, 3))
    );
    assert_eq!(
        refuse(|doc| doc.element("a", |a| a.attribute("b", "1").and_then(|()| a.attribute("b", "2")))),
        Err((ErrorKind::Duplicate, 8))
    );
    assert_eq!(
        refuse(|doc| doc.element("a", |a| a.text("t").and_then(|()| a.attribute("b", "1")))),
        Err((ErrorKind::Type, 4))
    );
    assert_eq!(
        refuse(|doc| doc.element("a", |_| Ok(())).and_then(|()| doc.element("b", |_| Ok(())))),
        Err((ErrorKind::Type, 4))
    );
    assert_eq!(refuse(|doc| doc.text("t")), Err((ErrorKind::Type, 0)));
    assert_eq!(refuse(|_| Ok(())), Err((ErrorKind::Type, 0)));
    // A failed child restores the length, so the parent closes as an empty element.
    let len = xml::write(&mut out, |doc| {
        doc.element("a", |a| a.element("b", |b| b.text("\u{1}")).or(Ok(())))
    });
    assert_eq!(len.map(|len| &out[..len]), Ok(&b"<a/>"[..]));
}

/// The elements, attributes, and text of a document, with adjacent text joined.
#[cfg(not(target_family = "wasm"))]
fn content(input: &[u8]) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = Vec::new();
    let mut buf = vec![0; input.len()];
    xml::visit(
        input,
        &LIMITS,
        &mut [Slot::EMPTY; 64],
        &mut vec![0; input.len() * 3],
        |_, token| {
            match token {
                Token::Start(name) | Token::End(name) => out.push(format!("<{}", name.as_str())),
                Token::Attribute(name, value) => out.push(format!("{}={}", name.as_str(), value.decode(&mut buf)?)),
                Token::Text(text) | Token::Cdata(text) => match out.last_mut() {
                    Some(last) if last.starts_with('"') => last.push_str(text.decode(&mut buf)?),
                    _ => out.push(format!("\"{}", text.decode(&mut buf)?)),
                },
                Token::Comment(_) | Token::Instruction(..) => {}
            }
            Ok(())
        },
    )?;
    Ok(out)
}

/// Writes the document of `reader` again with the writer.
#[cfg(not(target_family = "wasm"))]
fn rewrite(
    reader: &mut xml::Reader<'_, '_>,
    writer: &mut xml::Writer<'_>,
    name: &str,
    buf: &mut [u8],
) -> Result<(), Error> {
    writer.element(name, |element| {
        loop {
            match reader.next()? {
                Some((_, Token::Attribute(name, value))) => element.attribute(name.as_str(), value.decode(buf)?)?,
                Some((_, Token::Text(text) | Token::Cdata(text))) => element.text(text.decode(buf)?)?,
                Some((_, Token::Start(child))) => rewrite(reader, element, child.as_str(), buf)?,
                Some((_, Token::End(_))) | None => return Ok(()),
                Some(_) => {}
            }
        }
    })
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn each_document_of_the_suite_that_reads_writes_back_to_the_same_content() {
    let (mut rewritten, mut directories) = (0, vec![std::path::PathBuf::from("tests/data/fetched/xmlconf")]);
    let mut documents = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).expect("fetch the XML suite of tests/data/README.md") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|extension| extension == "xml") {
                documents.push(path);
            }
        }
    }
    for path in documents {
        let input = std::fs::read(path).expect("a document");
        let Ok(expected) = content(&input) else { continue };
        let mut out = vec![0; input.len() * 6 + 64];
        let mut buf = vec![0; input.len()];
        let len = xml::write(&mut out, |writer| {
            xml::read(
                &input,
                &LIMITS,
                &mut [Slot::EMPTY; 64],
                &mut vec![0; input.len() * 3],
                |reader| {
                    loop {
                        if let Some((_, Token::Start(name))) = reader.next()? {
                            return rewrite(reader, writer, name.as_str(), &mut buf);
                        }
                    }
                },
            )
        });
        assert_eq!(content(&out[..len.expect("the document writes")]), Ok(expected));
        rewritten += 1;
    }
    // Namespaces refuse 20 documents that XML 1.0 alone accepts: the not-wf tests of Namespaces in XML, two tests
    // for a reader without namespaces, and an attribute named `:`.
    assert_eq!(rewritten, 539, "the documents of the suite that the reader accepts");
}

/// The refusals of XML 1.0 section 4.3.3 and of a short conversion buffer, each at its offset in the input.
#[test]
fn each_encoding_refusal_has_its_kind_and_its_input_offset() {
    let le = |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let be = |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_be_bytes).collect() };
    let declared = |name: &str| format!("<?xml version='1.0' encoding='{name}'?><a/>");
    let cases: Vec<(Vec<u8>, usize, Result<usize, Refusal>)> = vec![
        // Each form of the declaration, each name case, and an alias. The tokens are `start a` and `end a`.
        (le("\u{feff}<a/>"), 64, Ok(2)),
        (be("\u{feff}<?xml version=\"1.0\" standalone='no'?><a/>"), 128, Ok(2)),
        (le(&declared("utf-16le")), 128, Ok(2)),
        (declared("Latin1").into_bytes(), 0, Ok(2)),
        (declared("cp367").into_bytes(), 0, Ok(2)),
        (
            b"<?xml version='1.0' encoding='ISO_8859-1:1987' standalone='yes'?><a>\xe9</a>".to_vec(),
            128,
            Ok(3),
        ),
        // An odd length, a surrogate without its pair, and a lone second surrogate.
        (
            [le("\u{feff}<a/>"), vec![b' ']].concat(),
            64,
            Err((ErrorKind::Unmapped, 10)),
        ),
        (
            [le("\u{feff}<a>"), vec![0x00, 0xd8], le("</a>")].concat(),
            64,
            Err((ErrorKind::Unmapped, 8)),
        ),
        (
            [be("\u{feff}<a>"), vec![0xdc, 0x00], be("</a>")].concat(),
            64,
            Err((ErrorKind::Unmapped, 8)),
        ),
        // A byte that the encoding does not map refuses without a buffer.
        (
            b"<?xml version='1.0' encoding='US-ASCII'?><a>\xe9</a>".to_vec(),
            0,
            Err((ErrorKind::Unmapped, 44)),
        ),
        (
            b"<?xml version='1.0' encoding='windows-1252'?><a>\x81</a>".to_vec(),
            0,
            Err((ErrorKind::Unmapped, 48)),
        ),
        // UTF-16 without a byte-order mark names its encoding, and each name agrees with the byte form.
        (le("<?xml version='1.0'?><a/>"), 128, Err((ErrorKind::Encoding, 0))),
        (
            le(&format!("\u{feff}{}", declared("UTF-8"))),
            128,
            Err((ErrorKind::Encoding, 62)),
        ),
        (
            le(&format!("\u{feff}{}", declared("UTF-16BE"))),
            128,
            Err((ErrorKind::Encoding, 62)),
        ),
        (
            b"\xef\xbb\xbf<?xml version='1.0' encoding='ISO-8859-1'?><a/>".to_vec(),
            0,
            Err((ErrorKind::Encoding, 33)),
        ),
        (declared("UTF-16").into_bytes(), 0, Err((ErrorKind::Encoding, 30))),
        // A short buffer refuses at the first character that it cannot hold, before parsing.
        (le("\u{feff}<a>\u{10000}</a>"), 9, Err((ErrorKind::Buffer, 8))),
        (
            b"<?xml version='1.0' encoding='ISO-8859-1'?><a>\xe9</a>".to_vec(),
            47,
            Err((ErrorKind::Buffer, 46)),
        ),
        // A name limit refuses at the input offset of the character that holds the first byte past it.
        (
            le("\u{feff}<a\u{e9}\u{e9}/>"),
            64,
            Err((ErrorKind::Limit(Limit::NameBytes), 6)),
        ),
    ];
    let limits = Limits {
        name_bytes_max: 2,
        ..LIMITS
    };
    for (input, len, expected) in cases {
        let mut tokens = 0;
        let outcome = xml::visit(&input, &limits, &mut [Slot::EMPTY; 1], &mut vec![0; len], |_, _| {
            tokens += 1;
            Ok(())
        });
        let outcome = outcome.map(|()| tokens).map_err(|error| (error.kind(), error.offset()));
        assert_eq!(outcome, expected, "{:?}", String::from_utf8_lossy(&input));
    }
}
