//! The XML rivals of C403. A visit row gives each name and each decoded text of one document to a sink, and a tree
//! row builds its tree. Before timing, each row must give the events of rscodec for its document: the same names,
//! decoded text, and attribute values, with adjacent character data joined and the attributes of a tag in name order.
//! A typed row must give the page of its generator. The output of a write row must read back to the events of its
//! document. A session row reads or writes its document in pieces of at most 4 KiB, with the same check. The inputs are
//! the list pages of S3 and Azure, and each document of Silesia `xml` that rscodec admits.

#[path = "../common/aligned.rs"]
mod aligned;
mod bodies;
#[path = "../common/mod.rs"]
mod common;
mod namespaces;
mod pages;
mod session;

use core::hint::black_box;
use std::{fs, path::Path, sync::LazyLock};

use aligned::Aligned;
use common::Group;
use criterion::{Criterion, Throughput};
use pages::{Azure, Failure, Page, S3, Schema};
use quick_xml::{
    XmlVersion,
    escape::resolve_xml_entity,
    events::{BytesStart, Event},
};
use rscodec::xml::{self, Limits, Slot, Token};

pub(crate) const LIMITS: Limits = Limits {
    input_bytes_max: 1 << 24,
    depth_max: 256,
    name_bytes_max: 1 << 10,
    attributes_max: 256,
    text_bytes_max: 1 << 24,
    bindings_max: 256,
    expansion_bytes_max: 1 << 24,
    entity_depth_max: 64,
};

/// One slot for each open element, for each attribute of one tag, and for each declaration in scope, at the limits.
const SLOTS: usize = 768;

const SPACE: [char; 4] = [' ', '\t', '\n', '\r'];

pub(crate) fn main() {
    let marker = 0_u8;
    // A run at eight stack positions checks that each position moves this address.
    note(&format!("stack {}", (&raw const marker).addr() % 4096));
    common::run(&[
        read,
        typed,
        write,
        namespaces::read,
        namespaces::typed,
        session::read,
        session::write,
    ]);
}

/// The receiver of the events of one document, with each text and attribute value decoded.
pub(crate) trait Sink {
    fn start(&mut self, name: &str);
    fn attribute(&mut self, name: &str, value: &str);
    fn end(&mut self, name: &str);
    fn chars(&mut self, text: &str);
    fn comment(&mut self, text: &str);
    fn instruction(&mut self, target: &str, data: &str);
}

/// The sink of a timed visit. It keeps each argument and does no other work.
struct Discard;

impl Sink for Discard {
    #[inline(always)]
    fn start(&mut self, name: &str) {
        black_box(name);
    }

    #[inline(always)]
    fn attribute(&mut self, name: &str, value: &str) {
        black_box((name, value));
    }

    #[inline(always)]
    fn end(&mut self, name: &str) {
        black_box(name);
    }

    #[inline(always)]
    fn chars(&mut self, text: &str) {
        black_box(text);
    }

    #[inline(always)]
    fn comment(&mut self, text: &str) {
        black_box(text);
    }

