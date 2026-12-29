extern crate std;

use std::{string::String, vec, vec::Vec};

use super::escape;
use crate::{
    cpu::Timing,
    json::{Backend, string_len, tests::kernels, write::tests::reference},
    stream::Status,
};

#[expect(
    unsafe_code,
    reason = "a `Backend` exists only on a CPU that has the features of its kernel"
)]
fn run(kernel: Backend, text: &str, out: &mut [u8]) -> (usize, usize) {
    // SAFETY: as above.
    unsafe { kernel.escape()(text, out) }
}

fn public_kernels() -> Vec<Backend> {
    kernels()
        .into_iter()
        .filter(|kernel| kernel.1 == Timing::Public)
        .collect()
}

/// Checks the function and each kernel, in an output of the exact length and in a longer one.
fn check(text: &str, kernels: &[Backend]) {
    let quoted = reference(text);
    assert_eq!(string_len(text), quoted.len(), "the length of {text:?}");
    let expected = &quoted.as_bytes()[1..quoted.len() - 1];
    for room in [expected.len(), expected.len() + 600] {
        let mut out = vec![0; room];
        let progress = escape(text, &mut out);
        assert_eq!(
            (progress.status, progress.read, &out[..progress.written]),
            (Status::Done, text.len(), expected),
            "{room} bytes for {text:?}"
        );
        for &kernel in kernels {
            out.fill(0);
            let (read, written) = run(kernel, text, &mut out);
            assert_eq!(
                (read, &out[..written]),
                (text.len(), expected),
                "{kernel:?}, {room} bytes for {text:?}"
            );
        }
    }
}

/// A text of `len` bytes that need no escape, with `character` at the byte `at`.
fn with(character: char, at: usize, len: usize) -> String {
    let mut text: String = ('a'..='z').cycle().take(at).collect();
    text.push(character);
    text.extend(('A'..='Z').cycle().take(len.saturating_sub(text.len())));
    text
}

#[test]
fn each_kernel_writes_the_escape_of_a_character_at_each_place_of_each_length() {
    let kernels = public_kernels();
    for len in (1..=80).chain([127, 128, 129, 200]) {
        for at in 0..len {
            // Each short escape, some of the long ones, and the bytes beside them that need none.
            for character in "\"\\\u{8}\t\n\u{c}\r\0\u{7}\u{b}\u{1f} !#[]é".chars() {
                check(&with(character, at, len), &kernels);
            }
        }
    }
}

#[test]
fn each_kernel_writes_each_character_and_each_set_of_escapes_at_each_place_of_a_chunk() {
    let characters: String = (0..0x800)
        .chain(0xffd0..0x1_0040)
        .chain(0x10_ffc0..=0x10_ffff)
        .filter_map(char::from_u32)
        .collect();
    let short = ['"', '\\', '\u{8}', '\t', '\n', '\u{c}', '\r'];
    let sets: String = (0..256 * 8)
        .map(|at| {
            if (at / 8) >> (at % 8) & 1 == 0 {
                'x'
            } else {
                short[at % 7]
            }
        })
        .collect();
    // One byte of a chunk needs a long escape, and more of its bytes need a short one.
    let mixed: String = (0..64 * 64)
        .map(|at| {
            if at % 65 == 0 {
                '\u{1b}'
            } else if at % (at / 64 + 1) == 0 {
                short[at % 7]
            } else {
                'x'
            }
        })
        .collect();
    let kernels = public_kernels();
    for text in [&characters, &sets, &mixed] {
        for pad in 0..64 {
            let mut padded = "p".repeat(pad);
            padded.push_str(text);
            check(&padded, &kernels);
        }
    }
}

#[test]
fn each_output_length_takes_the_whole_characters_that_fit() {
    let text = "Say \"é\" to 😀\n\u{1b}[0m\\ and 鯨: ".repeat(8);
    let expected = reference(&text);
    let expected = &expected.as_bytes()[1..expected.len() - 1];
    for kernel in public_kernels() {
        for room in 0..=expected.len() {
            let (mut rest, mut joined, mut out) = (text.as_str(), Vec::new(), vec![0; room]);
            loop {
                let (read, written) = run(kernel, rest, &mut out);
                joined.extend_from_slice(&out[..written]);
                rest = rest.get(read..).expect("a part ends between two characters");
                let Some(next) = rest.chars().next() else { break };
                let len = reference(next.encode_utf8(&mut [0; 4])).len() - 2;
                assert!(
                    written + len > room,
                    "{kernel:?}: {next:?} fits in {room} bytes after {written}"
                );
                if read == 0 {
                    break;
                }
            }
            assert_eq!(joined, expected[..joined.len()], "{kernel:?}, parts of {room} bytes");
            assert!(
                rest.is_empty() || room < 6,
                "{kernel:?}: a part of {room} bytes takes no character"
            );
        }
    }
}
