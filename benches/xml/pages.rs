//! The list pages of S3 `ListObjectsV2` and Azure `List Blobs`, as the services write them, and their typed reads.
//! Each reader decodes the same fields into one [`Page`]. The text of a page goes to one reused arena, so a row
//! measures the reader and not the allocator.

use core::{error::Error, fmt::Write as _};

use aws_smithy_xml::decode::{Document, ScopedDecoder, try_data};
use quick_xml::{
    NsReader,
    escape::resolve_xml_entity,
    events::Event,
    name::{QName, ResolveResult},
};
use rscodec::xml::{self, Children, ErrorKind, Slot};

use super::LIMITS;

pub(crate) type Failure = Box<dyn Error>;

/// The start and the end of one text in [`Page::text`].
type Span = (usize, usize);

/// The fields of one listed object.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Entry {
    name: Span,
    modified: Span,
    etag: Span,
    size: u64,
    class: Span,
}

/// The typed result of one list page.
#[derive(Debug, Default)]
pub(crate) struct Page {
    truncated: bool,
    next: Option<Span>,
    entries: Vec<Entry>,
    text: String,
}

type View<'p> = (bool, Option<&'p str>, Vec<(&'p str, &'p str, &'p str, u64, &'p str)>);

impl Page {
    fn clear(&mut self) {
        self.truncated = false;
        self.next = None;
        self.entries.clear();
        self.text.clear();
    }

    fn push(&mut self, text: &str) -> Span {
        let start = self.text.len();
        self.text.push_str(text);
        (start, self.text.len())
    }

    /// Stores `text` as the value of `field`.
    fn put(&mut self, entry: &mut Option<Entry>, field: Field, text: &str) -> Result<(), Failure> {
        let start = self.text.len();
        self.text.push_str(text);
        self.close(entry, field, start)
    }

    /// Stores the text from `start` to the end of the arena as the value of `field`.
    fn close(&mut self, entry: &mut Option<Entry>, field: Field, start: usize) -> Result<(), Failure> {
        let span = (start, self.text.len());
        let text = self.text.get(start..).unwrap_or_default();
        match (field, entry) {
            (Field::Truncated, _) => {
                self.truncated = text == "true";
                self.text.truncate(start);
            }
            (Field::Next, _) => self.next = Some(span),
            (Field::Size, Some(entry)) => {
                entry.size = text.parse()?;
                self.text.truncate(start);
            }
            (Field::Name, Some(entry)) => entry.name = span,
            (Field::Modified, Some(entry)) => entry.modified = span,
            (Field::Etag, Some(entry)) => entry.etag = span,
            (Field::Class, Some(entry)) => entry.class = span,
            (_, None) => self.text.truncate(start),
        }
        Ok(())
    }

    /// The page with each span resolved, to compare two pages.
    pub(crate) fn view(&self) -> View<'_> {
        let text = |(start, end): Span| self.text.get(start..end).expect("each span is in the arena");
        let entries = self.entries.iter();
        let entries = entries.map(|e| (text(e.name), text(e.modified), text(e.etag), e.size, text(e.class)));
        (self.truncated, self.next.map(text), entries.collect())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Field {
    Name,
    Modified,
    Etag,
    Size,
    Class,
    Truncated,
    Next,
}

/// The names of the fields of one service. A reader descends into each other element.
pub(crate) trait Schema {
    /// The namespace URI of the elements of a page, or empty for no namespace.
    const NAMESPACE: &'static str;
    /// The element of one listed object.
    const ENTRY: &'static str;

    fn field(name: &str) -> Option<Field>;
}

pub(crate) struct S3;

impl Schema for S3 {
    const NAMESPACE: &'static str = "http://s3.amazonaws.com/doc/2006-03-01/";
    const ENTRY: &'static str = "Contents";

    #[inline(always)]
    fn field(name: &str) -> Option<Field> {
        Some(match name {
            "Key" => Field::Name,
            "LastModified" => Field::Modified,
            "ETag" => Field::Etag,
            "Size" => Field::Size,
            "StorageClass" => Field::Class,
            "IsTruncated" => Field::Truncated,
            "NextContinuationToken" => Field::Next,
            _ => return None,
        })
    }
}

pub(crate) struct Azure;

impl Schema for Azure {
    const NAMESPACE: &'static str = "";
    const ENTRY: &'static str = "Blob";