    #[inline(always)]
    fn instruction(&mut self, target: &str, data: &str) {
        black_box((target, data));
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Item {
    Start(String, Vec<(String, String)>),
    End(String),
    Chars(String),
    Comment(String),
    Instruction(String, String),
}

/// The sink of a check. It joins adjacent character data and drops the whitespace outside the root element.
#[derive(Default)]
struct Canon {
    items: Vec<Item>,
    depth: usize,
}

impl Canon {
    fn finish(mut self) -> Vec<Item> {
        for item in &mut self.items {
            if let Item::Start(_, attributes) = item {
                attributes.sort();
            }
        }
        self.items
    }
}

impl Sink for Canon {
    fn start(&mut self, name: &str) {
        self.depth += 1;
        self.items.push(Item::Start(name.to_owned(), Vec::new()));
    }

    fn attribute(&mut self, name: &str, value: &str) {
        let attributes = match self.items.last_mut() {
            Some(Item::Start(_, attributes)) => Some(attributes),
            _ => None,
        };
        let attributes = attributes.expect("an attribute follows its start tag");
        attributes.push((name.to_owned(), value.to_owned()));
    }

    fn end(&mut self, name: &str) {
        self.depth = self.depth.saturating_sub(1);
        self.items.push(Item::End(name.to_owned()));
    }

    fn chars(&mut self, text: &str) {
        if self.depth == 0 || text.is_empty() {
            return;
        }
        match self.items.last_mut() {
            Some(Item::Chars(earlier)) => earlier.push_str(text),
            _ => self.items.push(Item::Chars(text.to_owned())),
        }
    }

    fn comment(&mut self, text: &str) {
        self.items.push(Item::Comment(text.to_owned()));
    }

    fn instruction(&mut self, target: &str, data: &str) {
        self.items.push(Item::Instruction(target.to_owned(), data.to_owned()));
    }
}

#[derive(Clone, Copy)]
enum Service {
    S3,
    Azure,
}

/// One input document and its events, as rscodec reads them.
struct Cell {
    name: String,
    doc: Aligned,
    items: Vec<Item>,
    /// The service of a list page, and the page that its generator expects.
    page: Option<(Service, Page)>,
}

static CELLS: LazyLock<Vec<Cell>> = LazyLock::new(|| {
    let services = [
        (Service::S3, 1),
        (Service::S3, 100),
        (Service::S3, 1000),
        (Service::Azure, 1),
        (Service::Azure, 100),
        (Service::Azure, 5000),
    ];
    let mut cells: Vec<Cell> = services
        .into_iter()
        .map(|(service, count)| {
            let ((doc, page), name) = match service {
                Service::S3 => (pages::s3(count), format!("s3-{count}")),
                Service::Azure => (pages::azure(count), format!("azure-{count}")),
            };
            let items = events(doc.as_bytes()).expect("rscodec reads each list page");
            Cell {
                name,
                doc: Aligned::new(doc.as_bytes()),
                items,
                page: Some((service, page)),
            }
        })
        .collect();
    for (name, doc) in silesia() {
        match events(&doc) {
            Ok(items) => cells.push(Cell {
                name: format!("silesia-{name}"),
                doc: Aligned::new(&doc),
                items,
                page: None,
            }),
            Err(error) => note(&format!("leave out silesia-{name}: rscodec refuses it with {error}")),
        }
    }
    cells
});

/// The documents of the tar archive Silesia `xml`, by name. A member is a header block of 512 bytes, then its
/// data in blocks of 512 bytes. A zero block ends the archive.
fn silesia() -> Vec<(String, Vec<u8>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/data/fetched/silesia/xml");
    let tar = fs::read(path).expect("fetch the corpora of benches/data/README.md first");
    let mut docs = Vec::new();
    let mut rest = &tar[..];
    while let Some((header, after)) = rest.split_at_checked(512)
        && header.iter().any(|&byte| byte != 0)
    {
        let name = header[..100].split(|&byte| byte == 0).next().unwrap_or_default();
        let size = core::str::from_utf8(&header[124..136])
            .ok()
            .and_then(|octal| usize::from_str_radix(octal.trim_matches(['\0', ' ']), 8).ok())
            .expect("a tar member has an octal size");
        let data = after.get(..size).expect("a tar member is complete");
        let name = String::from_utf8_lossy(name);
        docs.push((name.trim_end_matches(".xml").to_owned(), data.to_vec()));
        rest = after.get(size.next_multiple_of(512)..).unwrap_or_default();
    }
    assert!(!docs.is_empty(), "Silesia xml holds documents");
    docs
}

#[expect(
    clippy::print_stdout,
    reason = "a benchmark binary reports each input and row that it leaves out on standard output, beside Criterion"
)]
fn note(line: &str) {
    println!("{line}");
}

fn bytes(len: usize) -> Throughput {
    Throughput::Bytes(u64::try_from(len).expect("a length fits u64"))
}

/// The events of one document, as rscodec reads them.
fn events(doc: &[u8]) -> Result<Vec<Item>, xml::Error> {
    let mut canon = Canon::default();
    rscodec_visit(doc, &mut [Slot::EMPTY; SLOTS], &mut vec![0; doc.len() * 5], &mut canon)?;
    Ok(canon.finish())
}

