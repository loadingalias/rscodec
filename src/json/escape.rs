//! The escapes of a JSON string. RFC 8785 uses lowercase hex escapes and the short escapes for backspace, tab, newline,
//! form feed, and carriage return.

#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512bw")))]
mod parts;
#[cfg(test)]
mod tests;

#[cfg(all(target_arch = "x86_64", target_feature = "avx512bw"))]
use super::x86::copy;
#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512bw")))]
use parts::copy;

use super::Backend;
use crate::stream::{Progress, Status};

/// The bytes that the kernel of a CPU takes at once.
pub(super) const CHUNK: usize = 64;

/// The room for the form of a chunk with no `\u` escape, and for the rest of the last store.
pub(super) const ROOM: usize = 2 * CHUNK + 16;

/// The form of each byte in a string, and its length.
static FORMS: ([[u8; 8]; 256], [u8; 256]) = {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let (mut forms, mut lens, mut byte) = ([[0; 8]; 256], [1; 256], 0_u8);
    loop {
        let at = byte as usize;
        (forms[at], lens[at]) = match byte {
            b'"' | b'\\' => ([b'\\', byte, 0, 0, 0, 0, 0, 0], 2),
            0x08..=0x0d if byte != 0x0b => ([b'\\', b"btn.fr"[at - 8], 0, 0, 0, 0, 0, 0], 2),
            0..0x20 => ([b'\\', b'u', b'0', b'0', HEX[at >> 4], HEX[at & 15], 0, 0], 6),
            _ => ([byte, 0, 0, 0, 0, 0, 0, 0], 1),
        };
        if byte == u8::MAX {
            break;
        }
        byte += 1;
    }
    (forms, lens)
};

/// The form of a byte, and its length.
#[inline(always)]
fn form(byte: u8) -> (&'static [u8; 8], usize) {
    let (forms, lens) = &FORMS;
    (&forms[usize::from(byte)], usize::from(lens[usize::from(byte)]))
}

/// Writes the forms of the first `count` bytes of a text. `escaped` has a bit for each byte that needs an escape. Gives
/// the count of the bytes read and of the bytes written.
#[inline(never)]
pub(super) fn mixed(text: &[u8], escaped: u64, count: usize, out: &mut [u8]) -> (usize, usize) {
    let escaped = escaped & u64::MAX >> (CHUNK - count);
    let (Some(chunks), Some(room), true) = (
        text.first_chunk::<{ 2 * CHUNK }>(),
        out.first_chunk_mut::<{ 9 * CHUNK }>(),
        escaped.count_ones() <= 16,
    ) else {
        return singly(&text[..count], out);
    };
    let (mut left, mut read, mut at) = (escaped, 0, 0);
    loop {
        // The bytes up to the next escape, and bytes that the next step overwrites.
        if let (Some(run), Some(dest)) = (
            chunks[read % (CHUNK + 1)..].first_chunk::<CHUNK>(),
            room[at % (8 * CHUNK)..].first_chunk_mut(),
        ) {
            *dest = *run;
        }
        if left == 0 {
            return (count, at + count - read);
        }
        let next = left.trailing_zeros() as usize;
        at += next - read;
        let (form, len) = form(chunks[next]);
        if let Some(dest) = room[at % (8 * CHUNK)..].first_chunk_mut() {
            *dest = *form;
        }
        at += len;
        (left, read) = (left & (left - 1), next + 1);
    }
}

/// Writes the forms of a text byte by byte. Gives the count of the bytes read and of the bytes written.
fn singly(text: &[u8], out: &mut [u8]) -> (usize, usize) {
    if text.len() <= CHUNK
        && let Some(out) = out.first_chunk_mut::<{ 8 * CHUNK + 8 }>()
    {
        let mut at = 0;
        for &byte in text {
            let (form, len) = form(byte);
            if let Some(dest) = out[at % (8 * CHUNK)..].first_chunk_mut() {
                *dest = *form;
            }
            at += len;
        }
        return (text.len(), at);
    }
    let (room, mut rest) = (out.len(), out);
    let mut read = 0;
    for &byte in text {
        let (form, len) = form(byte);
        if let Some(dest) = rest.first_chunk_mut() {
            *dest = *form;
        } else {
            core::hint::cold_path();
            match rest.get_mut(..len) {
                Some(dest) => dest.copy_from_slice(&form[..len]),
                None => break,
            }
        }
        rest = &mut rest[len..];
        read += 1;
    }
    (read, room - rest.len())
}

