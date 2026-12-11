//! One adapter for each role of each rival. A warm adapter keeps its context between calls. A cold adapter sets up
//! a new context in each call. Google's C library has no context for one call, and it starts a new state for each
//! session.

use std::io::{self, Write as _};

use brotlic::{BrotliDecoder, BrotliEncoderOptions, CompressionMode, decode::DecoderInfo, encode::BrotliOperation};
use mbrotli::{
    Compressor, DecodeOperation, DecoderConfig, DecoderStatus, Decompressor, EncoderConfig, EncoderStatus, Operation,
    Quality, Window, WindowLimit,
};

use super::{Aligned, PIECE_BYTES};

/// Writes the stream of a whole input in one call.
pub(super) trait Encode: Sized {
    const NAME: &'static str;
    /// Gives `None` where the rival has no encoder at `quality`.
    fn new(quality: u8, window: u8) -> Option<Self>;
    /// Writes the stream to the start of `out`, which holds [`super::bound`] bytes, and returns its length.
    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize;
}

/// Decodes a whole stream in one call.
pub(super) trait Decode: Sized {
    const NAME: &'static str;
    fn new() -> Self;
    /// Decodes the stream into `out`, which holds exactly the decoded bytes, and returns their length.
    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize;
}

/// A session: the input arrives in pieces of [`PIECE_BYTES`], and each call fills at most one short `buffer`.
/// The input of an encoder session is the original bytes, and the input of a decoder session is a stream.
/// `drain` takes each filled part of the buffer, as the caller of a body path does.
pub(super) trait Session: Sized {
    const NAME: &'static str;
    /// A decoder session ignores `quality` and `window`.
    fn new(quality: u8, window: u8) -> Option<Self>;
    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8]));
}

/// The last piece of a session is the one that ends at the end of the input.
fn pieces(input: &[u8]) -> impl Iterator<Item = (&[u8], bool)> {
    let count = input.len().div_ceil(PIECE_BYTES);
    input
        .chunks(PIECE_BYTES)
        .enumerate()
        .map(move |(index, piece)| (piece, index + 1 == count))
}

fn mbrotli_config(quality: u8, window: u8) -> EncoderConfig {
    let quality = Quality::try_from(quality).expect("a quality from 0 to 11");
    let window = Window::standard(window).expect("a window from 10 to 24 bits");
    EncoderConfig::new().with_quality(quality).with_window(window)
}

/// The decoder of an HTTP body: a standard window of at most 24 bits.
fn mbrotli_decoder() -> Decompressor {
    let limit = WindowLimit::standard(24).expect("24 bits is a standard window");
    Decompressor::new(DecoderConfig::new().with_window_limit(limit)).expect("the configuration is valid")
}

pub(super) struct MbrotliEncode(Compressor);

impl Encode for MbrotliEncode {
    const NAME: &'static str = "mbrotli";

    fn new(quality: u8, window: u8) -> Option<Self> {
        Some(Self(
            Compressor::new(mbrotli_config(quality, window)).expect("the configuration is valid"),
        ))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        self.0
            .compress_to_slice(input, out)
            .expect("the output holds the bound")
    }
}

impl Session for MbrotliEncode {
    const NAME: &'static str = "mbrotli";

    fn new(quality: u8, window: u8) -> Option<Self> {
        <Self as Encode>::new(quality, window)
    }

    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        let mut session = self
            .0
            .start(Default::default())
            .expect("the compressor starts a stream");
        for (mut piece, _) in pieces(input) {
            while !piece.is_empty() {
                let progress = session
                    .process(piece, buffer, Operation::Process)
                    .expect("the input encodes");
                piece = &piece[progress.consumed..];
                drain(&buffer[..progress.produced]);
            }
        }
        loop {
            let progress = session
                .process(&[], buffer, Operation::Finish)
                .expect("the stream ends");
            drain(&buffer[..progress.produced]);
            if progress.status == EncoderStatus::Finished {
                return;
            }
        }
    }
}

pub(super) struct MbrotliEncodeCold(EncoderConfig);

impl Encode for MbrotliEncodeCold {
    const NAME: &'static str = "mbrotli-cold";

