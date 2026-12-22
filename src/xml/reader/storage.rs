//! Append-only storage for text that cannot borrow its spelling in the input.

use core::{marker::PhantomData, ptr::NonNull};

use super::{Error, ErrorKind, utf8};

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

    /// The storage of a session, which holds its text in the first `len` bytes of `buf`. The text ends at the first
    /// byte that is not UTF-8. Gives the refusal at its end too.
    #[expect(
        unsafe_code,
        reason = "the text and each later write share the exclusive loan, and no write touches the text"
    )]
    pub(super) fn resume(buf: &'a mut [u8], len: usize) -> (Self, ErrorKind) {
        let mut storage = Self::new("", buf);
        let len = len.min(storage.capacity);
        // SAFETY: The loan holds `len` initialized bytes or more, and each write starts after the text among them.
        let (text, bad) = utf8(unsafe { core::slice::from_raw_parts(storage.base.as_ptr(), len) });
        storage.text = text;
        (storage, bad)
    }

    pub(super) const fn text(&self) -> &'a str {
        self.text
    }

    /// Copies the document into the loan before the first write.
    #[expect(
        unsafe_code,
        reason = "the copy reads the separate input and fills the start of the exclusive loan"
    )]
    fn own(&mut self, at: usize) -> Result<(), Error> {
        let len = self.text.len();
        if core::ptr::eq(self.base.as_ptr(), self.text.as_ptr()) {
            return Ok(());
        }
        if self.capacity < len {
            return Err(Error::new(ErrorKind::Buffer, at));
        }
        // SAFETY: The check above leaves room for the document, which is UTF-8 and lies outside the loan.
        unsafe {
            self.base.as_ptr().copy_from_nonoverlapping(self.text.as_ptr(), len);
            self.text = core::str::from_utf8_unchecked(core::slice::from_raw_parts(self.base.as_ptr(), len));
        }
        Ok(())
    }

    #[expect(
        unsafe_code,
        reason = "the exclusive loan outlives each token and writes only extend the frozen prefix"
    )]
    pub(super) fn append(&mut self, value: &str, at: usize) -> Result<(), Error> {
        if value.is_empty() {
            return Ok(());
        }
        self.own(at)?;
        let len = self.text.len();
        if self.capacity - len < value.len() {
            return Err(Error::new(ErrorKind::Buffer, at));
        }
        // SAFETY: The source can overlap only the immutable prefix, and the check above leaves room after it.
        // The new prefix contains only complete UTF-8 strings. No write touches it again.
        unsafe {
            self.base
                .as_ptr()
                .add(len)
                .copy_from_nonoverlapping(value.as_ptr(), value.len());
            self.text =
                core::str::from_utf8_unchecked(core::slice::from_raw_parts(self.base.as_ptr(), len + value.len()));
        }
        Ok(())
    }

    /// Appends the text that `fill` writes at the start of the free space. `fill` gives the length of the text.
    #[expect(
        unsafe_code,
        reason = "the free space follows the frozen prefix in the exclusive loan, and only checked UTF-8 joins the prefix"
    )]
    pub(super) fn write(
        &mut self,
        at: usize,
        fill: impl FnOnce(&mut [u8]) -> Result<usize, Error>,
    ) -> Result<(), Error> {
        self.own(at)?;
        let len = self.text.len();
        // SAFETY: `own` put the prefix at the start of the loan, so the rest of the loan follows it. No other
        // reference reaches that space.
        let free = unsafe { core::slice::from_raw_parts_mut(self.base.as_ptr().add(len), self.capacity - len) };
        let filled = fill(free)?;
        let text = free
            .get(..filled)
            .and_then(|text| core::str::from_utf8(text).ok())
            .ok_or_else(|| Error::new(ErrorKind::Buffer, at))?;
        // SAFETY: `text` is UTF-8 and follows the prefix, which is UTF-8. No write touches either again.
        self.text = unsafe {
            core::str::from_utf8_unchecked(core::slice::from_raw_parts(self.base.as_ptr(), len + text.len()))
        };
        Ok(())
    }
}
