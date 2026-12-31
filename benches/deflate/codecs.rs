//! One adapter for each role of each rival. Each adapter calls the public entry point that keeps its state
//! between calls, so a row measures a warm context.

use miniz_oxide::{
    DataFormat, MZFlush, MZStatus,
    deflate::core::{CompressorOxide, TDEFLFlush, TDEFLStatus},
    inflate::{
        TINFLStatus,
        core::{DecompressorOxide, inflate_flags},
        stream::InflateState,
    },
};
use zlib_rs::{DeflateConfig, DeflateFlush, InflateFlush, Status};

use core::num::NonZero;

use super::corpus::Aligned;
use super::{Format, PIECE_BYTES};

/// Writes the stream of a whole input in one call.
pub(super) trait Encode: Sized {
    const NAME: &'static str;
    fn new(format: Format, level: u8) -> Option<Self>;
    /// Writes the stream to the start of `out`, which holds the bound of the format, and returns its length.
    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize;
}

/// Decodes a whole stream in one call.
pub(super) trait Decode: Sized {
    const NAME: &'static str;
    fn new(format: Format) -> Option<Self>;
    /// Returns the decoded bytes. `out` holds them and a margin of [`super::MARGIN`] bytes.
    fn decode<'o>(&'o mut self, stream: &[u8], out: &'o mut [u8]) -> &'o [u8];
}

/// A session: the input arrives in pieces of [`PIECE_BYTES`], and each call fills at most one short window.
/// The input of an encoder session is the original bytes, and the input of a decoder session is a stream.
/// `drain` takes each filled part of the window, as the caller of a body path does.
pub(super) trait Session: Sized {
    const NAME: &'static str;
    fn new(format: Format, level: u8) -> Option<Self>;
    fn run(&mut self, input: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8]));
}

fn window_bits(format: Format) -> i32 {
    match format {
        Format::Raw => -15,
        Format::Zlib => 15,
        Format::Gzip => 31,
    }
}

fn pieces(input: &[u8]) -> impl Iterator<Item = &[u8]> {
    input.chunks(PIECE_BYTES).chain(input.is_empty().then_some(&[][..]))
}

/// zenflate at the levels of libdeflate, whose bytes it writes.
pub(super) struct ZenflateEncode(Format, zenflate::Compressor);

impl Encode for ZenflateEncode {
    const NAME: &'static str = "zenflate";

    fn new(format: Format, level: u8) -> Option<Self> {
        let level = zenflate::CompressionLevel::libdeflate(level.into());
        Some(Self(format, zenflate::Compressor::new(level)))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        let stop = zenflate::Unstoppable;
        match self.0 {
            Format::Raw => self.1.deflate_compress(input, out, stop),
            Format::Zlib => self.1.zlib_compress(input, out, stop),
            Format::Gzip => self.1.gzip_compress(input, out, stop),
        }
        .expect("the output holds the bound")
    }
}

/// zenflate on its own scale of effort.
pub(super) struct ZenflateEffort(ZenflateEncode);

impl Encode for ZenflateEffort {
    const NAME: &'static str = "zenflate-effort";

    fn new(format: Format, level: u8) -> Option<Self> {
        let level = zenflate::CompressionLevel::new(level.into());
        Some(Self(ZenflateEncode(format, zenflate::Compressor::new(level))))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        self.0.encode(input, out)
    }
}

pub(super) struct ZenflateDecode(Format, zenflate::Decompressor);

impl Decode for ZenflateDecode {
    const NAME: &'static str = "zenflate";

    fn new(format: Format) -> Option<Self> {
        Some(Self(format, zenflate::Decompressor::new()))
    }