    fn new(quality: u8, window: u8) -> Option<Self> {
        Some(Self(mbrotli_config(quality, window)))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        let mut compressor = Compressor::new(self.0).expect("the configuration is valid");
        compressor
            .compress_to_slice(input, out)
            .expect("the output holds the bound")
    }
}

pub(super) struct MbrotliDecode(Decompressor);

impl Decode for MbrotliDecode {
    const NAME: &'static str = "mbrotli";

    fn new() -> Self {
        Self(mbrotli_decoder())
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        self.0.decompress_to_slice(stream, out).expect("the stream decodes")
    }
}

impl Session for MbrotliDecode {
    const NAME: &'static str = "mbrotli";

    fn new(_: u8, _: u8) -> Option<Self> {
        Some(<Self as Decode>::new())
    }

    /// The last piece and each call after it take `Finish`, with the rest of the input, as the session requires.
    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        let mut session = self
            .0
            .start(Default::default())
            .expect("the decompressor starts a stream");
        let mut status = DecoderStatus::NeedsInput;
        for (mut piece, last) in pieces(input) {
            let operation = if last {
                DecodeOperation::Finish
            } else {
                DecodeOperation::Process
            };
            while status != DecoderStatus::Finished && !(piece.is_empty() && status == DecoderStatus::NeedsInput) {
                let progress = session.process(piece, buffer, operation).expect("the stream decodes");
                piece = &piece[progress.consumed..];
                drain(&buffer[..progress.produced]);
                status = progress.status;
            }
        }
        assert_eq!(status, DecoderStatus::Finished, "the stream ends at its last byte");
    }
}

pub(super) struct MbrotliDecodeCold;

impl Decode for MbrotliDecodeCold {
    const NAME: &'static str = "mbrotli-cold";

    fn new() -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        mbrotli_decoder()
            .decompress_to_slice(stream, out)
            .expect("the stream decodes")
    }
}

/// burli 0.3.8 encodes qualities 0 to 5 only.
const BURLI_QUALITY_MAX: u8 = 5;

fn burli_options(quality: u8, window: u8) -> Option<burli::Options> {
    (quality <= BURLI_QUALITY_MAX).then(|| {
        burli::Options::default()
            .with_quality(quality)
            .and_then(|options| options.with_window_bits(window))
            .expect("a quality from 0 to 5 and a window from 10 to 24 bits")
    })
}

pub(super) struct BurliEncode(burli::Compressor);

impl Encode for BurliEncode {
    const NAME: &'static str = "burli";

    fn new(quality: u8, window: u8) -> Option<Self> {
        burli_options(quality, window).map(|options| Self(burli::Compressor::with_options(options)))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        self.0
            .compress_into_slice(input, out)
            .expect("the output holds the bound")
    }
}

pub(super) struct BurliEncodeCold(burli::Options);

impl Encode for BurliEncodeCold {
    const NAME: &'static str = "burli-cold";

    fn new(quality: u8, window: u8) -> Option<Self> {
        burli_options(quality, window).map(Self)
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        let mut compressor = burli::Compressor::with_options(self.0.clone());
        compressor
            .compress_into_slice(input, out)
            .expect("the output holds the bound")
    }
}

/// Gives each write of the burli stream encoder to the drain.
struct Drain<'d>(&'d mut dyn FnMut(&[u8]));

impl io::Write for Drain<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (self.0)(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// burli's stream encoder writes to an `io::Write`, not to a caller buffer, and it ends with its stream.
pub(super) struct BurliSession(burli::Options);

impl Session for BurliSession {
    const NAME: &'static str = "burli";

    fn new(quality: u8, window: u8) -> Option<Self> {
        burli_options(quality, window).map(Self)
    }

    fn run(&mut self, input: &[u8], _: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        let mut encoder =
            burli::StreamEncoder::with_options(Drain(drain), self.0.clone()).expect("the options are valid");
        for (piece, _) in pieces(input) {
            encoder.write_all(piece).expect("the input encodes");
        }
        encoder.finish().expect("the stream ends");
    }
}

pub(super) struct BurliDecode(burli::Decompressor);

impl Decode for BurliDecode {
    const NAME: &'static str = "burli";

    fn new() -> Self {
        Self(burli::Decompressor::new())
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        self.0.decompress_into_slice(stream, out).expect("the stream decodes")
    }
}

pub(super) struct BurliDecodeCold;

impl Decode for BurliDecodeCold {
    const NAME: &'static str = "burli-cold";

    fn new() -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        burli::decompress_into_slice(stream, out).expect("the stream decodes")
    }
}

