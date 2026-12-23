//! The messages of the rows in the types of each codec. One table gives the fields in the order of their numbers.
//! rscodec gets the code of its guide, and buffa the calls that its generator writes for a view. prost and femtopb
//! derive their code.

use buffa::{
    DecodeError, EncodeSink, SizeCache,
    bytes::Bytes,
    encoding::{Tag, WireType, count_varints, varint_len},
    types::{self, BOOL_ENCODED_LEN, FIXED32_ENCODED_LEN, FIXED64_ENCODED_LEN},
};
use femtopb::item_encoding;

use super::aligned::Aligned;

/// The lent buffer of a write, and the sizes that buffa keeps between its two passes.
pub(crate) struct Output {
    pub(crate) bytes: Aligned,
    pub(crate) sizes: SizeCache,
}

/// A message in the type of one codec.
pub(crate) trait Row: Sized + 'static {
    /// Reads each value of a message.
    fn read(input: &'static Bytes) -> Self;

    /// Writes the message, and returns its bytes.
    fn write<'o>(&self, out: &'o mut Output) -> &'o [u8];
}

/// One type of a `.proto` file: its Rust types, and the calls that the generator of buffa writes for it.
pub(crate) trait Kind {
    /// The value in a codec that borrows.
    type Value<'a>;
    /// The value in prost.
    type Owned;
    /// The type in a list of femtopb.
    type Item;
    const WIRE: WireType;
    fn decode(cur: &mut &'static [u8]) -> Result<Self::Value<'static>, DecodeError>;
    fn size(value: Self::Value<'static>) -> usize;
    fn encode(value: Self::Value<'static>, out: &mut impl EncodeSink);

    /// The tag and the value, as each `put_*_field` of buffa.
    #[inline(always)]
    fn put(number: u32, value: Self::Value<'static>, out: &mut impl EncodeSink) {
        Tag::new(number, Self::WIRE).encode(out);
        Self::encode(value, out);
    }
}

macro_rules! kinds {
    ($($kind:ident $value:ty, $owned:ty, $item:ident $wire:ident $decode:ident $encode:ident $size:expr;)+) => {
        #[expect(non_camel_case_types, reason = "the names are those of a `.proto` file")]
        pub(crate) mod kind {
            $(pub(crate) enum $kind {})+
        }

        $(
            impl Kind for kind::$kind {
                type Value<'a> = $value;
                type Owned = $owned;
                type Item = item_encoding::$item;
                const WIRE: WireType = WireType::$wire;

                #[inline(always)]
                fn decode(cur: &mut &'static [u8]) -> Result<Self::Value<'static>, DecodeError> {
                    types::$decode(cur)
                }

                #[inline(always)]
                fn size(value: Self::Value<'static>) -> usize {
                    $size(value)
                }

                #[inline(always)]
                fn encode(value: Self::Value<'static>, out: &mut impl EncodeSink) {
                    types::$encode(value, out);
                }
            }
        )+
    };
}
kinds! {
    string &'a str, String, String LengthDelimited borrow_str encode_string types::string_encoded_len;
    bytes &'a [u8], Bytes, Bytes LengthDelimited borrow_bytes encode_bytes types::bytes_encoded_len;
    int32 i32, i32, Int32 Varint decode_int32 encode_int32 types::int32_encoded_len;
    int64 i64, i64, Int64 Varint decode_int64 encode_int64 types::int64_encoded_len;
    uint32 u32, u32, UInt32 Varint decode_uint32 encode_uint32 types::uint32_encoded_len;
    uint64 u64, u64, UInt64 Varint decode_uint64 encode_uint64 types::uint64_encoded_len;
    bool bool, bool, Bool Varint decode_bool encode_bool |_| BOOL_ENCODED_LEN;
    fixed32 u32, u32, Fixed32 Fixed32 decode_fixed32 encode_fixed32 |_| FIXED32_ENCODED_LEN;
    fixed64 u64, u64, Fixed64 Fixed64 decode_fixed64 encode_fixed64 |_| FIXED64_ENCODED_LEN;
    float f32, f32, Float Fixed32 decode_float encode_float |_| FIXED32_ENCODED_LEN;
    double f64, f64, Double Fixed64 decode_double encode_double |_| FIXED64_ENCODED_LEN;
}

/// The type of a field, with the aliases of its codec. `[int32]` is a packed list.
macro_rules! value {
    ([$kind:ident]) => { Vec<Value<kind::$kind>> };
    (message <$type:ident>) => { Option<Nested<$type>> };
    (repeated message <$type:ident>) => { Vec<$type> };
    (repeated $kind:ident) => { Vec<Value<kind::$kind>> };
    (optional $kind:ident) => { Option<Value<kind::$kind>> };
    ($kind:ident) => { Value<kind::$kind> };
}

macro_rules! rscodec_read {
    ($value:expr, $field:ident, [int32]) => {
        $value.extend($field.repeated_int32()?)
    };
    ($value:expr, $field:ident, [int64]) => {
        $value.extend($field.repeated_int64()?)
    };
    ($value:expr, $field:ident, [uint32]) => {
        $value.extend($field.repeated_uint32()?)
    };
    ($value:expr, $field:ident, [uint64]) => {
        $value.extend($field.repeated_uint64()?)
    };
    ($value:expr, $field:ident, [fixed64]) => {
        $value.extend($field.repeated_fixed64()?)
    };
    ($value:expr, $field:ident, [float]) => {
        $value.extend($field.repeated_float()?)
    };
    ($value:expr, $field:ident, [double]) => {
        $value.extend($field.repeated_double()?)
    };
    ($value:expr, $field:ident, message) => {
        $value.get_or_insert_default().read($field.message()?)?
    };
    ($value:expr, $field:ident, repeated message) => {
        $value.push_mut(Default::default()).read($field.message()?)?
    };
    ($value:expr, $field:ident, repeated $kind:ident) => {
        $value.push($field.$kind()?)
    };
    ($value:expr, $field:ident, optional $kind:ident) => {
        $value = Some($field.$kind()?)
    };
    ($value:expr, $field:ident, $kind:ident) => {
        $value = $field.$kind()?
    };
}

macro_rules! rscodec_write {
    ($value:expr, $out:ident $number:tt, [int32]) => { $out.repeated_int32($number, &$value)? };
    ($value:expr, $out:ident $number:tt, [int64]) => { $out.repeated_int64($number, &$value)? };
    ($value:expr, $out:ident $number:tt, [uint32]) => { $out.repeated_uint32($number, &$value)? };
    ($value:expr, $out:ident $number:tt, [uint64]) => { $out.repeated_uint64($number, &$value)? };
    ($value:expr, $out:ident $number:tt, [fixed64]) => { $out.repeated_fixed64($number, &$value)? };
    ($value:expr, $out:ident $number:tt, [float]) => { $out.repeated_float($number, &$value)? };
    ($value:expr, $out:ident $number:tt, [double]) => { $out.repeated_double($number, &$value)? };
    ($value:expr, $out:ident $number:tt, message) => { rscodec_write!($value, $out $number, repeated message) };
    ($value:expr, $out:ident $number:tt, repeated message) => {
        for value in &$value {
            $out.message($number, |out| value.write(out))?;
        }
    };
    ($value:expr, $out:ident $number:tt, repeated string) => { $out.repeated_string($number, &$value)? };
    ($value:expr, $out:ident $number:tt, repeated bytes) => { $out.repeated_bytes($number, &$value)? };
    ($value:expr, $out:ident $number:tt, optional string) => { $out.optional_string($number, $value)? };
    ($value:expr, $out:ident $number:tt, optional int64) => { $out.optional_int64($number, $value)? };
    ($value:expr, $out:ident $number:tt, optional double) => { $out.optional_double($number, $value)? };
    ($value:expr, $out:ident $number:tt, optional bool) => { $out.optional_bool($number, $value)? };
    ($value:expr, $out:ident $number:tt, $kind:ident) => { $out.$kind($number, $value)? };
}

/// The wire type of a field.
macro_rules! wire {
    ($(optional)? message) => {
        WireType::LengthDelimited
    };
    (optional $kind:ident) => {
        kind::$kind::WIRE
    };
    ($kind:ident) => {
        kind::$kind::WIRE
    };
    ($($list:tt)+) => {
        WireType::LengthDelimited
    };
}

/// Reads a packed list. A list of varints first gets room for its count.
macro_rules! buffa_extend {
    ($value:expr, $payload:ident, int32) => {
        types::extend_packed_int32($payload, &mut $value, count_varints($payload))
    };
    ($value:expr, $payload:ident, int64) => {
        types::extend_packed_int64($payload, &mut $value, count_varints($payload))
    };
    ($value:expr, $payload:ident, uint32) => {
        types::extend_packed_uint32($payload, &mut $value, count_varints($payload))
    };
    ($value:expr, $payload:ident, uint64) => {
        types::extend_packed_uint64($payload, &mut $value, count_varints($payload))
    };
    ($value:expr, $payload:ident, fixed64) => {
        types::extend_packed_fixed64($payload, &mut $value)
    };
    ($value:expr, $payload:ident, float) => {
        types::extend_packed_float($payload, &mut $value)
    };
    ($value:expr, $payload:ident, double) => {
        types::extend_packed_double($payload, &mut $value)
    };
}

macro_rules! buffa_read {
    ($value:expr, $cur:ident $ctx:ident, [$kind:ident]) => {
        let payload = types::borrow_bytes(&mut $cur)?;
        buffa_extend!($value, payload, $kind)?;
    };
    ($value:expr, $cur:ident $ctx:ident, message <$type:ident>) => {
        let inner = $ctx.descend()?;
        let sub = types::borrow_bytes(&mut $cur)?;
        match &mut $value {
            Some(value) => value.merge(sub, inner)?,
            None => $value = Some(Box::new($type::nested(sub, inner)?)),
        }
    };
    ($value:expr, $cur:ident $ctx:ident, repeated message <$type:ident>) => {
        let inner = $ctx.descend()?;
        let sub = types::borrow_bytes(&mut $cur)?;
        $ctx.register_element_memory(size_of::<$type>())?;
        $value.push($type::nested(sub, inner)?);
    };
    ($value:expr, $cur:ident $ctx:ident, repeated $kind:ident) => {
        let value = kind::$kind::decode(&mut $cur)?;
        $ctx.register_element_memory(size_of::<Value<kind::$kind>>())?;
        $value.push(value);
    };
    ($value:expr, $cur:ident $ctx:ident, optional $kind:ident) => {
        $value = Some(kind::$kind::decode(&mut $cur)?);
    };
    ($value:expr, $cur:ident $ctx:ident, $kind:ident) => {
        $value = kind::$kind::decode(&mut $cur)?;
    };
}

macro_rules! buffa_size {
    ($value:expr, $size:ident $sizes:ident $tag:expr, [$kind:ident]) => {
        if !$value.is_empty() {
            let payload = $value.iter().map(|&value| kind::$kind::size(value) as u64).sum();
            $size += $tag + varint_len(payload) as u64 + payload;
        }
    };
    ($value:expr, $size:ident $sizes:ident $tag:expr, message) => { buffa_size!($value, $size $sizes $tag, repeated message) };
    ($value:expr, $size:ident $sizes:ident $tag:expr, repeated message) => {
        for value in &$value {
            let slot = $sizes.reserve();
            let len = value.compute_size($sizes);
            $sizes.set(slot, len);
            $size += $tag + varint_len(u64::from(len)) as u64 + u64::from(len);
        }
    };
    ($value:expr, $size:ident $sizes:ident $tag:expr, repeated $kind:ident) => {
        for &value in &$value {
            $size += $tag + kind::$kind::size(value) as u64;
        }
    };
    ($value:expr, $size:ident $sizes:ident $tag:expr, optional $kind:ident) => {
        if let Some(value) = $value {
            $size += $tag + kind::$kind::size(value) as u64;
        }
    };
    ($value:expr, $size:ident $sizes:ident $tag:expr, $kind:ident) => {
        if $value != <Value<kind::$kind>>::default() {
            $size += $tag + kind::$kind::size($value) as u64;
        }
    };
}

macro_rules! buffa_write {
    ($value:expr, $out:ident $sizes:ident $number:tt, [$kind:ident]) => {
        if !$value.is_empty() {
            let payload = $value.iter().map(|&value| kind::$kind::size(value) as u64).sum();
            types::put_len_delimited_header($number, payload, $out);
            for &value in &$value {
                kind::$kind::encode(value, $out);
            }
        }
    };
    ($value:expr, $out:ident $sizes:ident $number:tt, message) => { buffa_write!($value, $out $sizes $number, repeated message) };
    ($value:expr, $out:ident $sizes:ident $number:tt, repeated message) => {
        for value in &$value {
            types::put_len_delimited_header($number, u64::from($sizes.consume_next()), $out);
            value.write_to($sizes, $out);
        }
    };
    ($value:expr, $out:ident $sizes:ident $number:tt, repeated $kind:ident) => {
        for &value in &$value {
            kind::$kind::put($number, value, $out);
        }
    };
    ($value:expr, $out:ident $sizes:ident $number:tt, optional $kind:ident) => {
        if let Some(value) = $value {
            kind::$kind::put($number, value, $out);
        }
    };
    ($value:expr, $out:ident $sizes:ident $number:tt, $kind:ident) => {
        if $value != <Value<kind::$kind>>::default() {
            kind::$kind::put($number, $value, $out);
        }
    };
}

macro_rules! femtopb_value {
    ($a:lifetime [$kind:ident]) => { Packed<$a, <kind::$kind as Kind>::Value<$a>, <kind::$kind as Kind>::Item> };
    ($a:lifetime message <$type:ident>) => { Option<$type<$a>> };
    ($a:lifetime repeated message <$type:ident>) => { Repeated<$a, $type<$a>, item_encoding::Message<$a, $type<$a>>> };
    ($a:lifetime repeated $kind:ident) => { Repeated<$a, <kind::$kind as Kind>::Value<$a>, <kind::$kind as Kind>::Item> };
    ($a:lifetime optional $kind:ident) => { Option<<kind::$kind as Kind>::Value<$a>> };
    ($a:lifetime $kind:ident) => { <kind::$kind as Kind>::Value<$a> };
}

/// Decodes the values of a list, which femtopb leaves in the input.
macro_rules! femtopb_visit {
    ($value:expr, message) => {
        $value.iter().for_each(|value| value.visit())
    };
    ($value:expr, repeated message) => {
        $value.iter().for_each(|value| value.expect("a message").visit())
    };
    ($value:expr, optional $kind:ident) => {};
    ($value:expr, $kind:ident) => {};
    ($value:expr, $($list:tt)+) => {
        $value.iter().for_each(|value| {
            black_box(value.expect("a value"));
        })
    };
}

macro_rules! messages {
    ($($name:ident {
        $($number:tt $field:ident: $([$list:ident])? $($shape:ident)* $(<$type:ident>)?,)+
    })+) => {
        pub(crate) mod rscodec_types {
            use rscodec::protobuf::{self, Error, Message, Writer};

            use super::{Bytes, Kind, Output, Row, kind};

            type Value<K> = <K as Kind>::Value<'static>;
            type Nested<T> = T;

            $(
                #[derive(Default)]
                pub(crate) struct $name {
                    $($field: value!($([$list])? $($shape)* $(<$type>)?),)+
                }

                impl $name {
                    fn read(&mut self, mut message: Message<'static>) -> Result<(), Error> {
                        while let Some(field) = message.next()? {
                            match field.number() {
                                $($number => rscodec_read!(self.$field, field, $([$list])? $($shape)*),)+
                                _ => {}
                            }
                        }
                        Ok(())
                    }

                    fn write(&self, out: &mut Writer<'_>) -> Result<(), Error> {
                        $(rscodec_write!(self.$field, out $number, $([$list])? $($shape)*);)+
                        Ok(())
                    }
                }

                impl Row for $name {
                    fn read(input: &'static Bytes) -> Self {
                        let mut value = Self::default();
                        value.read(protobuf::read(input)).expect("a valid message");
                        value
                    }

                    fn write<'o>(&self, out: &'o mut Output) -> &'o [u8] {
                        let len = protobuf::write(&mut out.bytes, |out| self.write(out)).expect("room for the message");
                        &out.bytes[..len]
                    }
                }
            )+
        }

        pub(crate) mod buffa_types {
            use core::cell::Cell;

            use buffa::{
                DEFAULT_ELEMENT_MEMORY_LIMIT, DEFAULT_UNKNOWN_FIELD_LIMIT, DecodeContext, RECURSION_LIMIT,
                encoding::{check_wire_type, skip_field_depth},
                saturate_size,
            };

            use super::{
                Bytes, DecodeError, EncodeSink, Kind, Output, Row, SizeCache, Tag, WireType, count_varints, kind, types,
                varint_len,
            };

            type Value<K> = <K as Kind>::Value<'static>;
            type Nested<T> = Box<T>;

            $(
                #[derive(Default)]
                pub(crate) struct $name {
                    $($field: value!($([$list])? $($shape)* $(<$type>)?),)+
                }

                impl $name {
                    fn nested(input: &'static [u8], ctx: DecodeContext<'_>) -> Result<Self, DecodeError> {
                        let mut value = Self::default();
                        value.merge(input, ctx)?;
                        Ok(value)
                    }

                    fn merge(&mut self, mut cur: &'static [u8], ctx: DecodeContext<'_>) -> Result<(), DecodeError> {
                        while !cur.is_empty() {
                            let tag = Tag::decode(&mut cur)?;
                            match tag.field_number() {
                                $($number => {
                                    check_wire_type(tag, wire!($([$list])? $($shape)*))?;
                                    buffa_read!(self.$field, cur ctx, $([$list])? $($shape)* $(<$type>)?);
                                })+
                                _ => skip_field_depth(tag, &mut cur, ctx.depth())?,
                            }
                        }
                        Ok(())
                    }

                    fn compute_size(&self, _sizes: &mut SizeCache) -> u32 {
                        let mut size = 0_u64;
                        $(buffa_size!(self.$field, size _sizes varint_len($number << 3) as u64, $([$list])? $($shape)*);)+
                        saturate_size(size)
                    }

                    fn write_to(&self, _sizes: &mut SizeCache, out: &mut impl EncodeSink) {
                        $(buffa_write!(self.$field, out _sizes $number, $([$list])? $($shape)*);)+
                    }
                }

                impl Row for $name {
                    fn read(input: &'static Bytes) -> Self {
                        let (unknown, elements) = (Cell::new(DEFAULT_UNKNOWN_FIELD_LIMIT), Cell::new(DEFAULT_ELEMENT_MEMORY_LIMIT));
                        let ctx = DecodeContext::new(RECURSION_LIMIT, &unknown).with_element_memory(&elements);
                        Self::nested(input, ctx).expect("a valid message")
                    }

                    fn write<'o>(&self, out: &'o mut Output) -> &'o [u8] {
                        out.sizes.clear();
                        let len = self.compute_size(&mut out.sizes) as usize;
                        self.write_to(&mut out.sizes, &mut &mut out.bytes[..]);
                        &out.bytes[..len]
                    }
                }
            )+
        }

        pub(crate) mod prost_types {
            use prost::Message;

            use super::{Bytes, Kind, Output, Row, kind};

            type Value<K> = <K as Kind>::Owned;
            type Nested<T> = T;

            $(
                #[derive(Clone, Debug, PartialEq, Message)]
                #[prost(skip_debug)]
                pub(crate) struct $name {
                    $(
                        #[prost($(repeated, $list,)? $($shape,)* tag = $number)]
                        pub(crate) $field: value!($([$list])? $($shape)* $(<$type>)?),
                    )+
                }

                impl Row for $name {
                    fn read(input: &'static Bytes) -> Self {
                        Self::decode(input.clone()).expect("a valid message")
                    }

                    fn write<'o>(&self, out: &'o mut Output) -> &'o [u8] {
                        let mut rest = &mut out.bytes[..];
                        self.encode(&mut rest).expect("room for the message");
                        let left = rest.len();
                        &out.bytes[..out.bytes.len() - left]
                    }
                }
            )+
        }

        pub(crate) mod femtopb_types {
            use core::hint::black_box;

            use femtopb::{Message, Packed, Repeated, UnknownFields, item_encoding};

            use super::{Bytes, Kind, Output, Row, kind};

            $(
                #[derive(Clone, Message)]
                pub(crate) struct $name<'a> {
                    $(
                        #[femtopb($(packed, $list,)? $($shape,)* tag = $number)]
                        $field: femtopb_value!('a $([$list])? $($shape)* $(<$type>)?),
                    )+
                    #[femtopb(unknown_fields)]
                    unknown: UnknownFields<'a>,
                }

                impl $name<'_> {
                    fn visit(&self) {
                        $(femtopb_visit!(self.$field, $([$list])? $($shape)*);)+
                    }
                }

                impl Row for $name<'static> {
                    fn read(input: &'static Bytes) -> Self {
                        let value = Self::decode(input).expect("a valid message");
                        value.visit();
                        value
                    }

                    fn write<'o>(&self, out: &'o mut Output) -> &'o [u8] {
                        let mut rest = &mut out.bytes[..];
                        self.encode(&mut rest).expect("room for the message");
                        let left = rest.len();
                        &out.bytes[..out.bytes.len() - left]
                    }
                }
            )+
        }
    };
}

