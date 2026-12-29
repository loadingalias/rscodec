//! Contracts of the bzip2 decoder. bzip2 1.0.8 writes the streams, and decodes each file independently.

#[cfg(not(target_family = "wasm"))]
#[path = "../examples/bzip2_threads/pool.rs"]
mod pool;

use rscodec::{
    bzip2::{Decoder, ErrorKind, Job, Limits, Scan, WORKSPACE_WORDS_MAX, Worker, workspace_words},
    stream::Status,
};

const LIMITS: Limits = Limits {
    input_bytes: u64::MAX,
    output_bytes: u64::MAX,
};

/// The cause of a refusal, and its offset.
type Refusal = (ErrorKind, u64);
type End = Result<(), Refusal>;
/// A number, and the count of its bits.
type Field = (u64, usize);

/// The 48 bits before a block, and at the end of a stream.
const BLOCK: Field = (0x3141_5926_5359, 48);
const END: Field = (0x1772_4538_5090, 48);

/// A decoder and a worker with old data in their memory.
fn decoder() -> (Decoder<Vec<u32>>, Worker<Vec<u32>>) {
    let memory = vec![0xdead_beef; WORKSPACE_WORDS_MAX];
    (Decoder::new(memory.clone(), LIMITS), Worker::new(memory))
}

/// Gives a decoder the rest of a file in pieces, and appends the provisional bytes.
fn feed<W: AsMut<[u32]>>(
    decoder: &mut Decoder<W>,
    file: &[u8],
    source: usize,
    buffer: &mut [u8],
    bytes: &mut Vec<u8>,
) -> End {
    loop {
        let read = usize::try_from(decoder.position()).unwrap();
        let rest = file.get(read..).unwrap_or_default();
        let piece = &rest[..rest.len().min(source)];
        let progress = match decoder.decode(piece, buffer, usize::MAX) {
            Ok(progress) => progress,
            Err(error) => {
                bytes.extend_from_slice(&buffer[..error.written]);
                return Err((error.kind, error.offset));
            }
        };
        bytes.extend_from_slice(&buffer[..progress.written]);
        if progress.status == Status::Output {
            assert_eq!(
                progress.written,
                buffer.len(),
                "an output request fills the destination"
            );
        } else {
            assert_eq!(progress.read, piece.len(), "an input request takes the whole piece");
            if piece.len() == rest.len() {
                return Ok(());
            }
        }
    }
}

/// Decodes a file in pieces. Gives the provisional bytes and the end.
fn pieces<W: AsMut<[u32]>>(decoder: &mut Decoder<W>, file: &[u8], source: usize, destination: usize) -> (Vec<u8>, End) {
    let mut bytes = Vec::new();
    let end = feed(decoder, file, source, &mut vec![0; destination], &mut bytes);
    let finish = |()| decoder.finish().map_err(|error| (error.kind, error.offset));
    (bytes, end.and_then(finish))
}

/// Decodes a file with a job for each start. Gives also the count of the jobs that the decoder did not take.
fn stages<W: AsMut<[u32]>>(
    decoder: &mut Decoder<Vec<u32>>,
    worker: &mut Worker<W>,
    file: &[u8],
    room: usize,
) -> (Vec<u8>, End, usize) {
    let (mut scan, mut rest, mut job) = (Scan::new(), file, Job::new(vec![0; room]));
    let (mut bytes, mut end, mut missed) = (Vec::new(), Ok(()), 0);
    while end.is_ok()
        && let Some(start) = scan.next(&mut rest)
    {
        let at = usize::try_from(start.offset()).unwrap();
        job.decode(worker, start, &file[at..]);
        end = feed(decoder, &file[..=at], file.len(), &mut [0; 999], &mut bytes);
        match decoder.take(&mut job) {
            Some(block) => bytes.extend_from_slice(block),
            None => missed += 1,
        }
    }
    let (last, end) = match end {
        Ok(()) => pieces(decoder, file, file.len(), 1 << 20),
        Err(end) => (Vec::new(), Err(end)),
    };
    bytes.extend_from_slice(&last);
    (bytes, end, missed)
}

