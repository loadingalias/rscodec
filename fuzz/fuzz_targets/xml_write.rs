//! Writes each program in two ways: one call, and a session whose buffer has little more than the room that it needs.
//! Both accept the same events, give the same refusals at the same offsets, and write the same bytes. The reader gives
//! the accepted events back.
//!
//! The first four bytes set the calls and the buffer of the session. The rest is the program: events that a zero byte
//! separates, each with its form in its first byte.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rscodec::xml::{self, Error, ErrorKind, Limits, Slot, Token, WriteSession, Writer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event<'a> {
    Declaration,
    Start(&'a str),
    Attribute(&'a str, &'a str),
    Text(&'a str),
    End,
}

/// The events that the writer accepts, with each refusal at its place.
type Log<'a> = Vec<Result<Event<'a>, Error>>;

/// No written document reaches a limit of the reader, and none has an entity.
const LIMITS: Limits = Limits {
    input_bytes_max: u32::MAX,
    depth_max: u16::MAX,
    name_bytes_max: u32::MAX,
    attributes_max: u16::MAX,
    text_bytes_max: u32::MAX,
    bindings_max: u16::MAX,
    expansion_bytes_max: 0,
    entity_depth_max: 0,
};

fuzz_target!(|input: &[u8]| {
    let Some((&[depth, items, more, turns], program)) = input.split_first_chunk() else {
        return;
    };
    let program = String::from_utf8_lossy(program);
    let events = events(&program);

    // An escape takes at most six bytes for one, and the declaration takes 38.
    let (mut out, mut log) = (vec![0; 6 * program.len() + 64], Log::new());
    let written = xml::write(&mut out, |doc| write_items(doc, &mut &events[..], usize::MAX, &mut log));
    let written = written.map(|len| String::from_utf8_lossy(&out[..len]));

    let mut session_log = Log::new();
    let [depth, items, more] = [depth, items.max(1), more.max(1)].map(usize::from);
    let pieces = in_pieces(&events, depth, items, more, turns, &mut session_log);
    let pieces = pieces.as_deref().map(String::from_utf8_lossy).map_err(|&error| error);
    assert_eq!(session_log, log, "the session and one call take the same events");
    assert_eq!(pieces, written, "the session gives the bytes of one call");

    if let Ok(document) = written {
        read_back(&document, &log);
    }
});

/// The events of `program`, with an end for each start and no other end.
fn events(program: &str) -> Vec<Event<'_>> {
    let (mut events, mut open) = (Vec::new(), 0);
    for event in program.split('\0') {
        let event = match event.split_at_checked(1) {
            Some(("?", _)) => Event::Declaration,
            Some(("<", name)) => Event::Start(name),
            Some(("@", attribute)) => {
                let (name, value) = attribute.split_once('=').unwrap_or((attribute, ""));
                Event::Attribute(name, value)
            }
            Some((">", _)) => Event::End,
            _ => Event::Text(event),
        };
        match event {
            Event::Start(_) => open += 1,
            Event::End if open == 0 => continue,
            Event::End => open -= 1,
            _ => {}
        }
        events.push(event);
    }
    events.resize(events.len() + open, Event::End);
    events
}

/// Writes at most `items` items of the content of an element: each attribute, text, or element. Goes on after a refused
/// attribute or text, because the writer is then as it was before. A refused element is final.
fn write_items<'a>(
    writer: &mut Writer<'_>,
    events: &mut &[Event<'a>],
    items: usize,
    log: &mut Log<'a>,
) -> Result<(), Error> {
    for _ in 0..items {
        let [event, rest @ ..] = *events else { break };
        let (mut after, mut done) = (rest, *event);
        let written = match *event {
            Event::End => break,
            Event::Declaration => writer.declaration(),
            Event::Attribute(name, value) => writer.attribute(name, value),
            Event::Text(text) => writer.text(text),
            Event::Start(name) => {
                writer.element(name, |element| {
                    log.push(Ok(*event));
                    write_items(element, &mut after, usize::MAX, log)
                })?;
                // The content stops at the end of its element.
                (after, done) = (&after[1..], Event::End);
                Ok(())
            }
        };
        if written.is_err_and(|error| error.kind() == ErrorKind::Full) {
            return written;
        }
        log.push(written.map(|()| done));
        *events = after;
    }
    Ok(())
}

