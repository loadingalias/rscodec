//! The session rows of C704 and C705: one document in pieces, as the buffers of a network body arrive or go out. Each
//! reader keeps its storage from one document to the next.

use core::hint::black_box;
use std::io::{self, BufRead, BufWriter, Read, Write};

use criterion::Criterion;
use rscodec::xml::{Session, Slot, Token, WriteSession};

use super::{
    CELLS, Item, LIMITS, SLOTS, Sink, Visit, bodies, bytes, common::Group, events, pages::Failure, quick_xml_event,
    rscodec_token, utf8, visit_row,
};

const PIECE_BYTES: usize = 4096;

struct Rscodec {
    session: Session<Vec<Slot>, Vec<u8>>,
    buf: Vec<u8>,
}

impl Visit for Rscodec {
    #[inline(always)]
    fn visit(&mut self, doc: &[u8], sink: &mut impl Sink) -> Result<(), Failure> {
        let mut each = |_: usize, token: Token<'_>| rscodec_token(token, &mut self.buf, sink);
        for mut piece in doc.chunks(PIECE_BYTES) {
            self.session.visit(&mut piece, None, &mut each)?;
        }
        Ok(self.session.finish(None, &mut each)?)
    }
}

/// A document that a reader borrows in pieces, with no copy.
struct Pieces<'a> {
    doc: &'a [u8],
    at: usize,
}

impl Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.fill_buf()?.read(buf)?;
        self.consume(len);
        Ok(len)
    }
}

impl BufRead for Pieces<'_> {
    #[inline]
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let end = self.doc.len().min((self.at / PIECE_BYTES + 1) * PIECE_BYTES);
        Ok(&self.doc[self.at..end])
    }

    #[inline]
    fn consume(&mut self, len: usize) {
        self.at += len;
    }
}

struct QuickXml(Vec<u8>);

impl Visit for QuickXml {
    #[inline(always)]
    fn visit(&mut self, doc: &[u8], sink: &mut impl Sink) -> Result<(), Failure> {
        let mut reader = quick_xml::Reader::from_reader(Pieces { doc, at: 0 });
        loop {
            self.0.clear();
            if !quick_xml_event(reader.read_event_into(&mut self.0)?, sink)? {
                return Ok(());
            }
        }
    }
}

pub(super) fn read(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "xml-session");
    for cell in CELLS.iter() {
        group.throughput(bytes(cell.doc.len()));
        let reader = Rscodec {
            session: Session::new(&LIMITS, vec![Slot::EMPTY; SLOTS], vec![0; 1 << 16]),
            buf: vec![0; cell.doc.len()],
        };
        visit_row(&mut group, cell, "rscodec", reader);
        if utf8(cell) {
            visit_row(&mut group, cell, "quick-xml", QuickXml(Vec::new()));
        }
    }
}

/// The output of a writer that sends each buffer.
struct Send<'a>(&'a mut dyn FnMut(&[u8]));

impl Write for Send<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (self.0)(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_row<S>(
    group: &mut Group<'_>,
    input: &str,
    expected: &[Item],
    codec: &str,
    state: S,
    write: impl Fn(&mut S, &mut dyn FnMut(&[u8])) -> bool,
) {
    group.row(
        codec,
        input,
        state,
        |state| {
            write(state, &mut |piece| {
                black_box(piece);
            })
        },
        |written, state| {
            let (mut text, mut piece_bytes_max) = (Vec::new(), 0);
            let again = write(state, &mut |piece| {
                piece_bytes_max = piece_bytes_max.max(piece.len());
                text.extend_from_slice(piece);
            });
            assert!(
                written && again && piece_bytes_max <= PIECE_BYTES && events(&text).as_deref() == Ok(expected),
                "{codec} writes {input} in pieces that read back to its events"
            );
        },
    );
}

pub(super) fn write(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "xml-write-session");
    for (input, doc) in [
        ("complete-10000", bodies::complete(10_000)),
        ("delete-1000", bodies::delete(1_000)),
        ("blocks-50000", bodies::blocks(50_000)),
    ] {
        let items = events(doc.as_bytes()).expect("rscodec reads each document");
        group.throughput(bytes(doc.len()));
        let session = WriteSession::new(vec![0; PIECE_BYTES]);
        write_row(&mut group, input, &items, "rscodec", session, |doc, send| {
            bodies::rscodec_pieces(&items, doc, send).is_ok()
        });
        write_row(&mut group, input, &items, "quick-xml", (), |(), send| {
            let mut out = BufWriter::with_capacity(PIECE_BYTES, Send(send));
            bodies::quick_xml_into(&items, &mut out).is_ok() && out.flush().is_ok()
        });
    }
}