    #[inline(always)]
    fn field(name: &str) -> Option<Field> {
        Some(match name {
            "Name" => Field::Name,
            "Last-Modified" => Field::Modified,
            "Etag" => Field::Etag,
            "Content-Length" => Field::Size,
            "AccessTier" => Field::Class,
            "NextMarker" => Field::Next,
            _ => return None,
        })
    }
}

/// A fixed value of 64 bits for each index and salt (SplitMix64).
pub(crate) fn mix(index: usize, salt: u64) -> u64 {
    let mut z = (index as u64 ^ salt << 32).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// An object key. One key in 16 holds `&`, and one key in 64 is not ASCII, so a reader decodes some keys.
pub(crate) fn key(index: usize) -> String {
    const DIRECTORIES: [&str; 4] = ["logs/2026/12/01", "images/products", "backups/db", "reports/Q4"];
    let directory = DIRECTORIES[index % DIRECTORIES.len()];
    match index % 64 {
        0 => format!("{directory}/résumé-{index:05}.pdf"),
        16 | 32 | 48 => format!("{directory}/R&D {index:05}.csv"),
        _ => format!("{directory}/part-{index:05}.json.gz"),
    }
}

/// The text with the characters that a service escapes.
pub(crate) fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The time of one object in December 2026: an S3 timestamp and an HTTP date.
pub(crate) fn times(index: usize) -> (String, String) {
    const WEEKDAYS: [&str; 7] = ["Tue", "Wed", "Thu", "Fri", "Sat", "Sun", "Mon"];
    let value = mix(index, 1);
    let (day, hour, minute, second, milli) = (
        value % 31,
        value / 31 % 24,
        value / 744 % 60,
        value / 44_640 % 60,
        value % 1000,
    );
    let weekday = WEEKDAYS[usize::try_from(day % 7).expect("a weekday")];
    (
        format!("2026-12-{:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}Z", day + 1),
        format!(
            "{weekday}, {:02} Dec 2026 {hour:02}:{minute:02}:{second:02} GMT",
            day + 1
        ),
    )
}

/// A `ListObjectsV2` page of `count` objects. A page of 1,000 objects is truncated.
pub(crate) fn s3(count: usize) -> (String, Page) {
    const TOKEN: &str = "1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=";
    let truncated = count == 1000;
    let mut doc = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult \
         xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>example-bucket</Name><Prefix></Prefix>",
    );
    let mut page = Page {
        truncated,
        ..Page::default()
    };
    if truncated {
        write!(doc, "<NextContinuationToken>{TOKEN}</NextContinuationToken>").expect("a String takes each text");
        page.next = Some(page.push(TOKEN));
    }
    write!(
        doc,
        "<KeyCount>{count}</KeyCount><MaxKeys>1000</MaxKeys><IsTruncated>{truncated}</IsTruncated>"
    )
    .expect("a String takes each text");
    for index in 0..count {
        let (name, (modified, _)) = (key(index), times(index));
        let etag = format!("\"{:016x}{:016x}\"", mix(index, 2), mix(index, 3));
        let size = mix(index, 4) % 5_000_000_000;
        let class = if index % 5 == 4 { "STANDARD_IA" } else { "STANDARD" };
        write!(
            doc,
            "<Contents><Key>{}</Key><LastModified>{modified}</LastModified><ETag>{}</ETag>\
             <ChecksumAlgorithm>CRC64NVME</ChecksumAlgorithm><ChecksumType>FULL_OBJECT</ChecksumType>\
             <Size>{size}</Size><StorageClass>{class}</StorageClass></Contents>",
            escaped(&name),
            escaped(&etag),
        )
        .expect("a String takes each text");
        let entry = Entry {
            name: page.push(&name),
            modified: page.push(&modified),
            etag: page.push(&etag),
            size,
            class: page.push(class),
        };
        page.entries.push(entry);
    }
    doc.push_str("</ListBucketResult>");
    (doc, page)
}

/// A `List Blobs` page of `count` blobs, with the byte-order mark that Azure writes. A page of 5,000 blobs has a
/// marker for the next page.
pub(crate) fn azure(count: usize) -> (String, Page) {
    const MARKER: &str = "2!108!MDAwMDM1IWJsb2ItMDA1MDAwITAwMDAyOCE5OTk5LTEyLTMxVDIzOjU5OjU5Ljk5OTk5OTlaIQ--";
    let mut doc = String::from(
        "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults \
         ServiceEndpoint=\"https://account.blob.core.windows.net/\" ContainerName=\"container\">\
         <MaxResults>5000</MaxResults><Blobs>",
    );
    let mut page = Page::default();
    for index in 0..count {
        let (name, (_, modified)) = (key(index), times(index));
        let (created, _) = times(index + count);
        let etag = format!("0x8DD{:013X}", mix(index, 2) >> 12);
        let size = mix(index, 4) % 5_000_000_000;
        let tier = if index % 5 == 4 { "Cool" } else { "Hot" };
        write!(
            doc,
            "<Blob><Name>{}</Name><Properties><Creation-Time>{created}</Creation-Time>\
             <Last-Modified>{modified}</Last-Modified><Etag>{etag}</Etag><Content-Length>{size}</Content-Length>\
             <Content-Type>application/octet-stream</Content-Type><Content-Encoding /><Content-Language />\
             <Content-CRC64 /><Content-MD5>{:016x}{:06x}==</Content-MD5><Cache-Control /><Content-Disposition />\
             <BlobType>BlockBlob</BlobType><AccessTier>{tier}</AccessTier><AccessTierInferred>true</AccessTierInferred>\
             <LeaseStatus>unlocked</LeaseStatus><LeaseState>available</LeaseState>\
             <ServerEncrypted>true</ServerEncrypted></Properties><OrMetadata /></Blob>",
            escaped(&name),
            mix(index, 3),
            mix(index, 5) >> 40,
        )
        .expect("a String takes each text");
        let entry = Entry {
            name: page.push(&name),
            modified: page.push(&modified),
            etag: page.push(&etag),
            size,
            class: page.push(tier),
        };
        page.entries.push(entry);
    }
    doc.push_str("</Blobs>");
    if count == 5000 {
        write!(doc, "<NextMarker>{MARKER}</NextMarker>").expect("a String takes each text");
        page.next = Some(page.push(MARKER));
    } else {
        doc.push_str("<NextMarker />");
        page.next = Some(page.push(""));
    }
    doc.push_str("</EnumerationResults>");
    (doc, page)
}

/// Reads a page with the typed walk of rscodec: by the names as written, or by namespace and local part when
/// `EXPANDED`.
pub(crate) fn rscodec<S: Schema, const EXPANDED: bool>(
    doc: &[u8],
    scratch: &mut [Slot],
    buf: &mut [u8],
    page: &mut Page,
) -> Result<(), xml::Error> {
    page.clear();
    xml::read(doc, &LIMITS, scratch, &mut [], None, |reader| {
        rscodec_walk::<S, EXPANDED>(reader.root()?.children(), buf, page, &mut None)
    })
}

fn rscodec_walk<S: Schema, const EXPANDED: bool>(
    mut children: Children<'_, '_, '_>,
    buf: &mut [u8],
    page: &mut Page,
    entry: &mut Option<Entry>,
) -> Result<(), xml::Error> {
    while let Some(child) = children.next()? {
        // An element in another namespace is neither a field nor an entry.
        let name = if EXPANDED {
            Some(child.local()).filter(|&local| child.is(S::NAMESPACE, local))
        } else {
            Some(child.name())
        };
        if let Some(field) = name.and_then(S::field) {
            let at = child.offset();
            let text = child.text(buf)?;
            page.put(entry, field, text)
                .map_err(|_| xml::Error::new(ErrorKind::Type, at))?;
        } else if name == Some(S::ENTRY) {
            let mut listed = Some(Entry::default());
            rscodec_walk::<S, EXPANDED>(child.children(), buf, page, &mut listed)?;
            page.entries.extend(listed);
        } else {
            rscodec_walk::<S, EXPANDED>(child.children(), buf, page, entry)?;
        }
    }
    Ok(())
}

/// Reads a page with one pass over the events of quick-xml. The text of a field goes to the arena as it arrives.
pub(crate) fn quick_xml<S: Schema>(doc: &[u8], page: &mut Page) -> Result<(), Failure> {
    page.clear();
    let mut reader = quick_xml::Reader::from_str(core::str::from_utf8(doc)?);
    let (mut entry, mut field) = (None, None);
    loop {
        match reader.read_event()? {
            Event::Start(tag) => {
                let name = tag.name().0;
                if let Some(found) = S::field(name) {
                    field = Some((found, page.text.len()));
                } else if name == S::ENTRY {
                    entry = Some(Entry::default());
                }
            }
            Event::Empty(tag) => {
                if let Some(found) = S::field(tag.name().0) {
                    page.put(&mut entry, found, "")?;
                } else if tag.name().0 == S::ENTRY {
                    page.entries.push(Entry::default());
                }
            }
            Event::Text(text) if field.is_some() => page.text.push_str(&text.xml10_content()),
            Event::CData(text) if field.is_some() => page.text.push_str(&text.xml10_content()),
            Event::GeneralRef(reference) if field.is_some() => match reference.resolve_char_ref()? {
                Some(c) => page.text.push(c),
                None => page
                    .text
                    .push_str(resolve_xml_entity(&reference).ok_or("an undefined entity")?),
            },
            Event::End(tag) => match field.take() {
                Some((found, at)) => page.close(&mut entry, found, at)?,
                None if tag.name().0 == S::ENTRY => page.entries.extend(entry.take()),
                None => {}
            },
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// Reads a page with one pass over the events of the namespace reader of quick-xml, by namespace and local part.
pub(crate) fn quick_xml_namespaces<S: Schema>(doc: &[u8], page: &mut Page) -> Result<(), Failure> {
    page.clear();
    let mut reader = NsReader::from_str(core::str::from_utf8(doc)?);
    let (mut entry, mut field) = (None, None);
    loop {
        match reader.read_event()? {
            Event::Start(tag) => {
                let name = local::<S, _>(&reader, tag.name())?;
                if let Some(found) = name.and_then(S::field) {
                    field = Some((found, page.text.len()));
                } else if name == Some(S::ENTRY) {
                    entry = Some(Entry::default());
                }
            }
            Event::Empty(tag) => {
                let name = local::<S, _>(&reader, tag.name())?;
                if let Some(found) = name.and_then(S::field) {
                    page.put(&mut entry, found, "")?;
                } else if name == Some(S::ENTRY) {
                    page.entries.push(Entry::default());
                }
            }
            Event::Text(text) if field.is_some() => page.text.push_str(&text.xml10_content()),
            Event::CData(text) if field.is_some() => page.text.push_str(&text.xml10_content()),
            Event::GeneralRef(reference) if field.is_some() => match reference.resolve_char_ref()? {
                Some(c) => page.text.push(c),
                None => page
                    .text
                    .push_str(resolve_xml_entity(&reference).ok_or("an undefined entity")?),
            },
            Event::End(tag) => match field.take() {
                Some((found, at)) => page.close(&mut entry, found, at)?,
                None => {
                    if local::<S, _>(&reader, tag.name())? == Some(S::ENTRY) {
                        page.entries.extend(entry.take());
                    }
                }
            },
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

/// The local part of the element `name` when the namespace reader binds it to the namespace of the page, or `None`.
fn local<'n, S: Schema, R>(reader: &NsReader<R>, name: QName<'n>) -> Result<Option<&'n str>, Failure> {
    Ok(match reader.resolver().resolve_element(name) {
        (ResolveResult::Bound(namespace), local) if namespace.into_inner() == S::NAMESPACE => Some(local.into_inner()),
        (ResolveResult::Unbound, local) if S::NAMESPACE.is_empty() => Some(local.into_inner()),
        (ResolveResult::Unknown(prefix), _) => return Err(format!("an unbound prefix {prefix}").into()),
        _ => None,
    })
}

/// Reads a page from the tree of roxmltree: by local part, or by namespace and local part when `EXPANDED`.
pub(crate) fn roxmltree<S: Schema, const EXPANDED: bool>(doc: &[u8], page: &mut Page) -> Result<(), Failure> {
    page.clear();
    let tree = roxmltree::Document::parse(core::str::from_utf8(doc)?)?;
    roxmltree_walk::<S, EXPANDED>(tree.root_element(), page, &mut None)
}

fn roxmltree_walk<S: Schema, const EXPANDED: bool>(
    node: roxmltree::Node<'_, '_>,
    page: &mut Page,
    entry: &mut Option<Entry>,
) -> Result<(), Failure> {
    for child in node.children().filter(roxmltree::Node::is_element) {
        let tag = child.tag_name();
        let name = (!EXPANDED || tag.namespace().unwrap_or_default() == S::NAMESPACE).then_some(tag.name());
        if let Some(field) = name.and_then(S::field) {
            page.put(entry, field, child.text().unwrap_or_default())?;
        } else if name == Some(S::ENTRY) {
            let mut listed = Some(Entry::default());
            roxmltree_walk::<S, EXPANDED>(child, page, &mut listed)?;
            page.entries.extend(listed);
        } else {
            roxmltree_walk::<S, EXPANDED>(child, page, entry)?;
        }
    }
    Ok(())
}

/// Reads a page with the scoped decoder of aws-smithy-xml, as the code of the AWS SDK for Rust does.
pub(crate) fn smithy<S: Schema>(doc: &[u8], page: &mut Page) -> Result<(), Failure> {
    page.clear();
    let mut document = Document::try_from(doc)?;
    smithy_walk::<S>(&mut document.root_element()?, page, &mut None)
}

fn smithy_walk<S: Schema>(
    scope: &mut ScopedDecoder<'_, '_>,
    page: &mut Page,
    entry: &mut Option<Entry>,
) -> Result<(), Failure> {
    while let Some(mut child) = scope.next_tag() {
        let (field, listed) = {
            let name = child.start_el().local();
            (S::field(name), name == S::ENTRY)
        };
        if let Some(field) = field {
            page.put(entry, field, &try_data(&mut child)?)?;
        } else if listed {
            let mut listed = Some(Entry::default());
            smithy_walk::<S>(&mut child, page, &mut listed)?;
            page.entries.extend(listed);
        } else {
            smithy_walk::<S>(&mut child, page, entry)?;
        }
    }
    Ok(())
}