    fn decode<'o>(&'o mut self, stream: &[u8], out: &'o mut [u8]) -> &'o [u8] {
        let stop = zenflate::Unstoppable;
        let outcome = match self.0 {
            Format::Raw => self.1.deflate_decompress(stream, out, stop),
            Format::Zlib => self.1.zlib_decompress(stream, out, stop),
            Format::Gzip => self.1.gzip_decompress(stream, out, stop),
        }
        .expect("the reference stream decodes");
        &out[..outcome.output_written]
    }
}

/// Gives the stream to the zenflate session in pieces.
struct Pieces<'s>(&'s [u8]);

impl zenflate::InputSource for Pieces<'_> {
    type Error = !;

    fn fill_buf(&mut self) -> Result<&[u8], !> {
        Ok(&self.0[..self.0.len().min(PIECE_BYTES)])
    }

    fn consume(&mut self, n: usize) {
        self.0 = &self.0[n..];
    }
}

/// The zenflate session owns its window, so each stream starts a new session of the window size.
pub(super) struct ZenflateSession(Format);

impl Session for ZenflateSession {
    const NAME: &'static str = "zenflate";

    fn new(format: Format, _level: u8) -> Option<Self> {
        Some(Self(format))
    }

    fn run(&mut self, stream: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        let source = Pieces(stream);
        let mut session = match self.0 {
            Format::Raw => zenflate::StreamDecompressor::deflate(source, window.len()),
            Format::Zlib => zenflate::StreamDecompressor::zlib(source, window.len()),
            Format::Gzip => zenflate::StreamDecompressor::gzip(source, window.len()),
        };
        while !session.is_done() {
            let part = session.fill().expect("the reference stream decodes");
            let n = part.len();
            drain(part);
            session.advance(n);
            assert!(n > 0 || session.is_done(), "each fill before the end gives bytes");
        }
    }
}

/// zune-inflate decodes only whole buffers into a vector that it allocates.
pub(super) struct ZuneDecode(Format, Vec<u8>);

impl Decode for ZuneDecode {
    const NAME: &'static str = "zune-inflate";

    fn new(format: Format) -> Option<Self> {
        Some(Self(format, Vec::new()))
    }

    fn decode<'o>(&'o mut self, stream: &[u8], _out: &'o mut [u8]) -> &'o [u8] {
        let options = zune_inflate::DeflateOptions::default().set_confirm_checksum(true);
        let mut decoder = zune_inflate::DeflateDecoder::new_with_options(stream, options);
        self.1 = match self.0 {
            Format::Raw => decoder.decode_deflate(),
            Format::Zlib => decoder.decode_zlib(),
            Format::Gzip => decoder.decode_gzip(),
        }
        .expect("the reference stream decodes");
        &self.1
    }
}

pub(super) struct ZlibRsEncode(zlib_rs::Deflate);

impl ZlibRsEncode {
    fn config(format: Format, level: u8) -> DeflateConfig {
        DeflateConfig {
            level: level.into(),
            window_bits: window_bits(format),
            ..DeflateConfig::default()
        }
    }
}

impl Encode for ZlibRsEncode {
    const NAME: &'static str = "zlib-rs";

    fn new(format: Format, level: u8) -> Option<Self> {
        Some(Self(zlib_rs::Deflate::new_with_config(Self::config(format, level))))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        self.0.reset();
        let status = self
            .0
            .compress(input, out, DeflateFlush::Finish)
            .expect("the output holds the bound");
        assert_eq!(status, Status::StreamEnd, "one call with the bound finishes the stream");
        usize::try_from(self.0.total_out()).expect("a length fits usize")
    }
}

impl Session for ZlibRsEncode {
    const NAME: &'static str = "zlib-rs";

    fn new(format: Format, level: u8) -> Option<Self> {
        <Self as Encode>::new(format, level)
    }

