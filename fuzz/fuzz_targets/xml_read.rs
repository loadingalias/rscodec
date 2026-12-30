//! Reads each document in three ways: one visit, the typed walk, and a session that gets the document in pieces. Each
//! way accepts the document, or refuses it with the same error at the same offset. The session gives the tokens of the
//! visit, and asks for no other external entity. The secret read of the root gives the text of the public read.
//!
//! The first six bytes set the limits, the slots, the growth of the buffer, and the pieces. A form feed, which XML
//! refuses, ends the document and each external entity after it. An entity starts with its system identifier and a line
//! feed.

#![no_main]

use core::iter;

use libfuzzer_sys::fuzz_target;
use rscodec::{
    with_dit,
    xml::{self, Element, Error, ErrorKind, External, ExternalId, Limits, Session, Slot, Token},
};

/// The longest buffer of a session that gives each token in the call that reads its end.
const PROMPT: usize = 16 << 10;
/// A comment that is longer, so the tokens after it can wait for a later call.
const LONG: usize = 17 << 10;

fuzz_target!(|input: &[u8]| {
    let Some((&[bits, slots, more, size, low, high], body)) = input.split_first_chunk() else {
        return;
    };
    let bit = |n: u8| bits >> n & 1 != 0;
    let limits = Limits {
        // At this limit alone, a session gives tokens before the refusal of one call.
        input_bytes_max: u32::MAX,
        depth_max: if bit(0) { 2 } else { 256 },
        name_bytes_max: if bit(1) { 7 } else { u32::MAX },
        attributes_max: if bit(2) { 2 } else { 256 },
        text_bytes_max: if bit(3) { 6 } else { u32::MAX },
        bindings_max: if bit(4) { 1 } else { 256 },
        expansion_bytes_max: if bit(5) { 60 } else { 1 << 16 },
        entity_depth_max: if bit(6) { 1 } else { 32 },
    };
    let mut parts = body.split(|&byte| byte == b'\x0c');
    let mut document = parts.next().unwrap_or_default().to_vec();
    let entities: Vec<_> = parts
        .filter_map(|part| part.split_once(|&byte| byte == b'\n'))
        .collect();
    let find = |id: ExternalId<'_>| {
        let mut named = entities.iter().filter(|(name, _)| *name == id.system().as_bytes());
        named.next().map(|&(_, text)| text)
    };
    let calls_back = !entities.is_empty();
    let start = if bit(7) { hold(&mut document) } else { 0 };

    let mut scratch = vec![Slot::EMPTY; if slots == 0 { 1 << 12 } else { usize::from(slots) }];
    let room = 10 * (document.len() + input.len()) + (1 << 16);
    let (mut storage, mut tokens, mut asked) = (vec![0; room], Vec::new(), Vec::new());
    let external: &mut External<'_> = &mut |id| {
        asked.push(identifiers(id));
        find(id)
    };
    let mut external = calls_back.then_some(external);
    let once = external.as_deref_mut();
    let visited = xml::visit(&document, &limits, &mut scratch, &mut storage, once, |at, token| {
        if let Token::Attribute(_, text) | Token::Text(text) | Token::Cdata(text) = token {
            let decoded = text.decode(&mut vec![0; text.raw().len()]).map(str::len);
            assert!(decoded.is_ok(), "a decoded text fits its raw length: {text:?}");
        }
        tokens.push((at, token));
        Ok(())
    });

    let walked = xml::read(
        &document,
        &limits,
        &mut scratch,
        &mut vec![0; room],
        external,
        |reader| walk(reader.root()?),
    );
    assert_eq!(walked, visited, "the walk and the visit give the same outcome");

    let mut slots = vec![Slot::EMPTY; scratch.len()];
    let mut public = || {
        xml::read(&document, &limits, &mut slots, &mut [], None, |reader| {
            reader.root()?.text(&mut []).map(str::to_owned)
        })
    };
    let secret = with_dit(|dit| {
        xml::read_secret(dit, &document, &limits, &mut scratch, |reader| {
            reader.root()?.text_secret(dit)
        })
    });
    match secret.expect("this build makes the proof") {
        Ok(text) => assert_eq!(public().as_deref(), Ok(text), "both reads give the same text"),
        Err(error) => assert!(
            error.kind() == ErrorKind::Type || public().is_err(),
            "only the secret read refuses the root: {error}"
        ),
    }

    // Few documents need more room, and a session has no such limit.
    if visited.is_err_and(|error| error.kind() == ErrorKind::Buffer) {
        return;
    }
    let external: &mut External<'_> = &mut |id| {
        let id_and_bases = identifiers(id);
        assert!(asked.contains(&id_and_bases), "the visit asks for {id_and_bases:?} too");
        find(id)
    };
    let external = calls_back.then_some(external);
    let first = usize::from(u16::from_le_bytes([low, high])) % (document.len() + 1);
    let (head, rest) = document.split_at(first);
    let pieces = iter::once(head).chain(rest.chunks(if size == 0 { usize::MAX } else { usize::from(size) }));
    let read = in_pieces(
        &limits,
        &mut scratch,
        start,
        usize::from(more),
        pieces,
        external,
        &tokens,
    );
    assert_eq!(
        read,
        (tokens.len(), visited),
        "the session and the visit give the same outcome"
    );
});

