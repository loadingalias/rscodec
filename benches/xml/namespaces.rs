//! The namespace cells of C702. A visit row gives each element and attribute name as its namespace URI and its local
//! part, with each text and value decoded. A namespace declaration is an attribute in `http://www.w3.org/2000/xmlns/`,
//! as rscodec gives it. The inputs are the S3 list pages, whose elements are in a default namespace, and Atom feeds.
//! A feed has prefixes, declarations in nested scopes, a declaration after the attribute that it binds, and a
//! rebinding of the default namespace. A typed row reads an S3 page by namespace and local part.

use core::{fmt::Write as _, hint::black_box};
use std::sync::LazyLock;

use criterion::Criterion;
use quick_xml::{
    NsReader, XmlVersion,
    escape::resolve_xml_entity,
    events::{BytesStart, Event},
    name::ResolveResult,
};
use rscodec::xml::{self, Name, Slot, Token};

use super::{
    Aligned, CELLS, Canon, Discard, Group, Item, SLOTS, Service, Sink, bytes, note,
    pages::{self, Failure, S3},
    roxmltree_parse, typed_row,
};

const XMLNS: &str = "http://www.w3.org/2000/xmlns/";
const ATOM: &str = "http://www.w3.org/2005/Atom";
const MEDIA: &str = "http://search.yahoo.com/mrss/";
const THREAD: &str = "http://purl.org/syndication/thread/1.0";
const XHTML: &str = "http://www.w3.org/1999/xhtml";
const DC: &str = "http://purl.org/dc/elements/1.1/";

/// The receiver of the events of one document by namespace URI and local part.
trait Expanded {
    fn start(&mut self, namespace: &str, local: &str);
    fn attribute(&mut self, namespace: &str, local: &str, value: &str);
    fn end(&mut self, namespace: &str, local: &str);
    fn chars(&mut self, text: &str);
}

impl Expanded for Discard {
    #[inline(always)]
    fn start(&mut self, namespace: &str, local: &str) {
        black_box((namespace, local));
    }

    #[inline(always)]
    fn attribute(&mut self, namespace: &str, local: &str, value: &str) {
        black_box((namespace, local, value));
    }

    #[inline(always)]
    fn end(&mut self, namespace: &str, local: &str) {
        black_box((namespace, local));
    }

    #[inline(always)]
    fn chars(&mut self, text: &str) {
        black_box(text);
    }
}

/// The check writes each name as `{namespace}local`.
impl Expanded for Canon {
    fn start(&mut self, namespace: &str, local: &str) {
        Sink::start(self, &format!("{{{namespace}}}{local}"));
    }

    fn attribute(&mut self, namespace: &str, local: &str, value: &str) {
        Sink::attribute(self, &format!("{{{namespace}}}{local}"), value);
    }

    fn end(&mut self, namespace: &str, local: &str) {
        Sink::end(self, &format!("{{{namespace}}}{local}"));
    }

    fn chars(&mut self, text: &str) {
        Sink::chars(self, text);
    }
}

/// An Atom feed of `count` entries. Each entry has a link whose attribute `thr:count` comes before its declaration, a
/// `media:thumbnail`, and XHTML content that rebinds the default namespace. One entry in eight declares `dc`.
pub(crate) fn atom(count: usize) -> String {
    let mut doc = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<feed xmlns=\"{ATOM}\" xmlns:media=\"{MEDIA}\" xml:lang=\"en\">\
         <title>Example feed</title><id>urn:uuid:60a76c80-d399-11d9-b93c-0003939e0af6</id>\
         <updated>2026-12-20T18:30:02Z</updated>"
    );
    for index in 0..count {
        let (updated, _) = pages::times(index);
        let title = pages::escaped(&pages::key(index));
        let (declaration, creator) = if index % 8 == 0 {
            (
                format!(" xmlns:dc=\"{DC}\""),
                format!("<dc:creator>Author {}</dc:creator>", index % 13),
            )
        } else {
            (String::new(), String::new())
        };
        write!(
            doc,
            "<entry{declaration}><title>{title}</title><link rel=\"alternate\" type=\"text/html\" \
             href=\"https://example.org/posts/{index}\"/><link rel=\"replies\" type=\"application/atom+xml\" \
             href=\"https://example.org/posts/{index}/comments\" thr:count=\"{}\" xmlns:thr=\"{THREAD}\"/>\
             <id>urn:uuid:{:016x}</id><updated>{updated}</updated><author><name>Author {}</name></author>{creator}\
             <media:thumbnail url=\"https://example.org/thumbnails/{index}.jpg\" width=\"120\" height=\"90\"/>\
             <content type=\"xhtml\"><div xmlns=\"{XHTML}\"><p>Part {index} of <b>{title}</b> &amp; more.</p></div>\
             </content></entry>",
            pages::mix(index, 6) % 50,
            pages::mix(index, 7),
            index % 13,
        )
        .expect("a String takes each text");
    }
    doc.push_str("</feed>");
    doc
}

