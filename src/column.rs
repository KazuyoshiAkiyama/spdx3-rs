// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Numbers, links and bits in little memory. Nothing here knows SPDX.

use std::ops::Range;

/// The most numbers in a `Column` or entries in `Links`. Below it, their offsets fit into the bits.
pub const MAX: usize = 0x0fff_ffff;

const BLOCK: usize = 128;

/// Numbers in blocks of 128. A block holds its smallest number, and what each number is above it in as many bits as the largest needs.
pub struct Column {
    /// The smallest number. Then, from bit 6 on, where the bits start in units of 16 bytes, and below it the width.
    blocks: Vec<[u32; 2]>,
    bits: Vec<u8>,
}

/// Makes a `Column`.
pub struct Packer {
    column: Column,
    open: [u32; BLOCK],
    length: usize,
}

impl Packer {
    pub fn new() -> Packer {
        let column = Column {
            blocks: Vec::new(),
            bits: Vec::new(),
        };
        Packer {
            column,
            open: [0; BLOCK],
            length: 0,
        }
    }

    #[inline(always)]
    pub fn push(&mut self, number: u32) {
        self.open[self.length] = number;
        self.length += 1;
        if self.length == BLOCK {
            self.close_block();
        }
    }

    #[inline(never)]
    fn close_block(&mut self) {
        let numbers = &self.open[..self.length];
        let low = numbers.iter().copied().min().unwrap_or(0);
        let all = numbers.iter().fold(0, |all, number| all | (number - low));
        let width = 32 - all.leading_zeros();
        let start = self.column.bits.len() as u32 / 16;
        self.column.blocks.push([low, start << 6 | width]);
        let mut bits = [0; BLOCK * 4 + 8];
        let (mut word, mut filled, mut at) = (0u64, 0, 0);
        for number in numbers {
            word |= u64::from(number - low) << filled;
            bits[at..at + 8].copy_from_slice(&word.to_le_bytes());
            filled += width;
            if filled >= 32 {
                word >>= 32;
                filled -= 32;
                at += 4;
            }
        }
        self.column
            .bits
            .extend_from_slice(&bits[..at + filled.div_ceil(8) as usize]);
        self.length = 0;
    }

    pub fn finish(mut self) -> Column {
        if self.length > 0 {
            self.close_block();
        }
        // `get` reads 8 bytes at once.
        self.column.bits.extend([0; 8]);
        self.column.bits.shrink_to_fit();
        self.column.blocks.shrink_to_fit();
        self.column
    }
}

impl FromIterator<u32> for Column {
    fn from_iter<I: IntoIterator<Item = u32>>(numbers: I) -> Column {
        let mut packer = Packer::new();
        numbers.into_iter().for_each(|number| packer.push(number));
        packer.finish()
    }
}

/// How far a number can be above the smallest of its block.
#[inline(always)]
fn span(head: u32) -> u32 {
    ((1u64 << (head & 63)) - 1) as u32
}

impl Column {
    #[inline(always)]
    pub fn get(&self, at: usize) -> u32 {
        let [low, head] = self.blocks[at / BLOCK];
        let bit = at % BLOCK * (head & 63) as usize;
        let from = (head >> 6) as usize * 16 + bit / 8;
        let word = u64::from_le_bytes(self.bits[from..from + 8].try_into().unwrap());
        low + ((word >> (bit % 8)) as u32 & span(head))
    }

    /// The numbers at a place and at the next one, as the start and the end of a string.
    #[inline(always)]
    pub fn range(&self, at: usize) -> Range<usize> {
        self.get(at) as usize..self.get(at + 1) as usize
    }

    /// How many numbers it has, at most 127 too many.
    pub fn about(&self) -> usize {
        self.blocks.len() * BLOCK
    }

    /// `places` in parts that lie in one block, each with bounds of its numbers.
    pub fn parts(&self, places: Range<usize>) -> impl Iterator<Item = (Range<usize>, u32, u32)> {
        (places.start / BLOCK..places.end.div_ceil(BLOCK)).map(move |block| {
            let [low, head] = self.blocks[block];
            let part = (block * BLOCK).max(places.start)..((block + 1) * BLOCK).min(places.end);
            (part, low, low.saturating_add(span(head)))
        })
    }

    /// The numbers of a part from `parts`. This is faster than `get` for each.
    #[inline(always)]
    pub fn numbers(&self, part: Range<usize>) -> impl Iterator<Item = u32> {
        let [low, head] = self.blocks[part.start / BLOCK];
        let (width, span) = ((head & 63) as usize, span(head));
        let bits = &self.bits[(head >> 6) as usize * 16..];
        let first = part.start % BLOCK * width;
        (0..part.len()).map(move |at| {
            let bit = first + at * width;
            let word = u64::from_le_bytes(bits[bit / 8..bit / 8 + 8].try_into().unwrap());
            low + ((word >> (bit % 8)) as u32 & span)
        })
    }

