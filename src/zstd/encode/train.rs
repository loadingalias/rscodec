//! Dictionary training. See [`train`].
//!
//! One half of the samples gives candidates for the content, and the other half votes. The trainer parses each voter
//! after a pool of candidates, as an encoder parses a message after a dictionary. The bytes that a match copies get the
//! bits that it saves. The pool keeps the ranges that save the most for their length, and the voters vote again, until
//! the pool fits. So of the candidates that share a part, one keeps it. Several pools compete: after the best one, the
//! voters take the fewest bits.

use core::mem::replace;

use rscrypto::{FastHash, Xxh64};

use super::super::{BLOCK_MAX, DICTIONARY_MAGIC};
use super::fse::{Table, cost, describe, normalize};
use super::literals::describe_tree;
use super::optimal::next;
use super::parse::{Known, REPLACED_MAX, Search, Store};
use super::sequences::{LITERAL_BITS, LITERALS, LL_EXTRA, ML_EXTRA, Sequence, literal_code, match_code, offset_code};
use super::{EncodeError, Level, OFFSETS, Settings, Workspace, least, most};
use crate::huffman::Ranking;
use crate::stream::word_bytes;

/// The bytes of a dictionary.
const LEN_MIN: usize = 512;
const LEN_MAX: usize = 512 << 10;
/// The bytes before the content of a dictionary: about, and at most.
const HEADER: usize = 160;
const HEADER_MAX: usize = 320;
/// The bytes of a sample that serve. A dictionary helps the start of a message the most.
const SAMPLE_BITS: u32 = 15;
const SAMPLE_MAX: usize = 1 << SAMPLE_BITS;
/// The pools that compete.
const POOLS: usize = 6;
/// The parse of a voter for each level. A higher level gives no better content.
const VOTE: Settings = Settings::of_sample(Level(3));
/// What a literal takes, and a match without its distance, in eighths of a bit.
const LITERAL: u8 = 6 * 8;
const MATCH: u32 = 10 * 8;
/// What a cut takes that adds a match, in units of 1/64 bits. The low byte is free for [`choose`].
const CUT: u32 = 24 * 64;
/// The mark of the second place of a run of bytes with the same votes. It stands for the last byte, and holds the count.
const LAST: u32 = 1 << 31;

impl Settings {
    /// The settings that parse a sample at `level`.
    const fn of_sample(level: Level) -> Self {
        Self {
            window_bits: SAMPLE_BITS,
            ..Self::new(level)
        }
    }

    /// The words that [`train`] needs for a dictionary of `len` bytes.
    #[must_use]
    pub const fn train_words(&self, len: usize) -> usize {
        let [block, slots, data, votes, costs] = self.train_parts(len);
        block + slots + data + votes + costs
    }

    /// The words of a block, of the tables of a content, of a pool and a sample after it, of the votes for the pool, and
    /// of the costs of the voters.
    const fn train_parts(&self, len: usize) -> [usize; 5] {
        let len = least(len, LEN_MAX);
        let pool = most(4 * len, 64 << 10);
        let own = Self::of_sample(self.level);
        [
            most(VOTE.block_words(), own.block_words()),
            most(VOTE.known(pool).words(), own.known(len).words()),
            (pool + SAMPLE_MAX) / 4,
            2 * (pool + 1),
            most(8 * len, 512 << 10) / 4,
        ]
    }
}

