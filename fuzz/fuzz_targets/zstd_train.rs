//! Trains a dictionary of the length and for the level that the first three bytes select. Each line after them is a sample.
//! The bytes of the workspace change nothing, and libzstd decodes a frame of the samples after the dictionary.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rscodec::zstd::{Dictionary, EncodeError, Encoder, EncoderDictionary, Level, Settings, train};

fuzz_target!(|data: &[u8]| {
    let Some((&[low, high, level], body)) = data.split_first_chunk() else {
        return;
    };
    // From 22 down to -10, without 0.
    let level = 22 - i32::from(level % 32);
    let level = Level::new(if level > 0 { level } else { level - 1 });
    let settings = Settings::new(level.expect("a level of this version"));
    let samples: Vec<_> = body.split(|&byte| byte == b'\n').collect();
    let trained = |fill: u8| {
        let mut dictionary = vec![fill; usize::from(u16::from_le_bytes([low, high]))];
        let mut words = vec![u32::from_le_bytes([fill; 4]); settings.train_words(dictionary.len())];
        let len = train(settings, &samples, &mut words, &mut dictionary)?;
        dictionary.truncate(len);
        Ok::<_, EncodeError>(dictionary)
    };
    let dictionary = trained(255);
    assert_eq!(dictionary, trained(0), "the workspace changes nothing");
    let dictionary = match dictionary {
        Ok(dictionary) => dictionary,
        Err(EncodeError::Output) if high < 2 => return,
        Err(error) => return assert_eq!(error, EncodeError::Samples),
    };

    let words = vec![0; settings.dictionary_words(dictionary.len())];
    let ready = EncoderDictionary::new(settings, Dictionary::Formatted(&dictionary), words)
        .expect("a dictionary that follows RFC 8878");
    let mut encoder =
        Encoder::with_dictionary(&ready, vec![0; ready.encoder_words()]).expect("a workspace of its size");
    let mut frame = vec![0; settings.bound(body.len())];
    let len = encoder.frame(body, &mut frame).expect("the bound holds the frame");
    let mut decoder = zstd::bulk::Decompressor::with_dictionary(&dictionary).expect("libzstd reads the dictionary");
    let theirs = decoder
        .decompress(&frame[..len], body.len())
        .expect("libzstd reads the frame");
    assert!(theirs == body, "libzstd gives the samples");
});