fn rscodec_visit(doc: &[u8], scratch: &mut [Slot], buf: &mut [u8], sink: &mut impl Sink) -> Result<(), xml::Error> {
    let (buf, storage) = buf.split_at_mut(doc.len());
    xml::visit(
        doc,
        &LIMITS,
        scratch,
        storage,
        None,
        #[inline(always)]
        |_, token| rscodec_token(token, buf, sink),
    )
}

#[inline(always)]
fn rscodec_token(token: Token<'_>, buf: &mut [u8], sink: &mut impl Sink) -> Result<(), xml::Error> {
    match token {
        Token::Start(name) => sink.start(name.as_str()),
        Token::Attribute(name, value) => sink.attribute(name.as_str(), value.decode(buf)?),
        Token::End(name) => sink.end(name.as_str()),
        Token::Text(text) | Token::Cdata(text) => sink.chars(text.decode(buf)?),
        Token::Comment(text) => sink.comment(text),
        Token::Instruction(target, data) => sink.instruction(target, data),
    }
    Ok(())
}

/// Visits one document with quick-xml.
fn quick_xml_visit(doc: &[u8], sink: &mut impl Sink) -> Result<(), Failure> {
    let mut reader = quick_xml::Reader::from_str(core::str::from_utf8(doc)?);
    while quick_xml_event(reader.read_event()?, sink)? {}
    Ok(())
}

/// Gives one event to `sink`. Each reference arrives as its own event, and the row resolves it. Gives whether more
/// events follow.
#[inline(always)]
fn quick_xml_event(event: Event<'_>, sink: &mut impl Sink) -> Result<bool, Failure> {
    match event {
        Event::Start(tag) => quick_xml_start(&tag, sink)?,
        Event::Empty(tag) => {
            quick_xml_start(&tag, sink)?;
            sink.end(tag.name().0);
        }
        Event::End(tag) => sink.end(tag.name().0),
        Event::Text(text) => sink.chars(&text.xml10_content()),
        Event::CData(text) => sink.chars(&text.xml10_content()),
        Event::GeneralRef(reference) => match reference.resolve_char_ref()? {
            Some(c) => sink.chars(c.encode_utf8(&mut [0; 4])),
            None => sink.chars(resolve_xml_entity(&reference).ok_or("an undefined entity")?),
        },
        Event::Comment(text) => sink.comment(&text),
        Event::PI(instruction) => {
            sink.instruction(instruction.target(), instruction.content().trim_start_matches(SPACE));
        }
        Event::Decl(_) | Event::DocType(_) => {}
        Event::Eof => return Ok(false),
    }
    Ok(true)
}

#[inline(always)]
fn quick_xml_start(tag: &BytesStart<'_>, sink: &mut impl Sink) -> Result<(), Failure> {
    sink.start(tag.name().0);
    for attribute in tag.attributes() {
        let attribute = attribute?;
        sink.attribute(attribute.key.0, &attribute.normalized_value(XmlVersion::Implicit1_0)?);
    }
    Ok(())
}

fn roxmltree_parse(doc: &[u8]) -> Result<roxmltree::Document<'_>, Failure> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    Ok(roxmltree::Document::parse_with_options(
        core::str::from_utf8(doc)?,
        options,
    )?)
}

/// Gives the events of a roxmltree tree to `sink`. A namespace declaration of an element is an attribute.
fn roxmltree_walk(node: roxmltree::Node<'_, '_>, sink: &mut impl Sink) {
    let qualified = |namespace: Option<&str>, local: &str| match namespace.and_then(|uri| node.lookup_prefix(uri)) {
        Some(prefix) => format!("{prefix}:{local}"),
        None => local.to_owned(),
    };
    match node.node_type() {
        roxmltree::NodeType::Root => node.children().for_each(|child| roxmltree_walk(child, sink)),
        roxmltree::NodeType::Element => {
            let name = qualified(node.tag_name().namespace(), node.tag_name().name());
            sink.start(&name);
            let inherited = node.parent_element().map(namespaces).unwrap_or_default();
            let declared = namespaces(node).into_iter();
            for (prefix, uri) in declared.filter(|ns| ns.0.as_deref() != Some("xml") && !inherited.contains(ns)) {
                sink.attribute(
                    &prefix.map_or_else(|| "xmlns".to_owned(), |prefix| format!("xmlns:{prefix}")),
                    &uri,
                );
            }
            for attribute in node.attributes() {
                sink.attribute(&qualified(attribute.namespace(), attribute.name()), attribute.value());
            }
            node.children().for_each(|child| roxmltree_walk(child, sink));
            sink.end(&name);
        }
        roxmltree::NodeType::Text => sink.chars(node.text().unwrap_or_default()),
        roxmltree::NodeType::Comment => sink.comment(node.text().unwrap_or_default()),
        roxmltree::NodeType::PI => {
            if let Some(instruction) = node.pi() {
                sink.instruction(instruction.target, instruction.value.unwrap_or_default());
            }
        }
    }
}

