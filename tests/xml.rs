//! The XML reader against XML 1.0 (Fifth Edition) and the published S3 and Azure responses. Each
//! expected value comes from a production of the specification or from the published example.

#![cfg(feature = "xml")]

use rscodec::{
    with_dit,
    xml::{self, Error, ErrorKind, ExternalId, Limit, Limits, Name, Session, Slot, Token, WriteSession},
};

const LIMITS: Limits = Limits {
    input_bytes_max: 1 << 20,
    depth_max: 64,
    name_bytes_max: 64,
    attributes_max: 16,
    text_bytes_max: 1 << 16,
    bindings_max: 16,
    expansion_bytes_max: 1 << 20,
    entity_depth_max: 64,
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
    tokens_from(input, limits, scratch, None)
}

/// [`tokens`], with the external entities that `external` gives.
fn tokens_from<'s>(
    input: &[u8],
    limits: &Limits,
    scratch: &'s mut [Slot],
    external: Option<&'s mut xml::External<'s>>,
) -> Result<Vec<String>, Error> {
    let mut out = Vec::new();
    let mut buf = [0; 256];
    let mut storage = vec![0; input.len() * 7 + 1024];
    xml::visit(input, limits, scratch, &mut storage, external, |at, token| {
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
        (b"<!DOCTYPE a><!DOCTYPE a><a/>", ErrorKind::Syntax, 12),
        (b"<!DOCTYPE a [<!ENTITY x '\x01'>]><a/>", ErrorKind::Character, 25),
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
        expansion_bytes_max: 0,
        entity_depth_max: 0,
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
    xml::read(S3_LIST, &LIMITS, &mut [Slot::EMPTY; 4], &mut [], None, |reader| {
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
    // The names as written, and the namespace with the local part, give one page.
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
    let code = xml::read(error, &LIMITS, &mut [Slot::EMPTY; 2], &mut [], None, |reader| {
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
    let read = xml::read(azure, &LIMITS, &mut [Slot::EMPTY; 5], &mut [], None, |reader| {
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
    let child = xml::read(
        b"<a><b/></a>",
        &LIMITS,
        &mut [Slot::EMPTY; 2],
        &mut [],
        None,
        |reader| reader.root()?.text(&mut [0; 8]).map(|_| ()),
    );
    assert_eq!(
        child.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Type, 3))
    );
    let short = xml::read(
        b"<a>&amp;&amp;</a>",
        &LIMITS,
        &mut [Slot::EMPTY; 1],
        &mut [],
        None,
        |reader| reader.root()?.text(&mut [0; 1]).map(|_| ()),
    );
    assert_eq!(
        short.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Output, 2))
    );
    // After the walk, the reader checks the rest of the document.
    let rest = xml::read(
        b"<a><b/></a><c/>",
        &LIMITS,
        &mut [Slot::EMPTY; 2],
        &mut [],
        None,
        |reader| reader.root().map(|_| ()),
    );
    assert_eq!(
        rest.map_err(|error| (error.kind(), error.offset())),
        Err((ErrorKind::Syntax, 11))
    );
}

/// The secret text of the root of `input`, in the class that `with_dit` proves. `None` on a build that has no proof.
fn root_secret<'a>(input: &'a [u8], limits: &Limits) -> Option<Result<&'a str, (ErrorKind, usize)>> {
    let read = with_dit(|dit| {
        xml::read_secret(dit, input, limits, &mut [Slot::EMPTY; 8], |reader| {
            reader.root()?.text_secret(dit)
        })
    });
    Some(read.ok()?.map_err(|error| (error.kind(), error.offset())))
}

/// The answer of the S3 `CreateSession` operation, with the example credentials of the AWS documentation.
#[test]
fn a_secret_read_gives_the_credentials_of_an_s3_session() {
    let answer = br#"<?xml version="1.0" encoding="UTF-8"?>
<CreateSessionResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Credentials><SessionToken>AQoEXAMPLEH4aoAH0gNCAPy/J7o+q==</SessionToken><SecretAccessKey>wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY</SecretAccessKey><AccessKeyId>AKIAIOSFODNN7EXAMPLE</AccessKeyId><Expiration>2026-12-30T20:41:00Z</Expiration></Credentials></CreateSessionResult>"#;
    let read = with_dit(|dit| {
        xml::read_secret(dit, answer, &LIMITS, &mut [Slot::EMPTY; 4], |reader| {
            let (mut token, mut key, mut id) = ("", "", String::new());
            let mut results = reader.root()?.children();
            while let Some(result) = results.next()? {
                let mut fields = result.children();
                while let Some(field) = fields.next()? {
                    match field.local() {
                        "SessionToken" => token = field.text_secret(dit)?,
                        "SecretAccessKey" => key = field.text_secret(dit)?,
                        "AccessKeyId" => field.text(&mut [0; 32])?.clone_into(&mut id),
                        _ => field.skip()?,
                    }
                }
            }
            Ok((token, key, id))
        })
    });
    if let Ok(read) = read {
        assert_eq!(
            read,
            Ok((
                "AQoEXAMPLEH4aoAH0gNCAPy/J7o+q==",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "AKIAIOSFODNN7EXAMPLE".to_owned(),
            ))
        );
    }
}

/// A text in another form than the bytes of the secret would give a wrong key, so each one refuses.
#[test]
fn a_secret_read_refuses_each_text_that_is_not_the_bytes_of_the_secret() {
    let short = Limits {
        text_bytes_max: 3,
        ..LIMITS
    };
    let utf16: Vec<u8> = "\u{feff}<a>key</a>".encode_utf16().flat_map(u16::to_le_bytes).collect();
    for (input, limits, expected) in [
        (&b"<a>key</a>"[..], &short, Ok("key")),
        (b"<a k='v'>]\n ~</a>", &LIMITS, Ok("]\n ~")),
        (b"<a></a>", &LIMITS, Ok("")),
        (b"<a/>", &LIMITS, Ok("")),
        (b"<a>k&amp;y</a>", &LIMITS, Err((ErrorKind::Type, 3))),
        (b"<a>k&#101;y</a>", &LIMITS, Err((ErrorKind::Type, 3))),
        (b"<a>k\r\ny</a>", &LIMITS, Err((ErrorKind::Type, 3))),
        (b"<a>k]]>y</a>", &LIMITS, Err((ErrorKind::Type, 3))),
        ("<a>ké</a>".as_bytes(), &LIMITS, Err((ErrorKind::Type, 3))),
        (b"<a>k<![CDATA[ey]]></a>", &LIMITS, Err((ErrorKind::Type, 4))),
        (b"<a><![CDATA[key]]></a>", &LIMITS, Err((ErrorKind::Type, 3))),
        (b"<a>key<!--c--></a>", &LIMITS, Err((ErrorKind::Type, 6))),
        (b"<a>key<?p?></a>", &LIMITS, Err((ErrorKind::Type, 6))),
        (b"<a><b>key</b></a>", &LIMITS, Err((ErrorKind::Type, 3))),
        (b"<a>keys</a>", &short, Err((ErrorKind::Limit(Limit::TextBytes), 6))),
        (b"<a>key", &LIMITS, Err((ErrorKind::End, 6))),
        (b"<a>key</b>", &LIMITS, Err((ErrorKind::EndTag, 6))),
        // The reader checks the rest of the document.
        (b"<a>key</a><b/>", &LIMITS, Err((ErrorKind::Syntax, 10))),
        // With no `buf`, no conversion and no entity can hold a copy of the secret.
        (&utf16, &LIMITS, Err((ErrorKind::Buffer, 0))),
        (
            b"<!DOCTYPE a [<!ENTITY e 'key'>]><a>&e;</a>",
            &LIMITS,
            Err((ErrorKind::Type, 35)),
        ),
    ] {
        let read = root_secret(input, limits);
        assert!(
            read.is_none_or(|read| read == expected),
            "{}: {read:?}, not {expected:?}",
            String::from_utf8_lossy(input)
        );
    }
    // The scans of `read` classify whole blocks, with the bytes of the secret.
    let public = with_dit(|dit| {
        xml::read(
            b" <a>key</a>",
            &LIMITS,
            &mut [Slot::EMPTY; 1],
            &mut [],
            None,
            |reader| reader.root()?.text_secret(dit).map(|_| ()),
        )
    });
    if let Ok(public) = public {
        assert_eq!(
            public.map_err(|error| (error.kind(), error.offset())),
            Err((ErrorKind::PublicReader, 1))
        );
    }
}

/// Each file of the W3C suite, by its path.
#[cfg(not(target_family = "wasm"))]
fn suite() -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let (mut files, mut directories) = (
        std::collections::BTreeMap::new(),
        vec![std::path::PathBuf::from("tests/data/fetched/xmlconf")],
    );
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).expect("fetch the XML suite of tests/data/README.md") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
            } else {
                let bytes = std::fs::read(&path).expect("a file");
                files.insert(path, bytes);
            }
        }
    }
    files
}

/// The path of the file that `id` names. XML 1.0 section 4.2.2 makes a system identifier relative to the entity
/// that holds its declaration, which is `document` for an identifier with no base.
fn located(id: &ExternalId<'_>, document: &std::path::Path) -> std::path::PathBuf {
    let base = id
        .base()
        .map_or_else(|| document.to_path_buf(), |base| located(&base, document));
    let mut path = base.parent().expect("a directory").to_path_buf();
    for name in id.system().split('/') {
        match name {
            ".." => _ = path.pop(),
            "." => {}
            name => path.push(name),
        }
    }
    path
}

/// The canonical form of the suite for the content of a document: each element with its attributes in the order
/// of their names, each instruction, and the text with a reference for each character of markup or whitespace.
#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
struct Canonical {
    out: String,
    attributes: Vec<(String, String)>,
    tag: bool,
}