/// Trains a dictionary for messages like the `samples`, writes it at the start of `output`, and gives its length.
///
/// The result is a formatted dictionary (RFC 8878, section 5), for
/// [`Dictionary::Formatted`](crate::zstd::Dictionary::Formatted) and for each other implementation of the format. It fills
/// `output` when the samples have enough bytes. A longer `output` gets 512 KiB. `words` has [`Settings::train_words`] for
/// the length of `output`. Of the settings, only the level counts: the tables of the dictionary are for its frames.
///
/// Give messages of the real use, at least a hundred of them. The dictionary holds parts of them, so leave out secret
/// data. Of a sample, the first 32 KiB serve. The same samples give the same dictionary.
///
/// # Errors
///
/// `output` has fewer than 512 bytes, `words` is too short, the samples are too few, or a dictionary saves nothing for
/// them.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a stride is at most the count of the samples, the ID is below 2^31, and a sample has at most 2^15 bytes"
)]
pub fn train<S: AsRef<[u8]>>(
    settings: Settings,
    samples: &[S],
    words: &mut [u32],
    output: &mut [u8],
) -> Result<usize, EncodeError> {
    let size = output.len().min(LEN_MAX);
    if size < LEN_MIN {
        return Err(EncodeError::Output);
    }
    let required = settings.train_words(size);
    if words.len() < required {
        return Err(EncodeError::Workspace { required });
    }
    let [block, slots, data, votes, costs] = settings.train_parts(size);
    let (words, rest) = words.split_at_mut(block);
    let (slots, rest) = rest.split_at_mut(slots);
    let (data, rest) = rest.split_at_mut(data);
    let (votes, rest) = rest.split_at_mut(votes);
    let (data, votes) = (word_bytes(data), votes.as_chunks_mut().0);
    let costs = word_bytes(&mut rest[..costs]);
    let pool = votes.len() - 1;

    // A long candidate gives an eighth of a pool, so that several fit.
    let half = |i: usize| {
        let max = [SAMPLE_MAX.min(pool / 8), SAMPLE_MAX][i];
        let samples = samples.iter().skip(i).step_by(2).map(AsRef::as_ref);
        samples.map(move |sample| &sample[..sample.len().min(max)])
    };
    // One sample of so many serves, so that the bytes of a half fit.
    let strides = [(0, pool), (1, costs.len())].map(|(i, max)| {
        let bytes: u64 = half(i).map(|sample| sample.len() as u64).sum();
        bytes.div_ceil(max as u64) as usize
    });
    if strides.contains(&0) {
        return Err(EncodeError::Samples);
    }
    let samples = half(1).step_by(strides[1]).scan(costs.len(), |left, sample| {
        *left = left.checked_sub(sample.len())?;
        Some(sample)
    });
    let mut voters = Voters {
        samples,
        words,
        slots,
        data,
    };

    // Without a dictionary, a byte is a literal or has a share of a match.
    costs.fill(LITERAL);
    voters.parse(&VOTE, 0, OFFSETS, REPLACED_MAX, |start, sequences, _| {
        for found in matches(sequences, start, OFFSETS) {
            let share = found.bits() / found.length as u32;
            costs[found.at..][..found.length].fill(share.clamp(1, u32::from(LITERAL)) as u8);
        }
    });

    // The best content so far is at the end of the output. The headers of two pools have about the same length.
    let (mut content, mut end, mut least) = (0, HEADER, u64::MAX);
    let stride = strides[0].max(POOLS);
    for i in 0..POOLS {
        let mut len = 0;
        for part in [i, (i + 1) % POOLS] {
            for sample in half(0).skip(part * stride / POOLS).step_by(stride) {
                let n = sample.len().min(pool - len);
                voters.data[len..len + n].copy_from_slice(&sample[..n]);
                len += n;
            }
        }
        while len > size - end {
            len = voters.round(len, size - end, votes, costs);
        }
        if len < 8 {
            continue;
        }
        let tables = voters.tables(&VOTE, len, size, OFFSETS, &mut []);
        end = tables.end;
        if tables.bits < least {
            (content, least) = (len, tables.bits);
            output[size - len..size].copy_from_slice(&voters.data[..len]);
        }
    }
    if content == 0 {
        return Err(EncodeError::Samples);
    }

    voters.data[..content].copy_from_slice(&output[size - content..size]);
    let own = Settings::of_sample(settings.level);
    let mut tables = voters.tables(&own, content, size, OFFSETS, &mut votes.as_flattened_mut()[..=content]);
    // At the first byte of a frame, the shortest code is the one of the second distance.
    let [a, b, c] = tables.firsts;
    for firsts in [[a, b, c], [b, a, c]] {
        let again = voters.tables(&own, content, size, firsts, &mut []);
        // The header can take the first bytes of the content, and then no distance reaches them.
        if again.bits < tables.bits && firsts.iter().all(|&first| first <= size - again.end) {
            tables = again;
        }
    }
    let Tables { mut header, end, .. } = tables;
    // The ends of samples fill the front of a short content.
    let mut from = size - content.min(size - end);
    for sample in half(1).chain(half(0)) {
        let n = sample.len().min(from - end);
        output[from - n..from].copy_from_slice(&sample[sample.len() - n..]);
        from -= n;
    }
    output.copy_within(from..size, end);
    let len = end + size - from;
    // The other IDs are not for free use (RFC 8878, section 5).
    let id = Xxh64::hash(&output[end..len]) % ((1 << 31) - (1 << 15)) + (1 << 15);
    header[4..8].copy_from_slice(&(id as u32).to_le_bytes());
    output[..end].copy_from_slice(&header[..end]);
    Ok(len)
}