/// burli's push decoder has no reset, so each stream takes a new decoder.
pub(super) struct BurliPush;

impl Session for BurliPush {
    const NAME: &'static str = "burli";

    fn new(_: u8, _: u8) -> Option<Self> {
        Some(Self)
    }

    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        use burli::DecodeStatus::{Finished, NeedsInput};
        let mut decoder = burli::PushDecoder::new();
        let mut status = NeedsInput;
        for (mut piece, _) in pieces(input) {
            while status != Finished && !(piece.is_empty() && status == NeedsInput) {
                let progress = decoder.decompress(piece, buffer).expect("the stream decodes");
                piece = &piece[progress.consumed..];
                drain(&buffer[..progress.written]);
                status = progress.status;
            }
        }
        assert_eq!(status, Finished, "the stream ends at its last byte");
    }
}

/// Google's encoder through `BrotliEncoderCompress`, which sets up its state in each call.
pub(super) struct GoogleEncode(brotlic::Quality, brotlic::WindowSize);

impl Encode for GoogleEncode {
    const NAME: &'static str = "google";

    fn new(quality: u8, window: u8) -> Option<Self> {
        Some(Self(
            brotlic::Quality::new(quality).expect("a quality from 0 to 11"),
            brotlic::WindowSize::new(window).expect("a window from 10 to 24 bits"),
        ))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        brotlic::compress(input, out, self.0, self.1, CompressionMode::Generic).expect("the output holds the bound")
    }
}

impl Session for GoogleEncode {
    const NAME: &'static str = "google";

    fn new(quality: u8, window: u8) -> Option<Self> {
        <Self as Encode>::new(quality, window)
    }

    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        let mut encoder = BrotliEncoderOptions::new()
            .quality(self.0)
            .window_size(self.1)
            .build()
            .expect("the options are valid");
        for (mut piece, _) in pieces(input) {
            while !piece.is_empty() || encoder.has_output() {
                let result = encoder
                    .compress(piece, buffer, BrotliOperation::Process)
                    .expect("the input encodes");
                piece = &piece[result.bytes_read..];
                drain(&buffer[..result.bytes_written]);
            }
        }
        while !encoder.is_finished() {
            let result = encoder
                .compress(&[], buffer, BrotliOperation::Finish)
                .expect("the stream ends");
            drain(&buffer[..result.bytes_written]);
        }
    }
}

/// Google's decoder through `BrotliDecoderDecompress`, which sets up its state in each call.
pub(super) struct GoogleDecode;

impl Decode for GoogleDecode {
    const NAME: &'static str = "google";

    fn new() -> Self {
        Self
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        brotlic::decompress(stream, out).expect("the stream decodes")
    }
}

/// Google's decoder state decodes one stream, so each stream takes a new state.
impl Session for GoogleDecode {
    const NAME: &'static str = "google";

    fn new(_: u8, _: u8) -> Option<Self> {
        Some(Self)
    }

    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        use DecoderInfo::{Finished, NeedsMoreInput};
        let mut decoder = BrotliDecoder::new();
        let mut info = NeedsMoreInput;
        for (mut piece, _) in pieces(input) {
            while info != Finished && !(piece.is_empty() && info == NeedsMoreInput) {
                let result = decoder.decompress(piece, buffer).expect("the stream decodes");
                piece = &piece[result.bytes_read..];
                drain(&buffer[..result.bytes_written]);
                info = result.info;
            }
        }
        assert_eq!(info, Finished, "the stream ends at its last byte");
    }
}