    /// Whether the numbers at `places` are all the same.
    pub fn is_constant(&self, places: Range<usize>) -> bool {
        let first = self.get(places.start);
        self.parts(places).all(|(part, low, high)| {
            low == high && low == first || self.numbers(part).all(|number| number == first)
        })
    }

    /// For ascending numbers: the last place in `places` whose number is not above `number`. The first one's is not.
    pub fn place_of(&self, number: u32, places: Range<usize>) -> usize {
        let Range { mut start, mut end } = places;
        // Often the place is near.
        for _ in 0..4 {
            if start + 1 == end || self.get(start + 1) > number {
                return start;
            }
            start += 1;
        }
        let block = self.blocks.partition_point(|&[low, _]| low <= number) - 1;
        start = start.max(block * BLOCK);
        end = end.min((block + 1) * BLOCK);
        while start + 1 < end {
            let middle = (start + end) / 2;
            if self.get(middle) <= number {
                start = middle;
            } else {
                end = middle;
            }
        }
        start
    }
}

/// The nodes that belong to each id, ascending, each with a code. The first node is stored as its distance from the id, a later one as its distance from the one before.
pub struct Links {
    starts: Column,
    bytes: Vec<u8>,
    code_bits: u32,
}

const NOTHING: u32 = u32::MAX;

/// Counts the bytes for each id while `written` is None, and writes them after that.
pub struct Entries {
    last: Vec<u32>,
    at: Vec<u32>,
    /// Where the bytes of each id start, and the bytes.
    written: Option<(Column, Vec<u8>)>,
    code_bits: u32,
}

impl Entries {
    #[inline(always)]
    pub fn add(&mut self, id: u32, node: u32, code: u32) {
        let distance = match std::mem::replace(&mut self.last[id as usize], node) {
            NOTHING => fold(i64::from(node) - i64::from(id)),
            last => u64::from(node - last),
        };
        let mut value = distance << self.code_bits | u64::from(code);
        let at = &mut self.at[id as usize];
        let Some((_, bytes)) = &mut self.written else {
            *at += (64 - (value | 1).leading_zeros()).div_ceil(7);
            return;
        };
        while value > 127 {
            bytes[*at as usize] = value as u8 | 128;
            *at += 1;
            value >>= 7;
        }
        bytes[*at as usize] = value as u8;
        *at += 1;
    }

    /// To count first. The nodes of an id come in ascending order.
    pub fn new(ids: usize, code_bits: u32) -> Entries {
        Entries {
            last: vec![NOTHING; ids],
            at: vec![0; ids],
            written: None,
            code_bits,
        }
    }

    /// After all entries were added once, the same are added again. After the second time it gives the links.
    pub fn end(&mut self) -> Option<Links> {
        if let Some((starts, bytes)) = self.written.take() {
            return Some(Links {
                starts,
                bytes,
                code_bits: self.code_bits,
            });
        }
        let mut starts = Packer::new();
        let mut sum = 0;
        for at in &mut self.at {
            starts.push(sum);
            sum += std::mem::replace(at, sum);
        }
        starts.push(sum);
        self.last.fill(NOTHING);
        self.written = Some((starts.finish(), vec![0; sum as usize]));
        None
    }
}

impl Links {
    /// Nothing for no id.
    pub fn get(&self, id: Option<u32>) -> impl Iterator<Item = (u32, u32)> {
        let bytes = id.map_or(0..0, |id| self.starts.range(id as usize));
        let mut bytes = self.bytes[bytes].iter();
        let mut last = None;
        std::iter::from_fn(move || {
            let (mut value, mut shift) = (0, 0);
            loop {
                let byte = *bytes.next()?;
                value |= u64::from(byte & 127) << shift;
                shift += 7;
                if byte < 128 {
                    break;
                }
            }
            let distance = value >> self.code_bits;
            let node = match last {
                None => (i64::from(id?) + unfold(distance)) as u32,
                Some(last) => last + distance as u32,
            };
            last = Some(node);
            Some((node, (value & ((1 << self.code_bits) - 1)) as u32))
        })
    }
}

/// A signed number as one that is small if the distance from 0 is.
pub fn fold(number: i64) -> u64 {
    (number << 1 ^ number >> 63) as u64
}

/// The number that `fold` was given.
pub fn unfold(value: u64) -> i64 {
    (value >> 1) as i64 ^ -((value & 1) as i64)
}

pub struct Bits(Vec<u32>);

impl Bits {
    pub fn new(length: usize) -> Bits {
        Bits(vec![0; length / 32 + 1])
    }

    #[inline(always)]
    pub fn set(&mut self, at: usize) {
        self.0[at / 32] |= 1 << (at % 32);
    }