/// The start of a dictionary for the samples that vote.
struct Tables {
    /// The header without the ID, which ends at `end`.
    header: [u8; HEADER_MAX],
    end: usize,
    /// What the samples take with them.
    bits: u64,
    /// The distances that the samples use first.
    firsts: [usize; 3],
}

/// The samples that vote, and the lent memory for their parses.
struct Voters<'w, V> {
    samples: V,
    /// The workspace of a block, and the tables of a content.
    words: &'w mut [u32],
    slots: &'w mut [u32],
    /// A content, and then a sample.
    data: &'w mut [u8],
}

impl<'a, V: Iterator<Item = &'a [u8]> + Clone> Voters<'_, V> {
    /// Parses each sample as a frame that starts with the distances `offsets` after a content, the first `len` bytes of
    /// the data. A match of at most `replaced_max` bytes can be replaced. Gives `each` the count of the bytes before the
    /// sample, its sequences, and its literals.
    fn parse(
        &mut self,
        settings: &Settings,
        len: usize,
        offsets: [usize; 3],
        replaced_max: usize,
        mut each: impl FnMut(usize, &[Sequence], &[u8]),
    ) {
        let search = settings.known(len);
        let slots = &mut self.slots[..search.words()];
        search.clear(slots);
        search.learn(slots, &self.data[..len], 0, 1);
        let known = (len > 0).then_some(Known { search, slots, len });
        let ends = settings.ends(0);
        let (mut search, mut start, mut end) = (Search::NONE, 0, 0);
        for sample in self.samples.clone() {
            let (workspace, _) = Workspace::new(self.words, ends, known);
            search.restart(
                end,
                (settings.level, sample.len() as u64, false),
                known,
                workspace.slots,
                sample,
            );
            end = len + sample.len();
            self.data[len..end].copy_from_slice(sample);
            let store = Store::new(workspace.sequences, workspace.literals);
            let mut store = Store { replaced_max, ..store };
            let data = &self.data[..end];
            search.run(workspace.slots, known, data, len, &mut { offsets }, &mut store);
            let (sequences, literals) = store.parts(sample);
            each(start, sequences, literals);
            start += sample.len();
        }
    }

    /// Keeps the best ranges of a pool, the first `len` bytes of the data: one half of the bytes that save something, or
    /// `room` bytes when that is more. Gives their bytes, which are fewer than before.
    #[expect(clippy::cast_possible_truncation, reason = "a byte saves less than 2^29")]
    fn round(&mut self, len: usize, room: usize, votes: &mut [[u32; 2]], costs: &[u8]) -> usize {
        let votes = &mut votes[..=len];
        votes.fill([0; 2]);
        // Each match votes for its own source, so no match replaces another.
        self.parse(&VOTE, len, OFFSETS, 0, |start, sequences, _| {
            vote(votes, len, matches(sequences, len, OFFSETS), &costs[start..]);
        });
        // The votes are the sums of the changes. A match has at least four bytes, so there are at most 2^20 for a byte. The
        // bytes from one change to the next are a run, which takes one place, or two.
        let (mut sum, mut total, mut useful) = ([0u32; 2], 0, 0);
        let (mut at, mut runs) = (0, 0);
        while at < votes.len() {
            let count = 1 + votes[at + 1..].iter().take_while(|&&change| change == [0; 2]).count();
            sum = [0, 1].map(|i| sum[i].wrapping_add(votes[at][i]));
            at += count;
            votes[runs] = [sum[0], sum[1].min(1 << 30)];
            runs += 1;
            if count > 1 {
                votes[runs] = [count as u32, LAST];
                runs += 1;
            }
            total += count as u64 * u64::from(sum[0]);
            useful += if sum[0] > 0 { count } else { 0 };
        }
        let goal = room.max(useful / 2);
        // The highest price that keeps enough is near a quarter of the mean. A price of 1 keeps the most.
        let mean = (total / useful.max(1) as u64) as u32;
        let (mut low, mut high) = (if useful > room { (mean / 8).max(1) } else { 1 }, 0);
        let i = loop {
            let step = if high > 0 { (high - low).div_ceil(4) } else { low };
            let prices = [0, 1, 2, 3].map(|i| (low + i * step).min(1 << 30));
            let kept = choose(&mut votes[..runs], prices);
            match kept.iter().rposition(|&kept| kept >= goal) {
                Some(i) if kept[i] <= goal + goal / 4 || step <= 1 + low / 16 => break i,
                Some(i) => (low, high) = (prices[i], prices.get(i + 1).copied().unwrap_or(high)),
                None if low > 1 => (low, high) = (1, low),
                None => break 0,
            }
        };
        keep(votes, runs, i, &mut self.data[..len], goal)
    }

    /// The tables of a dictionary of `size` bytes for frames after its content, the first `len` bytes of the data. `seen`
    /// counts the distances that the frames use first.
    #[expect(clippy::cast_possible_truncation, reason = "a dictionary has at most 2^19 bytes")]
    fn tables(
        &mut self,
        settings: &Settings,
        len: usize,
        size: usize,
        offsets: [usize; 3],
        seen: &mut [u32],
    ) -> Tables {
        // Each literal and each code occurs, so that each message can use the tables. The longest offset reaches the start
        // of the dictionary from the end of the first block.
        let codes = [(size + BLOCK_MAX).ilog2() as usize + 1, 53, 36];
        let mut fields = codes.map(|codes| {
            let mut counts = [0; 64];
            counts[..codes].fill(1);
            counts
        });
        let mut literals = [1; 256];
        let mut bits = 0;
        seen.fill(0);
        self.parse(settings, len, offsets, REPLACED_MAX, |_, sequences, bytes| {
            for &byte in bytes {
                literals[usize::from(byte)] += 1;
            }
            for &[value, lengths] in sequences {
                let codes = [
                    offset_code(value),
                    match_code(lengths >> LITERAL_BITS),
                    literal_code(lengths & LITERALS),
                ];
                for (counts, code) in fields.iter_mut().zip(codes) {
                    counts[code] += 1;
                }
                bits += codes[0] as u64 + u64::from(ML_EXTRA[codes[1]] + LL_EXTRA[codes[2]]);
            }
            let new = matches(sequences, len, offsets).filter(|found| found.value > 3);
            for found in new.take(3) {
                if let Some(count) = seen.get_mut(found.distance) {
                    *count += 1;
                }
            }
        });
        let mut header = [0; HEADER_MAX];
        header[..4].copy_from_slice(&DICTIONARY_MAGIC.to_le_bytes());

        // A codeword has at most 11 bits, and each one past the limit makes others longer. With a floor of 1.25 times the
        // share of 11 bits, few pass it.
        let floor = 5 * literals.iter().sum::<u32>() / (4 << 11);
        let mut lens = [0; 256];
        let mut ranking = Ranking::NEW;
        ranking.rank(&literals.map(|count| count.max(floor)), &mut [0; 256]);
        ranking.lengths(11, &mut lens);
        if lens == [8; 256] {
            // The format has no tree of equal codewords.
            [lens[0], lens[1], lens[2]] = [7, 9, 9];
        }
        let mut sizes = [0; 16];
        for (&len, &count) in lens.iter().zip(&literals) {
            sizes[usize::from(len)] += 1;
            bits += u64::from(count) * u64::from(len);
        }
        let end = describe_tree(&lens, &sizes, 255, &mut Table::new(&[0; 64]), &mut header, 8);
        let mut end = end.expect("a tree of 256 codewords takes at most 95 bytes");
        for ((counts, codes), log) in fields.iter().zip(codes).zip([8, 9, 9]) {
            let counts = &counts[..codes];
            let norm = &normalize(counts, counts.iter().sum(), log)[..codes];
            end = describe(norm, log, &mut header, end);
            bits += cost(counts, norm, log) / 512;
        }
        for offset in offsets {
            header[end..end + 4].copy_from_slice(&(offset as u32).to_le_bytes());
            end += 4;
        }

        let mut firsts = OFFSETS;
        for first in &mut firsts {
            if let Some(most) = (0..seen.len()).max_by_key(|&distance| seen[distance])
                && seen[most] > 0
            {
                (*first, seen[most]) = (most, 0);
            }
        }
        Tables {
            header,
            end,
            bits,
            firsts,
        }
    }
}

