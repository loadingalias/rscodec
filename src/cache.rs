//! Cache lines for the tables of the codecs.

/// The bytes of a cache line, and its words.
pub(crate) const LINE_BYTES: usize = 64;
#[cfg(any(feature = "brotli", feature = "xz", feature = "zstd"))]
pub(crate) const LINE_WORDS: usize = LINE_BYTES / size_of::<u32>();

/// A lent buffer from its first cache line on, so that a row of a table is in one line. A `Vec` often starts between
/// two lines. The gap has fewer than [`LINE_BYTES`] bytes, and stays when the buffer moves with its owner.
#[cfg(any(feature = "brotli", feature = "xz", feature = "zstd"))]
pub(crate) struct Lines<B> {
    buffer: B,
    pub(crate) gap: usize,
}

#[cfg(any(feature = "brotli", feature = "xz", feature = "zstd"))]
impl<B> Lines<B> {
    pub(crate) fn new<T>(mut buffer: B) -> Self
    where
        B: AsMut<[T]>,
    {
        let gap = buffer.as_mut().as_ptr().align_offset(LINE_BYTES);
        Self { buffer, gap }
    }
}

#[cfg(any(feature = "brotli", feature = "xz", feature = "zstd"))]
impl<T, B: AsMut<[T]>> AsMut<[T]> for Lines<B> {
    fn as_mut(&mut self) -> &mut [T] {
        &mut self.buffer.as_mut()[self.gap..]
    }
}

#[cfg(feature = "zstd")]
impl<T, B: AsRef<[T]>> AsRef<[T]> for Lines<B> {
    fn as_ref(&self) -> &[T] {
        &self.buffer.as_ref()[self.gap..]
    }
}

/// Starts the load of the cache line of `target`.
#[inline(always)]
#[cfg(any(feature = "brotli", feature = "xz", feature = "zstd"))]
pub(crate) fn prefetch<T>(target: &T) {
    start_load(core::ptr::from_ref(target));
}

/// Starts the load of the cache line of `slice[index]`. An index past the end does no harm.
#[inline(always)]
#[cfg(feature = "bzip2")]
pub(crate) fn prefetch_at<T>(slice: &[T], index: usize) {
    start_load(slice.as_ptr().wrapping_add(index));
}

/// The instruction reads no value and accepts each address.
#[inline(always)]
fn start_load<T>(line: *const T) {
    #[cfg(target_arch = "x86_64")]
    #[expect(
        unsafe_code,
        reason = "`_mm_prefetch` needs SSE, and the x86-64 architecture puts SSE in each CPU"
    )]
    // SAFETY: the only condition of the call is SSE at run time, and each x86-64 CPU has it. The intrinsic is safe
    // for each pointer: PREFETCHT0 only hints at a load and faults on no address.
    unsafe {
        core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(line.cast());
    }
    #[cfg(target_arch = "aarch64")]
    #[expect(
        unsafe_code,
        reason = "PRFM reads no value, faults on no address, and changes no register or flag"
    )]
    // SAFETY: PRFM is in the A64 base instruction set. It only hints at a load, faults on no address, and writes no
    // memory, register, or flag, as the options state.
    unsafe {
        core::arch::asm!("prfm pldl1keep, [{line}]", line = in(reg) line, options(nostack, preserves_flags, readonly));
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = line;
}