#[cfg(not(target_family = "wasm"))]
impl Canonical {
    fn text(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                '&' => self.out.push_str("&amp;"),
                '<' => self.out.push_str("&lt;"),
                '>' => self.out.push_str("&gt;"),
                '"' => self.out.push_str("&quot;"),
                '\t' | '\n' | '\r' => self.out.push_str(&format!("&#{};", u32::from(c))),
                c => self.out.push(c),
            }
        }
    }

    /// Ends the start tag that waits for its attributes.
    fn finish(&mut self) -> &str {
        if core::mem::take(&mut self.tag) {
            self.attributes.sort();
            for (name, value) in core::mem::take(&mut self.attributes) {
                self.out.push_str(&format!(" {name}=\""));
                self.text(&value);
                self.out.push('"');
            }
            self.out.push('>');
        }
        &self.out
    }

    fn token(&mut self, token: Token<'_>) -> Result<(), Error> {
        let mut buf = vec![0; 1 << 16];
        if let Token::Attribute(name, value) = token {
            self.attributes
                .push((name.as_str().to_owned(), value.decode(&mut buf)?.to_owned()));
            return Ok(());
        }
        self.finish();
        match token {
            Token::Start(name) => {
                self.out.push_str(&format!("<{}", name.as_str()));
                self.tag = true;
            }
            Token::End(name) => self.out.push_str(&format!("</{}>", name.as_str())),
            Token::Text(text) | Token::Cdata(text) => self.text(text.decode(&mut buf)?),
            // The reader gives the data as written. XML 1.0 section 2.11 gives one line feed for each line end.
            Token::Instruction(target, data) => {
                let data = data.replace("\r\n", "\n").replace('\r', "\n");
                self.out.push_str(&format!("<?{target} {data}?>"));
            }
            Token::Attribute(..) | Token::Comment(_) => {}
        }
        Ok(())
    }
}