/// One input document and its events by expanded name, as rscodec reads them.
struct Document {
    name: String,
    doc: Aligned,
    items: Vec<Item>,
}

static DOCUMENTS: LazyLock<Vec<Document>> = LazyLock::new(|| {
    let s3 = [1, 100, 1000].map(|count| (format!("s3-{count}"), pages::s3(count).0));
    let atom = [1, 100, 1000].map(|count| (format!("atom-{count}"), atom(count)));
    s3.into_iter()
        .chain(atom)
        .map(|(name, doc)| {
            let (mut canon, len) = (Canon::default(), doc.len());
            rscodec(
                doc.as_bytes(),
                &mut [Slot::EMPTY; SLOTS],
                &mut vec![0; len],
                &mut vec![0; len],
                &mut canon,
            )
            .expect("rscodec reads each document");
            Document {
                name,
                doc: Aligned::new(doc.as_bytes()),
                items: canon.finish(),
            }
        })
        .collect()
});

fn rscodec(
    doc: &[u8],
    scratch: &mut [Slot],
    uris: &mut [u8],
    buf: &mut [u8],
    sink: &mut impl Expanded,
) -> Result<(), xml::Error> {
    xml::visit(
        doc,
        &super::LIMITS,
        scratch,
        &mut [],
        None,
        #[inline(always)]
        |_, token| {
            match token {
                Token::Start(name) => sink.start(namespace(name, uris)?, name.local()),
                Token::Attribute(name, value) => {
                    sink.attribute(namespace(name, uris)?, name.local(), value.decode(buf)?)
                }
                Token::End(name) => sink.end(namespace(name, uris)?, name.local()),
                Token::Text(text) | Token::Cdata(text) => sink.chars(text.decode(buf)?),
                Token::Comment(_) | Token::Instruction(..) => {}
            }
            Ok(())
        },
    )
}

/// The decoded namespace URI of `name`, or empty for a name in no namespace.
#[inline(always)]
fn namespace<'a: 'b, 'b>(name: Name<'a>, buf: &'b mut [u8]) -> Result<&'b str, xml::Error> {
    name.namespace().map_or(Ok(""), |uri| uri.decode(buf))
}