    fn run(&mut self, input: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        self.0.reset();
        let mut pieces = pieces(input).peekable();
        while let Some(mut piece) = pieces.next() {
            let flush = if pieces.peek().is_some() {
                DeflateFlush::NoFlush
            } else {
                DeflateFlush::Finish
            };
            loop {
                let (taken, made) = (self.0.total_in(), self.0.total_out());
                let status = self
                    .0
                    .compress(piece, window, flush)
                    .expect("compress accepts a window");
                let taken = usize::try_from(self.0.total_in() - taken).expect("a length fits usize");
                let made = usize::try_from(self.0.total_out() - made).expect("a length fits usize");
                drain(&window[..made]);
                piece = &piece[taken..];
                if status == Status::StreamEnd
                    || (piece.is_empty() && made < window.len() && flush == DeflateFlush::NoFlush)
                {
                    break;
                }
            }
        }
    }
}

/// `Inflate::reset` returns to a zlib or raw stream, so a gzip decoder starts again for each stream.
pub(super) struct ZlibRsDecode(Format, zlib_rs::Inflate);

impl ZlibRsDecode {
    fn inflate(format: Format) -> zlib_rs::Inflate {
        match format {
            Format::Raw => zlib_rs::Inflate::new(false, 15),
            Format::Zlib => zlib_rs::Inflate::new(true, 15),
            Format::Gzip => zlib_rs::Inflate::new(true, 31),
        }
    }

    fn reset(&mut self) {
        match self.0 {
            Format::Raw => self.1.reset(false),
            Format::Zlib => self.1.reset(true),
            Format::Gzip => self.1 = Self::inflate(Format::Gzip),
        }
    }
}

impl Decode for ZlibRsDecode {
    const NAME: &'static str = "zlib-rs";

    fn new(format: Format) -> Option<Self> {
        Some(Self(format, Self::inflate(format)))
    }

    fn decode<'o>(&'o mut self, stream: &[u8], out: &'o mut [u8]) -> &'o [u8] {
        self.reset();
        let status = self
            .1
            .decompress(stream, out, InflateFlush::Finish)
            .expect("the reference stream decodes");
        assert_eq!(status, Status::StreamEnd, "the output holds the decoded bytes");
        &out[..usize::try_from(self.1.total_out()).expect("a length fits usize")]
    }
}

impl Session for ZlibRsDecode {
    const NAME: &'static str = "zlib-rs";

    fn new(format: Format, _level: u8) -> Option<Self> {
        <Self as Decode>::new(format)
    }

    fn run(&mut self, stream: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        self.reset();
        for mut piece in pieces(stream) {
            loop {
                let (taken, made) = (self.1.total_in(), self.1.total_out());
                let status = self.1.decompress(piece, window, InflateFlush::NoFlush);
                let taken = usize::try_from(self.1.total_in() - taken).expect("a length fits usize");
                let made = usize::try_from(self.1.total_out() - made).expect("a length fits usize");
                drain(&window[..made]);
                piece = &piece[taken..];
                match status.expect("the reference stream decodes") {
                    Status::StreamEnd => return,
                    Status::Ok | Status::BufError if piece.is_empty() && made < window.len() => break,
                    Status::Ok | Status::BufError => {}
                }
            }
        }
    }
}

fn miniz_format(format: Format) -> Option<DataFormat> {
    match format {
        Format::Raw => Some(DataFormat::Raw),
        Format::Zlib => Some(DataFormat::Zlib),
        Format::Gzip => None,
    }
}

/// miniz_oxide has no gzip wrapper.
pub(super) struct MinizEncode(Box<CompressorOxide>);

impl Encode for MinizEncode {
    const NAME: &'static str = "miniz_oxide";

    fn new(format: Format, level: u8) -> Option<Self> {
        let mut compressor = Box::<CompressorOxide>::default();
        compressor.set_format_and_level(miniz_format(format)?, level);
        Some(Self(compressor))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        self.0.reset();
        let (status, taken, made) = miniz_oxide::deflate::core::compress(&mut self.0, input, out, TDEFLFlush::Finish);
        assert_eq!(
            (status, taken),
            (TDEFLStatus::Done, input.len()),
            "one call with the bound finishes the stream"
        );
        made
    }
}