/// Writes `events` with a session, and gives all its output. One call opens or ends an element, or writes `items` items.
/// An element inside `depth` open elements is one item. After a call, the low bits of `turns` tell whether the caller
/// takes the output, and whether it swaps the buffer for a shorter one. The buffer starts empty. A call that has no
/// room, and no output to take, gets `more` bytes.
fn in_pieces<'a>(
    mut events: &[Event<'a>],
    depth: usize,
    items: usize,
    more: usize,
    mut turns: u8,
    log: &mut Log<'a>,
) -> Result<Vec<u8>, Error> {
    let (mut body, mut doc) = (Vec::new(), WriteSession::new(Vec::new()));
    let (mut open, mut len) = (0, 0_usize);
    while let [event, rest @ ..] = events {
        let (mut after, logged) = (rest, log.len());
        let written = match *event {
            Event::Start(name) if open < depth => doc.open(name).map(|()| {
                open += 1;
                log.push(Ok(*event));
            }),
            Event::End => doc.close().map(|()| {
                open -= 1;
                log.push(Ok(*event));
            }),
            _ => {
                after = events;
                doc.write(|writer| write_items(writer, &mut after, items, log))
            }
        };
        let full = written.is_err_and(|error| error.kind() == ErrorKind::Full);
        if full {
            assert_ne!(*event, Event::End, "the end of an element has its room");
            log.truncate(logged);
        } else {
            written?;
            (events, turns) = (after, turns.rotate_right(2));
        }
        let output = if full || turns & 1 != 0 { doc.take() } else { &[] };
        body.extend_from_slice(output);
        let short = full && output.is_empty();
        if short || !full && turns & 2 != 0 {
            // A step of 1/64 bounds the count of the refusals for a long text.
            let step = more.max(len / 64);
            len = if short { len + step } else { len.saturating_sub(step) };
            let mut buf = vec![0xa5; len];
            let output = loop {
                match doc.swap(&mut buf) {
                    Ok(output) => break output,
                    Err(_) => len += step,
                }
                buf = vec![0xa5; len];
            };
            body.extend_from_slice(&buf[..output]);
        }
    }
    body.extend_from_slice(doc.finish()?);
    Ok(body)
}

/// Reads `document` and compares its tokens with the accepted events of `log`. Adjacent texts give one token, and an
/// empty text gives none.
fn read_back(document: &str, log: &Log<'_>) {
    let mut events = log.iter().flatten().copied();
    let mut next = || events.find(|event| !matches!(event, Event::Declaration | Event::Text("")));
    let (mut expected, mut buf) = (next(), vec![0; document.len()]);
    let read = xml::visit(
        document.as_bytes(),
        &LIMITS,
        // A namespace declaration takes one slot in its tag, and one in scope.
        &mut vec![Slot::EMPTY; 2 * log.len()],
        &mut [],
        None,
        |_, token| {
            let event = match token {
                Token::Start(name) => Event::Start(name.as_str()),
                Token::Attribute(name, value) => Event::Attribute(name.as_str(), value.decode(&mut buf)?),
                Token::End(_) => Event::End,
                Token::Text(text) => {
                    let mut text = text.decode(&mut buf)?;
                    while let Some(Event::Text(part)) = expected {
                        text = text
                            .strip_prefix(part)
                            .expect("the reader gives the text of the program");
                        expected = next();
                    }
                    assert_eq!(text, "", "the reader gives no more text than the program");
                    return Ok(());
                }
                token => panic!("the program has no such event: {token:?}"),
            };
            assert_eq!(Some(event), expected, "the reader gives the events of the program");
            expected = next();
            Ok(())
        },
    );
    assert_eq!(
        (read, expected),
        (Ok(()), None),
        "the reader reads the document to its end"
    );
}
