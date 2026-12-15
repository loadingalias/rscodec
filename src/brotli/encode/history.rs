//! A view of the input in stream order. A circular history has at most two contiguous parts.

/// The parser uses the same offsets for borrowed input and for a wrapped history.
pub(super) trait InputBytes: Copy {
    fn len(&self) -> usize;

    /// The contiguous bytes from `at` up to the end or the wrap.
    fn tail(&self, at: usize) -> &[u8];

    /// The contiguous bytes that end at `end`, back to the start or to the wrap.
    fn before(&self, end: usize) -> &[u8];

    #[inline]
    fn byte(&self, at: usize) -> u8 {
        self.tail(at)[0]
    }

    /// The two parts of a range in stream order.
    #[inline]
    fn parts(&self, at: usize, len: usize) -> [&[u8]; 2] {
        let tail = self.tail(at);
        if let Some(all) = tail.get(..len) {
            [all, &[]]
        } else {
            [tail, &self.tail(at + tail.len())[..len - tail.len()]]
        }
    }

    fn copy_to(&self, at: usize, dst: &mut [u8]) {
        let [left, right] = self.parts(at, dst.len());
        let (a, b) = dst.split_at_mut(left.len());
        a.copy_from_slice(left);
        b.copy_from_slice(right);
    }

    /// Borrows a sample in place. Only a sample across the wrap needs the small scratch buffer.
    #[inline]
    fn sample<'a, const N: usize>(&'a self, at: usize, len: usize, scratch: &'a mut [u8; N]) -> &'a [u8] {
        if let Some(bytes) = self.tail(at).get(..len) {
            bytes
        } else {
            self.copy_to(at, &mut scratch[..len]);
            &scratch[..len]
        }
    }

    #[inline]
    fn word<const N: usize>(&self, at: usize) -> [u8; N] {
        if let Some(word) = self.tail(at).first_chunk() {
            *word
        } else {
            let mut bytes = [0; N];
            if self.len() - at >= N {
                self.copy_to(at, &mut bytes);
            }
            bytes
        }
    }

    /// The common prefix at two offsets, up to `limit` bytes. Each range can wrap once.
    #[inline]
    fn matching(&self, a: usize, b: usize, limit: usize) -> usize {
        let mut matched = 0;
        while matched < limit {
            let (x, y) = (self.tail(a + matched), self.tail(b + matched));
            let n = (limit - matched).min(x.len()).min(y.len());
            assert!(n > 0, "the two match ranges hold the requested bytes");
            let same = match_len(x, y, n);
            matched += same;
            if same < n {
                break;
            }
        }
        matched
    }
}

impl InputBytes for &[u8] {
    #[inline]
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    #[inline]
    fn tail(&self, at: usize) -> &[u8] {
        &self[at..]
    }

    #[inline]
    fn before(&self, end: usize) -> &[u8] {
        &self[..end]
    }

    #[inline]
    fn parts(&self, at: usize, len: usize) -> [&[u8]; 2] {
        [&self[at..at + len], &[]]
    }

    #[inline]
    fn sample<'a, const N: usize>(&'a self, at: usize, len: usize, _: &'a mut [u8; N]) -> &'a [u8] {
        &self[at..at + len]
    }

    #[inline]
    fn word<const N: usize>(&self, at: usize) -> [u8; N] {
        self.get(at..).and_then(<[u8]>::first_chunk).copied().unwrap_or([0; N])
    }

    #[inline(always)]
    fn matching(&self, a: usize, b: usize, limit: usize) -> usize {
        match_len(&self[a..], &self[b..], limit)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Wrapped<'a>(pub(super) &'a [u8], pub(super) &'a [u8]);

impl InputBytes for Wrapped<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.0.len() + self.1.len()
    }

    #[inline]
    fn tail(&self, at: usize) -> &[u8] {
        if at < self.0.len() {
            &self.0[at..]
        } else {
            &self.1[at - self.0.len()..]
        }
    }

    #[inline]
    fn before(&self, end: usize) -> &[u8] {
        if end <= self.0.len() {
            &self.0[..end]
        } else {
            &self.1[..end - self.0.len()]
        }
    }
}

/// The bytes at the start of `x` that equal those at the start of `y`, at most `limit`.
#[inline(always)]
fn match_len(x: &[u8], y: &[u8], limit: usize) -> usize {
    let (x, y) = (&x[..limit], &y[..limit]);
    let mut i = 0;
    while i + 8 <= limit {
        let diff = u64::from_le_bytes(x.word(i)) ^ u64::from_le_bytes(y.word(i));
        if diff != 0 {
            return i + (diff.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    while i < limit && x[i] == y[i] {
        i += 1;
    }
    i
}