/// Decodes a file in one call, in pieces, and with jobs, after any file before it. Each way gives the same bytes and the
/// same end. bzip2 1.0.8 gives the same bytes, or also refuses the file.
fn decode(
    (decoder, worker): &mut (Decoder<Vec<u32>>, Worker<Vec<u32>>),
    file: &[u8],
    splits: &[(usize, usize)],
) -> (Vec<u8>, End) {
    decoder.reset();
    let (bytes, end) = pieces(decoder, file, file.len(), 1 << 20);
    for &(source, destination) in splits {
        decoder.reset();
        let (other, other_end) = pieces(decoder, file, source, destination);
        assert_eq!(other_end, end, "pieces={source},{destination}");
        assert!(other == bytes, "pieces={source},{destination}");
    }
    for room in [1 << 20, bytes.len() * 2 / 3] {
        decoder.reset();
        let (other, other_end, missed) = stages(decoder, worker, file, room);
        assert_eq!(other_end, end, "room={room}");
        assert!(other == bytes, "room={room}");
        assert!(
            missed == 0 || end.is_err() || room < 1 << 20,
            "a job has room for each block"
        );
    }
    #[cfg(not(target_family = "wasm"))]
    assert!(
        reference(file).as_ref() == end.is_ok().then_some(&bytes),
        "bzip2 1.0.8 does not agree: {end:?}"
    );
    (bytes, end)
}

/// The bytes that bzip2 1.0.8 gives for the streams of a file, or `None` if it refuses the file.
#[cfg(not(target_family = "wasm"))]
fn reference(file: &[u8]) -> Option<Vec<u8>> {
    let (mut bytes, mut rest) = (Vec::new(), file);
    loop {
        let (mut stream, mut read) = (bzip2::Decompress::new(false), 0);
        loop {
            bytes.reserve(1 << 20);
            let before = (read, bytes.len());
            let status = stream.decompress_vec(&rest[read..], &mut bytes).ok()?;
            read = usize::try_from(stream.total_in()).unwrap();
            if status == bzip2::Status::StreamEnd {
                break;
            }
            if (read, bytes.len()) == before {
                return None;
            }
        }
        rest = &rest[read..];
        if rest.is_empty() {
            return Some(bytes);
        }
    }
}

/// The bytes as one stream of bzip2 1.0.8.
#[cfg(not(target_family = "wasm"))]
fn encode(bytes: &[u8], level: u32) -> Vec<u8> {
    let mut file = Vec::with_capacity(bytes.len() + bytes.len() / 100 + 700);
    let status = bzip2::Compress::new(bzip2::Compression::new(level), 0)
        .compress_vec(bytes, &mut file, bzip2::Action::Finish)
        .unwrap();
    assert_eq!(status, bzip2::Status::StreamEnd);
    file
}

/// The bits of a number, from the top.
fn bits((value, count): Field) -> Vec<bool> {
    (0..count).rev().map(|at| value >> at & 1 != 0).collect()
}

#[cfg(not(target_family = "wasm"))]
fn unpack(file: &[u8]) -> Vec<bool> {
    file.iter().flat_map(|&byte| bits((byte.into(), 8))).collect()
}

/// The bytes of the bits, with zeros after the last one.
fn pack(bits: &[bool]) -> Vec<u8> {
    let byte = |bits: &[bool]| (0..8).fold(0, |byte, at| byte << 1 | u8::from(bits.get(at) == Some(&true)));
    bits.chunks(8).map(byte).collect()
}

/// The first bit of each place with a magic.
#[cfg(not(target_family = "wasm"))]
fn places(file: &[bool], magic: Field) -> Vec<usize> {
    let magic = bits(magic);
    (0..file.len()).filter(|&at| file[at..].starts_with(&magic)).collect()
}

/// Numbers below a limit, from a linear congruential generator.
#[cfg(not(target_family = "wasm"))]
fn random() -> impl FnMut(usize) -> usize {
    let mut state = 1_u64;
    move |limit| {
        state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        usize::try_from(state >> 33).unwrap() % limit
    }
}

/// Bytes with up to `values` values, copies of up to `copy` earlier bytes, and runs of up to `run` equal bytes.
#[cfg(not(target_family = "wasm"))]
fn text(random: &mut impl FnMut(usize) -> usize, len: usize, [values, copy, run]: [usize; 3]) -> Vec<u8> {
    let mut text = vec![b'a'];
    while text.len() < len {
        let byte = random(values).to_le_bytes()[0].wrapping_mul(37);
        match random(4) {
            0 if copy > 0 => {
                let from = random(text.len());
                text.extend_from_within(from..text.len().min(from + 1 + random(copy)));
            }
            1 => text.extend(core::iter::repeat_n(byte, 1 + random(run))),
            _ => text.push(byte),
        }
    }
    text.truncate(len);
    text
}