impl Session for MinizEncode {
    const NAME: &'static str = "miniz_oxide";

    fn new(format: Format, level: u8) -> Option<Self> {
        <Self as Encode>::new(format, level)
    }

    fn run(&mut self, input: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        self.0.reset();
        let mut pieces = pieces(input).peekable();
        while let Some(mut piece) = pieces.next() {
            let flush = if pieces.peek().is_some() {
                MZFlush::None
            } else {
                MZFlush::Finish
            };
            loop {
                let result = miniz_oxide::deflate::stream::deflate(&mut self.0, piece, window, flush);
                drain(&window[..result.bytes_written]);
                piece = &piece[result.bytes_consumed..];
                match result.status.expect("compress accepts a window") {
                    MZStatus::StreamEnd => break,
                    _ if piece.is_empty() && result.bytes_written < window.len() && flush == MZFlush::None => break,
                    _ => {}
                }
            }
        }
    }
}

pub(super) struct MinizDecode(u32, Box<DecompressorOxide>);

impl Decode for MinizDecode {
    const NAME: &'static str = "miniz_oxide";

    fn new(format: Format) -> Option<Self> {
        let header = match miniz_format(format)? {
            DataFormat::Zlib => inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER,
            _ => 0,
        };
        let flags = header | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
        Some(Self(flags, Box::new(DecompressorOxide::new())))
    }

    fn decode<'o>(&'o mut self, stream: &[u8], out: &'o mut [u8]) -> &'o [u8] {
        self.1.init();
        let (status, _, made) = miniz_oxide::inflate::core::decompress(&mut self.1, stream, out, 0, self.0);
        assert_eq!(status, TINFLStatus::Done, "the reference stream decodes");
        &out[..made]
    }
}

pub(super) struct MinizSession(DataFormat, Box<InflateState>);

impl Session for MinizSession {
    const NAME: &'static str = "miniz_oxide";

    fn new(format: Format, _level: u8) -> Option<Self> {
        let format = miniz_format(format)?;
        Some(Self(format, InflateState::new_boxed(format)))
    }

    fn run(&mut self, stream: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        self.1.reset(self.0);
        for mut piece in pieces(stream) {
            loop {
                let result = miniz_oxide::inflate::stream::inflate(&mut self.1, piece, window, MZFlush::None);
                drain(&window[..result.bytes_written]);
                piece = &piece[result.bytes_consumed..];
                // `Buf` reports a call that made no progress, which a full window or an empty piece explains.
                let status = match result.status {
                    Err(miniz_oxide::MZError::Buf) => Ok(MZStatus::Ok),
                    status => status,
                };
                if status.expect("the reference stream decodes") == MZStatus::StreamEnd {
                    return;
                }
                if piece.is_empty() && result.bytes_written < window.len() {
                    break;
                }
            }
        }
    }
}

pub(super) struct LibdeflateEncode(Format, libdeflater::Compressor);

impl Encode for LibdeflateEncode {
    const NAME: &'static str = "libdeflate";

    fn new(format: Format, level: u8) -> Option<Self> {
        let level = libdeflater::CompressionLvl::new(level.into()).expect("libdeflate has levels 0 to 12");
        Some(Self(format, libdeflater::Compressor::new(level)))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        match self.0 {
            Format::Raw => self.1.deflate_compress(input, out),
            Format::Zlib => self.1.zlib_compress(input, out),
            Format::Gzip => self.1.gzip_compress(input, out),
        }
        .expect("the output holds the bound")
    }
}

pub(super) struct LibdeflateDecode(Format, libdeflater::Decompressor);

impl Decode for LibdeflateDecode {
    const NAME: &'static str = "libdeflate";

    fn new(format: Format) -> Option<Self> {
        Some(Self(format, libdeflater::Decompressor::new()))
    }