messages! {
    // The Remote Execution API, with google.rpc.Status and the well-known types.
    Digest { 1 hash: string, 2 size_bytes: int64, }
    FindMissingBlobsRequest { 1 instance_name: string, 2 blob_digests: repeated message<Digest>, 3 digest_function: int32, }
    Any { 1 type_url: string, 2 value: bytes, }
    Status { 1 code: int32, 2 message: string, 3 details: repeated message<Any>, }
    BlobResponse { 1 digest: message<Digest>, 2 data: bytes, 3 status: message<Status>, 4 compressor: int32, }
    BatchReadBlobsResponse { 1 responses: repeated message<BlobResponse>, }
    ReadResponse { 10 data: bytes, }
    Timestamp { 1 seconds: int64, 2 nanos: int32, }
    UInt32Value { 1 value: uint32, }
    NodeProperty { 1 name: string, 2 value: string, }
    NodeProperties { 1 properties: repeated message<NodeProperty>, 2 mtime: message<Timestamp>, 3 unix_mode: message<UInt32Value>, }
    OutputFile {
        1 path: string, 2 digest: message<Digest>, 4 is_executable: bool, 5 contents: bytes,
        7 node_properties: message<NodeProperties>,
    }
    OutputDirectory {
        1 path: string, 3 tree_digest: message<Digest>, 4 is_topologically_sorted: bool,
        5 root_directory_digest: message<Digest>,
    }
    OutputSymlink { 1 path: string, 2 target: string, 4 node_properties: message<NodeProperties>, }
    ExecutedActionMetadata {
        1 worker: string, 2 queued: message<Timestamp>, 3 worker_start: message<Timestamp>,
        4 worker_completed: message<Timestamp>, 5 input_fetch_start: message<Timestamp>,
        6 input_fetch_completed: message<Timestamp>, 7 execution_start: message<Timestamp>,
        8 execution_completed: message<Timestamp>, 9 output_upload_start: message<Timestamp>,
        10 output_upload_completed: message<Timestamp>, 11 auxiliary_metadata: repeated message<Any>,
        12 virtual_execution_duration: message<Timestamp>,
    }
    ActionResult {
        2 output_files: repeated message<OutputFile>, 3 output_directories: repeated message<OutputDirectory>,
        4 exit_code: int32, 5 stdout_raw: bytes, 6 stdout_digest: message<Digest>, 7 stderr_raw: bytes,
        8 stderr_digest: message<Digest>, 9 execution_metadata: message<ExecutedActionMetadata>,
        10 output_file_symlinks: repeated message<OutputSymlink>,
        11 output_directory_symlinks: repeated message<OutputSymlink>, 12 output_symlinks: repeated message<OutputSymlink>,
    }
    UpdateCapabilities { 1 update_enabled: bool, }
    PriorityRange { 1 min_priority: int32, 2 max_priority: int32, }
    PriorityCapabilities { 1 priorities: repeated message<PriorityRange>, }
    FastCdcParams { 1 avg_chunk_size_bytes: uint64, 2 seed: uint32, }
    RepMaxCdcParams { 1 min_chunk_size_bytes: uint64, 2 horizon_size_bytes: uint64, }
    CacheCapabilities {
        1 digest_functions: [int32], 2 action_cache_update: message<UpdateCapabilities>,
        3 cache_priority: message<PriorityCapabilities>, 4 max_batch_total_size_bytes: int64,
        5 symlink_absolute_path_strategy: int32, 6 supported_compressors: [int32],
        7 supported_batch_update_compressors: [int32], 8 max_cas_blob_size_bytes: int64, 9 split_blob_support: bool,
        10 splice_blob_support: bool, 11 fast_cdc_2020_params: message<FastCdcParams>,
        12 rep_max_cdc_params: message<RepMaxCdcParams>,
    }
    ExecutionCapabilities {
        1 digest_function: int32, 2 exec_enabled: bool, 3 execution_priority: message<PriorityCapabilities>,
        4 supported_node_properties: repeated string, 5 digest_functions: [int32],
    }
    SemVer { 1 major: int32, 2 minor: int32, 3 patch: int32, 4 prerelease: string, }
    ServerCapabilities {
        1 cache: message<CacheCapabilities>, 2 execution: message<ExecutionCapabilities>, 3 deprecated_api_version: message<SemVer>,
        4 low_api_version: message<SemVer>, 5 high_api_version: message<SemVer>,
    }

    // The benchmark messages of buffa. The entry of a map is a message, and a member of a `oneof` is an optional field.
    ApiResponse {
        1 request_id: int64, 2 status_code: int32, 3 message: string, 4 latency_ms: double, 5 cached: bool,
        6 trace_id: optional string, 7 retry_after_ms: optional int64, 8 tags: repeated string,
    }
    Context { 1 file: string, 2 line: int32, 3 function: string, }
    LogRecord {
        1 timestamp_nanos: int64, 2 service_name: string, 3 instance_id: string, 4 severity: int32, 5 message: string,
        6 labels: repeated message<NodeProperty>, 7 trace_id: string, 8 span_id: string, 9 source: message<Context>,
    }
    Property {
        1 key: string, 2 string_value: optional string, 3 int_value: optional int64, 4 double_value: optional double,
        5 bool_value: optional bool,
    }
    Section { 1 name: string, 2 attributes: repeated message<Property>, 3 children: repeated message<Section>, }
    AnalyticsEvent {
        1 event_id: string, 2 timestamp: int64, 3 user_id: string, 4 properties: repeated message<Property>,
        5 sections: repeated message<Section>,
    }
    GoogleMessage1SubMessage {
        1 field1: int32, 2 field2: int32, 3 field3: int32, 12 field12: bool, 13 field13: int64, 14 field14: int64,
        15 field15: string, 16 field16: int32, 19 field19: int32, 20 field20: bool, 21 field21: fixed64, 22 field22: int32,
        23 field23: bool, 28 field28: bool, 203 field203: fixed32, 204 field204: int32, 205 field205: string,
        206 field206: bool, 207 field207: uint64, 300 field300: uint64,
    }
    GoogleMessage1 {
        1 field1: string, 2 field2: int32, 3 field3: int32, 4 field4: string, 5 field5: [fixed64], 6 field6: int32,
        7 field7: string, 9 field9: string, 12 field12: bool, 13 field13: bool, 14 field14: bool,
        15 field15: message<GoogleMessage1SubMessage>, 16 field16: int32, 17 field17: bool, 18 field18: string,
        22 field22: int64, 23 field23: int32, 24 field24: bool, 25 field25: int32, 29 field29: int32, 30 field30: bool,
        59 field59: bool, 60 field60: int32, 67 field67: int32, 68 field68: int32, 78 field78: bool, 80 field80: bool,
        81 field81: bool, 100 field100: int32, 101 field101: int32, 102 field102: string, 103 field103: string,
        104 field104: int32, 128 field128: int32, 129 field129: string, 130 field130: int32, 131 field131: int32,
        150 field150: int32, 271 field271: int32, 272 field272: int32, 280 field280: int32,
    }
    Attachment { 1 key: string, 2 value: bytes, }
    MediaFrame {
        1 frame_id: string, 2 timestamp_nanos: int64, 3 content_type: string, 4 body: bytes, 5 chunks: repeated bytes,
        6 attachments: repeated message<Attachment>,
    }
    TileCell { 1 id: uint32, 2 geometry: [uint32], 3 samples: [float], 4 positions: [double], }
    PackedTile { 1 cells: repeated message<TileCell>, 2 checksums: [uint64], }
    PackedSigned { 1 deltas: [int32], 2 wide_deltas: [int64], }
    ColumnBatch {
        1 symbol_dict: repeated string, 2 symbol_ids: [uint32], 3 timestamps: [int64], 4 values: [double], 5 weights: [float],
    }
    Vertex { 1 px: float, 2 py: float, 3 pz: float, }
    Face { 1 a: message<Vertex>, 2 b: message<Vertex>, 3 c: message<Vertex>, 4 n: message<Vertex>, }
    TriMesh { 1 faces: repeated message<Face>, }
}