/// Puts a long comment at the start of the internal subset, or before a document with no internal subset, in a DOCTYPE.
/// Gives the length of the comment.
fn hold(document: &mut Vec<u8>) -> usize {
    let comment = format!("<!--{}-->", "x".repeat(LONG));
    let (at, text) = match document.windows(2).position(|pair| pair == b" [") {
        Some(at) => (at + 2, comment),
        None => (0, format!("<!DOCTYPE a [{comment}]>")),
    };
    drop(document.splice(at..at, text.into_bytes()));
    LONG
}

/// The system and the public identifier of `id`, then those of each of its bases.
fn identifiers(id: ExternalId<'_>) -> Vec<(String, Option<String>)> {
    iter::successors(Some(id), ExternalId::base)
        .map(|id| (id.system().to_owned(), id.public().map(str::to_owned)))
        .collect()
}

fn walk(element: Element<'_, '_, '_>) -> Result<(), Error> {
    let mut children = element.children();
    while let Some(child) = children.next()? {
        walk(child)?;
    }
    Ok(())
}

/// Gives `pieces` to a session, then ends the document. Compares each token with that of the visit. Gives the count of
/// the tokens and the outcome. The buffer starts with `start` bytes. A refusal for room gives it `more` bytes, or the
/// length that the refusal asks for when `more` is zero.
fn in_pieces<'p>(
    limits: &Limits,
    scratch: &mut [Slot],
    start: usize,
    more: usize,
    pieces: impl Iterator<Item = &'p [u8]>,
    mut external: Option<&mut External<'_>>,
    tokens: &[(usize, Token<'_>)],
) -> (usize, Result<(), Error>) {
    let mut session = Session::new(limits, scratch, vec![0xa5; start]);
    let (mut given, mut len) = (0, start);
    for piece in pieces.map(Some).chain([None]) {
        let mut rest = piece.unwrap_or_default();
        loop {
            let mut each = |at, token: Token<'_>| {
                assert_eq!(
                    Some(&(at, token)),
                    tokens.get(given),
                    "token {given} is that of the visit"
                );
                assert!(
                    piece.is_some() || len > PROMPT,
                    "token {given} waits for the end of the input"
                );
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
                    // A step of 1/64 bounds the count of the refusals for a long token.
                    len = if more == 0 {
                        error.offset()
                    } else {
                        len + more.max((len - start) / 64)
                    };
                    session.grow(vec![0xa5; len]);
                }
                Err(error) => return (given, Err(error)),
                Ok(()) => break,
            }
        }
        assert!(rest.is_empty(), "a session reads each piece to its end");
    }
    (given, Ok(()))
}
