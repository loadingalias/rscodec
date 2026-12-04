use core::ops::{Deref, DerefMut};

/// A caller buffer with a 64-byte-aligned start. Benchmarks use bytes and prefix table entries.
pub(crate) struct Aligned<T = u8> {
    buffer: Vec<T>,
    start: usize,
    len: usize,
}

impl<T: Copy + Default> Aligned<T> {
    pub(crate) fn new(values: &[T]) -> Self {
        let mut buffer = Self::zeroed(values.len());
        buffer.copy_from_slice(values);
        buffer
    }

    pub(crate) fn zeroed(len: usize) -> Self {
        let buffer = vec![T::default(); len + 63];
        let start = buffer.as_ptr().align_offset(64);
        assert!(start < 64, "the buffer elements must allow 64-byte alignment");
        Self { buffer, start, len }
    }
}

impl<T> AsRef<[T]> for Aligned<T> {
    fn as_ref(&self) -> &[T] {
        &self.buffer[self.start..self.start + self.len]
    }
}

impl<T> AsMut<[T]> for Aligned<T> {
    fn as_mut(&mut self) -> &mut [T] {
        &mut self.buffer[self.start..self.start + self.len]
    }
}

impl<T> Deref for Aligned<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.as_ref()
    }
}

impl<T> DerefMut for Aligned<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut()
    }
}
