//! The XML reader against XML 1.0 (Fifth Edition) and the published S3 and Azure responses. Each
//! expected value comes from a production of the specification or from the published example.

#![cfg(feature = "xml")]

use rscodec::xml::{self, Error, ErrorKind, Limit, Limits, Slot, Token};

const LIMITS: Limits = Limits {
    input_bytes_max: 1 << 20,
    depth_max: 64,
    name_bytes_max: 64,
    attributes_max: 16,
    text_bytes_max: 1 << 16,
};

/// Each token with its offset, as `offset kind name text`, with text decoded.
fn tokens(input: &[u8], limits: &Limits, scratch: &mut [Slot]) -> Result<Vec<String>, Error> {
    let mut out = Vec::new();
    let mut buf = [0; 256];
    xml::visit(input, limits, scratch, |at, token| {
        out.push(match token {
            Token::Start(name) => format!("{at} start {name}"),
            Token::Attribute(name, value) => format!("{at} attribute {name} {}", value.decode(&mut buf)?),
            Token::End(name) => format!("{at} end {name}"),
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
        (b"<!-- a -- b --><a/>", ErrorKind::Syntax, 9),
        (b"<!-- a ---><a/>", ErrorKind::Syntax, 9),
        (b"<!DOCTYPE a><a/>", ErrorKind::Doctype, 0),
        (
            b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><a/>",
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
    };
    tokens(b"<abc x=\"123\"><b>abc</b></abc>", &at_limits, &mut [Slot::EMPTY; 2]).unwrap();
    // One slot for the element, and none for its attribute.
    assert_eq!(refusal(b"<a x=\"1\"/>", &LIMITS, 1), (ErrorKind::Scratch, 3));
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

#[test]
fn the_typed_walk_reads_the_published_s3_list() {
    let mut scratch = [Slot::EMPTY; 4];
    let (mut key, mut etag, mut size, mut truncated) = ([0; 64], [0; 64], 0_u64, true);
    let key_len = xml::read(S3_LIST, &LIMITS, &mut scratch, |reader| {
        let mut key_len = 0;
        let mut fields = reader.root()?.children();
        while let Some(field) = fields.next()? {
            match field.name() {
                "IsTruncated" => truncated = field.text(&mut [0; 8])? == "true",
                "Contents" => {
                    let mut contents = field.children();
                    while let Some(field) = contents.next()? {
                        match field.name() {
                            "Key" => key_len = copy(field.text(&mut [0; 64])?, &mut key),
                            "ETag" => _ = copy(field.text(&mut [0; 64])?, &mut etag),
                            "Size" => size = field.text(&mut [0; 20])?.parse().expect("a number"),
                            _ => field.skip()?,
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(key_len)
    });
    assert_eq!(key_len.map(|len| &key[..len]), Ok(&b"my-image.jpg"[..]));
    assert_eq!(&etag[..34], b"\"fba9dede5f27731c9771645a39863328\"");
    assert_eq!((size, truncated), (434_234, false));
}

fn copy(text: &str, out: &mut [u8]) -> usize {
    out[..text.len()].copy_from_slice(text.as_bytes());
    text.len()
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
    let code = xml::read(error, &LIMITS, &mut [Slot::EMPTY; 2], |reader| {
        let mut fields = reader.root()?.children();
        let first = fields.next()?.expect("a field");
        Ok((first.name() == "Code", first.text(&mut [0; 16])? == "NoSuchKey"))
    });
    assert_eq!(code, Ok((true, true)));

    let azure = b"\xef\xbb\xbf<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<EnumerationResults ServiceEndpoint=\"https://myaccount.blob.core.windows.net/\" ContainerName=\"mycontainer\">\
<Blobs><Blob><Name>a b.txt</Name><Properties><Content-Length>12</Content-Length></Properties></Blob></Blobs>\
<NextMarker /></EnumerationResults>";
    // Five open elements: `EnumerationResults` to `Content-Length`.
    let read = xml::read(azure, &LIMITS, &mut [Slot::EMPTY; 5], |reader| {
        let root = reader.root()?;
        let container = root
            .attribute("ContainerName")
            .map(|value| value.raw() == "mycontainer");
        let mut blobs = root.children();
        let mut blob = blobs.next()?.expect("Blobs").children();
        let mut fields = blob.next()?.expect("Blob").children();
        let name = fields.next()?.expect("Name").text(&mut [0; 16])? == "a b.txt";
        Ok((container, name))
    });
    assert_eq!(read, Ok((Some(true), true)));
}

#[test]
fn the_typed_walk_refuses_a_child_in_text_and_a_short_buffer() {
    let child = xml::read(b"<a><b/></a>", &LIMITS, &mut [Slot::EMPTY; 2], |reader| {
        reader.root()?.text(&mut [0; 8]).map(|_| ())
    });
    assert_eq!(
        child.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Type, 3))
    );
    let short = xml::read(b"<a>&amp;&amp;</a>", &LIMITS, &mut [Slot::EMPTY; 1], |reader| {
        reader.root()?.text(&mut [0; 1]).map(|_| ())
    });
    assert_eq!(
        short.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Output, 2))
    );
    // After the walk, the reader checks the rest of the document.
    let rest = xml::read(b"<a><b/></a><c/>", &LIMITS, &mut [Slot::EMPTY; 2], |reader| {
        reader.root().map(|_| ())
    });
    assert_eq!(
        rest.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Syntax, 11))
    );
}

/// The W3C XML Conformance Test Suite, which `tests/data/README.md` fetches. Each test leaves out its
/// reason: an optional error, XML 1.1, a namespace constraint, or a rule of an edition before the fifth.
/// A document with a DOCTYPE, or in an encoding other than UTF-8, gives a refusal. Without a DTD, a
/// valid and an invalid document are both well-formed, so each is accepted, and each not-wf document refused.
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
    let (mut left_out, mut ran, mut wrong) = (BTreeMap::new(), 0, Vec::new());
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
                (_, recommendation, _) if recommendation.starts_with("NS") => Some("a namespace constraint"),
                (.., edition) if !edition.is_empty() && !edition.contains('5') => Some("an edition before the fifth"),
                _ => None,
            };
            if let Some(reason) = reason {
                *left_out.entry(reason).or_insert(0) += 1;
                continue;
            }
            let input = read(&path.parent().expect("a directory").join(get("URI")));
            let text = String::from_utf8_lossy(&input);
            let encoding = attribute(text.split("?>").next().unwrap_or_default(), "encoding");
            let other_encoding = input.starts_with(&[0xfe, 0xff])
                || input.starts_with(&[0xff, 0xfe])
                || text.starts_with("<?xml") && encoding.is_some_and(|name| !name.eq_ignore_ascii_case("utf-8"));
            // A DOCTYPE can follow only comments and instructions in the prolog.
            let mut prolog = text.trim_start_matches('\u{feff}');
            while let Some(close) = [("<!--", "-->"), ("<?", "?>")]
                .into_iter()
                .find_map(|(open, close)| prolog.trim_start().starts_with(open).then_some(close))
            {
                prolog = prolog.split_once(close).map_or("", |(_, rest)| rest);
            }
            let doctype = prolog.trim_start().starts_with("<!DOCTYPE");
            let accepted = !doctype && !other_encoding && get("TYPE") != "not-wf";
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
        ("a namespace constraint", 48),
        ("an edition before the fifth", 309),
        ("an optional error", 33),
    ];
    assert_eq!((ran, left_out), (1926, expected), "the counts of the suite");
}