/// A match of a sample.
struct Match {
    at: usize,
    /// The offset value of the format, and the distance that it gives.
    value: u32,
    distance: usize,
    length: usize,
}

impl Match {
    /// About what the match takes, in eighths of a bit.
    const fn bits(&self) -> u32 {
        MATCH + 8 * self.value.ilog2()
    }
}

/// The matches of a sample that starts at `at`, with the distances `offsets`.
#[expect(clippy::cast_possible_truncation, reason = "a dictionary has at most 2^19 bytes")]
fn matches(sequences: &[Sequence], mut at: usize, offsets: [usize; 3]) -> impl Iterator<Item = Match> {
    let mut last = offsets.map(|offset| offset as u32);
    sequences.iter().map(move |&[value, lengths]| {
        let literals = lengths & LITERALS;
        last = next(last, value, literals == 0);
        let found = Match {
            at: at + literals as usize,
            value,
            distance: last[0] as usize,
            length: (lengths >> LITERAL_BITS) as usize + 3,
        };
        at = found.at + found.length;
        found
    })
}

/// Adds the votes of a sample after a pool, the first `len` bytes of the data. `costs` has what the bytes of the sample take
/// without a dictionary. A vote is a change from its byte on: of what each byte saves, and of what a cut before it takes.
#[expect(clippy::cast_possible_truncation, reason = "a match has at most 2^15 bytes")]
fn vote(votes: &mut [[u32; 2]], len: usize, matches: impl Iterator<Item = Match>, costs: &[u8]) {
    // The last three distances, and the end of the last match of each.
    let mut last = [(0, 0); 3];
    for found in matches {
        let Match {
            at, distance, length, ..
        } = found;
        let place = last.iter().position(|last| last.0 == distance);
        // A cut in the match adds a match. So does a cut between it and the last match of its distance.
        let cut = place.map_or(at + 1, |i| last[i].1);
        last[..=place.unwrap_or(2)].rotate_right(1);
        last[0] = (distance, at + length);
        let from = at - distance;
        if from >= len {
            continue;
        }
        let to = len.min(from + length);
        let costs = &costs[at - len..][..to - from];
        // Without a check for each sum, this is vector code.
        let alone = costs.iter().fold(0u32, |sum, &cost| sum.wrapping_add(cost.into()));
        let saved = alone.saturating_sub(found.bits());
        if saved == 0 {
            continue;
        }
        // Each byte has an equal share, in units of 1/64 bits.
        let share = 8 * saved / (to - from) as u32;
        for (i, from, change) in [(0, from, share), (1, cut - distance, CUT)] {
            votes[from][i] = votes[from][i].wrapping_add(change);
            votes[to][i] = votes[to][i].wrapping_sub(change);
        }
    }
}