/// rscodec in one call: `decode_at`, whose output is the history, with an arena that the adapter keeps.
pub(super) struct RscodecDecode(rscodec::brotli::Decoder<Aligned<u32>, [u8; 0]>);

impl Decode for RscodecDecode {
    const NAME: &'static str = "rscodec";

    fn new() -> Self {
        let tables = Aligned::zeroed(rscodec::brotli::TABLES_MAX);
        Self(rscodec::brotli::Decoder::new(tables, []))
    }

    fn decode(&mut self, stream: &[u8], out: &mut [u8]) -> usize {
        self.0.reset();
        let progress = self
            .0
            .decode_at(stream, out, 0, usize::MAX)
            .expect("the stream decodes");
        assert_eq!(
            progress.status,
            rscodec::stream::Status::Done,
            "the output holds the stream"
        );
        progress.written
    }
}

/// rscodec in a session: `decode` with a window of the largest size, which the adapter keeps.
pub(super) struct RscodecSession(rscodec::brotli::Decoder<Aligned<u32>, Aligned>);

impl Session for RscodecSession {
    const NAME: &'static str = "rscodec";

    fn new(_: u8, _: u8) -> Option<Self> {
        let tables = Aligned::zeroed(rscodec::brotli::TABLES_MAX);
        let window = Aligned::zeroed(rscodec::brotli::WINDOW_MAX);
        Some(Self(rscodec::brotli::Decoder::new(tables, window)))
    }

    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        use rscodec::stream::Status;
        self.0.reset();
        let mut status = Status::Input;
        for (mut piece, _) in pieces(input) {
            while status != Status::Done && !(piece.is_empty() && status == Status::Input) {
                let progress = self.0.decode(piece, buffer, usize::MAX).expect("the stream decodes");
                piece = &piece[progress.read..];
                drain(&buffer[..progress.written]);
                status = progress.status;
            }
        }
        assert_eq!(status, Status::Done, "the stream ends at its last byte");
    }
}

fn rscodec_quality(quality: u8) -> Option<rscodec::brotli::Quality> {
    match quality {
        4 => Some(rscodec::brotli::Quality::Q4),
        5 => Some(rscodec::brotli::Quality::Q5),
        6 => Some(rscodec::brotli::Quality::Q6),
        _ => None,
    }
}

type RscodecEncoder = rscodec::brotli::Encoder<Aligned<u32>, Aligned>;

/// rscodec's encoder, which keeps its lent buffers between streams, as a server does.
pub(super) struct RscodecEncode(RscodecEncoder);

impl Encode for RscodecEncode {
    const NAME: &'static str = "rscodec";

    fn new(quality: u8, window: u8) -> Option<Self> {
        let quality = rscodec_quality(quality)?;
        let window = u32::from(window);
        let words = Aligned::zeroed(RscodecEncoder::words(quality));
        let bytes = Aligned::zeroed(RscodecEncoder::bytes(quality, window));
        Some(Self(
            RscodecEncoder::new(quality, window, words, bytes).expect("buffers of the sizes that the encoder gives"),
        ))
    }

    fn encode(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        self.0.reset();
        let progress = self.0.encode(input, out, rscodec::brotli::Flush::Finish);
        assert_eq!(
            progress.status,
            rscodec::stream::Status::Done,
            "the output holds the stream"
        );
        progress.written
    }
}

impl Session for RscodecEncode {
    const NAME: &'static str = "rscodec";

    fn new(quality: u8, window: u8) -> Option<Self> {
        <Self as Encode>::new(quality, window)
    }

    fn run(&mut self, input: &[u8], buffer: &mut [u8], drain: &mut dyn FnMut(&[u8])) {
        use rscodec::{brotli::Flush, stream::Status};
        self.0.reset();
        for (mut piece, _) in pieces(input) {
            while !piece.is_empty() {
                let progress = self.0.encode(piece, buffer, Flush::None);
                piece = &piece[progress.read..];
                drain(&buffer[..progress.written]);
            }
        }
        loop {
            let progress = self.0.encode(&[], buffer, Flush::Finish);
            drain(&buffer[..progress.written]);
            if progress.status == Status::Done {
                return;
            }
        }
    }
}
