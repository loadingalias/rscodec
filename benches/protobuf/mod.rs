//! The Protocol Buffers rows. A read row gives each value of its messages in the types of one codec. A write row writes
//! them into one lent buffer. A session row takes the parts of a long field. prost writes the messages: those of the
//! Remote Execution API, and the nine data sets of buffa. Before timing, each codec must write what it read as the same
//! bytes.

#[path = "../common/aligned.rs"]
mod aligned;
#[path = "../common/mod.rs"]
mod common;
mod messages;

use core::hint::black_box;
use std::{fs, path::Path, sync::LazyLock};

use aligned::Aligned;
use buffa::{SizeCache, bytes::Bytes};
use common::Group;
use criterion::{Criterion, Throughput};
use messages::{
    Output, Row, buffa_types, femtopb_types,
    prost_types::{
        self, ActionResult, BatchReadBlobsResponse, BlobResponse, Digest, FindMissingBlobsRequest, OutputFile,
        ReadResponse, ServerCapabilities, Status,
    },
    rscodec_types,
};
use prost::Message;
use rscodec::protobuf::{Error, Session};

/// The bytes of a piece in the session row, as in an HTTP/2 frame of the default size.
const PIECE: usize = 1 << 14;

pub(crate) fn main() {
    common::run(&[
        |criterion| rows(criterion, Operation::Read),
        |criterion| rows(criterion, Operation::Write),
        session,
    ]);
}

#[derive(Clone, Copy)]
enum Operation {
    Read,
    Write,
}

struct Input {
    name: &'static str,
    messages: Vec<Bytes>,
    codecs: [(&'static str, Codec); 4],
}

/// Adds the row of one codec.
type Codec = fn(&mut Group<'_>, Operation, &str, &'static Input);

/// Two of the messages in `tests/data/protobuf/fixtures.binpb`.
#[derive(Clone, PartialEq, Message)]
struct Fixtures {
    #[prost(message, tag = 2)]
    server_capabilities: Option<ServerCapabilities>,
    #[prost(message, tag = 4)]
    action_result: Option<ActionResult>,
}

/// A data set of buffa.
#[derive(Clone, PartialEq, Message)]
struct Dataset {
    #[prost(bytes = "vec", repeated, tag = 3)]
    messages: Vec<Vec<u8>>,
}

static INPUTS: LazyLock<Vec<Input>> = LazyLock::new(|| {
    macro_rules! input {
        ($name:expr, $type:ident, $values:expr) => {
            Input {
                name: $name,
                messages: $values
                    .iter()
                    .map(|value: &prost_types::$type| Bytes::from_owner(Aligned::new(&value.encode_to_vec())))
                    .collect(),
                codecs: [
                    ("rscodec", row::<rscodec_types::$type>),
                    ("buffa", row::<buffa_types::$type>),
                    ("prost", row::<prost_types::$type>),
                    ("femtopb", row::<femtopb_types::$type>),
                ],
            }
        };
    }
    let fixtures =
        Fixtures::decode(&include_bytes!("../../tests/data/protobuf/fixtures.binpb")[..]).expect("the fixtures");
    let mut result = fixtures.action_result.expect("a fixture");
    result.output_files = (0..12)
        .map(|index| OutputFile {
            path: format!("target/debug/deps/librscodec-{index}.rlib"),
            digest: Some(digest(index)),
            is_executable: index % 2 == 0,
            ..OutputFile::default()
        })
        .collect();
    let find = |count| FindMissingBlobsRequest {
        instance_name: "main".to_owned(),
        blob_digests: (0..count).map(digest).collect(),
        digest_function: 1,
    };
    let batch = BatchReadBlobsResponse {
        responses: (0..64)
            .map(|index| BlobResponse {
                digest: Some(digest(index)),
                data: blob(1 << 10),
                status: Some(Status::default()),
                compressor: 0,
            })
            .collect(),
    };
    let read = |len| ReadResponse { data: blob(len) };
    vec![
        input!(
            "server-capabilities",
            ServerCapabilities,
            [fixtures.server_capabilities.expect("a fixture")]
        ),
        input!("action-result-12", ActionResult, [result]),
        input!("find-missing-1", FindMissingBlobsRequest, [find(1)]),
        input!("find-missing-100", FindMissingBlobsRequest, [find(100)]),
        input!("find-missing-10000", FindMissingBlobsRequest, [find(10_000)]),
        input!("batch-read-64", BatchReadBlobsResponse, [batch]),
        input!("read-response-64k", ReadResponse, [read(1 << 16)]),
        input!("read-response-2m", ReadResponse, [read(1 << 21)]),
        input!("api-response", ApiResponse, dataset("api_response")),
        input!("log-record", LogRecord, dataset("log_record")),
        input!("analytics-event", AnalyticsEvent, dataset("analytics_event")),
        input!("google-message1", GoogleMessage1, dataset("google_message1_proto3")),
        input!("media-frame", MediaFrame, dataset("media_frame")),
        input!("packed-tile", PackedTile, dataset("packed_tile")),
        input!("packed-signed", PackedSigned, dataset("packed_signed")),
        input!("column-batch", ColumnBatch, dataset("column_batch")),
        input!("mesh", TriMesh, dataset("mesh")),
    ]
});

/// A digest with a hash and a size that differ for each index.
fn digest(index: u64) -> Digest {
    let word = |seed: u64| (index + 1).wrapping_mul(seed);
    let [a, b, c, d] = [
        0x9E37_79B9_7F4A_7C15,
        0xBF58_476D_1CE4_E5B9,
        0x94D0_49BB_1331_11EB,
        0xD6E8_FEB8_6659_FD93,
    ]
    .map(word);
    Digest {
        hash: format!("{a:016x}{b:016x}{c:016x}{d:016x}"),
        size_bytes: i64::try_from(a >> (36 + index % 24)).expect("at most 28 bits"),
    }
}

fn blob(len: usize) -> Bytes {
    (0_u8..=255).cycle().take(len).collect()
}

/// The messages of a data set of buffa.
fn dataset<M: Message + Default>(name: &str) -> Vec<M> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("benches/data/fetched/{name}.pb"));
    let file = fs::read(path).expect("fetch the corpora of benches/data/README.md first");
    let messages = Dataset::decode(&file[..]).expect("a data set").messages;
    messages
        .iter()
        .map(|message| M::decode(&message[..]).expect("a message"))
        .collect()
}

