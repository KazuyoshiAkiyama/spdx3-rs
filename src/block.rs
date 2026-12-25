// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Scans of bytes in blocks of 16. The three forms of `Block` give equal results.

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
use sse2::Block;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use simd128::Block;

#[cfg(not(any(
    all(target_arch = "x86_64", target_feature = "sse2"),
    all(target_arch = "wasm32", target_feature = "simd128")
)))]
use plain::Block;

const SIZE: usize = 16;

/// The first place from `from` on where `hit` marks a byte, or the length of `bytes`.
/// `hit` sees each block once, and the last block has zeros after the end of `bytes`.
#[inline(always)]
fn find(bytes: &[u8], from: usize, mut hit: impl FnMut(Block) -> u32) -> usize {
    let mut at = from;
    while let Some(block) = bytes.get(at..).and_then(|rest| rest.first_chunk()) {
        let hits = hit(Block::load(block));
        if hits != 0 {
            return at + hits.trailing_zeros() as usize;
        }
        at += SIZE;
    }
    let rest = bytes.get(at..).unwrap_or_default();
    let mut block = [0; SIZE];
    block[..rest.len()].copy_from_slice(rest);
    let end = 1 << rest.len();
    bytes
        .len()
        .min(at + (hit(Block::load(&block)) | end).trailing_zeros() as usize)
}

/// The first quote, backslash or control character. `ascii` stays true only if every byte before it is ASCII.
#[inline(always)]
pub fn string_stop(bytes: &[u8], from: usize, ascii: &mut bool) -> usize {
    find(bytes, from, |block| {
        *ascii &= block.high_bits() == 0;
        let quotes = block
            .equal(Block::splat(b'"'))
            .or(block.equal(Block::splat(b'\\')));
        quotes.or(block.less(Block::splat(b' '))).high_bits()
    })
}

/// The first byte that a writer may have to escape: as `string_stop`, and 0xED, with which a surrogate starts.
#[inline(always)]
pub fn escape_stop(bytes: &[u8], from: usize) -> usize {
    find(bytes, from, |block| {
        let quotes = block
            .equal(Block::splat(b'"'))
            .or(block.equal(Block::splat(b'\\')));
        let others = block
            .less(Block::splat(b' '))
            .or(block.equal(Block::splat(0xed)));
        quotes.or(others).high_bits()
    })
}

/// Longer needles are found by `find_long`, because `find_text` may compare the whole needle at each place.
const LONG_NEEDLE: usize = 64;

/// The first place from `from` on that holds `needle`, with ASCII letters equal in both cases. `needle` is not empty.
pub fn find_text(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.len() > LONG_NEEDLE {
        return find_long(bytes, from, needle);
    }
    let last = needle.len() - 1;
    let same = |block: Block, byte: u8| {
        block
            .equal(Block::splat(byte.to_ascii_lowercase()))
            .or(block.equal(Block::splat(byte.to_ascii_uppercase())))
    };
    let mut at = from;
    loop {
        let blocks = bytes.get(at..)?.first_chunk().zip(
            bytes
                .get(at + last..)
                .and_then(|rest| rest.first_chunk::<SIZE>()),
        );
        let Some((head, tail)) = blocks else { break };
        let mut hits = same(Block::load(head), needle[0])
            .and(same(Block::load(tail), needle[last]))
            .high_bits();
        while hits != 0 {
            let found = at + hits.trailing_zeros() as usize;
            if bytes[found..=found + last].eq_ignore_ascii_case(needle) {
                return Some(found);
            }
            hits &= hits - 1;
        }
        at += SIZE;
    }
    let found = bytes[at..]
        .windows(needle.len())
        .position(|text| text.eq_ignore_ascii_case(needle))?;
    Some(at + found)
}

