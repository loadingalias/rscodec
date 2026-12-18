//! The request bodies of C402: S3 `CompleteMultipartUpload` and `DeleteObjects`, and Azure `Put Block List`.
//! Each writer writes the same prepared tree. A read back of the output must give the events of the tree.

use std::io;

use aws_smithy_xml::encode::{ElWriter, XmlWriter};
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use rscodec::xml;

use super::{
    Sink,
    pages::{key, mix},
};

const S3_NAMESPACE: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

pub(crate) struct Node {
    name: &'static str,
    attributes: Vec<(&'static str, &'static str)>,
    children: Vec<Child>,
}

enum Child {
    Element(Node),
    Text(String),
}

fn leaf(name: &'static str, text: String) -> Child {
    Child::Element(Node {
        name,
        attributes: Vec::new(),
        children: vec![Child::Text(text)],
    })
}

fn parent(name: &'static str, children: Vec<Child>) -> Child {
    Child::Element(Node {
        name,
        attributes: Vec::new(),
        children,
    })
}

/// `CompleteMultipartUpload` with `parts` parts. S3 takes at most 10,000.
pub(crate) fn complete(parts: usize) -> Node {
    let part = |number: usize| {
        let etag = format!("\"{:016x}{:016x}\"", mix(number, 6), mix(number, 7));
        parent("Part", vec![leaf("ETag", etag), leaf("PartNumber", number.to_string())])
    };
    Node {
        name: "CompleteMultipartUpload",
        attributes: vec![("xmlns", S3_NAMESPACE)],
        children: (1..=parts).map(part).collect(),
    }
}

/// `DeleteObjects` of `keys` keys in quiet mode. S3 takes at most 1,000.
pub(crate) fn delete(keys: usize) -> Node {
    let object = |index| parent("Object", vec![leaf("Key", key(index))]);
    Node {
        name: "Delete",
        attributes: vec![("xmlns", S3_NAMESPACE)],
        children: [leaf("Quiet", "true".to_owned())]
            .into_iter()
            .chain((0..keys).map(object))
            .collect(),
    }
}

/// `Put Block List` of `blocks` block IDs. Azure takes at most 50,000. Each ID is base64 text of one length.
pub(crate) fn blocks(blocks: usize) -> Node {
    let id = |index| leaf("Latest", format!("{:016X}{:016X}", mix(index, 8), mix(index, 9)));
    Node {
        name: "BlockList",
        attributes: Vec::new(),
        children: (0..blocks).map(id).collect(),
    }
}

impl Node {
    /// Gives the events of the tree to `sink`.
    pub(crate) fn emit(&self, sink: &mut impl Sink) {
        sink.start(self.name);
        for (name, value) in &self.attributes {
            sink.attribute(name, value);
        }
        for child in &self.children {
            match child {
                Child::Element(node) => node.emit(sink),
                Child::Text(text) => sink.chars(text),
            }
        }
        sink.end(self.name);
    }
}

pub(crate) fn rscodec(node: &Node, out: &mut [u8]) -> Result<usize, xml::Error> {
    xml::write(out, |doc| rscodec_node(doc, node))
}

fn rscodec_node(doc: &mut xml::Writer<'_>, node: &Node) -> Result<(), xml::Error> {
    doc.element(node.name, |element| {
        for (name, value) in &node.attributes {
            element.attribute(name, value)?;
        }
        node.children.iter().try_for_each(|child| match child {
            Child::Element(node) => rscodec_node(element, node),
            Child::Text(text) => element.text(text),
        })
    })
}

pub(crate) fn quick_xml(node: &Node, out: &mut Vec<u8>) -> io::Result<usize> {
    out.clear();
    quick_xml_node(&mut quick_xml::Writer::new(&mut *out), node)?;
    Ok(out.len())
}

fn quick_xml_node(writer: &mut quick_xml::Writer<&mut Vec<u8>>, node: &Node) -> io::Result<()> {
    let mut start = BytesStart::new(node.name);
    for &attribute in &node.attributes {
        start.push_attribute(attribute);
    }
    if node.children.is_empty() {
        return writer.write_event(Event::Empty(start));
    }
    writer.write_event(Event::Start(start))?;
    for child in &node.children {
        match child {
            Child::Element(node) => quick_xml_node(writer, node)?,
            Child::Text(text) => writer.write_event(Event::Text(BytesText::new(text)))?,
        }
    }
    writer.write_event(Event::End(BytesEnd::new(node.name)))
}

/// Writes with the writer of aws-smithy-xml, as the code of the AWS SDK for Rust does. It writes into a `String`.
pub(crate) fn smithy(node: &Node, out: &mut String) -> usize {
    out.clear();
    smithy_node(XmlWriter::new(out).start_el(node.name), node);
    out.len()
}

fn smithy_node(mut element: ElWriter<'_, '_>, node: &Node) {
    for (name, value) in &node.attributes {
        element.write_attribute(name, value);
    }
    let mut scope = element.finish();
    for child in &node.children {
        match child {
            Child::Element(node) => smithy_node(scope.start_el(node.name), node),
            Child::Text(text) => scope.data(text),
        }
    }
    scope.finish();
}
