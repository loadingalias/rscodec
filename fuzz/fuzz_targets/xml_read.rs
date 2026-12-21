//! The XML reader against itself. The token visit and the typed walk give each document the same
//! outcome, and each decoded text fits a buffer of its raw length.

#![cfg_attr(not(test), no_main)]

use rscodec::xml::{self, Element, Error, Limits, Slot, Token};

const LIMITS: Limits = Limits {
    input_bytes_max: u32::MAX,
    depth_max: 256,
    name_bytes_max: u32::MAX,
    attributes_max: 256,
    text_bytes_max: u32::MAX,
    bindings_max: 256,
    expansion_bytes_max: 1 << 16,
    entity_depth_max: 32,
};

#[cfg(not(test))]
libfuzzer_sys::fuzz_target!(|input: &[u8]| check(input));

fn check(input: &[u8]) {
    let mut scratch = [Slot::EMPTY; 768];
    let (mut buf, mut converted) = (vec![0; input.len()], vec![0; input.len() * 7]);
    let visited = xml::visit(input, &LIMITS, &mut scratch, &mut converted, None, |_, token| {
        if let Token::Attribute(_, text) | Token::Text(text) | Token::Cdata(text) = token {
            // A reference and a CR LF are each longer than their characters.
            assert!(text.decode(&mut buf)?.len() <= text.raw().len());
        }
        Ok(())
    });
    let walked = xml::read(input, &LIMITS, &mut scratch, &mut converted, None, |reader| {
        walk(reader.root()?)
    });
    assert_eq!(visited, walked, "the visit and the walk give the same outcome");
}

fn walk(element: Element<'_, '_, '_>) -> Result<(), Error> {
    let mut children = element.children();
    while let Some(child) = children.next()? {
        walk(child)?;
    }
    Ok(())
}