/// The W3C catalog requires a nonvalidating reader to accept valid and invalid documents. The callback gives each
/// external entity from the files of the suite. Where the suite gives the canonical form of a document, the tokens
/// give that form.
#[cfg(not(target_family = "wasm"))]
#[test]
fn the_w3c_conformance_suite_gives_the_outcome_of_its_catalog() {
    use std::{collections::BTreeMap, path::Path};
    let files = suite();
    let root = Path::new("tests/data/fetched/xmlconf");
    let read = |path: &Path| files.get(path).expect("a file of the suite").clone();
    let catalog = String::from_utf8(read(&root.join("xmlconf.xml"))).expect("UTF-8");
    let attribute = |tag: &str, name: &str| -> Option<String> {
        let tag = tag.replace(char::is_whitespace, " ");
        let (_, value) = tag.split_once(&format!(" {name}="))?;
        let quote = value.chars().next()?;
        Some(value.get(1..)?.split_once(quote)?.0.to_owned())
    };
    let (mut left_out, mut ran, mut wrong, mut encoded) = (BTreeMap::new(), 0, Vec::new(), BTreeMap::new());
    let (mut namespace_dtd, mut loaded, mut compared) = (0, 0, 0);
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
            let document = path.parent().expect("a directory").join(get("URI"));
            let input = read(&document);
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
            let accepted = get("TYPE") != "not-wf";
            let limits = Limits {
                attributes_max: 256,
                name_bytes_max: 1 << 16,
                ..LIMITS
            };
            let (mut calls, mut canonical) = (0, Canonical::default());
            let outcome = xml::visit(
                &input,
                &limits,
                &mut [Slot::EMPTY; 1 << 11],
                &mut vec![0; input.len() * 7 + (1 << 16)],
                Some(&mut |id| {
                    calls += 1;
                    files.get(&located(&id, &document)).map(Vec::as_slice)
                }),
                |_, token| canonical.token(token),
            );
            loaded += usize::from(calls != 0);
            // The suite gives the content of some documents in its canonical form. The form of a document with a
            // notation has a DOCTYPE, and the reader gives no token for a DTD.
            let output = Some(get("OUTPUT")).filter(|output| !output.is_empty());
            let output = output.map(|output| read(&path.parent().expect("a directory").join(output)));
            let output = output.map(|output| String::from_utf8(output).expect("UTF-8"));
            if let Some(output) = output.filter(|output| outcome.is_ok() && !output.contains("<!DOCTYPE")) {
                compared += 1;
                if canonical.finish() != output {
                    wrong.push(format!("{} {}: the content differs", get("ID"), get("URI")));
                }
            }
            if get("RECOMMENDATION").starts_with("NS1.0") && text.contains("<!DOCTYPE") {
                namespace_dtd += 1;
            }
            if outcome.is_ok() != accepted
                || outcome.is_err_and(|e| {
                    matches!(
                        e.kind(),
                        ErrorKind::Limit(_) | ErrorKind::Scratch | ErrorKind::Buffer | ErrorKind::External
                    )
                })
            {
                wrong.push(format!(
                    "{} {} {} {}: {:?}",
                    get("ID"),
                    get("URI"),
                    get("TYPE"),
                    get("ENTITIES"),
                    outcome.err()
                ));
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
    assert_eq!(namespace_dtd, 18);
    assert_eq!(
        (loaded, compared),
        (239, 354),
        "the documents that ask for an external entity, and those with a canonical form"
    );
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
fn outcome(input: &[u8], scratch: &mut [Slot]) -> (Vec<(usize, String)>, Option<Refusal>) {
    let wide = Limits {
        input_bytes_max: u32::MAX,
        depth_max: u16::MAX,
        name_bytes_max: u32::MAX,
        attributes_max: u16::MAX,
        text_bytes_max: u32::MAX,
        bindings_max: u16::MAX,
        expansion_bytes_max: 1 << 20,
        entity_depth_max: 64,
    };
    let mut tokens = Vec::new();
    let result = xml::visit(
        input,
        &wide,
        scratch,
        &mut vec![0; input.len() * 7],
        None,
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
    /// Appends a character, or gives `None` for one that the encoding does not have.
    type Encode = Box<dyn Fn(char, &mut Vec<u8>) -> Option<()>>;
    let utf16 = |be: bool| -> Encode {
        Box::new(move |c, out| {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.extend(if be { unit.to_be_bytes() } else { unit.to_le_bytes() });
            }
            Some(())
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
        let encode: Encode = Box::new(move |c, out| {
            out.push(if c.is_ascii() { c as u8 } else { *bytes.get(&c)? });
            Some(())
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
    let mut scratch = vec![Slot::EMPTY; 1 << 16];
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
        let (tokens, refusal) = outcome(body.as_bytes(), &mut scratch);
        'encodings: for (name, bom, encode) in &encodings {
            let mut input = bom.to_vec();
            let declaration = name.map(|name| format!("<?xml version=\"1.0\" encoding=\"{name}\"?>"));
            for c in declaration.unwrap_or_default().chars() {
                encode(c, &mut input).expect("an ASCII character");
            }
            let mut offsets = vec![usize::MAX; body.len() + 1];
            for (at, c) in body.char_indices() {
                offsets[at] = input.len();
                if encode(c, &mut input).is_none() {
                    continue 'encodings;
                }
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
                outcome(&input, &mut scratch),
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

/// The document of [`complete`] with one part.
const COMPLETE: &str = "<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Part>\
<ETag>\"a54357aff0632cce46d942af68356b38\"</ETag><PartNumber>1</PartNumber></Part></CompleteMultipartUpload>";

#[test]
fn the_writer_gives_the_published_s3_body_and_short_outputs_refuse() {
    let mut out = vec![0; COMPLETE.len()];
    assert_eq!(xml::write(&mut out, |doc| complete(doc, 1)), Ok(COMPLETE.len()));
    assert_eq!(out, COMPLETE.as_bytes());
    for len in 0..COMPLETE.len() {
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
        xml::read(body, &limits, &mut [Slot::EMPTY; 4], &mut [], None, |reader| {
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
    // A failed call leaves the element as it was, so it closes as an empty element.
    let len = xml::write(&mut out, |doc| {
        doc.element("a", |a| {
            a.attribute("b", "1\u{1}").or(Ok(()))?;
            a.text("t\u{1}").or(Ok(()))?;
            a.element("b", |b| b.text("\u{1}")).or(Ok(()))
        })
    });
    assert_eq!(len.map(|len| &out[..len]), Ok(&b"<a/>"[..]));
}

/// One event of a document for the writer.
#[derive(Clone, Debug, PartialEq)]
enum Event {
    Start(String),
    Attribute(String, String),
    Text(String),
    End,
}

/// The tags, the attributes, and the text of a document.
fn events(input: &[u8]) -> Result<Vec<Event>, Error> {
    let (mut events, mut buf, mut storage) = (Vec::new(), vec![0; input.len()], vec![0; input.len() * 7]);
    xml::read(input, &LIMITS, &mut [Slot::EMPTY; 64], &mut storage, None, |reader| {
        while let Some((_, token)) = reader.next()? {
            events.push(match token {
                Token::Start(name) => Event::Start(name.as_str().to_owned()),
                Token::Attribute(name, value) => {
                    Event::Attribute(name.as_str().to_owned(), value.decode(&mut buf)?.to_owned())
                }
                Token::Text(text) | Token::Cdata(text) => Event::Text(text.decode(&mut buf)?.to_owned()),
                Token::End(_) => Event::End,
                Token::Comment(_) | Token::Instruction(..) => continue,
            });
        }
        Ok(())
    })?;
    Ok(events)
}

/// Writes at most `items` items of the content of an element: each attribute, text, or element.
fn write_items(writer: &mut xml::Writer<'_>, events: &mut &[Event], items: usize) -> Result<(), Error> {
    for _ in 0..items {
        let [event, rest @ ..] = *events else { break };
        let mut rest = rest;
        match event {
            Event::Start(name) => {
                writer.element(name, |element| write_items(element, &mut rest, usize::MAX))?;
                rest = &rest[1..];
            }
            Event::Attribute(name, value) => writer.attribute(name, value)?,
            Event::Text(text) => writer.text(text)?,
            Event::End => break,
        }
        *events = rest;
    }
    Ok(())
}

/// Writes `events` with a session, and gives all its output. One call opens or ends an element, or writes `items`
/// items. An element inside `depth` open elements is one item. After a call, the caller takes the output, swaps the
/// buffer, or does neither, by turns. The buffer starts empty. A call that has no room gets `more` bytes.
fn write_in_pieces(mut events: &[Event], depth: usize, items: usize, more: usize) -> Result<Vec<u8>, Error> {
    let (mut body, mut doc) = (Vec::new(), WriteSession::new(Vec::new()));
    let (mut open, mut len, mut turn) = (0, 0, 0);
    while let [event, rest @ ..] = events {
        let mut after = rest;
        let written = match event {
            Event::Start(name) if open < depth => doc.open(name).map(|()| open += 1),
            Event::End => doc.close().map(|()| open -= 1),
            _ => {
                after = events;
                doc.write(|writer| write_items(writer, &mut after, items))
            }
        };
        let full = written.is_err_and(|error| error.kind() == ErrorKind::Full && *event != Event::End);
        if !full {
            written?;
            (events, turn) = (after, turn + 1);
        }
        if full || turn % 3 == 0 {
            let output = doc.take();
            if !output.is_empty() {
                body.extend_from_slice(output);
                continue;
            }
        }
        if full || turn % 3 == 1 {
            len += if full { more } else { 0 };
            let mut buf = vec![0xa5; len];
            let output = doc.swap(&mut buf)?;
            body.extend_from_slice(&buf[..output]);
        }
    }
    body.extend_from_slice(doc.finish()?);
    Ok(body)
}

/// The writer gives the text of each small document that the reader reads. It refuses each other one with the kind of
/// the reader, at the byte before the name at which the reader refuses. A session does the same, one event in a call.
#[test]
fn the_writer_takes_the_namespaces_that_the_reader_takes() {
    type Tag<'a> = (&'a str, Vec<(&'a str, &'a str)>);
    /// Each name with none, with each one, and with each two of the attributes, written as `name=value`.
    fn tags<'a>(names: &'a str, attributes: &'a str) -> Vec<Tag<'a>> {
        let one = || attributes.split(' ').filter_map(|attribute| attribute.split_once('='));
        let two = one().flat_map(|a| one().map(move |b| vec![a, b]));
        let lists: Vec<_> = [vec![]].into_iter().chain(one().map(|a| vec![a])).chain(two).collect();
        let tags = names
            .split(' ')
            .flat_map(|name| lists.iter().map(move |list| (name, list.clone())));
        tags.collect()
    }
    let start = |(name, attributes): &Tag<'_>| -> Vec<Event> {
        let attributes = attributes
            .iter()
            .map(|&(name, value)| Event::Attribute(name.into(), value.into()));
        [Event::Start((*name).into())].into_iter().chain(attributes).collect()
    };
    let (mut out, mut taken) = ([0; 512], 0);
    let mut compare = |root: &Tag<'_>, first: &Tag<'_>, second: &Tag<'_>, nested: bool| {
        let [open, one, two] = [root, first, second].map(|(name, attributes)| {
            let attributes = attributes.iter().map(|(name, value)| format!(" {name}=\"{value}\""));
            format!("<{name}{}", attributes.collect::<String>())
        });
        let text = if nested {
            format!("{open}>{one}>{two}/></{}></{}>", first.0, root.0)
        } else {
            format!("{open}>{one}/>{two}/></{}>", root.0)
        };
        let read = xml::visit(
            text.as_bytes(),
            &LIMITS,
            &mut [Slot::EMPTY; 32],
            &mut [],
            None,
            |_, _| Ok(()),
        );
        let expected = read
            .map(|()| text.as_bytes())
            .map_err(|error| (error.kind(), error.offset()));
        let refusal = |error: Error| (error.kind(), error.offset() + 1);
        let (mut events, ends) = (start(root), [Event::End, Event::End, Event::End]);
        events.extend(start(first));
        events.extend_from_slice(&ends[..usize::from(!nested)]);
        events.extend(start(second));
        events.extend_from_slice(&ends[usize::from(!nested)..]);
        let written = xml::write(&mut out, |doc| write_items(doc, &mut &events[..], 1));
        assert_eq!(written.map(|len| &out[..len]).map_err(refusal), expected, "{text}");
        let written = write_in_pieces(&events, usize::MAX, 1, 512);
        assert_eq!(
            written.as_deref().map_err(|&error| refusal(error)),
            expected,
            "{text} in pieces"
        );
        taken += usize::from(read.is_ok());
    };
    // Each constraint on one tag, between a parent that declares `p` and an element that uses it.
    let constraints = "xmlns=u xmlns= xmlns:p=u xmlns:p=v xmlns:p= xmlns:q=u xmlns:xml=u xmlns:xmlns=u p:x=1 q:x=1 x=1 \
                       xml:x=1 p:y=1 xmlns=http://www.w3.org/XML/1998/namespace xmlns:q=http://www.w3.org/2000/xmlns/ \
                       xmlns:p=http://www.w3.org/XML/1998/namespace xmlns:xml=http://www.w3.org/XML/1998/namespace";
    for tag in tags("a p:a q:a xml:a xmlns:a", constraints) {
        compare(&("r", vec![("xmlns:p", "u")]), &tag, &("p:e", vec![]), true);
    }
    // Each scope of two prefixes with one URI, over nested elements and siblings.
    let scopes = tags("a p:a q:a", "xmlns:p=u xmlns:q=u p:x=1 q:x=1");
    for root in scopes.iter().filter(|tag| tag.1.len() < 2) {
        for first in &scopes {
            for second in &scopes {
                compare(root, first, second, true);
                compare(root, first, second, false);
            }
        }
    }
    assert_eq!(taken, 10_204, "the documents that both take");
}

/// A tag with more attributes than the writer has classes, and longer than its offsets reach.
#[test]
fn a_tag_of_any_size_refuses_each_repeated_name_and_binds_each_prefix() {
    let prefixes: Vec<String> = (0..200).map(|n| format!("p{n}")).collect();
    let (long, mut out) = ("v".repeat(1 << 16), vec![0; 1 << 17]);
    let written = xml::write(&mut out, |doc| {
        doc.element("r", |tag| {
            for (at, prefix) in prefixes.iter().enumerate() {
                if at == 100 {
                    tag.attribute("long", &long)?;
                }
                tag.attribute(&format!("xmlns:{prefix}"), "u")?;
            }
            for prefix in &prefixes {
                let repeated = tag.attribute(&format!("xmlns:{prefix}"), "u");
                assert_eq!(repeated.map_err(|error| error.kind()), Err(ErrorKind::Duplicate));
            }
            prefixes
                .iter()
                .try_for_each(|prefix| tag.element(&format!("{prefix}:e"), |_| Ok(())))
        })
    });
    assert!(written.is_ok_and(|len| len > 1 << 16), "{written:?}");
}

/// The elements and attributes of a document with their namespaces, and its text, with adjacent text joined.
#[cfg(not(target_family = "wasm"))]
fn content(input: &[u8]) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = Vec::new();
    let mut buf = vec![0; input.len()];
    xml::visit(
        input,
        &LIMITS,
        &mut [Slot::EMPTY; 64],
        &mut vec![0; input.len() * 7],
        None,
        |_, token| {
            match token {
                Token::Start(name) | Token::End(name) => out.push(format!("<{}", named(name, &mut buf)?)),
                Token::Attribute(name, value) => {
                    out.push(format!("{}={}", named(name, &mut buf)?, value.decode(&mut buf)?));
                }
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
    assert_eq!(documents.len(), 3078, "the XML files of the W3C archive");
    for path in documents {
        let input = std::fs::read(path).expect("a document");
        let Ok(expected) = content(&input) else { continue };
        let (mut out, events) = (
            vec![0; input.len() * 6 + 64],
            events(&input).expect("the document reads"),
        );
        let len = xml::write(&mut out, |doc| write_items(doc, &mut &events[..], 1)).expect("the document writes");
        assert_eq!(content(&out[..len]), Ok(expected));
        for (depth, items) in [(usize::MAX, 1), (1, usize::MAX)] {
            let pieces = write_in_pieces(&events, depth, items, 64 + len / 16);
            assert_eq!(pieces.as_deref(), Ok(&out[..len]));
        }
        rewritten += 1;
    }
    // This count also covers documents outside the catalog and editions before the fifth.
    assert_eq!(rewritten, 1823, "the documents that read and write at these limits");
}

/// The buffer grows by one byte at each refusal, so each call runs at the exact length that it needs.
#[test]
fn a_session_gives_the_bytes_of_one_call_at_each_buffer_length() {
    let each = |of: fn(char) -> String| ('a'..='p').map(of).collect::<String>();
    let declared = each(|prefix| format!(" xmlns:{prefix}=\"{}\"", u32::from(prefix)));
    let (elements, attributes) = (
        each(|prefix| format!("<{prefix}:e/>")),
        each(|prefix| format!(" {prefix}:x=\"\"")),
    );
    for document in [
        "<a/>",
        COMPLETE,
        // The two attributes of the last element have two namespaces again after the end of `e`.
        "<a:r xmlns:a=\"1\" xmlns:i=\"2\"><e xmlns:i=\"1\" i:x=\"&lt;&quot;\">t&amp;<a:e xmlns:a=\"3\"/>\u{e9}</e>\
         <i:e a:x=\"\" i:x=\"\"/></a:r>",
        &format!("<r{declared}>{elements}<e{attributes}/></r>"),
    ] {
        let events = events(document.as_bytes()).expect("the document reads");
        for (depth, items) in [0, 1, 2, usize::MAX]
            .into_iter()
            .flat_map(|depth| [1, 2, usize::MAX].map(|n| (depth, n)))
        {
            let pieces = write_in_pieces(&events, depth, items, 1).map(|pieces| String::from_utf8(pieces).unwrap());
            assert_eq!(
                pieces.as_deref(),
                Ok(document),
                "{items} items in a call, inside {depth} open elements"
            );
        }
    }
}

#[test]
fn a_refused_call_of_a_session_changes_nothing_and_counts_from_the_start_of_the_document() {
    let refusal = |result: Result<(), Error>| result.map_err(|error| (error.kind(), error.offset()));
    let (mut body, mut doc) = (Vec::new(), WriteSession::new([0; 128]));
    assert_eq!(refusal(doc.write(|doc| doc.text("t"))), Err((ErrorKind::Type, 0)));
    assert_eq!(refusal(doc.open("1a")), Err((ErrorKind::Name, 0)));
    assert_eq!(refusal(doc.close()), Err((ErrorKind::Type, 0)));
    assert_eq!(refusal(doc.finish().map(|_| ())), Err((ErrorKind::Type, 0)));
    assert_eq!(doc.write(|doc| doc.declaration()), Ok(()));
    body.extend_from_slice(doc.take());
    assert_eq!(refusal(doc.write(|doc| doc.declaration())), Err((ErrorKind::Type, 38)));

    assert_eq!(doc.open("a"), Ok(()));
    assert_eq!(doc.write(|a| a.attribute("b", "1")), Ok(()));
    assert_eq!(doc.take(), b"", "the start tag can get more attributes");
    assert_eq!(
        refusal(doc.write(|a| a.attribute("b", "2"))),
        Err((ErrorKind::Duplicate, 46))
    );
    // For example, the refusal of a decode in `content`.
    let own = Error::new(ErrorKind::Output, 7);
    let declare = |a: &mut xml::Writer<'_>| {
        a.attribute("xmlns:p", "u")?;
        a.element("p:c", |_| Ok(()))
    };
    assert_eq!(doc.write(|a| declare(a).and(Err(own))), Err(own));
    let undeclared = doc.write(|a| a.element("p:c", |_| Ok(())));
    assert_eq!(refusal(undeclared), Err((ErrorKind::Prefix, 47)));

    assert_eq!(doc.write(|a| a.text("t")), Ok(()));
    assert_eq!(
        refusal(doc.write(|a| a.attribute("c", "1"))),
        Err((ErrorKind::Type, 48))
    );
    assert_eq!(refusal(doc.finish().map(|_| ())), Err((ErrorKind::Type, 0)));
    assert_eq!(
        doc.open("c").and_then(|()| doc.close()).and_then(|()| doc.close()),
        Ok(())
    );
    assert_eq!(refusal(doc.open("d")), Err((ErrorKind::Type, 56)));
    assert_eq!(refusal(doc.close()), Err((ErrorKind::Type, 56)));
    body.extend_from_slice(doc.finish().expect("the root element is complete"));
    assert_eq!(body, b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><a b=\"1\">t<c/></a>");
    assert_eq!(refusal(doc.close()), Err((ErrorKind::Type, 0)), "the next document");
}

/// A session keeps the end tag of each open element, the text of each declaration in scope, and a `usize` for each.
#[test]
fn a_session_fills_its_room_and_no_more() {
    let kept = "</p:a>p=\"u\"".len() + 2 * size_of::<usize>();
    let mut doc = WriteSession::new(vec![0; kept + 40]);
    assert_eq!(doc.open("p:a"), Ok(()));
    let start = |a: &mut xml::Writer<'_>| a.attribute("xmlns:p", "u").and_then(|()| a.text(""));
    assert_eq!(doc.write(start), Ok(()));
    assert_eq!(doc.room(), 40 - "<p:a xmlns:p=\"u\">".len());
    let (fits, longer) = ("x".repeat(doc.room()), "x".repeat(doc.room() + 1));
    let refused = doc.write(|a| a.text(&longer));
    assert_eq!(refused.map_err(|error| error.kind()), Err(ErrorKind::Full));
    assert_eq!((doc.write(|a| a.text(&fits)), doc.room()), (Ok(()), 0));

    let (mut short, mut buf) = (vec![0; kept - 1], vec![0; kept]);
    assert_eq!(doc.swap(&mut short).map_err(|error| error.kind()), Err(ErrorKind::Full));
    assert_eq!((doc.swap(&mut buf), buf.len()), (Ok(40), kept + 40));
    assert_eq!((doc.room(), doc.close()), (0, Ok(())), "the end tag has its room");
    assert_eq!(doc.finish(), Ok(&b"</p:a>"[..]));
}

/// A session that walks its open elements for a prefix, or at the end of an element, does not end within the time limit
/// of a test.
#[test]
fn the_open_elements_of_a_session_have_a_linear_cost() {
    let depth = 1 << 19;
    let (mut body, mut doc) = (Vec::new(), WriteSession::new(vec![0; 1 << 25]));
    let mut write = || -> Result<(), Error> {
        doc.open("p:r")?;
        doc.write(|r| r.attribute("xmlns:p", "u"))?;
        for _ in 0..depth {
            doc.open("p:e")?;
            doc.write(|e| e.attribute("xmlns:q", "u"))?;
            body.extend_from_slice(doc.take());
        }
        for _ in 0..depth {
            doc.write(|e| e.element("q:s", |s| s.attribute("p:x", "")))?;
            doc.open("p:s")?;
            doc.write(|s| s.attribute("xmlns:q", "v"))?;
            doc.close()?;
        }
        (0..=depth).try_for_each(|_| doc.close())?;
        body.extend_from_slice(doc.finish()?);
        Ok(())
    };
    assert_eq!(write(), Ok(()));
    let nested = ["<p:r xmlns:p=\"u\">", &"<p:e xmlns:q=\"u\">".repeat(depth)].concat();
    let siblings = "<q:s p:x=\"\"/><p:s xmlns:q=\"v\"/>".repeat(depth);
    let expected = [&nested, &siblings, &"</p:e>".repeat(depth), "</p:r>"].concat();
    assert!(body == expected.as_bytes(), "the document of the session differs");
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
        let outcome = xml::visit(
            &input,
            &limits,
            &mut [Slot::EMPTY; 1],
            &mut vec![0; len],
            None,
            |_, _| {
                tokens += 1;
                Ok(())
            },
        );
        let outcome = outcome.map(|()| tokens).map_err(|error| (error.kind(), error.offset()));
        assert_eq!(outcome, expected, "{:?}", String::from_utf8_lossy(&input));
    }
}

/// Nine replacements of 40 bytes consume the full budget on the first path to a leaf.
/// Stop at the first leaf even if a reader fails to charge a nested reference.
#[test]
fn nine_levels_of_ten_entities_stop_before_the_first_leaf() {
    use core::fmt::Write;
    let mut doc = String::from("<!DOCTYPE r [<!ENTITY e0 'x'>");
    for level in 1..=9 {
        let references = format!("&e{};", level - 1).repeat(10);
        write!(doc, "<!ENTITY e{level} '{references}'>").unwrap();
    }
    doc.push_str("]><r>");
    let at = doc.len();
    doc.push_str("&e9;</r>");
    let limits = Limits {
        expansion_bytes_max: 9 * 40,
        ..LIMITS
    };
    let outcome = xml::visit(
        doc.as_bytes(),
        &limits,
        &mut [Slot::EMPTY; 31],
        &mut [],
        None,
        |pos, token| {
            if matches!(token, Token::Text(_)) {
                return Err(Error::new(ErrorKind::Type, pos));
            }
            Ok(())
        },
    );
    assert_eq!(outcome, Err(Error::new(ErrorKind::Limit(Limit::ExpansionBytes), at)));
}

#[test]
fn each_entity_reference_charges_its_bytes_and_depth_at_the_outer_reference() {
    let doc = "<!DOCTYPE r [<!ENTITY a 'é'><!ENTITY b '&a;&a;'>]><r>&b;</r>";
    let at = doc.find("&b;").unwrap();
    let limits = Limits {
        expansion_bytes_max: 10,
        entity_depth_max: 2,
        ..LIMITS
    };
    let mut scratch = [Slot::EMPTY; 8];
    let output = tokens(doc.as_bytes(), &limits, &mut scratch).unwrap();
    assert_eq!(&output[1..3], [format!("{at} text é"), format!("{at} text é")]);
    for (limited, why) in [
        (
            Limits {
                expansion_bytes_max: 9,
                ..limits
            },
            Limit::ExpansionBytes,
        ),
        (
            Limits {
                entity_depth_max: 1,
                ..limits
            },
            Limit::EntityDepth,
        ),
        (
            Limits {
                entity_depth_max: 0,
                ..limits
            },
            Limit::EntityDepth,
        ),
    ] {
        assert_eq!(refusal(doc.as_bytes(), &limited, 8), (ErrorKind::Limit(why), at));
    }
    let one = Limits {
        expansion_bytes_max: 1,
        ..LIMITS
    };
    for (doc, at) in [
        ("<!DOCTYPE r [<!ENTITY a ''>]><r>&a;&a;</r>", "&a;</r>"),
        ("<!DOCTYPE r [<!ENTITY a 'xx'>]><r v='&a;'/>", "&a;"),
        ("<!DOCTYPE r [<!ENTITY % a '  '>%a;]><r/>", "%a;"),
        ("<!DOCTYPE r [<!ATTLIST r a CDATA 'xy'>]><r/>", "<r/>"),
    ] {
        assert_eq!(
            refusal(doc.as_bytes(), &one, 8),
            (ErrorKind::Limit(Limit::ExpansionBytes), doc.find(at).unwrap())
        );
    }
}

#[test]
fn nested_entities_keep_their_markup_scope_and_reference_offset() {
    let doc = r#"<!DOCTYPE r [
        <!ENTITY leaf "&#60;p:b v='&amp;'/>">
        <!ENTITY pair "<p:a>&leaf;<!--ok--><?pi go?><![CDATA[&leaf;]]></p:a>">
        ]><r xmlns:p="urn:p">before&pair;after</r>"#;
    let at = doc.find("&pair;").unwrap();
    let output = tokens(doc.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 12]).unwrap();
    let events = [
        "start p:a (urn:p)",
        "start p:b (urn:p)",
        "attribute v &",
        "end p:b (urn:p)",
        "comment ok",
        "instruction pi go",
        "cdata &leaf;",
        "end p:a (urn:p)",
    ];
    assert_eq!(output[3..11], events.map(|event| format!("{at} {event}")));
    assert_eq!(output[11], format!("{} text after", at + 6));

    xml::read(
        doc.as_bytes(),
        &LIMITS,
        &mut [Slot::EMPTY; 12],
        &mut [0; 512],
        None,
        |reader| {
            let mut children = reader.root()?.children();
            let a = children.next()?.unwrap();
            assert_eq!(a.offset(), at);
            assert!(a.is("urn:p", "a"));
            let mut inside = a.children();
            let b = inside.next()?.unwrap();
            assert_eq!(b.offset(), at);
            assert!(b.is("urn:p", "b"));
            let value = b.attribute("v").unwrap();
            assert_eq!(value.raw(), "&amp;");
            assert_eq!(value.decode(&mut [0])?, "&");
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn recursion_external_data_and_unbalanced_markup_refuse_at_the_reference() {
    for (doc, spelling, cause) in [
        (
            "<!DOCTYPE r [<!ENTITY x '&x;'>]><r>&x;</r>",
            "&x;",
            ErrorKind::Recursive,
        ),
        (
            "<!DOCTYPE r [<!ENTITY x '&y;'><!ENTITY y '&x;'>]><r a='&x;'/>",
            "&x;",
            ErrorKind::Recursive,
        ),
        (
            "<!DOCTYPE r [<!ENTITY % x '&#37;x;'>%x;]><r/>",
            "%x;",
            ErrorKind::Recursive,
        ),
        (
            "<!DOCTYPE r [<!ENTITY x '<b>'>]><r>&x;</b></r>",
            "&x;",
            ErrorKind::EndTag,
        ),
        (
            "<!DOCTYPE r [<!ENTITY x '</r><r>'>]><r>&x;</r>",
            "&x;",
            ErrorKind::EndTag,
        ),
        (
            "<!DOCTYPE r [<!ENTITY x SYSTEM 'file'>]><r>&x;</r>",
            "&x;",
            ErrorKind::External,
        ),
        (
            "<!DOCTYPE r [<!ENTITY % x SYSTEM 'file'>%x;]><r/>",
            "%x;",
            ErrorKind::External,
        ),
        ("<!DOCTYPE r SYSTEM 'file'><r>&x;</r>", "&x;", ErrorKind::External),
        (
            "<?xml version='1.0' standalone='yes'?><!DOCTYPE r SYSTEM 'file'><r>&x;</r>",
            "&x;",
            ErrorKind::Entity,
        ),
        (
            "<!DOCTYPE r [<!ENTITY x SYSTEM 'file'>]><r a='&x;'/>",
            "&x;",
            ErrorKind::Entity,
        ),
        (
            "<!DOCTYPE r [<!ENTITY x SYSTEM 'file' NDATA img>]><r>&x;</r>",
            "&x;",
            ErrorKind::Entity,
        ),
    ] {
        assert_eq!(
            refusal(doc.as_bytes(), &LIMITS, 12),
            (cause, doc.rfind(spelling).unwrap()),
            "{doc}"
        );
    }
}

#[test]
fn parameter_declarations_supply_defaults_before_namespace_resolution() {
    let doc = r#"<!DOCTYPE p:r [
        <!ENTITY u 'urn:x'>
        <!ENTITY % defs "<!ATTLIST p:r p:n NMTOKENS '  x   y  ' xmlns:p CDATA '&u;' xmlns CDATA 'urn:d'>">
        <!ATTLIST p:r first CDATA 'one'>
        %defs;
        <!ATTLIST p:r p:n CDATA 'ignored' a CDATA #FIXED 'unused'>
        ]><p:r a='set' p:k='ok'><child/></p:r>"#;
    let at = doc.find("<p:r ").unwrap();
    let output = tokens(doc.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 27]).unwrap();
    let xmlns = "http://www.w3.org/2000/xmlns/";
    assert_eq!(
        output[..8],
        [
            format!("{at} start p:r (urn:x)"),
            format!("{} attribute a set", at + 5),
            format!("{} attribute p:k (urn:x) ok", at + 13),
            format!("{at} attribute first one"),
            format!("{at} attribute p:n (urn:x) x y"),
            format!("{at} attribute xmlns:p ({xmlns}) urn:x"),
            format!("{at} attribute xmlns ({xmlns}) urn:d"),
            format!("{} start child (urn:d)", doc.find("<child").unwrap()),
        ]
    );
    xml::read(
        doc.as_bytes(),
        &LIMITS,
        &mut [Slot::EMPTY; 27],
        &mut [0; 1024],
        None,
        |reader| {
            let root = reader.root()?;
            assert!(root.is("urn:x", "r"));
            assert_eq!(root.attribute("p:n").unwrap().decode(&mut [])?, "x y");
            assert_eq!(root.attribute("a").unwrap().decode(&mut [])?, "set");
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn declared_types_normalize_spaces_after_entity_and_character_references() {
    for kind in [
        "CDATA",
        "ID",
        "IDREF",
        "IDREFS",
        "ENTITY",
        "ENTITIES",
        "NMTOKEN",
        "NMTOKENS",
        "(x|y)",
        "NOTATION (x|y)",
    ] {
        let doc =
            format!("<!DOCTYPE r [<!ENTITY w '&#13;&#10;'><!ATTLIST r a {kind} #IMPLIED>]><r a='  x&w;  y&#9; '/>");
        let want = if kind == "CDATA" { "  x    y\t " } else { "x y\t" };
        let output = tokens(doc.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 9]).unwrap();
        assert_eq!(
            output[1],
            format!("{} attribute a {want}", doc.find("a='").unwrap()),
            "{kind}"
        );
    }
    let doc = br#"<!DOCTYPE r [<!ENTITY item "<item a='x&#13;&#10;y'/>">]><r>&item;</r>"#;
    let output = tokens(doc, &LIMITS, &mut [Slot::EMPTY; 6]).unwrap();
    assert!(output[2].ends_with(" attribute a x  y"));
    let doc = b"<!DOCTYPE r [<!ENTITY a '&#13;&amp;'>]><r>1&a;2</r>";
    xml::read(doc, &LIMITS, &mut [Slot::EMPTY; 4], &mut [0; 128], None, |reader| {
        assert_eq!(reader.root()?.text(&mut [0; 8])?, "1\r&2");
        Ok(())
    })
    .unwrap();
}

/// Declares names that are the start of others, and that differ in each pair of bits of a byte. The model keeps the
/// first declaration of each name.
#[test]
fn each_declaration_of_a_dtd_applies_to_its_own_name() {
    use core::fmt::Write;
    use std::collections::BTreeMap;
    let letters = "defgimAQq\u{e8}\u{e9}\u{20ac}\u{1f600}";
    let symbols = format!("1{letters}");
    let long = letters
        .chars()
        .flat_map(|first| symbols.chars().map(move |last| format!("{first}{last}")));
    let names: Vec<String> = letters.chars().map(String::from).chain(long).collect();
    let mut state = 1_u32;
    let mut pick = |count: usize| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 16) as usize % count
    };
    let mut doc = String::from("<!DOCTYPE r [");
    // The parameter entity `x` declares the general entity `x-`.
    let mut entities = BTreeMap::new();
    for n in 0..400 {
        let name = &names[pick(names.len())];
        if n % 2 == 0 {
            write!(doc, "<!ENTITY {name} '{n}'>").unwrap();
            entities.entry(name.clone()).or_insert(n);
        } else {
            write!(doc, "<!ENTITY % {name} \"<!ENTITY {name}- '{n}'>\">").unwrap();
            entities.entry(format!("{name}-")).or_insert(n);
        }
    }
    let parameters: Vec<&str> = entities.keys().filter_map(|name| name.strip_suffix('-')).collect();
    for name in &parameters {
        write!(doc, "%{name};").unwrap();
    }
    // The attributes of each element in the order of their declarations, each with its number and its type. No element
    // and no attribute has a name with an odd index.
    let mut elements: BTreeMap<&str, Vec<(&str, usize, &str)>> = BTreeMap::new();
    for n in 0..1500 {
        let (element, attribute) = (&names[2 * pick(names.len() / 2)], &names[2 * pick(24)]);
        let kind = ["CDATA", "NMTOKENS"][n % 2];
        write!(doc, "<!ATTLIST {element} {attribute} {kind} ").unwrap();
        if n % 3 == 0 {
            doc.push_str("#IMPLIED>");
        } else {
            write!(doc, "' {n}  x '>").unwrap();
        }
        let attributes = elements.entry(element).or_default();
        if attributes.iter().all(|(name, ..)| name != attribute) {
            attributes.push((attribute, n, kind));
        }
    }
    doc.push_str("]><r>");
    let mut expected = vec![format!("{} start r", doc.len() - 3)];
    for name in names.iter().flat_map(|name| [name.clone(), format!("{name}-")]) {
        // A DTD that refers to a parameter entity can lack the declaration. Then the reference is text.
        let text = entities
            .get(&name)
            .map_or_else(|| format!("&{name};"), usize::to_string);
        expected.push(format!("{} text {text}", doc.len()));
        write!(doc, "&{name};").unwrap();
    }
    let value = |kind: &str, written: &str| match kind {
        "CDATA" => written.to_owned(),
        _ => written.split_whitespace().collect::<Vec<_>>().join(" "),
    };
    let mut attributes_max = 0;
    for element in &names {
        let attributes = elements.get(element.as_str()).map_or(&[][..], Vec::as_slice);
        for written in &names[..48] {
            let at = doc.len();
            write!(doc, "<{element} {written}=' 1  2 '/>").unwrap();
            expected.push(format!("{at} start {element}"));
            let first = expected.len();
            let kind = attributes.iter().find(|(name, ..)| name == written);
            let written_value = value(kind.map_or("CDATA", |&(.., kind)| kind), " 1  2 ");
            expected.push(format!(
                "{} attribute {written} {written_value}",
                at + element.len() + 2
            ));
            for &(name, n, kind) in attributes.iter().filter(|&&(name, n, _)| name != written && n % 3 != 0) {
                expected.push(format!("{at} attribute {name} {}", value(kind, &format!(" {n}  x "))));
            }
            attributes_max = attributes_max.max(expected.len() - first);
            expected.push(format!("{} end {element}", doc.len() - 2));
        }
    }
    expected.push(format!("{} end r", doc.len()));
    doc.push_str("</r>");
    let limits = Limits {
        attributes_max: 32,
        entity_depth_max: 1,
        ..LIMITS
    };
    let attributes: usize = elements.values().map(Vec::len).sum();
    let declarations = entities.len() + parameters.len() + elements.len() + attributes;
    // One open entity, two open elements, and the attributes of a tag follow the declarations.
    let slots = 2 * declarations + 1 + 2 + attributes_max;
    let output = tokens(doc.as_bytes(), &limits, &mut vec![Slot::EMPTY; slots]).unwrap();
    for (output, expected) in output.iter().zip(&expected) {
        assert_eq!(output, expected);
    }
    assert_eq!(output.len(), expected.len());
    assert_eq!(refusal(doc.as_bytes(), &limits, slots - 1).0, ErrorKind::Scratch);
    assert_eq!(same_in_pieces("a DTD", doc.as_bytes(), &limits, None, |_| None), Ok(()));
}

#[test]
fn a_standalone_reference_needs_a_local_declaration_and_predefined_names_keep_their_meaning() {
    let doc = r#"<?xml version="1.0" standalone="yes"?><!DOCTYPE r [<!ENTITY % p "<!ENTITY x 'v'>">%p;]><r>&x;</r>"#;
    assert_eq!(
        refusal(doc.as_bytes(), &LIMITS, 7),
        (ErrorKind::Entity, doc.find("&x;").unwrap())
    );
    for declaration in ["amp '&#38;'", "lt '<'", "gt SYSTEM 'x'", "apos 'a'", "quot '&quot;'"] {
        let doc = format!("<!DOCTYPE r [<!ENTITY {declaration}>]><r/>");
        assert_eq!(
            refusal(doc.as_bytes(), &LIMITS, 6),
            (ErrorKind::Entity, doc.find(declaration).unwrap())
        );
    }
    let doc = b"<!DOCTYPE r [<!ENTITY amp '&#38;#38;'><!ENTITY gt '>'>]><r a='&amp;&gt;'/>";
    assert!(tokens(doc, &LIMITS, &mut [Slot::EMPTY; 2]).unwrap()[1].ends_with(" a &>"));
}

#[test]
fn only_a_rewritten_value_needs_bytes_beside_the_declaration_and_frame_slots() {
    let doc = b"<!DOCTYPE r [<!ENTITY x 'word'>]><r a='&amp;&#32;'>&x;</r>";
    xml::read(doc, &LIMITS, &mut [Slot::EMPTY; 5], &mut [], None, |reader| {
        let root = reader.root()?;
        assert_eq!(root.attribute("a").unwrap().decode(&mut [0; 2])?, "& ");
        assert_eq!(root.text(&mut [])?, "word");
        Ok(())
    })
    .unwrap();
    assert_eq!(refusal(doc, &LIMITS, 4).0, ErrorKind::Scratch);
    let doc = b"<!DOCTYPE r [<!ENTITY x 'word'>]><r a='&x;'/>";
    let mut bytes = [0; 64];
    let error = xml::visit(
        doc,
        &LIMITS,
        &mut [Slot::EMPTY; 5],
        &mut bytes[..doc.len() + 3],
        None,
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(error, Error::new(ErrorKind::Buffer, doc.len() - 6));
    let value = xml::read(
        doc,
        &LIMITS,
        &mut [Slot::EMPTY; 5],
        &mut bytes[..doc.len() + 4],
        None,
        |reader| Ok(reader.root()?.attribute("a").unwrap().raw()),
    )
    .unwrap();
    assert_eq!(value, "word");
}

#[test]
fn a_default_prefix_cannot_duplicate_a_written_expanded_name() {
    let doc = "<!DOCTYPE r [<!ATTLIST r xmlns:p CDATA 'u' p:a CDATA 'x'>]><r q:a='y' xmlns:q='u'/>";
    assert_eq!(
        refusal(doc.as_bytes(), &LIMITS, 13),
        (ErrorKind::Duplicate, doc.find("<r ").unwrap())
    );
}

#[test]
fn the_callback_gets_each_identifier_with_its_base_and_its_entity_gives_tokens_at_the_reference() {
    use std::path::{Path, PathBuf};
    let doc = r#"<!DOCTYPE r PUBLIC "-//T//DTD r//EN" "dtd/r.dtd" [<!ENTITY % local SYSTEM 'local.ent'>%local;]><r>&chapter;!</r>"#;
    let files: [(&str, &[u8]); 5] = [
        ("doc/local.ent", b"<!ENTITY chapter SYSTEM 'text/chapter.xml'>"),
        (
            "doc/dtd/r.dtd",
            b"<!ATTLIST r lang CDATA 'en'><!ENTITY % more PUBLIC 'more' 'more.ent'>%more;",
        ),
        (
            "doc/dtd/more.ent",
            b"<!ATTLIST r rev CDATA '2'><!ENTITY note SYSTEM '../note.txt'>",
        ),
        ("doc/text/chapter.xml", b"<p>one &note;</p>"),
        ("doc/note.txt", b"two"),
    ];
    let mut asked = Vec::new();
    let mut external = |id: ExternalId<'_>| {
        let path = located(&id, Path::new("doc/r.xml"));
        let bytes = files
            .iter()
            .find(|(name, _)| Path::new(name) == path)
            .map(|file| file.1);
        asked.push((id.public().map(String::from), id.system().to_owned(), path));
        bytes
    };
    let output = tokens_from(doc.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 25], Some(&mut external));
    let (root, at) = (doc.find("<r>").unwrap(), doc.find("&chapter;").unwrap());
    // Each default follows the internal subset, so the external subset gives both. Each token of an entity has the
    // offset of the reference in the document.
    let expected = [
        format!("{root} start r"),
        format!("{root} attribute lang en"),
        format!("{root} attribute rev 2"),
        format!("{at} start p"),
        format!("{at} text one "),
        format!("{at} text two"),
        format!("{at} end p"),
        format!("{} text !", at + 9),
        format!("{} end r", at + 10),
    ];
    assert_eq!(output, Ok(expected.to_vec()));
    // The reader asks at the first reference, and for the external subset after the internal subset. `note.txt` is
    // relative to `more.ent`, whose own location is relative to the DTD.
    let request = |public: Option<&str>, system: &str, path: &str| {
        (public.map(String::from), system.to_owned(), PathBuf::from(path))
    };
    let expected = [
        request(None, "local.ent", "doc/local.ent"),
        request(Some("-//T//DTD r//EN"), "dtd/r.dtd", "doc/dtd/r.dtd"),
        request(Some("more"), "more.ent", "doc/dtd/more.ent"),
        request(None, "text/chapter.xml", "doc/text/chapter.xml"),
        request(None, "../note.txt", "doc/note.txt"),
    ];
    assert_eq!(asked, expected);
}

#[test]
fn each_external_entity_charges_its_replacement_at_each_reference() {
    let doc = "<!DOCTYPE r SYSTEM 's'><r>&e;&e;</r>";
    // The subset has 22 bytes. The entity has 10 after its text declaration.
    let (subset, entity): (&[u8], &[u8]) = (b"<!ENTITY e SYSTEM 'e'>", b"<?xml encoding='UTF-8'?>0123456789");
    let read = |expansion_bytes_max, entity_depth_max| {
        let limits = Limits {
            expansion_bytes_max,
            entity_depth_max,
            ..LIMITS
        };
        let mut calls = 0;
        let outcome = tokens_from(
            doc.as_bytes(),
            &limits,
            &mut [Slot::EMPTY; 8],
            Some(&mut |id| {
                calls += 1;
                Some(if id.system() == "s" { subset } else { entity })
            }),
        );
        (
            outcome
                .map(|tokens| tokens.len())
                .map_err(|error| (error.kind(), error.offset())),
            calls,
        )
    };
    let budget = |at| Err((ErrorKind::Limit(Limit::ExpansionBytes), at));
    // The subset charges one time and the entity at each reference: 22 + 10 + 10. The caller gives each one time.
    assert_eq!(read(42, 1), (Ok(4), 2));
    assert_eq!(read(41, 1), (budget(doc.rfind("&e;").unwrap()), 2));
    assert_eq!(read(31, 1), (budget(doc.find("&e;").unwrap()), 2));
    assert_eq!(read(21, 1), (budget(0), 1));
    // A spent budget and a depth limit of zero refuse the subset before the call.
    assert_eq!(read(0, 1), (budget(0), 0));
    assert_eq!(read(42, 0), (Err((ErrorKind::Limit(Limit::EntityDepth), 0)), 0));
}

#[test]
fn a_callback_that_gives_no_data_acts_as_no_callback() {
    for (doc, reference) in [
        // An identifier that the document does not use needs no data.
        ("<!DOCTYPE r SYSTEM 's' [<!ENTITY x SYSTEM 'f'>]><r/>", None),
        ("<!DOCTYPE r SYSTEM 's'><r>&x;</r>", Some("&x;")),
        ("<!DOCTYPE r [<!ENTITY x SYSTEM 'f'>]><r>&x;</r>", Some("&x;")),
        ("<!DOCTYPE r [<!ENTITY % x SYSTEM 'f'>%x;]><r/>", Some("%x;")),
    ] {
        let expected = reference.map(|reference| (ErrorKind::External, doc.find(reference).unwrap()));
        let refusal = |outcome: Result<Vec<String>, Error>| outcome.err().map(|error| (error.kind(), error.offset()));
        let none = tokens(doc.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 8]);
        let refused = tokens_from(doc.as_bytes(), &LIMITS, &mut [Slot::EMPTY; 8], Some(&mut |_| None));
        assert_eq!((refusal(none), refusal(refused)), (expected, expected), "{doc}");
    }
}

#[test]
fn an_external_entity_in_each_encoding_gives_its_text_with_one_line_feed_for_each_line_end() {
    let utf16 = |text: &str, unit: fn(u16) -> [u8; 2]| -> Vec<u8> { text.encode_utf16().flat_map(unit).collect() };
    let doc = "<!DOCTYPE r [<!ENTITY e SYSTEM 'e'>]><r>&e;</r>";
    let at = doc.find("&e;").unwrap();
    let read = |doc: &str, entity: &[u8]| {
        tokens_from(
            doc.as_bytes(),
            &LIMITS,
            &mut [Slot::EMPTY; 8],
            Some(&mut |_| Some(entity)),
        )
        .map_err(|error| (error.kind(), error.offset()))
    };
    // XML 1.0 section 2.11 gives one line feed for CR LF and for a lone CR.
    let expected = [
        format!("{} start r", at - 3),
        format!("{at} text \u{e9}\n\nz"),
        format!("{} end r", at + 3),
    ];
    let forms = [
        "\u{e9}\r\n\rz".as_bytes().to_vec(),
        "\u{feff}<?xml version='1.0' encoding='UTF-8'?>\u{e9}\r\n\rz"
            .as_bytes()
            .to_vec(),
        b"<?xml encoding='ISO-8859-1'?>\xe9\r\n\rz".to_vec(),
        utf16("\u{feff}\u{e9}\r\n\rz", u16::to_le_bytes),
        utf16("<?xml encoding='UTF-16BE'?>\u{e9}\r\n\rz", u16::to_be_bytes),
    ];
    for entity in forms {
        assert_eq!(
            read(doc, &entity),
            Ok(expected.to_vec()),
            "{:?}",
            String::from_utf8_lossy(&entity)
        );
    }
    // Each refusal of an entity has the offset of its reference.
    let refusals: [(&[u8], ErrorKind); 9] = [
        (b"<?xml encoding='Shift_JIS'?>x", ErrorKind::Encoding),
        (b"\xef\xbb\xbf<?xml encoding='ISO-8859-1'?>x", ErrorKind::Encoding),
        (b"<?xml encoding='US-ASCII'?>\xe9", ErrorKind::Unmapped),
        (b"\xff\xfex", ErrorKind::Unmapped),
        (b"x\xff", ErrorKind::Utf8),
        (b"x\x01", ErrorKind::Character),
        // A text declaration needs an encoding, and has no standalone flag.
        (b"<?xml version='1.0'?>x", ErrorKind::Syntax),
        (b"<?xml encoding='UTF-8' standalone='yes'?>x", ErrorKind::Syntax),
        // An entity of a document of version 1.0 has that version.
        (b"<?xml version='1.1' encoding='UTF-8'?>x", ErrorKind::Syntax),
    ];
    for (entity, kind) in refusals {
        assert_eq!(
            read(doc, entity),
            Err((kind, at)),
            "{:?}",
            String::from_utf8_lossy(entity)
        );
    }
    let later = format!("<?xml version='1.1'?>{doc}");
    read(&later, b"<?xml version='1.1' encoding='UTF-8'?>x").unwrap();
    // The buffer holds the document and then each entity in UTF-8.
    let visit = |len| {
        xml::visit(
            doc.as_bytes(),
            &LIMITS,
            &mut [Slot::EMPTY; 8],
            &mut vec![0; len],
            Some(&mut |_| Some(b"0123456789")),
            |_, _| Ok(()),
        )
    };
    assert_eq!(visit(doc.len() + 9), Err(Error::new(ErrorKind::Buffer, at)));
    assert_eq!(visit(doc.len() + 10), Ok(()));
}

/// Reads `pieces` with a session, then ends the document. Gives the count of the tokens, the count of those that equal
/// `tokens`, and the outcome. The buffer starts empty. A refusal for room gives it `more` bytes, or the length that the
/// refusal asks for.
fn in_pieces<'p>(
    limits: &Limits,
    scratch: &mut [Slot],
    more: Option<usize>,
    pieces: impl Iterator<Item = &'p [u8]>,
    mut external: Option<&mut xml::External<'_>>,
    tokens: &[(usize, Token<'_>)],
) -> (usize, usize, Result<(), Error>) {
    let mut session = Session::new(limits, scratch, Vec::new());
    let (mut given, mut equal, mut len) = (0, 0, 0);
    for piece in pieces.map(Some).chain([None]) {
        let mut rest = piece.unwrap_or_default();
        loop {
            let mut each = |at, token: Token<'_>| {
                equal += usize::from(tokens.get(given) == Some(&(at, token)));
                given += 1;
                Ok(())
            };
            let result = if piece.is_some() {
                session.visit(&mut rest, external.as_deref_mut(), &mut each)
            } else {
                session.finish(external.as_deref_mut(), &mut each)
            };
            match result {
                Err(error) if error.kind() == ErrorKind::Token => {
                    len = more.map_or_else(|| error.offset(), |more| len + more);
                    session.grow(vec![0xa5; len]);
                }
                Err(error) => return (given, equal, Err(error)),
                Ok(()) => break,
            }
        }
        assert!(rest.is_empty(), "a session reads each piece to its end");
    }
    (given, equal, Ok(()))
}

/// Compares sessions over `input` with one call: in short pieces, and for some `more` also with a cut at each byte and
/// with a buffer that grows by `more` bytes at each refusal. Gives the outcome of the call.
fn same_in_pieces<'s>(
    name: &str,
    input: &[u8],
    limits: &Limits,
    more: Option<usize>,
    mut external: impl FnMut(ExternalId<'_>) -> Option<&'s [u8]>,
) -> Result<(), Error> {
    let (mut scratch, mut again) = ([Slot::EMPTY; 1 << 12], [Slot::EMPTY; 1 << 12]);
    let mut storage = vec![0; input.len() * 7 + (1 << 20)];
    let mut tokens = Vec::new();
    let outcome = {
        let external: &mut xml::External<'_> = &mut |id| external(id);
        xml::visit(
            input,
            limits,
            &mut scratch,
            &mut storage,
            Some(external),
            |at, token| {
                tokens.push((at, token));
                Ok(())
            },
        )
    };
    let mut same = |first: usize, size: usize, more: Option<usize>| {
        let (head, rest) = input.split_at(first);
        let pieces = core::iter::once(head).chain(rest.chunks(size));
        let external: &mut xml::External<'_> = &mut |id| external(id);
        assert_eq!(
            in_pieces(limits, &mut again, more, pieces, Some(external), &tokens),
            (tokens.len(), tokens.len(), outcome),
            "{name} in a piece of {first} and pieces of {size} bytes, with {more:?} more: {}",
            input.escape_ascii()
        );
    };
    for size in [1, 63, 64, 65] {
        same(0, size, None);
    }
    if more.is_some() {
        for size in [1, 3, 64, usize::MAX] {
            same(0, size, more);
        }
        for at in 0..=input.len() {
            same(at, usize::MAX, None);
        }
    }
    outcome
}

/// Each form of a token in content, in a tag, and in a DTD, with characters of each length in UTF-8. The external
/// entities are those of [`each_split_of_a_document_gives_the_tokens_and_the_refusal_of_one_call`].
const ACCEPTED: [&str; 6] = [
    "<!--a-b--><?p q?x?>\r\n<r xmlns='urn:d' xmlns:\u{e9}=\"urn:p\">t&amp;u;\u{20ac}\r\n<\u{e9}:a b='>\"' \u{e9}:c=\"&#x20AC;'\t\"/><b xmlns=''><c\n/>]] ></b><\u{e9}:d ><![CDATA[]] >\u{1f600}<&]]]></\u{e9}:d ></r\t><!--\u{1f600}--> <?e?>\n",
    "<!DOCTYPE r [<!--]>\"--><?p ]>'?><!ENTITY e \"x<b c='&#38;d;'>\r\n&d;</b>\"><!ENTITY d '\u{e9}'><!ELEMENT r (a|b)*><!ATTLIST r xmlns:q CDATA 'urn:&d;' k NMTOKENS ' 1  2 '><!NOTATION n SYSTEM ']>'>]>\n<r q:z='&d;&lt;'>1&e;2<q:s a=' &d;\t'/>&e;</r>",
    "<?xml version='1.0' standalone='no'?><!DOCTYPE r SYSTEM 's' [<!ENTITY % l SYSTEM 'l'>%l;]><r><a/>&x;&y;<a b='&i;'/>&x;&y;]]</r>",
    "<!DOCTYPE r [<!ENTITY e '<e/>'>]><r xmlns:p='u'>&e;<a xmlns:p='&#38;' p:b='c'><p:c/></a><p:d/></r>",
    // The first byte of a document in UTF-16 can be that of a tag too.
    "<\u{1f600}/>",
    "\u{feff}<a>\u{feff}</a>",
];

/// Each kind of refusal at a place that a cut can change.
const REFUSED: [&[u8]; 22] = [
    b"<a><b></a>",
    b"<a b='1' b='2'/>",
    b"<a b='<'/>",
    b"<a b='1'c='2'/>",
    b"<p:a xmlns:q='u'/>",
    b"<a>]]></a>",
    b"<a>x&b;</a>",
    b"<a>&#0;</a>",
    b"<a>x\x01</a>",
    b"<a>x\xff</a>",
    b"<a>x\xe2\x82</a>",
    b"<a/>x",
    b"<a/><b/>",
    b"<!-- -- --><a/>",
    b"<?xml version='1.0' encoding='Shift_JIS'?><a/>",
    b"<?xml version='1.0' encoding='US-ASCII'?><a>\xe9</a>",
    b"<!DOCTYPE a [<!ENTITY e '&e;'>]><a>&e;</a>",
    b"<!DOCTYPE a [<!ENTITY e '<b>'>]><a>&e;</b></a>",
    b"<!DOCTYPE a [<!ENTITY e SYSTEM 'none'>]><a>&e;</a>",
    b"<!DOCTYPE a><!DOCTYPE a><a/>",
    // The reader writes this literal again for its line ends, over the place of the byte that is not UTF-8.
    b"<!DOCTYPE a [<!ENTITY e '\r\n0123456789\r\n\xff z",
    // Three bytes start a document in UTF-16, and the fourth one does not.
    b"\0<\0\xf0\x9f\x98\x80",
];

/// `form` with a comment of 17 KiB in its DOCTYPE, or after a DOCTYPE that holds only the comment. A session keeps the
/// DOCTYPE, so the tokens after it wait for more input or for the end.
fn after_a_long_doctype(form: &[u8]) -> Vec<u8> {
    let subset = format!(" [<!--{}-->", "x".repeat(17 << 10));
    match form.windows(2).position(|pair| pair == b" [") {
        Some(at) => [&form[..at], subset.as_bytes(), &form[at + 2..]].concat(),
        None => [b"<!DOCTYPE a", subset.as_bytes(), b"]>", form].concat(),
    }
}

#[test]
fn each_split_of_a_document_gives_the_tokens_and_the_refusal_of_one_call() {
    let external = |id: ExternalId<'_>| -> Option<&[u8]> {
        match id.system() {
            "s" => Some(b"<!ATTLIST a d CDATA 'D'>"),
            "l" => Some(b"<!ENTITY x SYSTEM 'x'><!ENTITY y SYSTEM 'x'><!ENTITY i 'I'>"),
            "x" => Some(b"<?xml encoding='ISO-8859-1'?><y>\xe9\r\n&i;<z/></y>"),
            _ => None,
        }
    };
    let tight = Limits {
        depth_max: 2,
        name_bytes_max: 7,
        attributes_max: 2,
        text_bytes_max: 6,
        bindings_max: 1,
        expansion_bytes_max: 60,
        entity_depth_max: 1,
        ..LIMITS
    };
    for form in ACCEPTED {
        let outcome = same_in_pieces("a form", form.as_bytes(), &LIMITS, Some(1), external);
        assert_eq!(outcome, Ok(()), "{form}");
        _ = same_in_pieces("a form at the limits", form.as_bytes(), &tight, Some(1), external);
        for len in 0..form.len() {
            _ = same_in_pieces("a cut form", &form.as_bytes()[..len], &LIMITS, None, external);
        }
        for encoded in encodings(form) {
            _ = same_in_pieces("an encoded form", &encoded, &LIMITS, Some(1), external);
        }
        let held = after_a_long_doctype(form.as_bytes());
        _ = same_in_pieces("a form that waits", &held, &LIMITS, None, external);
    }
    for form in REFUSED {
        let outcome = same_in_pieces("a refused form", form, &LIMITS, Some(1), external);
        assert!(outcome.is_err(), "{}", form.escape_ascii());
        let held = after_a_long_doctype(form);
        _ = same_in_pieces("a refused form that waits", &held, &LIMITS, None, external);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let files = suite();
        let is_document = |path: &std::path::Path| path.extension().is_some_and(|extension| extension == "xml");
        let documents = files.iter().filter(|(path, _)| is_document(path));
        for (path, input) in documents {
            let external = |id: ExternalId<'_>| files.get(&located(&id, path)).map(Vec::as_slice);
            let (name, short) = (path.to_string_lossy(), input.len() <= 600);
            _ = same_in_pieces(&name, input, &LIMITS, short.then_some(16), external);
            if let Ok(text) = core::str::from_utf8(input)
                && !text.contains("encoding")
            {
                let [utf16, ..] = encodings(text);
                _ = same_in_pieces(&name, &utf16, &LIMITS, None, external);
            }
        }
    }
}

/// `text` in UTF-16 with a byte-order mark, in UTF-16 with a declaration, and in a single-byte encoding. A character
/// that the last one does not have is a byte that it does not map.
fn encodings(text: &str) -> [Vec<u8>; 3] {
    let declared = |name: &str| format!("<?xml version='1.0' encoding='{name}'?>{text}");
    let marked = format!("\u{feff}{text}");
    [
        marked.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        declared("UTF-16BE").encode_utf16().flat_map(u16::to_be_bytes).collect(),
        declared("windows-1252")
            .chars()
            .map(|c| u8::try_from(c).unwrap_or(0x81))
            .collect(),
    ]
}

/// Each token of the pieces that `session` reads, with its offset.
fn session_tokens<S: AsMut<[Slot]>, B: AsMut<[u8]>>(
    session: &mut Session<S, B>,
    piece: &mut &[u8],
) -> (Vec<String>, Result<(), Error>) {
    let mut out = Vec::new();
    let outcome = session.visit(piece, None, &mut |at, token| {
        out.push(format!("{at} {token:?}"));
        Ok(())
    });
    (out, outcome)
}

/// Refuses a token that `finish` gives. A session that keeps a short text gives each token in the call that reads its
/// end.
const fn late(at: usize, _: Token<'_>) -> Result<(), Error> {
    Err(Error::new(ErrorKind::Type, at))
}

#[test]
fn a_session_holds_one_token_and_asks_for_the_room_of_a_longer_one() {
    // 64 bytes hold each token of a document of 17,007 bytes, and the names of its open elements.
    let doc = format!("<r>{}</r>", "<e a='1'>text</e>".repeat(1000));
    let mut session = Session::new(&LIMITS, [Slot::EMPTY; 3], [0; 64]);
    for _ in 0..2 {
        let mut tokens = 0;
        for mut piece in doc.as_bytes().chunks(16) {
            let (given, outcome) = session_tokens(&mut session, &mut piece);
            assert_eq!((outcome, piece.len()), (Ok(()), 0));
            tokens += given.len();
        }
        // The end of a document is the start of the next one.
        assert_eq!((tokens, session.finish(None, &mut late)), (4002, Ok(())));
    }
    // The text has 100 bytes. The refusal gives a length that is sufficient, and the session goes on with the rest of
    // the piece. Before that, the end of the document cannot pass the token that waits.
    let doc = format!("<a>{}</a>", "x".repeat(100));
    let mut session = Session::new(&LIMITS, vec![Slot::EMPTY], vec![0; 64]);
    let mut piece = doc.as_bytes();
    let (given, refusal) = session_tokens(&mut session, &mut piece);
    let refusal = refusal.unwrap_err();
    assert_eq!((given.len(), refusal.kind()), (1, ErrorKind::Token));
    assert_eq!(session.finish(None, &mut late), Err(refusal));
    assert_eq!(session.finish(None, &mut late), Err(refusal));
    assert_eq!(
        session.grow(vec![0; refusal.offset()]).len(),
        64,
        "the session gives its buffer back"
    );
    let (given, outcome) = session_tokens(&mut session, &mut piece);
    assert_eq!((given.len(), outcome, piece.len()), (2, Ok(()), 0));
    assert!(
        given[0].starts_with("3 Text") && given[1].starts_with("103 End"),
        "{given:?}"
    );
    assert_eq!(session.finish(None, &mut late), Ok(()));
    // A shorter buffer does not replace a longer one.
    assert_eq!(session.grow(vec![0; 1]).len(), 1);
}

#[test]
fn each_other_refusal_of_a_session_is_final_until_a_reset() {
    let limits = Limits {
        input_bytes_max: 9,
        ..LIMITS
    };
    let mut session = Session::new(&limits, [Slot::EMPTY; 4], [0; 64]);
    let refused = |session: &mut Session<_, _>, piece: &str, expected: (ErrorKind, usize)| {
        let outcome = session.visit(&mut piece.as_bytes(), None, &mut |_, token| match token {
            Token::Comment(_) => Err(Error::new(ErrorKind::Type, 2)),
            _ => Ok(()),
        });
        let refusal = outcome.expect_err("the piece is refused");
        assert_eq!((refusal.kind(), refusal.offset()), expected, "{piece}");
        let (given, again) = session_tokens(session, &mut &b"<a/>"[..]);
        assert_eq!(
            (given.len(), again, session.finish(None, &mut late)),
            (0, Err(refusal), Err(refusal)),
            "{piece}"
        );
        session.reset();
    };
    refused(&mut session, "<a></b>", (ErrorKind::EndTag, 3));
    refused(&mut session, "<!--e-->", (ErrorKind::Type, 2));
    refused(&mut session, "<a>1234567", (ErrorKind::Limit(Limit::InputBytes), 9));
}

/// Limits that no document of the cost tests reaches. An implementation with a quadratic cost does not end within the
/// time limit of a test.
const LONG: Limits = Limits {
    input_bytes_max: 1 << 25,
    name_bytes_max: 1 << 24,
    text_bytes_max: 1 << 24,
    expansion_bytes_max: 1 << 24,
    ..LIMITS
};

/// Reads `start` in one piece, then 1 MiB of `part` and `end` in pieces of one byte.
fn read_long(start: &str, part: &str, end: &str) {
    let rest = part.repeat((1 << 20) / part.len()) + end;
    let mut session = Session::new(&LONG, vec![Slot::EMPTY; 1 << 17], vec![0; 1 << 25]);
    for mut piece in core::iter::once(start.as_bytes()).chain(rest.as_bytes().chunks(1)) {
        session
            .visit(&mut piece, None, &mut |_, _| Ok(()))
            .expect("the document has no refusal");
    }
    assert_eq!(session.finish(None, &mut |_, _| Ok(())), Ok(()), "{part}");
}

#[test]
fn a_long_token_in_pieces_of_one_byte_has_a_linear_cost() {
    for (start, part, end) in [
        ("<a>", "x", "</a>"),
        ("<a>", ">]", "</a>"),
        ("<a>", "&#x9;", "</a>"),
        ("<a>;", ";", "</a>"),
        ("<a b='", ">", "'/>"),
        ("<", "a", "/>"),
        ("<a", " ", "/>"),
        ("<!--", "> ", "--><a/>"),
        ("<a><![CDATA[", "]>", "]]></a>"),
        ("<?p ", "?x>", "?><a/>"),
        ("<!DOCTYPE a [<!--", "> ", "-->]><a/>"),
        ("<!DOCTYPE a [", "<!ENTITY e ']>'>", "]><a/>"),
        ("", "<!---->", "<a/>"),
        ("", " ", "<a/>"),
    ] {
        read_long(start, part, end);
    }
}

#[test]
fn a_long_text_that_a_session_keeps_has_a_linear_cost() {
    // The session keeps the DOCTYPE, and the name of each open element.
    let long = "x".repeat(1 << 23);
    read_long(&format!("<!DOCTYPE a [<!--{long}-->]>"), "<?p?>", "<a/>");
    read_long(&format!("<!DOCTYPE a [<!--{long}-->]><a>"), "<b/>", "</a>");
    read_long(&format!("<{long}>"), "<b/>", &format!("</{long}>"));
}

#[test]
fn many_declarations_and_their_uses_have_a_linear_cost() {
    use core::fmt::Write;
    let (mut doc, count) = (String::from("<!DOCTYPE r ["), 1 << 17);
    for n in 0..count {
        write!(doc, "<!ENTITY % e{n} ''>%e{n};<!ENTITY e{n} 'x'>").unwrap();
        write!(doc, "<!ATTLIST e{n} a CDATA 'x'><!ATTLIST r e{n} NMTOKEN #IMPLIED>").unwrap();
    }
    doc.push_str("]><r>");
    for n in 0..count {
        write!(doc, "&e{n};<e{n}/><r e{n}=' x'/>").unwrap();
    }
    doc.push_str("</r>");
    let mut scratch = vec![Slot::EMPTY; 10 * count + 128];
    let mut read = |doc: &str| {
        let (mut found, mut buf) = (0, vec![0; 2 * doc.len()]);
        let outcome = xml::visit(doc.as_bytes(), &LONG, &mut scratch, &mut buf, None, |_, token| {
            if let Token::Text(text) | Token::Attribute(_, text) = token {
                found += usize::from(text.raw() == "x");
            }
            Ok(())
        });
        (outcome, found)
    };
    assert_eq!(read(&doc), (Ok(()), 3 * count));
    // Each long name differs from the next one at a later byte. A search for `d` must not follow them past its own end.
    doc = String::from("<!DOCTYPE r [");
    for n in 1..=1 << 12 {
        write!(doc, "<!ATTLIST {}e a CDATA 'x'>", "d".repeat(n)).unwrap();
    }
    write!(doc, "]><r>{}</r>", "<d/>".repeat(1 << 22)).unwrap();
    assert_eq!(read(&doc), (Ok(()), 0));
}

#[test]
fn nested_ignored_sections_have_a_linear_cost() {
    let depth = 1 << 19;
    let subset = format!("<![IGNORE[{}{}]]>", "<![".repeat(depth), "]]>".repeat(depth));
    let outcome = xml::visit(
        b"<!DOCTYPE r SYSTEM 's'><r/>",
        &LONG,
        &mut [Slot::EMPTY; 2],
        &mut vec![0; subset.len() + 64],
        Some(&mut |_| Some(subset.as_bytes())),
        |_, _| Ok(()),
    );
    assert_eq!(outcome, Ok(()));
}

#[test]
fn the_default_attributes_of_a_converted_document_have_a_linear_cost() {
    // The offset of a default attribute is that of its tag, before the attributes that the tag writes.
    let tags = 200_000;
    let doc = format!(
        "<!DOCTYPE r [<!ATTLIST e d CDATA '1'>]><r>{}</r>",
        "<e a='2'/>".repeat(tags)
    );
    let input: Vec<u8> = format!("\u{feff}{doc}")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let first = 2 + 2 * doc.find("<e").unwrap();
    let mut defaults = 0;
    let outcome = xml::visit(
        &input,
        &LONG,
        &mut [Slot::EMPTY; 8],
        &mut vec![0; input.len()],
        None,
        |at, token| {
            if let Token::Attribute(name, _) = token
                && name.as_str() == "d"
            {
                assert_eq!(at, first + 20 * defaults);
                defaults += 1;
            }
            Ok(())
        },
    );
    assert_eq!((outcome, defaults), (Ok(()), tags));
}
