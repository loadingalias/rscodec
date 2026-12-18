extern crate std;

use std::{format, string::String, vec, vec::Vec};

use super::{Limits, Slot, Token, kernel::Kernel, reader::Reader};

const LIMITS: Limits = Limits {
    input_bytes_max: u32::MAX,
    depth_max: 64,
    name_bytes_max: 1024,
    attributes_max: 16,
    text_bytes_max: u32::MAX,
};

/// Each kernel of this CPU. The portable kernel, the reference, comes last.
fn kernels() -> Vec<Kernel> {
    let kernels: Vec<_> = Kernel::ALL
        .iter()
        .copied()
        .filter(|kernel| crate::cpu::caps().has(kernel.needs().0))
        .collect();
    assert_eq!(kernels.first(), Some(&Kernel::of_cpu()));
    assert_eq!(kernels.last(), Some(&Kernel::Portable));
    kernels
}

/// The tokens of `input` with their offsets and decoded text, then the outcome of the walk.
fn outcome(kernel: Kernel, input: &[u8]) -> Vec<String> {
    let mut scratch = [Slot::EMPTY; 32];
    let mut buf = vec![0; input.len()];
    let mut tokens = Vec::new();
    let result = Reader::new(input, kernel, &LIMITS, &mut scratch).and_then(|mut reader| {
        while let Some((at, token)) = reader.next()? {
            let decoded = match token {
                Token::Attribute(_, text) | Token::Text(text) | Token::Cdata(text) => {
                    Some(text.decode(&mut buf).map(String::from))
                }
                _ => None,
            };
            tokens.push(format!("{at} {token:?} {decoded:?}"));
        }
        Ok(())
    });
    tokens.push(format!("{result:?}"));
    tokens
}

/// Checks that each kernel gives the outcome of the portable kernel for `input`.
fn check(kernels: &[Kernel], input: &[u8]) {
    let reference = outcome(Kernel::Portable, input);
    for &kernel in kernels {
        let tokens = outcome(kernel, input);
        if let Some(index) = (0..=tokens.len()).find(|&index| tokens.get(index) != reference.get(index)) {
            panic!(
                "{kernel:?} differs from the portable kernel at token {index} of {:?}:\n{:?}\n{:?}",
                String::from_utf8_lossy(input),
                tokens.get(index),
                reference.get(index),
            );
        }
    }
}

/// Documents with each class of each scan, each token longer than a block, and each refusal of a byte.
const DOCUMENTS: [&[u8]; 18] = [
    b"<a>text &amp; more &#x3c; &#60; ]] ] &lt;\r\n</a>",
    b"<root xmlns:p='urn:x'><p:item k=\"v1\" q='a\"b' t='x\ty\nz\r'>t</p:item><p:item/></root>",
    b"<long-name-of-an-element-that-passes-the-end-of-one-block-of-sixty-four-bytes.and-more_9:x>v</long-name-of-an-element-that-passes-the-end-of-one-block-of-sixty-four-bytes.and-more_9:x>",
    b"<a value='a value that passes the end of one block of sixty-four bytes &amp; ends in the next one'/>",
    b"<a>character data that passes the end of one block of sixty-four bytes &#169; and ends after it</a>",
    b"<a>t</ab>",
    b"<a b='<'/>",
    b"<a>x ]]> y</a>",
    b"<a>&unknown;</a>",
    b"<a>&#xD800;</a>",
    b"<a>\x01</a>",
    b"<a>\xef\xbf\xbe \xef\xbf\xbd</a>",
    b"<a>\xef\xbf\xbf</a>",
    b"<a>\xc3\x28</a>",
    "<é·ab é·c='1' d·é=\"2\">ü<!-- c --><?pi data?><![CDATA[x\r\ny]]></é·ab>".as_bytes(),
    "<a·>bad</a·><ab×>".as_bytes(),
    b"<a b='1' b='2'/>",
    b"<?xml version='1.0' encoding='UTF-8'?>\n<a/>\n<!-- after -->",
];

/// The kernels find each token at each offset in a block, and each tail: the documents after 0 to 63
/// spaces and before 0 to 63 spaces.
#[test]
fn each_kernel_gives_the_outcome_of_the_portable_kernel_at_each_offset() {
    let kernels = kernels();
    for document in DOCUMENTS {
        for before in 0..64 {
            for after in [0, 1, 7, 31, 63].map(|after| (after + before) % 64) {
                let mut input = vec![b' '; before];
                input.extend_from_slice(document);
                input.resize(input.len() + after, b' ');
                check(&kernels, &input);
            }
        }
    }
}

/// The kernels against the portable kernel on documents that a random walk changes: each change sets,
/// inserts, or removes one byte of a class that a scan finds, or cuts the document.
#[test]
fn each_kernel_gives_the_outcome_of_the_portable_kernel_on_changed_documents() {
    const BYTES: &[u8] = b"<>&;\"'=/!?-][\r\n\t \0\x01\xef\xbf\xbe\xc3\x80a1:._#x";
    let kernels = kernels();
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut random = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % below as u64).unwrap_or_default()
    };
    for _ in 0..200 {
        for document in DOCUMENTS {
            let mut input = vec![b' '; random(64)];
            input.extend_from_slice(document);
            for _ in 0..1 + random(3) {
                if input.is_empty() {
                    break;
                }
                let at = random(input.len());
                match random(4) {
                    0 => input[at] = BYTES[random(BYTES.len())],
                    1 => input.insert(at, BYTES[random(BYTES.len())]),
                    2 => _ = input.remove(at),
                    _ => input.truncate(at),
                }
            }
            check(&kernels, &input);
        }
    }
}

/// The kernels against the portable kernel on each document of the W3C suite.
#[cfg(not(target_family = "wasm"))]
#[test]
fn each_kernel_gives_the_outcome_of_the_portable_kernel_on_the_w3c_suite() {
    use std::{fs, path::Path};
    fn documents(dir: &Path, out: &mut Vec<Vec<u8>>) {
        for entry in fs::read_dir(dir).expect("fetch the XML suite of tests/data/README.md") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                documents(&path, out);
            } else if path.extension().is_some_and(|extension| extension == "xml") {
                out.push(fs::read(&path).expect("a readable document"));
            }
        }
    }
    let mut inputs = Vec::new();
    documents(Path::new("tests/data/fetched/xmlconf"), &mut inputs);
    assert!(inputs.len() > 2000, "the suite has its documents");
    let kernels = kernels();
    for input in &inputs {
        check(&kernels, input);
    }
}
