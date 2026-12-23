//! The session rows of C704: one document in pieces, as the buffers of a network body arrive. Each reader keeps its
//! storage from one document to the next.

use std::io::{self, BufRead, Read};

use criterion::Criterion;
use rscodec::xml::{Session, Slot};

use super::{
    CELLS, LIMITS, SLOTS, Sink, Visit, bytes, common::Group, pages::Failure, quick_xml_event, rscodec_token, utf8,
    visit_row,
};

const PIECE_BYTES: usize = 4096;

struct Rscodec {
    session: Session<Vec<Slot>, Vec<u8>>,
    buf: Vec<u8>,
}

impl Visit for Rscodec {
    #[inline(always)]
    fn visit(&mut self, doc: &[u8], sink: &mut impl Sink) -> Result<(), Failure> {
        for mut piece in doc.chunks(PIECE_BYTES) {
            self.session.visit(
                &mut piece,
                None,
                #[inline(always)]
                |_, token| rscodec_token(token, &mut self.buf, sink),
            )?;
        }
        Ok(self
            .session
            .finish(None, |_, token| rscodec_token(token, &mut self.buf, sink))?)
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
