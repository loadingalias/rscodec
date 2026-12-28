//! The text of a block: the inverse of the Burrows-Wheeler transform.
//!
//! The transform sorted the block. Each row of the sorted block has one byte of the text, and leads to the row of the
//! byte before it. Each step of this chain is a load that waits for the one before it. So a walk follows several chains
//! at the same time. Marks at regular rows divide the chain into segments, and the segments then go to their places in
//! the text.

use core::{array, hint::cold_path};

use super::{
    block::{BYTE, CODES, word},
    words,
};
use crate::{cache::prefetch_at, stream::word_bytes};

/// The most chains of a walk.
pub(super) const LANES: usize = 32;

/// The rounds of a group. In a group, each lane writes its bytes to a line of its own, from its end to its start.
const LINE: usize = 256;

/// The most rows between two marks.
const GAP_MAX: usize = 256;

/// The rows between two marks of a walk with `LANES` chains through a block of `len` rows. A mark costs the time of
/// some steps. But the last chains of a walk end at different times, and longer segments leave more lanes without work
/// then.
const fn gap(len: usize) -> usize {
    match len >> 10 {
        0..16 => 32,
        16..64 => 64,
        64..256 => 128,
        _ => GAP_MAX,
    }
}

/// A part of the text that one chain gives: the place of its end, its length, and the segment before it in the text.
/// Segment 0 starts at the start row, and segment `k + 1` at mark `k`. A chain can have more segments, and they come
/// after these.
pub(super) type Segment = [u32; 3];

/// The segments of a block of up to `limit` bytes.
pub(super) const fn segments_max(limit: usize) -> usize {
    // A shorter block with a shorter gap has at most 2,048 marks.
    2 + if limit / GAP_MAX > 2048 { limit / GAP_MAX } else { 2048 } + words::chunks_max(limit)
}

/// The words of the memory for the walk through a block of up to `limit` bytes: a base for each code, and a byte for
/// each step of each chain. The last chains end at different times, so some steps give no byte of the text.
pub(super) const fn memory_words(limit: usize) -> usize {
    let walked = CODES + (limit + limit / 8 + 8 * LANES * LINE).div_ceil(4);
    let words = words::memory_words(limit);
    if walked > words { walked } else { words }
}

/// A block before the inverse of its transform.
pub(super) struct Sorted<'w> {
    /// The entry of each row.
    pub(super) rows: &'w mut [u32],
    /// For each byte value, the number that turns an entry with it into the row before it in the text.
    pub(super) bases: &'w [u32; 256],
    /// The row of the last byte of the text.
    pub(super) start: usize,
}

/// Replaces the rows of a block by its text, which has a byte for each row. The rows of its `strips` have no entries
/// yet.
///
/// The walk goes from the last byte of the text to the first.
pub(super) fn invert(
    block: &mut Sorted<'_>,
    strips: usize,
    limit: usize,
    segments: &mut [Segment],
    memory: &mut [u32],
) {
    let len = block.rows.len();
    let gap = gap(len);
    let period = if len >= 4096 && words::walk(block, gap, strips, limit, segments, memory) {
        let walked = &word_bytes(memory)[words::WALKED..];
        let copy = |to: &mut [u8], end: usize| to.copy_from_slice(&walked[end - to.len()..end]);
        Some(join(segments, len.div_ceil(gap), word_bytes(block.rows), copy))
    } else {
        words::write(block.rows, words::strips(memory, limit, strips));
        // The rows of a small block are in a cache near the CPU. So fewer chains fill the time of a step, and they need
        // fewer marks.
        match len {
            0..256 => None,
            256..2048 => walk_and_join::<4>(block, 64, segments, memory),
            2048..8192 => walk_and_join::<8>(block, 128, segments, memory),
            8192..131_072 => walk_and_join::<16>(block, 256, segments, memory),
            _ => walk_and_join::<LANES>(block, gap, segments, memory),
        }
    };
    let mut period = period.unwrap_or_else(|| {
        let walked = word_bytes(memory);
        let period = walk(block, &mut walked[..len]);
        word_bytes(block.rows)[..period].copy_from_slice(&walked[len - period..len]);
        period
    });
    // The rows of a text that repeats are several cycles, and the walk went through one of them.
    let text = &mut word_bytes(block.rows)[..len];
    while period < len {
        let count = period.min(len - period);
        text.copy_within(..count, period);
        period += count;
    }
}