/// Visits one document with the namespace reader of quick-xml. Each reference arrives as its own event.
fn quick_xml(doc: &[u8], sink: &mut impl Expanded) -> Result<(), Failure> {
    let mut reader = NsReader::from_str(core::str::from_utf8(doc)?);
    loop {
        match reader.read_event()? {
            Event::Start(tag) => quick_xml_start(&reader, &tag, sink)?,
            Event::Empty(tag) => {
                quick_xml_start(&reader, &tag, sink)?;
                let (namespace, local) = reader.resolver().resolve_element(tag.name());
                sink.end(uri(namespace)?, local.into_inner());
            }
            Event::End(tag) => {
                let (namespace, local) = reader.resolver().resolve_element(tag.name());
                sink.end(uri(namespace)?, local.into_inner());
            }
            Event::Text(text) => sink.chars(&text.xml10_content()),
            Event::CData(text) => sink.chars(&text.xml10_content()),
            Event::GeneralRef(reference) => match reference.resolve_char_ref()? {
                Some(c) => sink.chars(c.encode_utf8(&mut [0; 4])),
                None => sink.chars(resolve_xml_entity(&reference).ok_or("an undefined entity")?),
            },
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

#[inline(always)]
fn quick_xml_start<R>(reader: &NsReader<R>, tag: &BytesStart<'_>, sink: &mut impl Expanded) -> Result<(), Failure> {
    let resolver = reader.resolver();
    let (namespace, local) = resolver.resolve_element(tag.name());
    sink.start(uri(namespace)?, local.into_inner());
    for attribute in tag.attributes() {
        let attribute = attribute?;
        let (namespace, local) = resolver.resolve_attribute(attribute.key);
        let local = local.into_inner();
        // quick-xml gives the declaration `xmlns` no namespace, and rscodec gives it the namespace of `xmlns:p`.
        let namespace = match namespace {
            ResolveResult::Unbound if local == "xmlns" => XMLNS,
            namespace => uri(namespace)?,
        };
        sink.attribute(namespace, local, &attribute.normalized_value(XmlVersion::Implicit1_0)?);
    }
    Ok(())
}

fn uri(result: ResolveResult<'_>) -> Result<&str, Failure> {
    match result {
        ResolveResult::Bound(namespace) => Ok(namespace.into_inner()),
        ResolveResult::Unbound => Ok(""),
        ResolveResult::Unknown(prefix) => Err(format!("an unbound prefix {prefix}").into()),
    }
}

/// Gives the events of a roxmltree tree to `sink`. roxmltree keeps the declarations of an element apart from its
/// attributes, so the walk gives each declaration that the element adds as an attribute.
fn roxmltree_walk(node: roxmltree::Node<'_, '_>, sink: &mut impl Expanded) {
    match node.node_type() {
        roxmltree::NodeType::Root => node.children().for_each(|child| roxmltree_walk(child, sink)),
        roxmltree::NodeType::Element => {
            let tag = node.tag_name();
            let namespace = tag.namespace().unwrap_or_default();
            sink.start(namespace, tag.name());
            let inherited = node.parent_element().map(super::namespaces).unwrap_or_default();
            let declared = super::namespaces(node).into_iter();
            for (prefix, uri) in declared.filter(|ns| ns.0.as_deref() != Some("xml") && !inherited.contains(ns)) {
                sink.attribute(XMLNS, prefix.as_deref().unwrap_or("xmlns"), &uri);
            }
            for attribute in node.attributes() {
                sink.attribute(
                    attribute.namespace().unwrap_or_default(),
                    attribute.name(),
                    attribute.value(),
                );
            }
            node.children().for_each(|child| roxmltree_walk(child, sink));
            sink.end(namespace, tag.name());
        }
        roxmltree::NodeType::Text => sink.chars(node.text().unwrap_or_default()),
        roxmltree::NodeType::Comment | roxmltree::NodeType::PI => {}
    }
}

/// A reader of the visit rows. The timed visit and the checked visit run the same code with another sink.
trait Visit {
    fn visit(&mut self, doc: &[u8], sink: &mut impl Expanded) -> Result<(), Failure>;
}

struct Rscodec {
    scratch: Vec<Slot>,
    uris: Vec<u8>,
    buf: Vec<u8>,
}

impl Visit for Rscodec {
    #[inline(always)]
    fn visit(&mut self, doc: &[u8], sink: &mut impl Expanded) -> Result<(), Failure> {
        Ok(rscodec(doc, &mut self.scratch, &mut self.uris, &mut self.buf, sink)?)
    }
}

struct QuickXml;

impl Visit for QuickXml {
    #[inline(always)]
    fn visit(&mut self, doc: &[u8], sink: &mut impl Expanded) -> Result<(), Failure> {
        quick_xml(doc, sink)
    }
}

fn visit_row(group: &mut Group<'_>, document: &'static Document, codec: &str, mut reader: impl Visit) {
    let doc = &document.doc[..];
    if let Err(error) = reader.visit(doc, &mut Discard) {
        note(&format!("no row xml-ns-read/{codec}/{}: {error}", document.name));
        return;
    }
    group.row(
        codec,
        &document.name,
        reader,
        |reader| reader.visit(doc, &mut Discard).is_ok(),
        |read, reader| {
            assert!(read, "{codec} reads {}", document.name);
            let mut canon = Canon::default();
            reader
                .visit(doc, &mut canon)
                .expect("the reader reads the document again");
            assert!(
                canon.finish() == document.items,
                "{codec} gives the expanded names of rscodec for {}",
                document.name
            );
        },
    );
}

/// A row of roxmltree, which builds a tree and resolves each name. The check walks the tree.
fn tree_row(group: &mut Group<'_>, document: &'static Document) {
    let doc = &document.doc[..];
    group.row(
        "roxmltree",
        &document.name,
        (),
        |()| black_box(roxmltree_parse(doc)).is_ok(),
        |read, ()| {
            assert!(read, "roxmltree reads {}", document.name);
            let tree = roxmltree_parse(doc).expect("roxmltree reads the document again");
            let mut canon = Canon::default();
            roxmltree_walk(tree.root(), &mut canon);
            assert!(
                canon.finish() == document.items,
                "roxmltree gives the expanded names of rscodec for {}",
                document.name
            );
        },
    );
}

pub(crate) fn read(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "xml-ns-read");
    for document in DOCUMENTS.iter() {
        let len = document.doc.len();
        group.throughput(bytes(len));
        let reader = Rscodec {
            scratch: vec![Slot::EMPTY; SLOTS],
            uris: vec![0; len],
            buf: vec![0; len],
        };
        visit_row(&mut group, document, "rscodec", reader);
        visit_row(&mut group, document, "quick-xml", QuickXml);
        tree_row(&mut group, document);
    }
}

/// The S3 pages read by namespace and local part.
pub(crate) fn typed(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "xml-ns-typed");
    for cell in CELLS.iter() {
        let Some((Service::S3, page)) = &cell.page else {
            continue;
        };
        group.throughput(bytes(cell.doc.len()));
        let state = (vec![Slot::EMPTY; SLOTS], vec![0; 1 << 12]);
        typed_row(&mut group, cell, page, "rscodec", state, |(scratch, buf), doc, page| {
            pages::rscodec::<S3, true>(doc, scratch, buf, page).is_ok()
        });
        typed_row(&mut group, cell, page, "quick-xml", (), |(), doc, page| {
            pages::quick_xml_namespaces::<S3>(doc, page).is_ok()
        });
        typed_row(&mut group, cell, page, "roxmltree", (), |(), doc, page| {
            pages::roxmltree::<S3, true>(doc, page).is_ok()
        });
    }
}