fn rows(criterion: &mut Criterion, operation: Operation) {
    let name = match operation {
        Operation::Read => "protobuf-read",
        Operation::Write => "protobuf-write",
    };
    let mut group = Group::new(criterion, name);
    for input in &*INPUTS {
        group.throughput(throughput(input.messages.iter().map(Bytes::len).sum()));
        for (codec, add) in input.codecs {
            add(&mut group, operation, codec, input);
        }
    }
}

fn row<M: Row>(group: &mut Group<'_>, operation: Operation, codec: &str, input: &'static Input) {
    let messages = &input.messages;
    let mut out = Output {
        bytes: Aligned::zeroed(messages.iter().map(Bytes::len).max().unwrap_or_default()),
        sizes: SizeCache::new(),
    };
    let values: Vec<M> = messages.iter().map(M::read).collect();
    if values
        .iter()
        .zip(messages)
        .any(|(value, message)| value.write(&mut out) != message)
    {
        assert_ne!(codec, "rscodec", "a changed message of {}", input.name);
        return note(&format!("no row: {codec} changes a message of {}", input.name));
    }
    match operation {
        Operation::Read => group.row(
            codec,
            input.name,
            (),
            |()| {
                for message in messages {
                    black_box(M::read(message));
                }
            },
            |(), ()| {},
        ),
        Operation::Write => group.row(
            codec,
            input.name,
            out,
            |out| {
                for value in &values {
                    black_box(value.write(out));
                }
            },
            |(), _| {},
        ),
    }
}

#[expect(
    clippy::print_stdout,
    reason = "a benchmark binary reports each row that it leaves out, beside Criterion"
)]
fn note(line: &str) {
    println!("{line}");
}

/// The field `data` of a `ReadResponse` of 2 MiB. No rival gives a field in parts.
fn session(criterion: &mut Criterion) {
    let input = INPUTS
        .iter()
        .find(|input| input.name == "read-response-2m")
        .expect("the input");
    let message = &input.messages[0];
    let mut group = Group::new(criterion, "protobuf-session");
    group.throughput(throughput(message.len()));
    group.row(
        "rscodec",
        input.name,
        (),
        |()| -> Result<usize, Error> {
            let mut session = Session::new(message.len());
            let mut len = 0;
            for mut piece in message.chunks(PIECE) {
                while let Some(part) = session.next(&mut piece)? {
                    len += black_box(part.bytes()?).len();
                }
            }
            session.finish().map(|()| len)
        },
        |len, ()| assert_eq!(len, Ok(1 << 21)),
    );
}

fn throughput(len: usize) -> Throughput {
    Throughput::Bytes(u64::try_from(len).expect("a length fits u64"))
}