    fn decode<'o>(&'o mut self, stream: &[u8], out: &'o mut [u8]) -> &'o [u8] {
        let made = match self.0 {
            Format::Raw => self.1.deflate_decompress(stream, out),
            Format::Zlib => self.1.zlib_decompress(stream, out),
            Format::Gzip => self.1.gzip_decompress(stream, out),
        }
        .expect("the stream decodes");
        &out[..made]
    }
}

/// The level of rscodec at a zlib level of the benches, which encode at levels 1, 6, and 9.
const fn rscodec_level(level: u8) -> Option<rscodec::deflate::Level> {
    match level {
        1 => Some(rscodec::deflate::Level::L1),
        6 => Some(rscodec::deflate::Level::L6),
        9 => Some(rscodec::deflate::Level::L9),
        _ => None,
    }
}

/// The rscodec encoder of each format.
enum RscodecEncoder {
    Raw(Box<rscodec::deflate::Encoder>),
    Zlib(Box<rscodec::zlib::Encoder>),
    Gzip(Box<rscodec::gzip::Encoder>),
}

impl RscodecEncoder {
    fn new(format: Format, level: rscodec::deflate::Level) -> Self {
        match format {
            Format::Raw => Self::Raw(rscodec::deflate::Encoder::in_box(Box::new_uninit(), level)),
            Format::Zlib => Self::Zlib(rscodec::zlib::Encoder::in_box(Box::new_uninit(), level)),
            Format::Gzip => Self::Gzip(rscodec::gzip::Encoder::in_box(Box::new_uninit(), level)),
        }
    }

    fn reset(&mut self, level: rscodec::deflate::Level) {
        match self {
            Self::Raw(encoder) => encoder.reset(level),
            Self::Zlib(encoder) => encoder.reset(level),
            Self::Gzip(encoder) => encoder.reset(level),
        }
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8], flush: rscodec::deflate::Flush) -> rscodec::stream::Progress {
        match self {
            Self::Raw(encoder) => encoder.encode(input, out, flush),
            Self::Zlib(encoder) => encoder.encode(input, out, flush),
            Self::Gzip(encoder) => encoder.encode(input, out, flush),
        }
    }
}

pub(super) struct RscodecEncode(rscodec::deflate::Level, RscodecEncoder);

impl Encode for RscodecEncode {
    const NAME: &'static str = "rscodec";

    fn new(format: Format, level: u8) -> Option<Self> {
        let level = rscodec_level(level)?;
        Some(Self(level, RscodecEncoder::new(format, level)))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        self.1.reset(self.0);
        let progress = self.1.encode(input, out, rscodec::deflate::Flush::Finish);
        assert_eq!(
            progress.status,
            rscodec::stream::Status::Done,
            "one call with the bound finishes the stream"
        );
        progress.written
    }
}

impl Session for RscodecEncode {
    const NAME: &'static str = "rscodec";

    fn new(format: Format, level: u8) -> Option<Self> {
        <Self as Encode>::new(format, level)
    }

    fn run(&mut self, input: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        self.1.reset(self.0);
        let mut pieces = pieces(input).peekable();
        while let Some(mut piece) = pieces.next() {
            let flush = if pieces.peek().is_some() {
                rscodec::deflate::Flush::None
            } else {
                rscodec::deflate::Flush::Finish
            };
            loop {
                let progress = self.1.encode(piece, window, flush);
                drain(&window[..progress.written]);
                piece = &piece[progress.read..];
                match progress.status {
                    rscodec::stream::Status::Done => return,
                    rscodec::stream::Status::Input => break,
                    rscodec::stream::Status::Output => {}
                }
            }
        }
    }
}

fn sirocco_format(format: Format) -> sirocco::Format {
    match format {
        Format::Raw => sirocco::Format::Deflate,
        Format::Zlib => sirocco::Format::Zlib,
        Format::Gzip => sirocco::Format::Gzip,
    }
}

