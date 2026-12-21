//! Append-only storage for text that cannot borrow its spelling in the input.

use core::{marker::PhantomData, ptr::NonNull};

use super::{Error, ErrorKind};

/// The first write copies the document so that one offset addresses both the document and the new text.
/// Each token can keep its slice until the caller releases the buffer.
#[derive(Debug)]
pub(super) struct Storage<'a> {
    text: &'a str,
    base: NonNull<u8>,
    capacity: usize,
    loan: PhantomData<&'a mut [u8]>,
}

impl<'a> Storage<'a> {
    pub(super) fn new(text: &'a str, buf: &'a mut [u8]) -> Self {
        Self {
            text,
            capacity: buf.len().min(u32::MAX as usize),
            base: NonNull::from(&mut *buf).cast(),
            loan: PhantomData,
        }
    }

    pub(super) const fn text(&self) -> &'a str {
        self.text
    }

    #[expect(
        unsafe_code,
        reason = "the exclusive loan outlives each token and writes only extend the frozen prefix"
    )]
    pub(super) fn append(&mut self, value: &str, at: usize) -> Result<(), Error> {
        if value.is_empty() {
            return Ok(());
        }
        let len = self.text.len();
        if self.capacity.saturating_sub(len) < value.len() {
            return Err(Error::new(ErrorKind::Buffer, at));
        }
        // SAFETY: The first copy reads the separate input. Each later source can overlap only the
        // immutable prefix. The check above leaves room for both copies in the original loan.
        // The new prefix contains only complete UTF-8 strings. No write touches it again.
        unsafe {
            if !core::ptr::eq(self.base.as_ptr(), self.text.as_ptr()) {
                self.base.as_ptr().copy_from_nonoverlapping(self.text.as_ptr(), len);
            }
            self.base
                .as_ptr()
                .add(len)
                .copy_from_nonoverlapping(value.as_ptr(), value.len());
            self.text =
                core::str::from_utf8_unchecked(core::slice::from_raw_parts(self.base.as_ptr(), len + value.len()));
        }
        Ok(())
    }
}
