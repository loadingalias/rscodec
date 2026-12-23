//! The documents of the write cells: S3 `CompleteMultipartUpload` and `DeleteObjects`, Azure `Put Block List`, and a
//! WebDAV listing. Each writer writes the events of one document. A read back of the output must give them again.

use core::slice;
use std::io;

use aws_smithy_xml::encode::{ElWriter, XmlWriter};
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use rscodec::xml::{self, WriteSession};

use super::{
    Item,
    pages::{escaped, key, mix, times},
};

const S3_NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

/// `CompleteMultipartUpload` with `count` parts. S3 takes at most 10,000.
pub(crate) fn complete(count: usize) -> String {
    let part = |number| {
        let (high, low) = (mix(number, 6), mix(number, 7));
        format!("<Part><ETag>\"{high:016x}{low:016x}\"</ETag><PartNumber>{number}</PartNumber></Part>")
    };
    let parts: String = (1..=count).map(part).collect();
    format!("<CompleteMultipartUpload xmlns=\"{S3_NAMESPACE}\">{parts}</CompleteMultipartUpload>")
}

/// `DeleteObjects` of `count` keys in quiet mode. S3 takes at most 1,000.
pub(crate) fn delete(count: usize) -> String {
    let object = |index| format!("<Object><Key>{}</Key></Object>", escaped(&key(index)));
    let objects: String = (0..count).map(object).collect();
    format!("<Delete xmlns=\"{S3_NAMESPACE}\"><Quiet>true</Quiet>{objects}</Delete>")
}

/// `Put Block List` of `count` block IDs. Azure takes at most 50,000. Each ID is base64 text of one length.
pub(crate) fn blocks(count: usize) -> String {
    let block = |index| format!("<Latest>{:016X}{:016X}</Latest>", mix(index, 8), mix(index, 9));
    let blocks: String = (0..count).map(block).collect();
    format!("<BlockList>{blocks}</BlockList>")
}

/// The WebDAV `multistatus` of a folder with `count` files, in the form of Nextcloud. Each name has one of three
/// prefixes, which the root declares.
pub(crate) fn files(count: usize) -> String {
    let file = |index| {
        format!(
            "<d:response><d:href>/remote.php/dav/files/user/{}</d:href><d:propstat><d:prop>\
             <d:getlastmodified>{}</d:getlastmodified><d:getetag>\"{:016x}\"</d:getetag>\
             <d:getcontentlength>{}</d:getcontentlength><oc:fileid>{}</oc:fileid>\
             <oc:permissions>RGDNVW</oc:permissions><nc:has-preview>true</nc:has-preview></d:prop>\
             <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
            escaped(&key(index)),
            times(index).1,
            mix(index, 5),
            mix(index, 4) % (1 << 30),
            index + 1,
        )
    };
    let files: String = (0..count).map(file).collect();
    format!(
        "<d:multistatus xmlns:d=\"DAV:\" xmlns:s=\"http://sabredav.org/ns\" xmlns:oc=\"http://owncloud.org/ns\" \
         xmlns:nc=\"http://nextcloud.org/ns\">{files}</d:multistatus>"
    )
}

pub(crate) fn rscodec(items: &[Item], out: &mut [u8]) -> Result<usize, xml::Error> {
    xml::write(out, |doc| rscodec_content(doc, &mut items.iter()))
}

/// Writes an element that starts with `name` and `attributes`, with the items to its end.
#[inline(always)]
fn rscodec_element(
    parent: &mut xml::Writer<'_>,
    name: &str,
    attributes: &[(String, String)],
    items: &mut slice::Iter<'_, Item>,
) -> Result<(), xml::Error> {
    parent.element(name, |element| {
        for (name, value) in attributes {
            element.attribute(name, value)?;
        }
        rscodec_content(element, items)
    })
}

/// Writes the items to the end of the open element.
fn rscodec_content(element: &mut xml::Writer<'_>, items: &mut slice::Iter<'_, Item>) -> Result<(), xml::Error> {
    loop {
        match items.next() {
            Some(Item::Start(name, attributes)) => rscodec_element(element, name, attributes, items)?,
            Some(Item::Chars(text)) => element.text(text)?,
            _ => return Ok(()),
        }
    }
}

/// Writes each child of the root element in one call. The output goes to `send` when the buffer has less than 512 bytes
/// of room. Each child of the three request bodies is shorter.
pub(crate) fn rscodec_pieces(
    items: &[Item],
    doc: &mut WriteSession<Vec<u8>>,
    send: &mut dyn FnMut(&[u8]),
) -> Result<(), xml::Error> {
    let mut items = items.iter();
    if let Some(Item::Start(name, attributes)) = items.next() {
        doc.open(name)?;
        doc.write(|root| {
            attributes
                .iter()
                .try_for_each(|(name, value)| root.attribute(name, value))
        })?;
    }
    while let Some(Item::Start(name, attributes)) = items.next() {
        if doc.room() < 512 {
            send(doc.take());
        }
        doc.write(|root| rscodec_element(root, name, attributes, &mut items))?;
    }
    doc.close()?;
    send(doc.finish()?);
    Ok(())
}

pub(crate) fn quick_xml(items: &[Item], out: &mut Vec<u8>) -> io::Result<usize> {
    out.clear();
    quick_xml_into(items, &mut *out)?;
    Ok(out.len())
}

pub(crate) fn quick_xml_into(items: &[Item], out: impl io::Write) -> io::Result<()> {
    let mut writer = quick_xml::Writer::new(out);
    let mut items = items.iter().peekable();
    while let Some(item) = items.next() {
        writer.write_event(match item {
            Item::Start(name, attributes) => {
                let attributes = attributes.iter().map(|(name, value)| (name.as_str(), value.as_str()));
                let start = BytesStart::new(name).with_attributes(attributes);
                let empty = items.next_if(|next| matches!(next, Item::End(_))).is_some();
                if empty {
                    Event::Empty(start)
                } else {
                    Event::Start(start)
                }
            }
            Item::Chars(text) => Event::Text(BytesText::new(text)),
            Item::End(name) => Event::End(BytesEnd::new(name)),
            Item::Comment(_) | Item::Instruction(..) => continue,
        })?;
    }
    Ok(())
}

/// Writes with the writer of aws-smithy-xml, as the code of the AWS SDK for Rust does. It writes into a `String`.
pub(crate) fn smithy(items: &[Item], out: &mut String) -> usize {
    out.clear();
    let (mut writer, mut items) = (XmlWriter::new(out), items.iter());
    if let Some(Item::Start(name, attributes)) = items.next() {
        smithy_element(writer.start_el(name), attributes, &mut items);
    }
    out.len()
}

fn smithy_element(mut element: ElWriter<'_, '_>, attributes: &[(String, String)], items: &mut slice::Iter<'_, Item>) {
    for (name, value) in attributes {
        element.write_attribute(name, value);
    }
    let mut scope = element.finish();
    loop {
        match items.next() {
            Some(Item::Start(name, attributes)) => smithy_element(scope.start_el(name), attributes, items),
            Some(Item::Chars(text)) => scope.data(text),
            _ => return scope.finish(),
        }
    }
}