/// A sirocco encoder starts the next stream after one is done.
pub(super) struct SiroccoEncode(sirocco::deflate::Encoder);

impl Encode for SiroccoEncode {
    const NAME: &'static str = "sirocco";

    fn new(format: Format, level: u8) -> Option<Self> {
        let level = sirocco::deflate::Level::new(level);
        Some(Self(sirocco::deflate::Encoder::new(sirocco_format(format), level)))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        let progress = self.0.compress(input, out, sirocco::deflate::Flush::Finish);
        assert!(progress.done, "one call with the bound finishes the stream");
        progress.output.len()
    }
}

/// The input of a sirocco session stays in one buffer, which keeps the history. The size is the one that
/// sirocco names as fastest.
pub(super) struct SiroccoSession(SiroccoEncode, Aligned);

impl Session for SiroccoSession {
    const NAME: &'static str = "sirocco";

    fn new(format: Format, level: u8) -> Option<Self> {
        Some(Self(
            <SiroccoEncode as Encode>::new(format, level)?,
            Aligned::zeroed(256 << 10),
        ))
    }

    fn run(&mut self, input: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        let (encoder, buf) = (&mut self.0.0, &mut self.1);
        let mut len = 0;
        let mut pieces = pieces(input).peekable();
        while let Some(piece) = pieces.next() {
            let flush = if pieces.peek().is_some() {
                sirocco::deflate::Flush::None
            } else {
                sirocco::deflate::Flush::Finish
            };
            if buf.len() - len < piece.len() {
                len -= encoder.make_room(&mut buf[..len]);
            }
            buf[len..len + piece.len()].copy_from_slice(piece);
            len += piece.len();
            loop {
                let progress = encoder.compress(&buf[..len], window, flush);
                drain(progress.output);
                if progress.done {
                    return;
                }
                if !progress.full {
                    break;
                }
            }
        }
    }
}

/// A decoder that can use its caller's output as the history of a stream.
pub(super) trait RetainedDecoder: Sized {
    const NAME: &'static str;
    fn new(format: Format) -> Self;
    /// Some decoders restart automatically after a complete stream.
    fn restart(&mut self) {}
    fn step(
        &mut self,
        stream: &[u8],
        input: core::ops::Range<usize>,
        buf: &mut [u8],
        at: usize,
    ) -> rscodec::stream::Progress;
    /// Returns the number of bytes retained at the front of a full buffer.
    fn slide(&mut self, buf: &mut [u8]) -> usize;
}

/// Each benchmark gzip stream holds one member.
pub(super) enum RscodecDecoder {
    Raw(Box<rscodec::deflate::Decoder>),
    Zlib(Box<rscodec::zlib::Decoder>),
    Gzip(Box<rscodec::gzip::Decoder>),
}

impl RetainedDecoder for RscodecDecoder {
    const NAME: &'static str = "rscodec";

    fn new(format: Format) -> Self {
        match format {
            Format::Raw => Self::Raw(Box::default()),
            Format::Zlib => Self::Zlib(Box::default()),
            Format::Gzip => Self::Gzip(Box::new(rscodec::gzip::Decoder::new(NonZero::<u32>::MIN))),
        }
    }

    fn restart(&mut self) {
        match self {
            Self::Raw(decoder) => decoder.reset(),
            Self::Zlib(decoder) => decoder.reset(),
            Self::Gzip(decoder) => decoder.reset(),
        }
    }

    fn step(
        &mut self,
        stream: &[u8],
        input: core::ops::Range<usize>,
        buf: &mut [u8],
        at: usize,
    ) -> rscodec::stream::Progress {
        let piece = &stream[input];
        match self {
            Self::Raw(decoder) => decoder.decode_at(piece, buf, at).expect("the reference stream decodes"),
            Self::Zlib(decoder) => decoder.decode_at(piece, buf, at).expect("the reference stream decodes"),
            Self::Gzip(decoder) => decoder.decode_at(piece, buf, at).expect("the reference stream decodes"),
        }
    }