/// Finds the ranges that save the most above a price for each byte, for each of four prices. The low bits of a cut tell at
/// which prices a range starts or ends before the byte. In a run, the best place for that is the first byte or the last one.
/// Gives the bytes in the ranges.
#[expect(clippy::cast_possible_wrap, reason = "votes and prices are at most 2^30")]
fn choose(runs: &mut [[u32; 2]], prices: [u32; 4]) -> [usize; 4] {
    // Dynamic programming: how much more the ranges save so far when the last one is open, and their bytes when it is open
    // and when it is not.
    let mut lead = [-1; 4];
    let (mut open, mut closed) = ([0u32; 4], [0u32; 4]);
    let (mut gain, mut cost) = ([0i32; 4], 0);
    for [saved, cut] in runs {
        if *cut & LAST > 0 {
            let more = *saved - 2;
            for i in 0..4 {
                open[i] += more;
                let far = gain[i].saturating_mul(more as i32).saturating_add(lead[i]);
                lead[i] = far.clamp(gain[i] - cost, gain[i] + cost);
            }
        } else {
            cost = (*cut & !0xff) as i32;
            gain = prices.map(|price| *saved as i32 - price as i32);
        }
        let (starts, ends) = (lead.map(|lead| lead < -cost), lead.map(|lead| lead > cost));
        let bits = |marks: [bool; 4]| (0..4).fold(0, |bits, i| bits | u32::from(marks[i]) << i);
        *cut = *cut & !0xff | bits(starts) | bits(ends) << 4;
        for i in 0..4 {
            let before = if starts[i] { closed[i] } else { open[i] };
            closed[i] = if ends[i] { open[i] } else { closed[i] };
            open[i] = before + 1;
            lead[i] = lead[i].clamp(-cost, cost) + gain[i];
        }
    }
    closed.map(|bytes| bytes as usize)
}

