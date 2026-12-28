//! The dictionary of an encoder: its tables, ready for each frame. See [`EncoderDictionary`].

use core::fmt;

use super::super::block::dictionary_offsets;
use super::super::{Dictionary, ErrorKind, Work, dictionary_id};
use super::literals::Tree;
use super::parse::{Known, Search};
use super::sequences::Sequences;
use super::{EncodeError, Level, OFFSETS, Settings, least};
use crate::cache::{LINE_WORDS, Lines};
use crate::stream::word_bytes;

/// The most bytes of a dictionary, and of a frame that still reaches it. The entries of each table hold the positions of
/// both.
pub(super) const REACH_MAX: usize = 1 << 23;

/// A dictionary that is ready for each frame of many encoders, also on different threads.
///
/// The caller lends the workspace, which takes a copy of the content. So a program prepares a dictionary one time, and can
/// share it as long as it runs. [`Encoder::with_dictionary`](super::Encoder::with_dictionary) takes a pointer to it.
pub struct EncoderDictionary<W> {
    /// The tables, and then the content.
    words: Lines<W>,
    pub(super) parts: Parts,
}

/// What a frame starts with.
pub(super) struct Parts {
    pub(super) settings: Settings,
    pub(super) search: Search,
    /// The bytes of the content.
    pub(super) len: usize,
    /// The ID in the header of each frame. A raw dictionary has none, which is 0.
    pub(super) id: u32,
    pub(super) offsets: [usize; 3],
    pub(super) tree: Tree,
    pub(super) sequences: Sequences,
}

/// What a call of an encoder borrows.
#[derive(Clone, Copy)]
pub(super) struct Lent<'d> {
    pub(super) parts: &'d Parts,
    pub(super) known: Known<'d>,
    pub(super) content: &'d [u32],
}

impl<W> fmt::Debug for EncoderDictionary<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncoderDictionary")
            .field("settings", &self.parts.settings)
            .field("id", &self.parts.id)
            .finish_non_exhaustive()
    }
}

impl<W: AsRef<[u32]>> EncoderDictionary<W> {
    /// Prepares `dictionary` for encoders with `settings`. `words` has [`Settings::dictionary_words`].
    ///
    /// Of a content longer than the largest window of the level, or than 8 MiB, only the last bytes serve.
    ///
    /// # Errors
    ///
    /// The level does not allow the window, `words` is too short, or the dictionary has a bad header, table, or repeat
    /// offset. A raw dictionary has at least 8 bytes.
    pub fn new(settings: Settings, dictionary: Dictionary<'_>, mut words: W) -> Result<Self, EncodeError>
    where
        W: AsMut<[u32]>,
    {
        settings.check()?;
        let mut parts = Parts {
            settings,
            search: Search::NONE,
            len: 0,
            id: 0,
            offsets: OFFSETS,
            tree: Tree::EMPTY,
            sequences: Sequences::EMPTY,
        };
        let content = match dictionary {
            Dictionary::None => &[],
            Dictionary::Raw(bytes) if bytes.len() >= 8 => bytes,
            Dictionary::Raw(_) => return Err(EncodeError::Dictionary),
            Dictionary::Formatted(bytes) => parts.read(bytes).map_err(|_| EncodeError::Dictionary)?,
        };
        let content = &content[content.len().saturating_sub(settings.dictionary_max())..];
        let required = settings.dictionary_words(content.len());
        if words.as_mut().len() < required {
            return Err(EncodeError::Workspace { required });
        }
        let mut words = Lines::new(words);
        (parts.len, parts.search) = (content.len(), settings.known(content.len()));
        let (slots, rest) = words.as_mut().split_at_mut(parts.search.words());
        parts.search.clear(slots);
        parts.search.learn(slots, content, 0, 1);
        if parts.search.trees.positions > 0 && parts.id > 0 {
            // The first prices of a frame come from the tables.
            let counts = parts.sequences.counts().chain(parts.tree.counts());
            for (slot, count) in slots.iter_mut().zip(counts) {
                *slot = count.max(1);
            }
        }
        word_bytes(rest)[..content.len()].copy_from_slice(content);
        Ok(Self { words, parts })
    }

    /// The words that [`Encoder::with_dictionary`](super::Encoder::with_dictionary) needs.
    pub const fn encoder_words(&self) -> usize {
        self.parts.settings.words_after(self.parts.len)
    }

    pub(super) fn lend(&self) -> Lent<'_> {
        let words: &[u32] = self.words.as_ref();
        let (slots, content) = words.split_at(self.parts.search.words());
        Lent {
            parts: &self.parts,
            known: Known {
                search: self.parts.search,
                slots,
                len: self.parts.len,
            },
            content: &content[..self.parts.len.div_ceil(4)],
        }
    }
}

impl Parts {
    /// Reads the tables of a formatted dictionary (RFC 8878, section 5), and gives its content.
    fn read<'a>(&mut self, bytes: &'a [u8]) -> Result<&'a [u8], ErrorKind> {
        let mut work = Work(u64::MAX);
        let (id, mut rest) = dictionary_id(bytes)?;
        self.id = id;
        self.tree.read(&mut rest, &mut work)?;
        self.sequences.read(&mut rest, &mut work)?;
        self.offsets = dictionary_offsets(&mut rest)?;
        Ok(rest)
    }
}

impl Settings {
    /// The words that [`EncoderDictionary::new`] needs for a dictionary of `len` bytes.
    #[must_use]
    pub const fn dictionary_words(&self, len: usize) -> usize {
        let len = least(len, self.dictionary_max());
        LINE_WORDS - 1 + self.known(len).words() + len.div_ceil(4)
    }

    const fn dictionary_max(&self) -> usize {
        least(1 << self.level.window_bits_max(), REACH_MAX)
    }

    /// The search in a dictionary of `len` bytes. Each frame has the parse of its dictionary, so a small dictionary takes one
    /// that also serves a large frame.
    pub(super) const fn known(&self, len: usize) -> Search {
        let reach = if len < 1 << 15 { 1 << 15 } else { len };
        // The matches of a short message are short, so the levels below 2 have the keys and the slots of level 2.
        let level = if self.level.0 < 2 { Level(2) } else { self.level };
        Search::new(level, reach as u64, false)
    }
}