    fn slide(&mut self, buf: &mut [u8]) -> usize {
        match self {
            Self::Raw(decoder) => decoder.slide(buf),
            Self::Zlib(decoder) => decoder.slide(buf),
            Self::Gzip(decoder) => decoder.slide(buf),
        }
    }
}

impl RetainedDecoder for sirocco::inflate::Decoder {
    const NAME: &'static str = "sirocco";

    fn new(format: Format) -> Self {
        Self::new(sirocco_format(format))
    }

    fn step(
        &mut self,
        stream: &[u8],
        input: core::ops::Range<usize>,
        buf: &mut [u8],
        _at: usize,
    ) -> rscodec::stream::Progress {
        let end = input.end == stream.len();
        let progress = self
            .decompress(&stream[input], buf, end)
            .expect("the reference stream decodes");
        let status = if progress.done {
            rscodec::stream::Status::Done
        } else if progress.full {
            rscodec::stream::Status::Output
        } else {
            rscodec::stream::Status::Input
        };
        rscodec::stream::Progress {
            read: progress.consumed,
            written: progress.output.len(),
            status,
        }
    }

    fn slide(&mut self, buf: &mut [u8]) -> usize {
        buf.len() - self.make_room(buf)
    }
}

pub(super) struct WholeDecode<D>(D);

impl<D: RetainedDecoder> Decode for WholeDecode<D> {
    const NAME: &'static str = D::NAME;

    fn new(format: Format) -> Option<Self> {
        Some(Self(D::new(format)))
    }

    fn decode<'o>(&'o mut self, stream: &[u8], out: &'o mut [u8]) -> &'o [u8] {
        self.0.restart();
        let progress = self.0.step(stream, 0..stream.len(), out, 0);
        assert_eq!(
            (progress.status, progress.read),
            (rscodec::stream::Status::Done, stream.len()),
            "one call decodes the complete stream"
        );
        &out[..progress.written]
    }
}

pub(super) struct WindowDecode<D>(D, Aligned);

impl<D: RetainedDecoder> Session for WindowDecode<D> {
    const NAME: &'static str = D::NAME;

    fn new(format: Format, _level: u8) -> Option<Self> {
        // sirocco specifies 256 KiB for its fastest fixed buffer. Each call can still write only one output piece.
        Some(Self(D::new(format), Aligned::zeroed(256 << 10)))
    }

    fn run(&mut self, stream: &[u8], window: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        let Self(decoder, history) = self;
        decoder.restart();
        let (mut start, mut end, mut at) = (0, PIECE_BYTES.min(stream.len()), 0);
        loop {
            let limit = (at + window.len()).min(history.len());
            let progress = decoder.step(stream, start..end, &mut history[..limit], at);
            drain(&history[at..at + progress.written]);
            at += progress.written;
            start += progress.read;
            match progress.status {
                rscodec::stream::Status::Done => {
                    assert_eq!(start, stream.len(), "the decoder consumed the reference stream");
                    return;
                }
                rscodec::stream::Status::Input => {
                    assert!(
                        start == end && end < stream.len(),
                        "the reference stream has more input"
                    );
                    end = (end + PIECE_BYTES).min(stream.len());
                }
                rscodec::stream::Status::Output => {
                    if at == history.len() {
                        at = decoder.slide(history);
                        assert!(at < history.len(), "the decoder made room for the next output piece");
                    }
                }
            }
        }
    }
}

pub(super) type RscodecDecode = WholeDecode<RscodecDecoder>;
pub(super) type RscodecSession = WindowDecode<RscodecDecoder>;
pub(super) type SiroccoDecode = WholeDecode<sirocco::inflate::Decoder>;
pub(super) type SiroccoDecodeSession = WindowDecode<sirocco::inflate::Decoder>;
