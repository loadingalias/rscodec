//! The threads that encode the parts of one Zstandard frame.

use std::sync::{Mutex, PoisonError};
use std::thread;

use rscodec::zstd::{EncodeError, Encoder, Settings};

/// Encodes the frame of `input` into `output`, and gives its length. The calling thread and one more for each other
/// encoder take the parts in turn. Each encoder has `settings`. `output` has [`Settings::part_bound`] bytes for each of
/// the [`Settings::parts`].
///
/// # Errors
///
/// `output` is too short.
pub(crate) fn encode(
    encoders: &mut [Encoder<Vec<u32>>],
    settings: Settings,
    input: &[u8],
    output: &mut [u8],
) -> Result<usize, EncodeError> {
    let bound = settings.part_bound(input.len());
    // A part with no output keeps this refusal.
    let mut lens = vec![Err(EncodeError::Output); settings.parts(input.len())];
    // With a checksum, the last part reads the whole input. So the threads start with it.
    let parts = Mutex::new(output.chunks_mut(bound).zip(&mut lens).enumerate().rev());
    let work = |encoder: &mut Encoder<Vec<u32>>| {
        loop {
            let next = parts.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((index, (out, len))) = next else {
                return;
            };
            *len = encoder.part(input, index, out);
        }
    };
    thread::scope(|scope| {
        if let Some((own, others)) = encoders.split_first_mut() {
            for encoder in others {
                scope.spawn(|| work(encoder));
            }
            work(own);
        }
    });
    // Each part starts at a multiple of `bound`. The frame has no gaps.
    let mut end = 0;
    for (index, len) in lens.into_iter().enumerate() {
        let start = index * bound;
        let len = len?;
        output.copy_within(start..start + len, end);
        end += len;
    }
    Ok(end)
}