/// Walks with several chains. Gives the length of the text, which repeats in a longer block, or `None` if the walk ends
/// early.
fn walk_and_join<const LANES: usize>(
    block: &mut Sorted<'_>,
    gap: usize,
    segments: &mut [Segment],
    memory: &mut [u32],
) -> Option<usize> {
    // An entry can hold each code. So a base for each code spares a check for each step.
    let (bases, walked) = memory.split_first_chunk_mut::<CODES>()?;
    bases[..block.bases.len()].copy_from_slice(block.bases);
    let walked = word_bytes(walked);
    let marks = block.rows.len().div_ceil(gap);
    walk_lanes::<LANES>(block.rows, bases, block.start, gap, segments, walked).then(|| {
        join(segments, marks, word_bytes(block.rows), |to, end| {
            let (mut round, lane, mut left) = (end / LANES, end % LANES, to.len());
            while left > 0 {
                // The part of the segment in one line.
                let part = (LINE - round % LINE).min(left);
                let line = &walked[(round / LINE * LANES + lane) * LINE..][..LINE - round % LINE];
                to[left - part..left].copy_from_slice(&line[line.len() - part..]);
                left -= part;
                round += part;
            }
        })
    })
}

/// Follows the chain from the start row until it comes back. Its bytes are then at the end of `text`. Gives their
/// count.
fn walk(block: &Sorted<'_>, text: &mut [u8]) -> usize {
    let mut row = block.start;
    for (count, byte) in (1..).zip(text.iter_mut().rev()) {
        let entry = block.rows[row];
        [*byte, ..] = (entry >> BYTE).to_le_bytes();
        row = entry.wrapping_add(block.bases[usize::from(*byte)]) as usize;
        if row == block.start {
            return count;
        }
    }
    text.len()
}

/// Follows a chain from the start row and from each mark, up to the next mark. A round gives one byte of each chain.
/// Gives `false` if the chain from the start row meets no mark, or if the memory of the walk ends first.
fn walk_lanes<const LANES: usize>(
    rows: &[u32],
    bases: &[u32; CODES],
    start: usize,
    gap: usize,
    segments: &mut [Segment],
    walked: &mut [u8],
) -> bool {
    let count = 1 + rows.len().div_ceil(gap);
    let mark = |segment: usize| word((segment - 1) * gap);
    let inside = word(gap - 1);
    // A lane without a segment follows the first chain.
    let mut chains: [u32; LANES] = array::from_fn(|lane| {
        if (1..count).contains(&lane) {
            mark(lane)
        } else {
            word(start)
        }
    });
    let mut held: [usize; LANES] = array::from_fn(|lane| lane);
    let mut from = [0; LANES];
    let (mut started, mut open) = (LANES, count);
    let groups = walked.as_chunks_mut::<LINE>().0.as_chunks_mut::<LANES>().0;
    for (group, lines) in groups.iter_mut().enumerate() {
        for at in (0..LINE).rev() {
            macro_rules! steps {
                ($($lane:literal)*) => {$(if $lane < LANES {
                    let entry = rows[chains[$lane] as usize];
                    let code = entry >> BYTE;
                    [lines[$lane][at], ..] = code.to_le_bytes();
                    let mut row = entry.wrapping_add(bases[code as usize]);
                    if row & inside == 0 {
                        cold_path();
                        if held[$lane] < count {
                            let round = (group + 1) * LINE - at;
                            let next = 1 + row as usize / gap;
                            segments[held[$lane]] = [from[$lane] * LANES + $lane, round - from[$lane], next].map(word);
                            open -= 1;
                            from[$lane] = round;
                            held[$lane] = started;
                            if started < count {
                                row = mark(started);
                                started += 1;
                            }
                        }
                    }
                    chains[$lane] = row;
                    // With fewer chains, the rows are in a cache near the CPU.
                    if LANES > 8 {
                        prefetch_at(rows, row as usize);
                    }
                })*};
            }
            steps!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31);
            if open == 0 {
                return true;
            }
        }
    }
    false
}

/// Writes the segments in the order of the text: `copy` gives the bytes before a place. Gives the length of the text,
/// which repeats in a longer block.
fn join(segments: &[Segment], marks: usize, text: &mut [u8], copy: impl Fn(&mut [u8], usize)) -> usize {
    let mut first = segments[0][2];
    // The next mark after the start row. The segments before it are only the end of the text.
    while first as usize > marks {
        first = segments[first as usize][2];
    }
    let (mut period, mut segment) = (0, first);
    loop {
        let [_, len, next] = segments[segment as usize];
        period += len as usize;
        segment = next;
        if segment == first {
            break;
        }
    }
    // The chain of the last segment goes on through the start row, so the text has only its first bytes.
    let (mut left, mut segment) = (period, 0);
    while left > 0 {
        let [end, len, next] = segments[segment as usize];
        let len = left.min(len as usize);
        copy(&mut text[left - len..left], end as usize);
        left -= len;
        segment = next;
    }
    period
}

