//! A reader and a writer of Protocol Buffers messages, for caller-owned storage.
//!
//! [`read`] gives the fields of one message. [`write()`] writes one message into a lent buffer. A [`Session`] reads a
//! message that arrives in pieces, for a byte field that is too long to hold. None allocates.
//!
//! The method names are the type names of the `.proto` file. A caller writes one `match` on the field numbers to read a
//! message, and one call for each field to write it:
//!
//! ```
//! use rscodec::protobuf::{self, Error, Message, Writer};
//!
//! /// `message Digest { string hash = 1; int64 size_bytes = 2; }`
//! #[derive(Debug, Default, PartialEq)]
//! struct Digest<'a> {
//!     hash: &'a str,
//!     size_bytes: i64,
//! }
//!
//! impl<'a> Digest<'a> {
//!     fn read(&mut self, mut message: Message<'a>) -> Result<(), Error> {
//!         while let Some(field) = message.next()? {
//!             match field.number() {
//!                 1 => self.hash = field.string()?,
//!                 2 => self.size_bytes = field.int64()?,
//!                 _ => {}
//!             }
//!         }
//!         Ok(())
//!     }
//!
//!     fn write(&self, out: &mut Writer<'_>) -> Result<(), Error> {
//!         out.string(1, self.hash)?;
//!         out.int64(2, self.size_bytes)
//!     }
//! }
//!
//! let digest = Digest { hash: "abc", size_bytes: 300 };
//! let mut buffer = [0; 64];
//! let len = protobuf::write(&mut buffer, |out| digest.write(out))?;
//! assert_eq!(buffer[..len], *b"\x0a\x03abc\x10\xac\x02");
//!
//! let mut decoded = Digest::default();
//! decoded.read(protobuf::read(&buffer[..len]))?;
//! assert_eq!(decoded, digest);
//! # Ok::<(), Error>(())
//! ```

/// Applies a macro to the scalar types of a `.proto` file. Each row has the type name, the names of its repeated and
/// optional methods, its Rust type, its wire type, and the conversions from and to the raw number on the wire.
macro_rules! scalars {
    ($apply:ident) => {
        $apply! {
            int32 repeated_int32 optional_int32 i32 VARINT |raw| low(raw).cast_signed(), |value| i64::from(value).cast_unsigned();
            int64 repeated_int64 optional_int64 i64 VARINT |raw| raw.cast_signed(), |value| value.cast_unsigned();
            uint32 repeated_uint32 optional_uint32 u32 VARINT |raw| low(raw), |value| u64::from(value);
            uint64 repeated_uint64 optional_uint64 u64 VARINT |raw| raw, |value| value;
            sint32 repeated_sint32 optional_sint32 i32 VARINT
                |raw| (low(raw) >> 1).cast_signed() ^ -(low(raw) & 1).cast_signed(),
                |value| u64::from(((value << 1) ^ (value >> 31)).cast_unsigned());
            sint64 repeated_sint64 optional_sint64 i64 VARINT
                |raw| (raw >> 1).cast_signed() ^ -(raw & 1).cast_signed(),
                |value| ((value << 1) ^ (value >> 63)).cast_unsigned();
            bool repeated_bool optional_bool bool VARINT |raw| raw != 0, |value| u64::from(value);
            fixed32 repeated_fixed32 optional_fixed32 u32 FIXED32 |raw| low(raw), |value| u64::from(value);
            fixed64 repeated_fixed64 optional_fixed64 u64 FIXED64 |raw| raw, |value| value;
            sfixed32 repeated_sfixed32 optional_sfixed32 i32 FIXED32 |raw| low(raw).cast_signed(), |value| u64::from(value.cast_unsigned());
            sfixed64 repeated_sfixed64 optional_sfixed64 i64 FIXED64 |raw| raw.cast_signed(), |value| value.cast_unsigned();
            float repeated_float optional_float f32 FIXED32 |raw| f32::from_bits(low(raw)), |value| u64::from(value.to_bits());
            double repeated_double optional_double f64 FIXED64 |raw| f64::from_bits(raw), |value| value.to_bits();
        }
    };
}

mod error;
mod read;
mod session;
mod write;

pub use error::{Error, ErrorKind};
pub use read::{Field, Message, read};
pub use session::{Part, Session};
pub use write::{Writer, write, write_head};

/// The wire types: the low three bits of a tag.
const VARINT: u32 = 0;
const FIXED64: u32 = 1;
const LEN: u32 = 2;
const START: u32 = 3;
const END: u32 = 4;
const FIXED32: u32 = 5;

/// The highest length that an official parser accepts.
const LENGTH_MAX: usize = (1 << 31) - 1;

/// The messages and groups that can be open inside the outermost message, as in the official C++ and Java parsers.
const DEPTH_MAX: u32 = 100;

/// The low 32 bits of a number, which a 32-bit type keeps.
#[inline(always)]
#[expect(clippy::cast_possible_truncation, reason = "a 32-bit type keeps the low 32 bits")]
const fn low(raw: u64) -> u32 {
    raw as u32
}

/// Applies one conversion of [`scalars`]. The bound gives the closure its types.
#[inline(always)]
fn convert<T, U>(value: T, conversion: impl FnOnce(T) -> U) -> U {
    conversion(value)
}