    #[inline(always)]
    pub fn unset(&mut self, at: usize) {
        self.0[at / 32] &= !(1 << (at % 32));
    }

    /// False past the end.
    #[inline(always)]
    pub fn has(&self, at: usize) -> bool {
        self.0
            .get(at / 32)
            .is_some_and(|word| word >> (at % 32) & 1 != 0)
    }

    pub fn summary(&self) -> Summary {
        let mut count = 0;
        let counts = self.0.iter().map(|&word| {
            count += u32::from(word != 0);
            count
        });
        Summary([0].into_iter().chain(counts).collect())
    }

    pub fn list(&self) -> Vec<u32> {
        let mut found = Vec::new();
        for (at, &word) in (0..).zip(&self.0) {
            let mut left = word;
            while left != 0 {
                found.push(at * 32 + left.trailing_zeros());
                left &= left - 1;
            }
        }
        found
    }
}

/// How many of the first words of `Bits` have a bit that is set.
pub struct Summary(Vec<u32>);

impl Summary {
    /// Whether one of the words with the places `low..=high` has a bit that is set. It takes the same time for each range.
    #[inline(always)]
    pub fn may_have(&self, low: usize, high: usize) -> bool {
        let count = |words: usize| self.0[words.min(self.0.len() - 1)];
        count(high / 32 + 1) > count(low / 32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::Random;

    #[test]
    fn a_column_gives_its_numbers_back() {
        let mut random = Random(6);
        for length in [0, 1, 127, 128, 129, 1000] {
            for width in 0..=32 {
                let numbers: Vec<_> = (0..length)
                    .map(|_| (random.next() & ((1 << width) - 1)) as u32)
                    .collect();
                let column: Column = numbers.iter().copied().collect();
                let one_by_one: Vec<_> = (0..length).map(|at| column.get(at)).collect();
                assert_eq!(one_by_one, numbers);
                let from = random.below(length + 1);
                let mut read = Vec::new();
                for (part, low, high) in column.parts(from..length) {
                    let start = read.len();
                    read.extend(column.numbers(part));
                    assert!(read[start..].iter().all(|n| (low..=high).contains(n)));
                }
                assert_eq!(read, numbers[from..]);
            }
        }
    }

    #[test]
    fn the_place_of_a_number_in_ascending_ones() {
        let mut random = Random(7);
        let mut sum = 0;
        let mut next = || {
            sum += random.below(5) as u32;
            sum
        };
        let starts: Vec<u32> = (0..2_000).map(|_| next()).collect();
        let column: Column = starts.iter().copied().collect();
        for _ in 0..5_000 {
            let from = random.below(starts.len());
            let number = starts[from] + random.below(6_000) as u32;
            let expected = starts.partition_point(|&start| start <= number) - 1;
            assert_eq!(column.place_of(number, from..starts.len()), expected);
        }
    }

    #[test]
    fn links_give_their_entries_back() {
        let mut random = Random(8);
        for code_bits in 0..9 {
            let mut entries: Vec<_> = (0..3_000)
                .map(|_| {
                    let end = [50, MAX][random.below(2)];
                    let node = random.below(end);
                    let code = random.below(1 << code_bits);
                    (random.below(300) as u32, node as u32, code as u32)
                })
                .collect();
            entries.sort_by_key(|&(_, node, _)| node);
            let each = |to: &mut Entries| {
                entries
                    .iter()
                    .for_each(|&(id, node, code)| to.add(id, node, code));
            };
            let mut to = Entries::new(301, code_bits);
            each(&mut to);
            assert!(to.end().is_none());
            each(&mut to);
            let links = to.end().unwrap();
            for id in 0..301 {
                let expected = entries.iter().filter(|entry| entry.0 == id);
                let expected: Vec<_> = expected.map(|&(_, node, code)| (node, code)).collect();
                assert_eq!(links.get(Some(id)).collect::<Vec<_>>(), expected);
            }
        }
    }

    #[test]
    fn a_summary_misses_no_bit() {
        let mut random = Random(9);
        for _ in 0..2_000 {
            let mut bits = Bits::new(5_000);
            let mut set: Vec<_> = (0..random.below(4)).map(|_| random.below(5_000)).collect();
            set.iter().for_each(|&at| bits.set(at));
            let low = random.below(5_000);
            let high = low + random.below(6_000 - low);
            let any = set.iter().any(|at| (low..=high).contains(at));
            let words = low / 32..=high / 32;
            let near = set.iter().any(|at| words.contains(&(at / 32)));
            assert_eq!(bits.summary().may_have(low, high), near);
            assert!(near || !any);
            set.sort_unstable();
            set.dedup();
            let list: Vec<_> = bits.list().iter().map(|&at| at as usize).collect();
            assert_eq!(list, set);
        }
    }
}