/// The algorithm of Knuth, Morris and Pratt: its time does not depend on how often the needle almost fits.
fn find_long(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    // For each length of a matched start: the length of the next shorter start that also ends there.
    let mut shorter = vec![0; needle.len()];
    let step = |shorter: &[usize], mut matched: usize, byte: u8| {
        while matched > 0 && !needle[matched].eq_ignore_ascii_case(&byte) {
            matched = shorter[matched - 1];
        }
        matched + usize::from(needle[matched].eq_ignore_ascii_case(&byte))
    };
    for at in 1..needle.len() {
        shorter[at] = step(&shorter, shorter[at - 1], needle[at]);
    }
    let mut matched = 0;
    for (at, &byte) in bytes.iter().enumerate().skip(from) {
        matched = step(&shorter, matched, byte);
        if matched == needle.len() {
            return Some(at + 1 - matched);
        }
    }
    None
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[allow(unsafe_code)]
mod sse2 {
    //! SAFETY of every `unsafe` here: the intrinsics need SSE2, and this module exists only in builds that require it.
    //! The load reads 16 bytes without an alignment, and its argument is a reference to 16 bytes.

    use core::arch::x86_64::*;

    #[derive(Clone, Copy)]
    pub struct Block(__m128i);

    impl Block {
        #[inline(always)]
        pub fn load(bytes: &[u8; 16]) -> Block {
            Block(unsafe { _mm_loadu_si128(bytes.as_ptr().cast()) })
        }
        #[inline(always)]
        pub fn splat(byte: u8) -> Block {
            Block(unsafe { _mm_set1_epi8(byte as i8) })
        }
        /// 0xFF where the bytes are equal, else 0.
        #[inline(always)]
        pub fn equal(self, other: Block) -> Block {
            Block(unsafe { _mm_cmpeq_epi8(self.0, other.0) })
        }
        /// 0xFF where the byte of `self` is less, without a sign.
        #[inline(always)]
        pub fn less(self, other: Block) -> Block {
            // SSE2 compares only with a sign, so both sides move by 128.
            let sign = Block::splat(128);
            Block(unsafe {
                _mm_cmplt_epi8(
                    _mm_xor_si128(self.0, sign.0),
                    _mm_xor_si128(other.0, sign.0),
                )
            })
        }
        #[inline(always)]
        pub fn or(self, other: Block) -> Block {
            Block(unsafe { _mm_or_si128(self.0, other.0) })
        }
        #[inline(always)]
        pub fn and(self, other: Block) -> Block {
            Block(unsafe { _mm_and_si128(self.0, other.0) })
        }
        /// Bit n is the highest bit of byte n.
        #[inline(always)]
        pub fn high_bits(self) -> u32 {
            unsafe { _mm_movemask_epi8(self.0) as u32 }
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(unsafe_code)]
mod simd128 {
    use core::arch::wasm32::*;

    #[derive(Clone, Copy)]
    pub struct Block(v128);

    impl Block {
        #[inline(always)]
        pub fn load(bytes: &[u8; 16]) -> Block {
            // SAFETY: reads 16 bytes without an alignment, and the argument is a reference to 16 bytes.
            Block(unsafe { v128_load(bytes.as_ptr().cast()) })
        }
        #[inline(always)]
        pub fn splat(byte: u8) -> Block {
            Block(u8x16_splat(byte))
        }
        #[inline(always)]
        pub fn equal(self, other: Block) -> Block {
            Block(u8x16_eq(self.0, other.0))
        }
        #[inline(always)]
        pub fn less(self, other: Block) -> Block {
            Block(u8x16_lt(self.0, other.0))
        }
        #[inline(always)]
        pub fn or(self, other: Block) -> Block {
            Block(v128_or(self.0, other.0))
        }
        #[inline(always)]
        pub fn and(self, other: Block) -> Block {
            Block(v128_and(self.0, other.0))
        }
        #[inline(always)]
        pub fn high_bits(self) -> u32 {
            u8x16_bitmask(self.0).into()
        }
    }
}

#[cfg(any(
    test,
    not(any(
        all(target_arch = "x86_64", target_feature = "sse2"),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))
))]
mod plain {
    use core::array::from_fn;

    #[derive(Clone, Copy)]
    pub struct Block([u8; 16]);