#[test]
fn each_file_of_the_bzip2_suite_gives_its_output_or_refuses() {
    /// The first eight bytes of the SHA-256 of each output, or the refusal. Each output has the MD5 of the suite.
    const FILES: [(&str, Result<u64, Refusal>); 45] = [
        ("commons-compress/COMPRESS-131.bz2", Ok(0xe7b2_e987_6fb3_1d17)),
        ("commons-compress/bla.tar.bz2", Ok(0x8e08_1a96_1b6a_97f6)),
        ("commons-compress/bla.txt.bz2", Ok(0xdfbf_546f_d25e_b26a)),
        ("commons-compress/bla.xml.bz2", Ok(0x506c_377a_e611_6a19)),
        ("commons-compress/multiple.bz2", Ok(0xfb8e_20fc_2e4c_3f24)),
        ("dotnetzip/dancing-color.ps.bz2", Ok(0xaa69_deb2_5809_fa6c)),
        ("dotnetzip/sample1.bz2", Ok(0xaf42_3164_ec87_f495)),
        ("dotnetzip/sample2.bz2", Ok(0x316a_d671_3f2c_0541)),
        ("go/compress/Isaac.Newton-Opticks.txt.bz2", Ok(0xd4a9_ac22_462b_35e7)),
        ("go/compress/e.txt.bz2", Ok(0xb2fd_ec07_c4f4_9554)),
        ("go/compress/fail-issue5747.bz2.bad", Err((ErrorKind::BlockSize, 4))),
        ("go/compress/pass-random1.bz2", Ok(0x2eea_0619_95fd_69c0)),
        ("go/compress/pass-random2.bz2", Ok(0xf9d7_1ac9_4235_087c)),
        ("go/compress/pass-sawtooth.bz2", Ok(0xfbba_b289_f7f9_4b25)),
        ("go/compress/random.data.bz2", Ok(0xa832_3648_76d5_f66b)),
        ("go/crypto/SigVer.rsp.bz2", Ok(0xf4ec_69d8_45ef_78f9)),
        ("go/crypto/pss-vect.txt.bz2", Ok(0x443a_29b5_1800_da03)),
        ("go/regexp/re2-exhaustive.txt.bz2", Ok(0x3895_7f9c_0696_1d7f)),
        ("lbzip2/32767.bz2", Ok(0x13b8_96d5_51a1_0040)),
        ("lbzip2/ch255.bz2", Ok(0xd84f_dd58_1740_50cd)),
        ("lbzip2/codelen20.bz2", Ok(0x559a_ead0_8264_d579)),
        ("lbzip2/concat.bz2", Ok(0x13b8_96d5_51a1_0040)),
        ("lbzip2/crc1.bz2.bad", Err((ErrorKind::StreamCheck, 34))),
        ("lbzip2/crc2.bz2.bad", Err((ErrorKind::BlockCheck, 4))),
        ("lbzip2/cve.bz2.bad", Err((ErrorKind::BlockSize, 4))),
        ("lbzip2/cve2.bz2.bad", Err((ErrorKind::BlockSize, 4))),
        ("lbzip2/empty.bz2", Ok(0xe3b0_c442_98fc_1c14)),
        ("lbzip2/fib.bz2", Ok(0x63b1_1f0d_8845_f0b4)),
        ("lbzip2/gap.bz2", Err((ErrorKind::TrailingData, 45))),
        ("lbzip2/idx899999.bz2", Ok(0x87d6_15e5_c953_49d2)),
        ("lbzip2/incomp-1.bz2", Ok(0xd4b8_2b66_ec39_2076)),
        ("lbzip2/incomp-2.bz2", Ok(0xd4b8_2b66_ec39_2076)),
        ("lbzip2/overrun.bz2.bad", Err((ErrorKind::BlockSize, 4))),
        ("lbzip2/overrun2.bz2.bad", Err((ErrorKind::BlockSize, 27))),
        ("lbzip2/rand.bz2", Ok(0x13b8_96d5_51a1_0040)),
        ("lbzip2/repet.bz2", Ok(0x07a0_008c_d2bf_bf5f)),
        ("lbzip2/trash.bz2", Err((ErrorKind::TrailingData, 45))),
        ("lbzip2/void.bz2.bad", Err((ErrorKind::Truncated, 0))),
        ("pyflate/45MB-00.bz2", Ok(0x93d7_975b_14ff_5239)),
        ("pyflate/45MB-fb.bz2", Ok(0x660e_5f2b_4534_71c0)),
        ("pyflate/510B.bz2", Ok(0x927c_8049_2dc8_ccb7)),
        ("pyflate/765B.bz2", Ok(0x33be_7fb5_d170_6975)),
        ("pyflate/aaa.bz2", Ok(0xcc80_35f5_a037_0af1)),
        ("pyflate/empty.bz2", Ok(0xe3b0_c442_98fc_1c14)),
        ("pyflate/hello-world.bz2", Ok(0xa948_904f_2f0f_479b)),
    ];
    let mut decoder = decoder();
    for (name, expected) in FILES {
        let file = std::fs::read(format!("tests/data/fetched/bzip2-tests/{name}")).expect("run tests/data/fetch.sh");
        let (bytes, end) = decode(&mut decoder, &file, &[(61, 70_001), (1, 4096)]);
        let digest = u64::from_be_bytes(*rscrypto::Sha256::digest(&bytes).first_chunk().unwrap());
        assert_eq!(end.map(|()| digest), expected, "{name}");
        #[cfg(not(target_family = "wasm"))]
        check_threads(&file, &bytes, end);
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn each_text_comes_back_in_any_pieces() {
    let (mut decoder, mut random, mut other) = (decoder(), random(), random());
    let mut check = |text: &[u8], level: u32| {
        let splits = [
            (1 + random(5000), 1 + random(70_000)),
            (1 + random(90), 1 + random(900)),
        ];
        let (bytes, end) = decode(&mut decoder, &encode(text, level), &splits);
        assert_eq!(end, Ok(()));
        assert!(bytes == text, "{} bytes at level {level}", text.len());
    };
    for values in [1, 2, 5, 16, 33, 64, 256] {
        for copy in [0, 30, 5000] {
            for run in [1, 9, 600] {
                for len in [0, 1, 4, 5, 255, 256, 2047, 2048, 2049, 4096, 30_000] {
                    check(&text(&mut other, len, [values, copy, run]), 1);
                }
            }
            check(&text(&mut other, 900_000, [values, copy, 9]), 9);
        }
    }
    // A text that repeats a part of it has a transform with a cycle for each repeat. A last byte that differs gives one
    // cycle.
    for period in [1, 2, 3, 7, 250, 1000, 4096, 20_000] {
        let part = text(&mut other, period, [60, 0, 2]);
        for count in [2, 3, 4, 97_000 / period] {
            let mut text = part.repeat(count);
            check(&text, 1);
            *text.last_mut().unwrap() ^= 1;
            check(&text, 1);
        }
    }
    // Most last bytes of these texts are in the equal part of a record, so the walk starts in a long run of the transform.
    let part = text(&mut other, 200, [60, 0, 2]);
    let mut text: Vec<u8> = (0..75)
        .flat_map(|_| [&part[..], &text(&mut other, 3, [256, 0, 1])].concat())
        .collect();
    for _ in 0..12 {
        text.rotate_left(11);
        check(&text, 1);
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn each_level_decodes_in_the_memory_of_its_header_and_refuses_one_word_less() {
    let mut random = random();
    for level in 1..=9 {
        // Two blocks, and the first one is full.
        let text = text(&mut random, 100_000 * level + 5000, [256, 20, 1]);
        let file = encode(&text, u32::try_from(level).unwrap());
        assert_eq!(workspace_words(&file[..3]), Ok(None));
        let words = workspace_words(&file).unwrap().expect("the header is complete");
        let mut decoder = Decoder::new(vec![u32::MAX; words], LIMITS);
        let (bytes, end) = pieces(&mut decoder, &file, 4099, 70_001);
        assert_eq!((bytes == text, end), (true, Ok(())), "level {level}");
        // A job for a block that does not fit stays empty.
        for (words, expected) in [(words, 0), (words - 1, if level == 1 { 2 } else { 1 })] {
            decoder.reset();
            let (bytes, end, missed) = stages(&mut decoder, &mut Worker::new(vec![u32::MAX; words]), &file, 1 << 20);
            assert_eq!((bytes == text, end, missed), (true, Ok(()), expected), "level {level}");
        }
        let error = Decoder::new(vec![0; words - 1], LIMITS)
            .decode(&file, &mut [0; 9], usize::MAX)
            .expect_err("a word less");
        assert_eq!(
            (error.kind, error.offset, error.written),
            (ErrorKind::Workspace { required_words: words }, 0, 0)
        );
    }
    assert_eq!(workspace_words(b"BZh9"), Ok(Some(WORKSPACE_WORDS_MAX)));
    assert_eq!(workspace_words(b"BZh0"), Err(ErrorKind::Header));
}

/// Memory that moves by a word before each use, as an array in a decoder that moves does.
#[cfg(not(target_family = "wasm"))]
struct Moving {
    words: Vec<u32>,
    at: usize,
}

#[cfg(not(target_family = "wasm"))]
impl AsMut<[u32]> for Moving {
    fn as_mut(&mut self) -> &mut [u32] {
        let (from, len) = (self.at, self.words.len() - 32);
        self.at = (from + 1) % 32;
        self.words.copy_within(from..from + len, self.at);
        &mut self.words[self.at..][..len]
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn the_memory_can_move_between_two_calls() {
    let text = text(&mut random(), 60_000, [40, 30, 9]);
    let file = encode(&text, 1);
    let words = workspace_words(&file).unwrap().unwrap() + 32;
    let mut decoder = Decoder::new(
        Moving {
            words: vec![0; words],
            at: 0,
        },
        LIMITS,
    );
    assert!(pieces(&mut decoder, &file, 211, 701) == (text, Ok(())));
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn two_exchanged_blocks_fail_the_check_of_the_stream() {
    let text = text(&mut random(), 250_000, [90, 20, 1]);
    let file = unpack(&encode(&text, 1));
    let [first, second, third] = places(&file, BLOCK)[..] else {
        panic!("three blocks")
    };
    let [end] = places(&file, END)[..] else {
        panic!("one end")
    };
    let blocks = [
        &file[..first],
        &file[second..third],
        &file[first..second],
        &file[third..],
    ];
    let (bytes, result) = decode(&mut decoder(), &pack(&blocks.concat()), &[(977, 4096)]);
    assert_eq!(result, Err((ErrorKind::StreamCheck, (end / 8) as u64)));
    assert_eq!(bytes.len(), text.len(), "the check of each block passes");
}

/// Puts the checksum of its text into the bits of a file with one block.
#[cfg(not(target_family = "wasm"))]
fn seal(mut file: Vec<bool>) -> Vec<u8> {
    use rscrypto::checksum::{Checksum, Crc32Bzip2};

    let (bytes, end) = pieces(&mut decoder().0, &pack(&file), 1 << 20, 1 << 20);
    assert_eq!(end, Err((ErrorKind::BlockCheck, 4)), "the file has another checksum");
    let check = bits((Crc32Bzip2::checksum(&bytes).into(), 32));
    let end = places(&file, END)[0] + END.1;
    file[80..112].copy_from_slice(&check);
    file[end..end + 32].copy_from_slice(&check);
    pack(&file)
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_randomized_block_gives_the_text_of_bzip2() {
    // The table of the format has 512 distances with a sum of 261,120 bytes, and then starts again.
    let mut file = unpack(&encode(&text(&mut random(), 600_000, [90, 20, 9]), 9));
    file[112] = true;
    assert_eq!(decode(&mut decoder(), &seal(file), &[(977, 4096)]).1, Ok(()));
}

/// The bits of a file with one block: the fields of its byte values, the lengths of each code, and its codes.
#[cfg(not(target_family = "wasm"))]
fn one_block(values: &[Field], lengths: &[Field], codes: &[Field]) -> Vec<bool> {
    let selectors = codes.len().div_ceil(50);
    let fields = [
        &[(0x425a_6839, 32), BLOCK, (0, 32), (0, 25)],
        values,
        &[(2, 3), (selectors as u64, 15)],
        &vec![(0, 1); selectors],
        lengths,
        lengths,
        codes,
        &[END, (0, 32)],
    ];
    fields.concat().into_iter().flat_map(bits).collect()
}

/// A file with one block, which has a second complete block in its codes. Each code has eight bits.
#[cfg(not(target_family = "wasm"))]
fn nested() -> Vec<u8> {
    let inner = unpack(&encode(&text(&mut random(), 700, [20, 9, 3]), 1));
    let inner = &inner[32..places(&inner, END)[0]];
    let codes = (0..8)
        .map(|before| pack(&[&vec![false; before][..], inner].concat()))
        .find(|codes| !codes.contains(&0xff))
        .expect("eight ones end the outer block");
    let codes: Vec<Field> = codes.iter().chain(&[0xff]).map(|&code| (code.into(), 8)).collect();
    // 254 byte values, so 256 codes.
    let values = [vec![(0xffff, 16); 16], vec![(0xfffc, 16)]].concat();
    seal(one_block(
        &values,
        &[(8, 5), (0, 64), (0, 64), (0, 64), (0, 64)],
        &codes,
    ))
}

/// A file with a block of 2.2 MB, which bzip2 never writes: almost each code has 20 bits.
#[cfg(not(target_family = "wasm"))]
fn long() -> Vec<u8> {
    // The byte values `a` and `b`. The codes have 1, 2, 20, and 20 bits.
    let lengths = [(0b1_0100, 9), (0xa_aaaa_aaaa, 36), (0, 2)];
    let codes = [vec![(0xc_0000, 20); 899_000], vec![(0xc_0001, 20)]].concat();
    seal(one_block(&FILE[GROUPS..TABLES], &lengths, &codes))
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_block_inside_a_block_is_not_a_block_of_the_file() {
    let (good, nested, (mut decoder, mut worker)) = (good(), nested(), decoder());
    let file = [&good, &nested, &good[..]].concat();
    let (bytes, end, missed) = stages(&mut decoder, &mut worker, &file, 1 << 20);
    assert_eq!((reference(&file) == Some(bytes), end, missed), (true, Ok(()), 1));
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn the_scan_finds_each_start_in_any_pieces() {
    // The starts are at each bit of a byte. Between them are other bits, with parts of a start.
    let (mut random, mut file) = (random(), Vec::new());
    for _ in 0..40 {
        file.extend((0..random(900)).map(|_| random(2) != 0));
        file.extend(&bits(BLOCK)[..random(48)]);
        file.extend(bits(BLOCK));
    }
    let starts = places(&file, BLOCK);
    let file = pack(&file);
    for source in 1..200 {
        let (mut scan, mut found) = (Scan::new(), Vec::new());
        for mut piece in file.chunks(source) {
            found.extend(core::iter::from_fn(|| scan.next(&mut piece)).map(|start| start.offset()));
        }
        assert!(
            found.into_iter().eq(starts.iter().map(|&bit| bit as u64 / 8)),
            "pieces={source}"
        );
    }
}

/// Decodes a file with the pool of the example `bzip2_threads`, and compares the bytes and the end.
#[cfg(not(target_family = "wasm"))]
fn check_threads(file: &[u8], bytes: &[u8], end: End) {
    for threads in [1, 2, 4, 8, 16] {
        let mut other = Vec::new();
        let other_end = pool::decode(file, &mut other, threads, LIMITS).map_err(|error| {
            let error: rscodec::bzip2::Error = error.downcast().expect("only the decoder refuses");
            (error.kind, error.offset)
        });
        assert_eq!(other_end, end, "{threads} threads");
        assert!(other == bytes, "{threads} threads");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn threads_give_the_bytes_and_the_end_of_one_call_also_after_a_failure_in_any_block() {
    let mut random = random();
    let file = [
        // Five blocks, a block with another one inside, one that is longer than a part, and one that expands to 3 MB.
        encode(&text(&mut random, 450_000, [90, 20, 9]), 1),
        nested(),
        long(),
        encode(&text(&mut random, 3_000_000, [256, 0, 600]), 9),
    ]
    .concat();
    let mut decoder = decoder().0;
    let mut check = |file: &[u8]| {
        decoder.reset();
        let (bytes, end) = pieces(&mut decoder, file, file.len(), 1 << 20);
        check_threads(file, &bytes, end);
        end
    };
    assert_eq!(check(&file), Ok(()));
    let (mut scan, mut rest) = (Scan::new(), &file[..]);
    while let Some(start) = scan.next(&mut rest) {
        let mut file = file.clone();
        file[usize::try_from(start.offset()).unwrap() + 90] ^= 1;
        assert!(check(&file).is_err());
    }
}

/// The numbers of the fields of [`FILE`] that a case replaces.
const HEADER: usize = 0;
const LEVEL: usize = 1;
const MAGIC: usize = 2;
const CHECK: usize = 3;
const START: usize = 5;
const GROUPS: usize = 6;
const VALUES: usize = 7;
const TABLES: usize = 8;
const SELECTORS: usize = 9;
const SELECTOR: usize = 10;
const LENGTHS: usize = 11;
const SYMBOLS: usize = 13;
const LAST: usize = 14;
const TOTAL: usize = 15;

/// The fields of a file with the text `aab`: values, and counts of bits.
const FILE: [Field; 16] = [
    (0x0042_5a68, 24),
    (0x31, 8),
    BLOCK,
    (0x12a6_f917, 32),
    // The block is not randomized. Its text starts at row 0.
    (0, 1),
    (0, 24),
    // The byte values `a` and `b`, in group 6.
    (0x0200, 16),
    (0x6000, 16),
    // Two tables. The one selector names the first one.
    (2, 3),
    (1, 15),
    (0, 1),
    // Each code has two bits: a run of one or two, the other byte value, and the end of the block.
    (2 << 4, 9),
    (2 << 4, 9),
    (0b10_10_00_11, 8),
    END,
    (0x12a6_f917, 32),
];

/// The file with other values in one field. The next bytes start at a whole byte.
fn with(field: usize, values: &[Field]) -> Vec<u8> {
    let (before, after) = (&FILE[..field], &FILE[field + 1..]);
    pack(
        &[before, values, after]
            .concat()
            .into_iter()
            .flat_map(bits)
            .collect::<Vec<bool>>(),
    )
}

fn good() -> Vec<u8> {
    with(TOTAL, &[FILE[TOTAL]])
}

/// Pieces that put a boundary at each byte of a file.
fn each_split(file: &[u8]) -> Vec<(usize, usize)> {
    (1..=file.len()).map(|source| (source, 1 + source % 3)).collect()
}

#[test]
fn each_broken_rule_gives_its_kind_and_its_offset_at_each_split() {
    // The first bytes of the block, and of the end of the stream.
    let (block, last) = (4, 26);
    let (good, mut decoder) = (good(), decoder());
    assert_eq!(
        decode(&mut decoder, &good, &each_split(&good)),
        (b"aab".to_vec(), Ok(()))
    );
    // The byte with the last bit of a block gives its text.
    decoder.0.reset();
    let progress = decoder.0.decode(&good[..=last], &mut [0; 9], usize::MAX).unwrap();
    assert_eq!((progress.read, progress.written), (last + 1, 3));

    let literals = [(0xaaaa_aaaa_aaaa_aaaa, 64), (0xaa_aaaa_aaaa, 38), (0b11, 2)];
    let cases: [(usize, &[Field], ErrorKind, usize); 29] = [
        (HEADER, &[(0x0042_5a67, 24)], ErrorKind::Header, 0),
        (LEVEL, &[(0x30, 8)], ErrorKind::Header, 0),
        (LEVEL, &[(0x3a, 8)], ErrorKind::Header, 0),
        (MAGIC, &[(BLOCK.0 ^ 1, 48)], ErrorKind::Magic, block),
        (CHECK, &[(FILE[CHECK].0 ^ 1, 32)], ErrorKind::BlockCheck, block),
        (START, &[(3, 24)], ErrorKind::Start, block),
        (START, &[(1 << 23, 24)], ErrorKind::Start, block),
        (GROUPS, &[(0, 16)], ErrorKind::Tables, block),
        (VALUES, &[(0, 16)], ErrorKind::Tables, block),
        (TABLES, &[(0, 3)], ErrorKind::Tables, block),
        (TABLES, &[(1, 3)], ErrorKind::Tables, block),
        (TABLES, &[(7, 3)], ErrorKind::Tables, block),
        (SELECTORS, &[(0, 15)], ErrorKind::Selector, block),
        (SELECTOR, &[(0b110, 3)], ErrorKind::Selector, block),
        // A length starts at 0 or 21, or a step gives it.
        (LENGTHS, &[(0, 9)], ErrorKind::CodeLength, block),
        (LENGTHS, &[(21 << 4, 9)], ErrorKind::CodeLength, block),
        (LENGTHS, &[(1, 5), (0b110, 3)], ErrorKind::CodeLength, block),
        (LENGTHS, &[(20, 5), (0b100, 3)], ErrorKind::CodeLength, block),
        // Four codes of three bits: no code starts with a one. Then a code of 20 ones.
        (LENGTHS, &[(3 << 4, 9)], ErrorKind::Code, block),
        // A second selector is necessary after 50 symbols.
        (SYMBOLS, &literals, ErrorKind::Code, block),
        // An empty block. A block of 131,071 bytes at level 1, and one with more digits than a count has.
        (SYMBOLS, &[(0b11, 2)], ErrorKind::Start, block),
        (SYMBOLS, &[(0b11, 36)], ErrorKind::BlockSize, block),
        (SYMBOLS, &[(0b11, 64)], ErrorKind::BlockSize, block),
        // `aaaa` without the count of the bytes after them.
        (SYMBOLS, &[(0b01_00_11, 6)], ErrorKind::Run, block),
        (LAST, &[(END.0 ^ 1, 48)], ErrorKind::Magic, last),
        (TOTAL, &[(FILE[TOTAL].0 ^ 1, 32)], ErrorKind::StreamCheck, last),
        // The file ends before its last byte. Then other bytes follow the stream.
        (TOTAL, &[(FILE[TOTAL].0 >> 8, 24)], ErrorKind::Truncated, good.len() - 1),
        (TOTAL, &[FILE[TOTAL], (0, 14)], ErrorKind::TrailingData, good.len()),
        (
            TOTAL,
            &[FILE[TOTAL], (0, 6), (0x425a_6830, 32)],
            ErrorKind::TrailingData,
            good.len(),
        ),
    ];
    for (case, (field, values, kind, offset)) in cases.into_iter().enumerate() {
        let file = with(field, values);
        let (_, end) = decode(&mut decoder, &file, &each_split(&file));
        assert_eq!(end, Err((kind, offset as u64)), "case {case}");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn a_damaged_file_gives_its_text_or_a_refusal() {
    let (mut decoder, mut random) = (decoder(), random());
    for shape in [[3, 0, 1], [20, 30, 9], [256, 0, 1]] {
        let text = text(&mut random, 150, shape);
        let file = encode(&text, 1);
        for bit in 0..8 * file.len() {
            let mut file = file.clone();
            file[bit / 8] ^= 0x80 >> (bit % 8);
            let (bytes, end) = decode(&mut decoder, &file, &[(1 + bit % 23, 1 + bit % 90)]);
            assert!(end.is_err() || bytes == text, "bit {bit}");
        }
        for len in 0..file.len() {
            let (_, end) = decode(&mut decoder, &file[..len], &[(1 + len % 23, 1 << 16)]);
            assert_eq!(end, Err((ErrorKind::Truncated, len as u64)));
        }
    }
}

/// A stream with no block.
const EMPTY: &[u8] = b"BZh9\x17\x72\x45\x38\x50\x90\0\0\0\0";

#[test]
fn a_file_gives_each_of_its_streams_and_counts_its_offsets_from_its_start() {
    let (good, mut decoder) = (good(), decoder());
    let file = [EMPTY, &good, EMPTY, EMPTY, &good, &good].concat();
    let splits = each_split(&file);
    assert_eq!(decode(&mut decoder, &file, &splits), (b"aab".repeat(3), Ok(())));
    let block = file.len() - good.len() + 4;
    let mut file = file;
    file[block] ^= 1;
    let end = Err((ErrorKind::Magic, block as u64));
    assert_eq!(decode(&mut decoder, &file, &splits), (b"aab".repeat(2), end));
    // The level of a later stream needs more memory.
    let words = workspace_words(&good).unwrap().unwrap();
    let error = Decoder::new(vec![0; words], LIMITS)
        .decode(&[&good, EMPTY].concat(), &mut [0; 9], usize::MAX)
        .unwrap_err();
    let kind = ErrorKind::Workspace {
        required_words: WORKSPACE_WORDS_MAX,
    };
    assert_eq!((error.kind, error.offset, error.written), (kind, good.len() as u64, 3));
}

#[test]
fn one_stream_leaves_the_bytes_after_it_to_the_caller() {
    let good = good();
    let file = [&good, &b"BZh9 the next field"[..]].concat();
    let mut decoder = decoder().0.one_stream();
    for source in 1..=file.len() {
        decoder.reset();
        let (mut read, mut bytes, mut buffer) = (0, Vec::new(), [0; 2]);
        let mut status = Status::Input;
        while status != Status::Done {
            let piece = &file[read..file.len().min(read + source)];
            let progress = decoder.decode(piece, &mut buffer, usize::MAX).unwrap();
            read += progress.read;
            bytes.extend_from_slice(&buffer[..progress.written]);
            status = progress.status;
        }
        assert_eq!((read, &bytes[..]), (good.len(), &b"aab"[..]), "pieces={source}");
        assert_eq!(decoder.finish(), Ok(()));
    }
}

#[test]
fn each_limit_ends_the_file_with_its_kind() {
    // The block of each stream has three bytes, before and after its runs expand: six units of work.
    let file = [good(), good()].concat();
    let half = file.len() / 2;
    let decode = |file: &[u8], input_bytes: usize, output_bytes: u64, work: usize| {
        let limits = Limits {
            input_bytes: input_bytes as u64,
            output_bytes,
        };
        let mut decoder = Decoder::new(vec![0; WORKSPACE_WORDS_MAX], limits);
        let error = match decoder.decode(file, &mut [0; 9], work) {
            Ok(progress) => return Ok((progress.status, progress.read, progress.written)),
            Err(error) => error,
        };
        // A refusal is final, until `reset`.
        let again = decoder.decode(file, &mut [0; 9], usize::MAX).unwrap_err();
        assert_eq!((again.kind, again.read, again.written), (error.kind, 0, 0));
        Err((error.kind, error.written))
    };
    assert_eq!(decode(&file, 2 * half, 6, 12), Ok((Status::Done, 2 * half, 6)));
    assert_eq!(decode(&file[..half], half, 3, 6), Ok((Status::Done, half, 3)));
    assert_eq!(decode(&file, 2 * half - 1, 6, 12), Err((ErrorKind::InputLimit, 6)));
    assert_eq!(decode(&file, half, 6, 12), Err((ErrorKind::InputLimit, 3)));
    assert_eq!(decode(&file, 2 * half, 5, 12), Err((ErrorKind::OutputLimit, 5)));
    assert_eq!(decode(&file, 2 * half, 6, 11), Err((ErrorKind::Work, 5)));
    assert_eq!(decode(&file, 2 * half, 6, 8), Err((ErrorKind::Work, 3)));
    // With jobs, each limit gives the bytes and the end of one call.
    let mut worker = decoder().1;
    for (input_bytes, output_bytes) in
        (0..=2 * half as u64).flat_map(|input| (0..=6).map(move |output| (input, output)))
    {
        let limits = Limits {
            input_bytes,
            output_bytes,
        };
        let mut decoder = Decoder::new(vec![0; WORKSPACE_WORDS_MAX], limits);
        let expected = pieces(&mut decoder, &file, 2 * half, 9);
        decoder.reset();
        let (bytes, end, _) = stages(&mut decoder, &mut worker, &file, 9);
        assert_eq!((bytes, end), expected, "{limits:?}");
    }
}