/// The namespaces in the scope of an element: each prefix and its URI.
fn namespaces(node: roxmltree::Node<'_, '_>) -> Vec<(Option<String>, String)> {
    let namespaces = node.namespaces();
    namespaces
        .map(|ns| (ns.name().map(str::to_owned), ns.uri().to_owned()))
        .collect()
}

/// A reader of the visit rows. The timed visit and the checked visit run the same code with another sink.
trait Visit {
    fn visit(&mut self, doc: &[u8], sink: &mut impl Sink) -> Result<(), Failure>;
}

struct Rscodec {
    scratch: Vec<Slot>,
    buf: Vec<u8>,
}

impl Visit for Rscodec {
    #[inline(always)]
    fn visit(&mut self, doc: &[u8], sink: &mut impl Sink) -> Result<(), Failure> {
        Ok(rscodec_visit(doc, &mut self.scratch, &mut self.buf, sink)?)
    }
}

struct QuickXml;

impl Visit for QuickXml {
    #[inline(always)]
    fn visit(&mut self, doc: &[u8], sink: &mut impl Sink) -> Result<(), Failure> {
        quick_xml_visit(doc, sink)
    }
}

fn visit_row(group: &mut Group<'_>, cell: &'static Cell, codec: &str, mut reader: impl Visit) {
    let doc = &cell.doc[..];
    if let Err(error) = reader.visit(doc, &mut Discard) {
        note(&format!("no {codec} visit row for {}: {error}", cell.name));
        return;
    }
    group.row(
        codec,
        &cell.name,
        reader,
        |reader| reader.visit(doc, &mut Discard).is_ok(),
        |read, reader| {
            assert!(read, "{codec} reads {}", cell.name);
            let mut canon = Canon::default();
            reader
                .visit(doc, &mut canon)
                .expect("the reader reads the document again");
            assert!(
                canon.finish() == cell.items,
                "{codec} gives the events of rscodec for {}",
                cell.name
            );
        },
    );
}

/// A row of roxmltree, which builds a tree. The check walks the tree.
fn tree_row(group: &mut Group<'_>, cell: &'static Cell) {
    let doc = &cell.doc[..];
    if let Err(error) = roxmltree_parse(doc) {
        note(&format!("no row xml-read/roxmltree/{}: {error}", cell.name));
        return;
    }
    group.row(
        "roxmltree",
        &cell.name,
        (),
        |()| black_box(roxmltree_parse(doc)).is_ok(),
        |read, ()| {
            assert!(read, "roxmltree reads {}", cell.name);
            let tree = roxmltree_parse(doc).expect("roxmltree reads the document again");
            let mut canon = Canon::default();
            roxmltree_walk(tree.root(), &mut canon);
            assert!(
                canon.finish() == cell.items,
                "roxmltree gives the events of rscodec for {}",
                cell.name
            );
        },
    );
}

fn read(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "xml-read");
    for cell in CELLS.iter() {
        group.throughput(bytes(cell.doc.len()));
        let reader = Rscodec {
            scratch: vec![Slot::EMPTY; SLOTS],
            buf: vec![0; cell.doc.len() * 5],
        };
        visit_row(&mut group, cell, "rscodec", reader);
        if !utf8(cell) {
            continue;
        }
        visit_row(&mut group, cell, "quick-xml", QuickXml);
        tree_row(&mut group, cell);
    }
}