/// Restores the text of a randomized block. Writers before bzip2 0.9.5 changed one bit of some bytes of the text, at
/// distances from a fixed table, so that the block sort had no long repeats.
pub(super) fn restore(text: &mut [u8]) {
    let mut start = 0;
    for distance in DISTANCES.iter().cycle() {
        let distance = usize::from(*distance);
        let Some(byte) = text.get_mut(start + distance - 2) else {
            return;
        };
        *byte ^= 1;
        start += distance;
    }
}

/// The distances between the changed bytes of a randomized block, from bzip2 1.0.8.
#[rustfmt::skip]
const DISTANCES: [u16; 512] = [
    619, 720, 127, 481, 931, 816, 813, 233, 566, 247, 985, 724, 205, 454, 863, 491, 741, 242, 949, 214, 733, 859, 335,
    708, 621, 574, 73, 654, 730, 472, 419, 436, 278, 496, 867, 210, 399, 680, 480, 51, 878, 465, 811, 169, 869, 675,
    611, 697, 867, 561, 862, 687, 507, 283, 482, 129, 807, 591, 733, 623, 150, 238, 59, 379, 684, 877, 625, 169, 643,
    105, 170, 607, 520, 932, 727, 476, 693, 425, 174, 647, 73, 122, 335, 530, 442, 853, 695, 249, 445, 515, 909, 545,
    703, 919, 874, 474, 882, 500, 594, 612, 641, 801, 220, 162, 819, 984, 589, 513, 495, 799, 161, 604, 958, 533, 221,
    400, 386, 867, 600, 782, 382, 596, 414, 171, 516, 375, 682, 485, 911, 276, 98, 553, 163, 354, 666, 933, 424, 341,
    533, 870, 227, 730, 475, 186, 263, 647, 537, 686, 600, 224, 469, 68, 770, 919, 190, 373, 294, 822, 808, 206, 184,
    943, 795, 384, 383, 461, 404, 758, 839, 887, 715, 67, 618, 276, 204, 918, 873, 777, 604, 560, 951, 160, 578, 722,
    79, 804, 96, 409, 713, 940, 652, 934, 970, 447, 318, 353, 859, 672, 112, 785, 645, 863, 803, 350, 139, 93, 354, 99,
    820, 908, 609, 772, 154, 274, 580, 184, 79, 626, 630, 742, 653, 282, 762, 623, 680, 81, 927, 626, 789, 125, 411,
    521, 938, 300, 821, 78, 343, 175, 128, 250, 170, 774, 972, 275, 999, 639, 495, 78, 352, 126, 857, 956, 358, 619,
    580, 124, 737, 594, 701, 612, 669, 112, 134, 694, 363, 992, 809, 743, 168, 974, 944, 375, 748, 52, 600, 747, 642,
    182, 862, 81, 344, 805, 988, 739, 511, 655, 814, 334, 249, 515, 897, 955, 664, 981, 649, 113, 974, 459, 893, 228,
    433, 837, 553, 268, 926, 240, 102, 654, 459, 51, 686, 754, 806, 760, 493, 403, 415, 394, 687, 700, 946, 670, 656,
    610, 738, 392, 760, 799, 887, 653, 978, 321, 576, 617, 626, 502, 894, 679, 243, 440, 680, 879, 194, 572, 640, 724,
    926, 56, 204, 700, 707, 151, 457, 449, 797, 195, 791, 558, 945, 679, 297, 59, 87, 824, 713, 663, 412, 693, 342, 606,
    134, 108, 571, 364, 631, 212, 174, 643, 304, 329, 343, 97, 430, 751, 497, 314, 983, 374, 822, 928, 140, 206, 73,
    263, 980, 736, 876, 478, 430, 305, 170, 514, 364, 692, 829, 82, 855, 953, 676, 246, 369, 970, 294, 750, 807, 827,
    150, 790, 288, 923, 804, 378, 215, 828, 592, 281, 565, 555, 710, 82, 896, 831, 547, 261, 524, 462, 293, 465, 502,
    56, 661, 821, 976, 991, 658, 869, 905, 758, 745, 193, 768, 550, 608, 933, 378, 286, 215, 979, 792, 961, 61, 688,
    793, 644, 986, 403, 106, 366, 905, 644, 372, 567, 466, 434, 645, 210, 389, 550, 919, 135, 780, 773, 635, 389, 707,
    100, 626, 958, 165, 504, 920, 176, 193, 713, 857, 265, 203, 50, 668, 108, 645, 990, 626, 197, 510, 357, 358, 850,
    858, 364, 936, 638,
];
