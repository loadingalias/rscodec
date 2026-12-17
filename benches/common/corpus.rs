//! The compression measurement profile: the 12 files of the Silesia corpus and the three fetched JSON files, cut
//! at four sizes. The DEFLATE and Brotli benches read it.

#[path = "aligned.rs"]
mod aligned;
pub(crate) use aligned::Aligned;
use std::{fs, path::Path, sync::LazyLock};

/// Each input is the first bytes of one corpus file. A file shorter than a cut gives no input of that cut.
pub(crate) const CUTS: [usize; 4] = [512, 4096, 65536, 1 << 20];
/// The distinct input that a rotating cell cycles through, in chunks of its cut. One repeated input lets the
/// branch predictor learn it, and a server never encodes or decodes one body twice in a row. A single input of
/// 1 MiB was too long to learn, so a cell has at least two chunks.
const ROTATION_BYTES: usize = 1 << 20;

const SILESIA: [&str; 12] = [
    "dickens", "mozilla", "mr", "nci", "ooffice", "osdb", "reymont", "samba", "sao", "webster", "x-ray", "xml",
];
const JSON: [&str; 3] = ["twitter", "citm_catalog", "canada"];

pub(crate) struct Input {
    pub(crate) label: String,
    pub(crate) bytes: &'static [u8],
}

/// Each corpus file and its name.
pub(crate) static FILES: LazyLock<Vec<(&str, Aligned)>> = LazyLock::new(|| {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/data/fetched");
    let silesia = SILESIA.map(|name| (name, data.join("silesia").join(name)));
    let json = JSON.map(|name| (name, data.join(format!("{name}.json"))));
    silesia
        .into_iter()
        .chain(json)
        .map(|(name, path)| {
            (
                name,
                Aligned::new(&fs::read(path).expect("fetch the corpora of benches/data/README.md first")),
            )
        })
        .collect()
});

pub(crate) static INPUTS: LazyLock<Vec<Input>> = LazyLock::new(|| {
    FILES
        .iter()
        .flat_map(|(name, bytes)| {
            CUTS.into_iter()
                .filter(|&cut| cut <= bytes.len())
                .map(move |cut| Input {
                    label: format!("{name}-{cut}"),
                    bytes: &bytes[..cut],
                })
        })
        .collect()
});

/// The consecutive chunks of one file that a rotating cell cycles through.
pub(crate) struct Chunks {
    pub(crate) label: String,
    pub(crate) cut: usize,
    pub(crate) chunks: Vec<&'static [u8]>,
}

/// The number of complete chunks in one rotation of a file.
pub(crate) fn rotation_chunks(bytes: usize, cut: usize) -> usize {
    (ROTATION_BYTES / cut).max(2).min(bytes / cut)
}

pub(crate) static CHUNKS: LazyLock<Vec<Chunks>> = LazyLock::new(|| {
    let mut cells = Vec::new();
    for (name, bytes) in FILES.iter() {
        for cut in CUTS {
            let count = rotation_chunks(bytes.len(), cut);
            if count >= 2 {
                cells.push(Chunks {
                    label: format!("{name}-{cut}"),
                    cut,
                    chunks: bytes.chunks_exact(cut).take(count).collect(),
                });
            }
        }
    }
    cells
});