/// Moves the ranges of [`choose`] at price `i` to the start of `data`. The ones that save the most for their length are the
/// last, because a short distance takes fewer bits. Gives their bytes, which are at most `goal`.
#[expect(clippy::cast_possible_truncation, reason = "two words hold a range")]
fn keep(votes: &mut [[u32; 2]], runs: usize, i: usize, data: &mut [u8], goal: usize) -> usize {
    // The ranges take the last places. One that does not fit gives several.
    let (mut first, mut end, mut sum) = (votes.len(), 0, 0);
    let (mut at, mut bytes) = (votes.len(), 1);
    for run in (0..runs).rev() {
        let [mut saved, cut] = votes[run];
        // The first place of a run stands for all bytes but the last one.
        let count = replace(&mut bytes, 1);
        if cut & LAST > 0 {
            bytes = saved as usize - 1;
            saved = votes[run - 1][0];
        }
        at -= count;
        let cut = cut >> i;
        if end > 0 {
            sum += count as u64 * u64::from(saved);
            if cut & 1 > 0 || end - at >= goal {
                let mean = 4 * sum / (end - at) as u64;
                let range = mean.isqrt() << 48 | (at as u64) << 24 | end as u64;
                first -= 1;
                votes[first] = [(range >> 32) as u32, range as u32];
                (end, sum) = (if cut & 1 > 0 { 0 } else { at }, 0);
            }
        } else if cut & 16 > 0 {
            (end, sum) = (at, 0);
        }
    }
    let (free, ranges) = votes.split_at_mut(first);
    ranges.sort_unstable();
    let free = &mut word_bytes(free.as_flattened_mut())[..goal];
    let mut from = goal;
    for &[high, low] in ranges.iter().rev() {
        let range = u64::from(high) << 32 | u64::from(low);
        let (at, end) = ((range >> 24) as usize & 0xff_ffff, range as usize & 0xff_ffff);
        let n = (end - at).min(from);
        free[from - n..from].copy_from_slice(&data[end - n..end]);
        from -= n;
    }
    data[..goal - from].copy_from_slice(&free[from..]);
    goal - from
}
