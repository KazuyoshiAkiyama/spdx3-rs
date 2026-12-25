// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Gives equal strings one number.

use std::hash::{DefaultHasher, Hasher};

use crate::column::MAX;
use crate::read::{Limit, ReadError};

const MAX_BYTES: usize = u32::MAX as usize;

/// Distinct pairs of a string and a word beside it. Their codes count up from 0 in the order of the first use.
#[derive(Clone)]
pub struct Interner {
    /// Has read the seed.
    seeded: DefaultHasher,
    bytes: Vec<u8>,
    /// Where each string starts in `bytes`, and where the last one ends.
    starts: Vec<u32>,
    besides: Vec<u32>,
    hashes: Vec<u32>,
    /// Code + 1 at the first free place from the hash on, or 0. At most half full, and its length is a power of 2.
    table: Vec<u32>,
    max_strings: usize,
    max_bytes: usize,
}

impl Interner {
    /// The seed must be a secret from whoever wrote the input, or equal hashes can be made on purpose.
    pub fn new(seed: u64) -> Interner {
        let mut seeded = DefaultHasher::new();
        seeded.write_u64(seed);
        Interner {
            seeded,
            bytes: Vec::new(),
            starts: vec![0],
            besides: Vec::new(),
            hashes: Vec::new(),
            table: vec![0; 1024],
            max_strings: MAX,
            max_bytes: MAX_BYTES,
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

    fn hash(&self, text: &[u8], beside: u32) -> u32 {
        let mut hasher = self.seeded.clone();
        hasher.write_u32(beside);
        hasher.write(text);
        hasher.finish() as u32
    }

    /// The code of the pair, or the free place in the table where it belongs.
    fn search(&self, hash: u32, text: &[u8], beside: u32) -> Result<u32, usize> {
        let mask = self.table.len() - 1;
        let mut at = hash as usize & mask;
        while self.table[at] != 0 {
            let code = self.table[at] - 1;
            if self.hashes[code as usize] == hash
                && self.beside(code) == beside
                && self.text(code) == text
            {
                return Ok(code);
            }
            at = (at + 1) & mask;
        }
        Err(at)
    }

    /// The code of the pair, if it has one.
    pub fn find(&self, text: &[u8], beside: u32) -> Option<u32> {
        self.search(self.hash(text, beside), text, beside).ok()
    }

    /// The code of the pair, which is new if the pair is. After an error nothing has changed.
    pub fn code(&mut self, text: &[u8], beside: u32) -> Result<u32, ReadError> {
        let hash = self.hash(text, beside);
        let at = match self.search(hash, text, beside) {
            Ok(code) => return Ok(code),
            Err(at) => at,
        };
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
        self.table[at] = self.len() as u32;
        if self.len() * 2 > self.table.len() {
            self.grow();
        }
        Ok(self.len() as u32 - 1)
    }

    /// The bytes of all strings, where each starts and the last one ends, and the words beside them.
    pub fn into_parts(self) -> (Vec<u8>, Vec<u32>, Vec<u32>) {
        (self.bytes, self.starts, self.besides)
    }

    fn grow(&mut self) {
        let mask = self.table.len() * 2 - 1;
        self.table = vec![0; mask + 1];
        for (code, &hash) in (1..).zip(&self.hashes) {
            let mut at = hash as usize & mask;
            while self.table[at] != 0 {
                at = (at + 1) & mask;
            }
            self.table[at] = code;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_keeps_its_code_and_codes_count_up() {
        let mut codes = Interner::new(1);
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
    }

    /// Among 300,000 hashes of 32 bits about 10 pairs are equal.
    #[test]
    fn equal_hashes_do_not_join_what_differs() {
        let mut codes = Interner::new(1);
        for n in 0..300_000u32 {
            assert_eq!(codes.code(b"x", n), Ok(n));
        }
        let mut codes = Interner::new(1);
        for n in 0..300_000u32 {
            assert_eq!(codes.code(&n.to_le_bytes(), 0), Ok(n));
        }
    }

    #[test]
    fn the_hashes_depend_on_the_seed_and_the_codes_do_not() {
        let codes = |seed| {
            let mut interner = Interner::new(seed);
            let codes: Vec<_> = (0..3_000u32)
                .map(|n| interner.code(&(n * n % 1_009).to_le_bytes(), 0))
                .collect();
            (codes, interner.hashes)
        };
        let ((codes_1, hashes_1), (codes_2, hashes_2)) = (codes(1), codes(2));
        assert_eq!(codes_1, codes_2);
        assert_ne!(hashes_1, hashes_2);
    }

    #[test]
    fn past_a_limit_comes_an_error_and_no_wrong_text() {
        let mut codes = Interner {
            max_strings: 3,
            max_bytes: 10,
            ..Interner::new(1)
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