    impl Block {
        #[inline(always)]
        pub fn load(bytes: &[u8; 16]) -> Block {
            Block(*bytes)
        }
        #[inline(always)]
        pub fn splat(byte: u8) -> Block {
            Block([byte; 16])
        }
        #[inline(always)]
        pub fn equal(self, other: Block) -> Block {
            Block(from_fn(
                |at| {
                    if self.0[at] == other.0[at] { 0xff } else { 0 }
                },
            ))
        }
        #[inline(always)]
        pub fn less(self, other: Block) -> Block {
            Block(from_fn(
                |at| if self.0[at] < other.0[at] { 0xff } else { 0 },
            ))
        }
        #[inline(always)]
        pub fn or(self, other: Block) -> Block {
            Block(from_fn(|at| self.0[at] | other.0[at]))
        }
        #[inline(always)]
        pub fn and(self, other: Block) -> Block {
            Block(from_fn(|at| self.0[at] & other.0[at]))
        }
        #[inline(always)]
        pub fn high_bits(self) -> u32 {
            (0..16).fold(0, |bits, at| bits | u32::from(self.0[at] >> 7) << at)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::random::Random;

    /// Mostly bytes that a scan looks for, so that hits are dense.
    fn text(random: &mut Random, length: usize) -> Vec<u8> {
        const BYTES: &[u8] = b"\"\\\x00\x1f !aAbBzZ@`[{\x7f\x80\xed\xff";
        (0..length)
            .map(|_| {
                if random.below(4) == 0 {
                    random.below(256) as u8
                } else {
                    BYTES[random.below(BYTES.len())]
                }
            })
            .collect()
    }

    #[test]
    fn the_forms_of_a_block_agree() {
        let mut random = Random(1);
        for _ in 0..20_000 {
            let (a, b): ([u8; 16], [u8; 16]) = (
                text(&mut random, 16).try_into().unwrap(),
                text(&mut random, 16).try_into().unwrap(),
            );
            macro_rules! results {
                ($form:ident) => {{
                    let (a, b) = ($form::Block::load(&a), $form::Block::load(&b));
                    let one = $form::Block::splat(random.0 as u8);
                    [
                        a.high_bits(),
                        a.equal(b).high_bits(),
                        a.less(b).high_bits(),
                        b.less(a).high_bits(),
                        a.less(one).high_bits(),
                        one.equal(b).high_bits(),
                        a.or(b).high_bits(),
                        a.and(b).high_bits(),
                    ]
                }};
            }
            let expected = results!(plain);
            #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
            assert_eq!(results!(sse2), expected, "{a:?} {b:?}");
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            assert_eq!(results!(simd128), expected, "{a:?} {b:?}");
            let bits = |hit: &dyn Fn(usize) -> bool| {
                (0..16).fold(0, |bits, at| bits | u32::from(hit(at)) << at)
            };
            assert_eq!(expected[1], bits(&|at| a[at] == b[at]));
            assert_eq!(expected[2], bits(&|at| a[at] < b[at]));
            assert_eq!(expected[6], bits(&|at| a[at] | b[at] > 127));
        }
    }

    #[test]
    fn the_scans_agree_with_a_loop_over_bytes() {
        let mut random = Random(2);
        for round in 0..20_000 {
            let length = random.below(70);
            let mut bytes = text(&mut random, length);
            if round % 2 == 0 {
                bytes.fill(b'x');
                for _ in 0..random.below(3) {
                    let at = random.below(length + 1);
                    bytes.splice(at..at, text(&mut random, 1));
                }
            }
            let from = random.below(bytes.len() + 1);
            let stop = |stops: &dyn Fn(u8) -> bool| {
                (from..bytes.len())
                    .find(|&at| stops(bytes[at]))
                    .unwrap_or(bytes.len())
            };
            let expected = stop(&|byte| byte < 32 || byte == b'"' || byte == b'\\');
            let mut ascii = true;
            assert_eq!(string_stop(&bytes, from, &mut ascii), expected);
            assert!(!ascii || bytes[from..expected].is_ascii());
            assert!(ascii || !bytes[from..].is_ascii());
            let expected = stop(&|byte| byte < 32 || matches!(byte, b'"' | b'\\' | 0xed));
            assert_eq!(escape_stop(&bytes, from), expected);
        }
    }

    #[test]
    fn a_text_is_found_in_any_case_of_ascii_letters() {
        let mut random = Random(3);
        let mut found = 0;
        for _ in 0..20_000 {
            let mut some =
                |length| -> Vec<u8> { (0..length).map(|_| b"aAbB\xe9"[random.below(5)]).collect() };
            let bytes = some(200);
            let mut needle = some(1 + usize::from(bytes[0]) % 7);
            // Past LONG_NEEDLE a random needle never fits, so half of the needles are cut out of the text.
            if random.below(2) == 0 {
                let from = random.below(100);
                needle = bytes[from..from + 1 + random.below(100)].to_vec();
                needle.make_ascii_uppercase();
            }
            let from = random.below(60);
            let expected = (from..=bytes.len() - needle.len())
                .find(|&at| bytes[at..at + needle.len()].eq_ignore_ascii_case(&needle));
            assert_eq!(find_text(&bytes, from, &needle), expected);
            found += usize::from(expected.is_some());
        }
        assert!(found > 5_000);
        assert_eq!(find_text(b"@[`{", 0, b"`"), Some(2));
        assert_eq!(find_text(b"abc", 3, b"a"), None);
        assert_eq!(find_text(b"", 0, b"a"), None);
    }

    /// Comparing 32 kB at each of 4 million places would take minutes.
    #[test]
    fn a_long_needle_that_almost_fits_takes_no_longer() {
        let bytes = vec![b'a'; 4 << 20];
        let mut needle = vec![b'a'; 32 << 10];
        needle[16 << 10] = b'b';
        assert_eq!(find_text(&bytes, 0, &needle), None);
    }
}