/// Writes the forms of a text, as many as fit, and no part of a character. Gives the count of the bytes read and of the
/// bytes written.
///
/// `whole` writes the form of a chunk. `part` writes the form of the first bytes of a text, and also takes the last 16
/// bytes of the text. Each gives the length of the form. If a byte needs a `\u` escape, it gives a bit for each byte that
/// needs an escape.
#[inline(always)]
pub(super) fn fill(
    text: &str,
    out: &mut [u8],
    part: impl Fn(&[u8], &[u8; 16], usize, &mut [u8; ROOM]) -> Result<usize, u64>,
    whole: impl Fn(&[u8; CHUNK], &mut [u8; ROOM]) -> Result<usize, u64>,
) -> (usize, usize) {
    let room = out.len();
    let (mut rest, mut dest) = (text.as_bytes(), out);
    while !rest.is_empty() {
        // The first part ends where the last chunks start, so that each of them is whole.
        let count = (rest.len() - 1) % CHUNK + 1;
        let expanded = match (rest.first_chunk(), rest.last_chunk(), dest.first_chunk_mut()) {
            (Some(chunk), _, Some(dest)) if count == CHUNK => whole(chunk, dest),
            (_, Some(last), Some(dest)) => part(rest, last, count, dest),
            _ => {
                let clean = dest.get_mut(..count).is_some_and(|dest| copy(&rest[..count], dest));
                clean.ok_or(u64::MAX).map(|()| count)
            }
        };
        let (taken, written) = expanded.map_or_else(|escaped| mixed(rest, escaped, count, dest), |len| (count, len));
        (rest, dest) = (&rest[taken..], &mut dest[written..]);
        if taken < count {
            let read = text.len() - rest.len();
            let whole = text.floor_char_boundary(read);
            return (whole, room - dest.len() - (read - whole));
        }
    }
    (text.len(), room - dest.len())
}

/// Writes the forms of a text with the fastest kernel of the CPU.
#[expect(
    unsafe_code,
    reason = "a `Backend` exists only on a CPU that has the features of its kernel"
)]
#[inline(never)]
fn chosen(text: &str, out: &mut [u8]) -> (usize, usize) {
    let backend = cfg_select! {
        // The build has Neon, so the choice of this kernel reads nothing.
        all(target_arch = "aarch64", target_feature = "neon") => {
            Backend(super::Kernel::Neon, crate::cpu::Timing::Public)
        }
        _ => Backend::chosen(),
    };
    // SAFETY: as above.
    unsafe { backend.escape()(text, out) }
}

/// The reference of each kernel.
pub(super) fn portable(text: &str, out: &mut [u8]) -> (usize, usize) {
    let step =
        |text: &[u8], out: &mut [u8; ROOM]| copy(text, &mut out[..text.len()]).ok_or(u64::MAX).map(|()| text.len());
    fill(
        text,
        out,
        |rest, _, count, out| step(&rest[..count], out),
        |chunk, out| step(chunk, out),
    )
}

/// Writes the JSON string of a text, quotes included. `None` means that the output is full.
#[inline(never)]
pub(super) fn write(out: &mut [u8], at: usize, text: &str) -> Option<usize> {
    write_key(out, at, text)
}

/// Writes the JSON string of a key, as [`write`] does. Most keys are constants, and then only the stores stay in the
/// code of the caller.
#[inline(always)]
pub(super) fn write_key(out: &mut [u8], at: usize, text: &str) -> Option<usize> {
    let len = text.len() + 2;
    if let Some([open, inner @ .., close]) = out.get_mut(at..)?.get_mut(..len)
        && copy(text.as_bytes(), inner)
    {
        (*open, *close) = (b'"', b'"');
        return Some(at + len);
    }
    write_escaped(out, at, text)
}

#[inline(never)]
fn write_escaped(out: &mut [u8], at: usize, text: &str) -> Option<usize> {
    let (open, rest) = out.get_mut(at..)?.split_first_mut()?;
    *open = b'"';
    let (read, written) = chosen(text, rest);
    *rest.get_mut(written).filter(|_| read == text.len())? = b'"';
    Some(at + written + 2)
}

/// Writes a text as it is inside a JSON string, with the escapes of RFC 8785 and with no quotes.
///
/// [`Status::Done`] means that the output has the whole text. After [`Status::Output`], give more output and the text
/// from `read` on. No character is in two parts, and an output of 6 bytes takes each one.
#[inline]
#[must_use]
pub fn escape(text: &str, out: &mut [u8]) -> Progress {
    let clean = out.get_mut(..text.len()).is_some_and(|out| copy(text.as_bytes(), out));
    let (read, written) = if clean {
        (text.len(), text.len())
    } else {
        chosen(text, out)
    };
    let status = if read == text.len() {
        Status::Done
    } else {
        Status::Output
    };
    Progress { read, written, status }
}

/// The exact length of the JSON string that [`write`](super::write) writes for `text`, quotes included.
#[must_use]
pub fn string_len(text: &str) -> usize {
    let added = |bytes: &[u8]| {
        bytes.iter().fold(0, |sum: u8, &byte| {
            let short = (byte == b'"') | (byte == b'\\') | (byte.wrapping_sub(8) < 6) & (byte != 0x0b);
            let long = !short & (byte < b' ');
            sum.wrapping_add(u8::from(short) | (5 * u8::from(long)))
        })
    };
    // Each chunk adds at most 160 bytes, so its sum is a byte.
    let (chunks, rest) = text.as_bytes().as_chunks::<32>();
    let len = chunks
        .iter()
        .fold(text.len(), |len, chunk| len.saturating_add(usize::from(added(chunk))));
    len.saturating_add(usize::from(added(rest)) + 2)
}
