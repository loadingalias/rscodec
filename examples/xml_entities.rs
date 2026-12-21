//! Read a document with an external DTD and an external entity. A map gives the bytes of each one.

use std::collections::BTreeMap;

use rscodec::xml::{self, ExternalId, Limits, Slot};

fn main() -> Result<(), xml::Error> {
    let document = br#"<!DOCTYPE order SYSTEM "order.dtd"><order>&terms;</order>"#;
    // The reader does no I/O. It reads only the entities that the map holds.
    let entities: BTreeMap<&str, &[u8]> = BTreeMap::from([
        (
            "order.dtd",
            &b"<!ATTLIST order currency CDATA 'EUR'><!ENTITY terms SYSTEM 'terms.xml'>"[..],
        ),
        (
            "terms.xml",
            b"<?xml version='1.0' encoding='ISO-8859-1'?><terms>30 days \xb7 net</terms>",
        ),
    ]);
    let limits = Limits {
        input_bytes_max: 1024,
        depth_max: 2,
        name_bytes_max: 16,
        attributes_max: 1,
        text_bytes_max: 64,
        bindings_max: 0,
        // The DTD has 71 bytes, its default 3, and the entity 29 in UTF-8 after its text declaration.
        expansion_bytes_max: 103,
        // The external subset is one open entity, and so is `terms` in the content.
        entity_depth_max: 1,
    };
    // The DTD: the default, the entity, its identifier, and one open entity. The content: two open elements.
    let mut scratch = [Slot::EMPTY; 6];
    // The document of 57 bytes, then the DTD of 71 bytes and the entity of 72 bytes in UTF-8.
    let mut buf = [0; 200];
    let mut external = |id: ExternalId<'_>| entities.get(id.system()).copied();
    xml::read(
        document,
        &limits,
        &mut scratch,
        &mut buf,
        Some(&mut external),
        |reader| {
            let order = reader.root()?;
            assert_eq!(order.attribute("currency").map(|value| value.raw()), Some("EUR"));
            let mut children = order.children();
            let terms = children.next()?.expect("the entity holds one element");
            assert_eq!(terms.text(&mut [])?, "30 days \u{b7} net");
            Ok(())
        },
    )
}