/// Whether the declaration of a document leaves it in UTF-8, which each rival adapter takes. An ASCII-only sample can
/// still declare another encoding.
fn utf8(cell: &Cell) -> bool {
    if let Ok(Event::Decl(decl)) = quick_xml::Reader::from_reader(&cell.doc[..]).read_event()
        && let Some(Ok(encoding)) = decl.encoding()
        && !encoding.eq_ignore_ascii_case("utf-8")
    {
        note(&format!("no UTF-8 rivals for {}", cell.name));
        return false;
    }
    true
}

fn typed_row<T>(
    group: &mut Group<'_>,
    cell: &'static Cell,
    expected: &Page,
    codec: &str,
    state: T,
    mut read: impl FnMut(&mut T, &'static [u8], &mut Page) -> bool,
) {
    let doc = &cell.doc[..];
    group.row(
        codec,
        &cell.name,
        (state, Page::default()),
        |(state, page)| read(state, doc, page),
        |read, (_, page)| {
            assert!(read, "{codec} reads {}", cell.name);
            assert!(
                page.view() == expected.view(),
                "{codec} reads the page of the generator from {}",
                cell.name
            );
        },
    );
}

fn typed_rows<S: Schema>(group: &mut Group<'_>, cell: &'static Cell, expected: &Page) {
    let state = (vec![Slot::EMPTY; SLOTS], vec![0; 1 << 12]);
    typed_row(group, cell, expected, "rscodec", state, |(scratch, buf), doc, page| {
        pages::rscodec::<S, false>(doc, scratch, buf, page).is_ok()
    });
    typed_row(group, cell, expected, "quick-xml", (), |(), doc, page| {
        pages::quick_xml::<S>(doc, page).is_ok()
    });
    typed_row(group, cell, expected, "roxmltree", (), |(), doc, page| {
        pages::roxmltree::<S, false>(doc, page).is_ok()
    });
    typed_row(group, cell, expected, "aws-smithy-xml", (), |(), doc, page| {
        pages::smithy::<S>(doc, page).is_ok()
    });
}

fn typed(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "xml-typed");
    for cell in CELLS.iter() {
        let Some((service, page)) = &cell.page else {
            continue;
        };
        group.throughput(bytes(cell.doc.len()));
        match service {
            Service::S3 => typed_rows::<S3>(&mut group, cell, page),
            Service::Azure => typed_rows::<Azure>(&mut group, cell, page),
        }
    }
}

fn write_row<T: AsRef<[u8]>>(
    group: &mut Group<'_>,
    input: &str,
    expected: &[Item],
    codec: &str,
    out: T,
    mut write: impl FnMut(&mut T) -> Option<usize>,
) {
    group.row(
        codec,
        input,
        out,
        |out| write(out),
        |len, out| {
            let len = len.expect("the writer writes the body");
            let text = out.as_ref().get(..len).expect("the length is in the output");
            assert!(
                events(text).as_deref() == Ok(expected),
                "{codec} writes {input} so that it reads back to its events"
            );
        },
    );
}

fn write(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "xml-write");
    type Build = fn(usize) -> String;
    // Each document at 1 and 100 entries, and at the largest count that its service takes, or at 1,000.
    let kinds: [(&str, Build, usize); 5] = [
        ("complete", bodies::complete, 10_000),
        ("delete", bodies::delete, 1_000),
        ("blocks", bodies::blocks, 50_000),
        ("atom", namespaces::atom, 1_000),
        ("files", bodies::files, 1_000),
    ];
    for (kind, build, max) in kinds {
        for count in [1, 100, max] {
            let (input, doc) = (format!("{kind}-{count}"), build(count));
            let items = events(doc.as_bytes()).expect("rscodec reads each document");
            let mut out = vec![0; doc.len()];
            let len = bodies::rscodec(&items, &mut out).expect("rscodec writes each document");
            group.throughput(bytes(len));
            let g = &mut group;
            write_row(g, &input, &items, "rscodec", Aligned::zeroed(len), |out| {
                bodies::rscodec(&items, out).ok()
            });
            write_row(g, &input, &items, "quick-xml", Vec::new(), |out| {
                bodies::quick_xml(&items, out).ok()
            });
            write_row(g, &input, &items, "aws-smithy-xml", String::new(), |out| {
                Some(bodies::smithy(&items, out))
            });
        }
    }
}
