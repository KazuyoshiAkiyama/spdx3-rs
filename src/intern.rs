// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Gives equal strings one number.

use std::hash::{BuildHasher, DefaultHasher, Hasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::limits::{STRINGS, TEXT_BYTES};
use crate::read::{Limit, ReadError};

static SEED: AtomicU64 = AtomicU64::new(0);

/// Makes the hashes of all documents that are read or opened after the call depend on a secret number.
///
/// Whoever knows the hashes can write a document that takes very long to read. On most targets the standard library has random keys that prevent this.
/// On `wasm32-unknown-unknown` it has none, so a program there should give a random number before it reads a document of a stranger.
pub fn set_hash_seed(seed: u64) {
    SEED.store(seed, Ordering::Relaxed);
}

/// A hasher that has read the seed.
fn seeded(state: &RandomState) -> DefaultHasher {
    let mut hasher = state.build_hasher();
    hasher.write_u64(SEED.load(Ordering::Relaxed));
    hasher
}

/// Finds numbers from 0 on by the hash of what they stand for.
#[derive(Clone)]
pub struct Table {
    seeded: DefaultHasher,
    /// Code + 1 at the first free place from its hash on, or 0. At most half full, and its length is a power of 2.
    places: Vec<u32>,
}

impl Table {
    /// With room for `count` codes before it grows.
    pub fn new(count: usize) -> Table {
        Table {
            seeded: seeded(&RandomState::new()),
            places: vec![0; (count * 2).next_power_of_two()],
        }
    }

    pub fn hash(&self, text: &[u8], beside: u32) -> u32 {
        let mut hasher = self.seeded.clone();
        hasher.write_u32(beside);
        hasher.write(text);
        hasher.finish() as u32
    }

    /// Of several codes that fit, the one that was entered first.
    pub fn find(&self, hash: u32, fits: impl Fn(u32) -> bool) -> Option<u32> {
        let mask = self.places.len() - 1;
        let mut at = hash as usize & mask;
        loop {
            let code = self.places[at].checked_sub(1)?;
            if fits(code) {
                return Some(code);
            }
            at = (at + 1) & mask;
        }
    }

    /// Enters the next code. `hash_of` gives the hash of each code up to it.
    pub fn enter(&mut self, code: u32, mut hash_of: impl FnMut(&Table, u32) -> u32) {
        let mut from = code;
        if (code as usize + 1) * 2 > self.places.len() {
            self.places = vec![0; self.places.len() * 2];
            from = 0;
        }
        let mask = self.places.len() - 1;
        for code in from..=code {
            let mut at = hash_of(self, code) as usize & mask;
            while self.places[at] != 0 {
                at = (at + 1) & mask;
            }
            self.places[at] = code + 1;
        }
    }
}

/// Distinct pairs of a string and a word beside it. Their codes count up from 0 in the order of the first use.
#[derive(Clone)]
pub struct Interner {
    table: Table,
    bytes: Vec<u8>,
    /// Where each string starts in `bytes`, and where the last one ends.
    starts: Vec<u32>,
    besides: Vec<u32>,
    hashes: Vec<u32>,
    max_strings: usize,
    max_bytes: usize,
}

impl Interner {
    pub fn new() -> Interner {
        Interner {
            table: Table::new(512),
            bytes: Vec::new(),
            starts: vec![0],
            besides: Vec::new(),
            hashes: Vec::new(),
            max_strings: STRINGS,
            max_bytes: TEXT_BYTES,
        }
    }

    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    pub fn text(&self, code: u32) -> &[u8] {
        let code = code as usize;
        &self.bytes[self.starts[code] as usize..self.starts[code + 1] as usize]
    }

    pub fn beside(&self, code: u32) -> u32 {
        self.besides[code as usize]
    }

    fn search(&self, hash: u32, text: &[u8], beside: u32) -> Option<u32> {
        self.table.find(hash, |code| {
            self.hashes[code as usize] == hash
                && self.beside(code) == beside
                && self.text(code) == text
        })
    }

    /// The code of the pair, if it has one.
    pub fn find(&self, text: &[u8], beside: u32) -> Option<u32> {
        self.search(self.table.hash(text, beside), text, beside)
    }

    /// The code of the pair, which is new if the pair is. After an error nothing has changed.
    pub fn code(&mut self, text: &[u8], beside: u32) -> Result<u32, ReadError> {
        let hash = self.table.hash(text, beside);
        if let Some(code) = self.search(hash, text, beside) {
            return Ok(code);
        }
        if self.len() == self.max_strings {
            return Err(ReadError::TooLarge(Limit::Strings));
        }
        // Where addresses have 32 bits, the memory ends before `max_bytes`.
        if text.len() > self.max_bytes - self.bytes.len()
            || self.bytes.try_reserve(text.len()).is_err()
        {
            return Err(ReadError::TooLarge(Limit::TextBytes));
        }
        self.bytes.extend_from_slice(text);
        self.starts.push(self.bytes.len() as u32);
        self.besides.push(beside);
        self.hashes.push(hash);
        let code = self.len() as u32 - 1;
        self.table.enter(code, |_, code| self.hashes[code as usize]);
        Ok(code)
    }

    /// Takes away all pairs but the first `count`.
    pub fn truncate(&mut self, count: usize) {
        if count == self.len() {
            return;
        }
        self.bytes.truncate(self.starts[count] as usize);
        self.starts.truncate(count + 1);
        self.besides.truncate(count);
        self.hashes.truncate(count);
        self.table.places.fill(0);
        for code in 0..count as u32 {
            self.table.enter(code, |_, code| self.hashes[code as usize]);
        }
    }

    /// The bytes of all strings, where each starts and the last one ends, and the words beside them.
    pub fn into_parts(self) -> (Vec<u8>, Vec<u32>, Vec<u32>) {
        (self.bytes, self.starts, self.besides)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_keeps_its_code_and_codes_count_up() {
        let mut codes = Interner::new();
        let words: Vec<_> = (0..5_000).map(|n| format!("word {n}")).collect();
        for _ in 0..2 {
            for (code, word) in (0..).step_by(2).zip(&words) {
                assert_eq!(codes.code(word.as_bytes(), 7), Ok(code));
                assert_eq!(codes.code(word.as_bytes(), 8), Ok(code + 1));
            }
        }
        assert_eq!(codes.len(), 10_000);
        assert_eq!(
            (codes.text(9_999), codes.beside(9_999)),
            (&b"word 4999"[..], 8)
        );
        assert_eq!(codes.code(b"", 0), Ok(10_000));
        assert_eq!(codes.text(10_000), b"");

        codes.truncate(3);
        assert_eq!(codes.find(b"word 1", 7), Some(2));
        assert_eq!(codes.find(b"word 1", 8), None);
        assert_eq!(codes.code(b"word 9", 7), Ok(3));
        assert_eq!((codes.len(), codes.text(3)), (4, &b"word 9"[..]));
    }

    /// Among 300,000 hashes of 32 bits about 10 pairs are equal.
    #[test]
    fn equal_hashes_do_not_join_what_differs() {
        let mut codes = Interner::new();
        for n in 0..300_000u32 {
            assert_eq!(codes.code(b"x", n), Ok(n));
        }
        let mut codes = Interner::new();
        for n in 0..300_000u32 {
            assert_eq!(codes.code(&n.to_le_bytes(), 0), Ok(n));
        }
    }

    #[test]
    fn the_hashes_depend_on_the_seed() {
        // `wasm32-unknown-unknown` has the same state in each run.
        let state = RandomState::new();
        let hash = |seed| {
            set_hash_seed(seed);
            seeded(&state).finish()
        };
        assert_eq!(hash(1), hash(1));
        assert_ne!(hash(1), hash(2));
    }

    #[test]
    fn past_a_limit_comes_an_error_and_no_wrong_text() {
        let mut codes = Interner {
            max_strings: 3,
            max_bytes: 10,
            ..Interner::new()
        };
        assert_eq!(codes.code(b"123456", 0), Ok(0));
        let too_long = Err(ReadError::TooLarge(Limit::TextBytes));
        assert_eq!(codes.code(b"abcde", 0), too_long);
        assert_eq!(codes.code(b"abcd", 0), Ok(1));
        assert_eq!(codes.code(b"a", 0), too_long);
        assert_eq!(codes.code(b"", 0), Ok(2));
        assert_eq!(codes.code(b"", 1), Err(ReadError::TooLarge(Limit::Strings)));
        assert_eq!(codes.code(b"123456", 0), Ok(0));
        assert_eq!(
            [0, 1, 2].map(|code| codes.text(code)),
            [&b"123456"[..], b"abcd", b""]
        );
    }
}
