// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tables of a document as bytes, which are faster to read than JSON.

use std::fmt;

use crate::build::{Keys, keys_of, random_seed};
use crate::column::{Bits, Column, Packer, unfold};
use crate::limits::{DEPTH, NODES, STRINGS, TEXT_BYTES, VALUES};
use crate::number::is_number;
use crate::schema_table::REFERENCE_KEYS;
use crate::store::*;

const MAGIC: &[u8; 8] = b"spdx3-rs";
/// Counts up with each change of the format.
const LAYOUT: u64 = 1;

/// The hash FNV-1a of the names of the reference keys: with other ones, other strings are ids.
const REFERENCE_KEYS_HASH: u64 = {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    let mut key = 0;
    while key < REFERENCE_KEYS.len() {
        let name = REFERENCE_KEYS[key].as_bytes();
        let mut at = 0;
        while at <= name.len() {
            let byte = if at < name.len() { name[at] } else { 0 };
            hash = (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3);
            at += 1;
        }
        key += 1;
    }
    hash
};

/// Why bytes are not read as an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImageError {
    /// The image is of another version of this library.
    Version,
    /// The bytes are not an image, or not a whole one.
    Damaged,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ImageError::Version => "the image is of another version of spdx3-rs",
            ImageError::Damaged => "the bytes are not a whole image",
        })
    }
}

impl std::error::Error for ImageError {}

fn push(out: &mut Vec<u8>, mut number: u64) {
    while number > 127 {
        out.push(number as u8 | 128);
        number >>= 7;
    }
    out.push(number as u8);
}

/// The difference to the number before, so that near numbers are short.
fn push_near(out: &mut Vec<u8>, last: &mut u32, number: u32) {
    let distance = i64::from(number) - i64::from(std::mem::replace(last, number));
    push(out, (distance << 1 ^ distance >> 63) as u64);
}

fn push_strings<'a>(out: &mut Vec<u8>, strings: impl ExactSizeIterator<Item = &'a [u8]> + Clone) {
    push(out, strings.len() as u64);
    strings
        .clone()
        .for_each(|text| push(out, (text.len() as u64) << 1 | u64::from(is_hash(text))));
    for text in strings {
        if is_hash(text) {
            let digit = |digit: u8| {
                if digit < b'a' {
                    digit - b'0'
                } else {
                    digit - b'a' + 10
                }
            };
            let pairs = text.as_chunks::<2>().0.iter();
            out.extend(pairs.map(|&[high, low]| digit(high) << 4 | digit(low)));
        } else {
            out.extend_from_slice(text);
        }
    }
}

/// Strings in the order in which the columns name them, so that a compressor finds like beside like.
struct Order {
    codes: Vec<u32>,
    /// Code -> its place in `codes`, or NONE.
    places: Vec<u32>,
}

impl Order {
    fn new(count: usize) -> Order {
        Order {
            codes: Vec::new(),
            places: vec![NONE; count],
        }
    }

    fn place(&mut self, code: u32) -> u32 {
        let place = &mut self.places[code as usize];
        if *place == NONE {
            *place = self.codes.len() as u32;
            self.codes.push(code);
        }
        *place
    }
}

/// Whether a string is written as the bytes that its hexadecimal digits stand for. As text, a compressor cannot make it that short.
fn is_hash(text: &[u8]) -> bool {
    text.len() >= 32
        && text.len().is_multiple_of(2)
        && text
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl Strings {
    fn iter(&self) -> impl ExactSizeIterator<Item = &[u8]> + Clone {
        (0..self.count).map(|at| self.get(at))
    }
}

/// The part of an image that is not read yet.
struct Input<'a>(&'a [u8]);

type Read<T> = Result<T, ImageError>;

fn check(is_right: bool) -> Read<()> {
    is_right.then_some(()).ok_or(ImageError::Damaged)
}

impl<'a> Input<'a> {
    #[inline(always)]
    fn number(&mut self) -> Read<u64> {
        let (mut number, mut shift) = (0, 0);
        while let Some((&byte, rest)) = self.0.split_first() {
            self.0 = rest;
            number |= u64::from(byte & 127) << shift;
            if byte < 128 {
                return Ok(number);
            }
            shift += 7;
            check(shift < 64)?;
        }
        Err(ImageError::Damaged)
    }

    /// The number of things that follow, at most `most` and each of at least 1 byte. So nothing can ask for much more memory than the image takes.
    fn count(&mut self, most: usize) -> Read<usize> {
        let count = self.number()?;
        check(count <= most as u64 && count <= self.0.len() as u64)?;
        Ok(count as usize)
    }

    /// A number below `end`.
    #[inline(always)]
    fn below(&mut self, end: usize) -> Read<u32> {
        let number = self.number()?;
        check(number < end as u64)?;
        Ok(number as u32)
    }

    /// What `push_near` wrote, below `end`.
    #[inline(always)]
    fn near(&mut self, last: &mut u32, end: usize) -> Read<u32> {
        let number = i64::from(*last).wrapping_add(unfold(self.number()?));
        check((0..end as i64).contains(&number))?;
        *last = number as u32;
        Ok(*last)
    }

    fn take(&mut self, length: usize) -> Read<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length).ok_or(ImageError::Damaged)?;
        self.0 = rest;
        Ok(taken)
    }

    fn strings(&mut self) -> Read<Strings> {
        let count = self.count(STRINGS)?;
        let mut lengths = Input(self.0);
        for _ in 0..count {
            self.number()?;
        }
        let mut starts = Packer::new();
        let mut bytes = Vec::new();
        for _ in 0..count {
            starts.push(bytes.len() as u32);
            let number = lengths.number()?;
            let length = usize::try_from(number >> 1).map_err(|_| ImageError::Damaged)?;
            if number & 1 == 0 {
                bytes.extend_from_slice(self.take(length)?);
            } else {
                let digits = |byte: &u8| {
                    [byte >> 4, byte & 15].map(|digit| b"0123456789abcdef"[digit as usize])
                };
                bytes.extend(self.take(length / 2)?.iter().flat_map(digits));
            }
            check(bytes.len() <= TEXT_BYTES)?;
        }
        starts.push(bytes.len() as u32);
        bytes.shrink_to_fit();
        let strings = Strings {
            count,
            starts: starts.finish(),
            bytes,
        };
        check(is_text(&strings.bytes))?;
        let starts = (0..count).filter_map(|at| strings.bytes.get(strings.starts.get(at) as usize));
        check(starts.into_iter().all(|byte| !(0x80..0xc0).contains(byte)))?;
        Ok(strings)
    }

    fn keys(&mut self, seed: u64) -> Read<Keys> {
        let mut keys = Keys::new(seed);
        let names = self.strings()?;
        for (at, name) in (0..).zip(names.iter()) {
            check(keys.code(name).is_ok_and(|code| code == at))?;
        }
        for shape in 0..self.count(STRINGS)? as u32 {
            let mut list = Vec::new();
            for _ in 0..self.count(VALUES)? {
                list.extend(self.below(names.count)?.to_le_bytes());
            }
            check(keys.shape(&list).is_ok_and(|code| code == shape))?;
        }
        Ok(keys)
    }

    /// Reads the cells of the first node of a group, which stands inside `depth` objects and arrays, and gives the kinds of its strings.
    fn pattern(&mut self, keys: &Keys, depth: usize, pattern: &mut Vec<u32>) -> Read<Vec<u32>> {
        let mut leaves = Vec::new();
        // The open objects and arrays: the place of each, and the number of values that are missing.
        let mut open: Vec<(usize, u64)> = Vec::new();
        loop {
            let number = self.number()?;
            let (word_kind, rest) = ((number & 7) as u32, number >> 3);
            check(word_kind == OBJECT || !open.is_empty())?;
            if let Some((_, missing)) = open.last_mut() {
                *missing -= 1;
            }
            match word_kind {
                TEXT | ID | LITERAL => {
                    pattern.push(cell(word_kind, leaves.len() as u32));
                    leaves.push(word_kind);
                }
                OBJECT | ARRAY => {
                    let is_object = word_kind == OBJECT;
                    let end = if is_object {
                        keys.shape_count()
                    } else {
                        VALUES
                    };
                    check(rest < end as u64 && depth + open.len() < DEPTH)?;
                    check(!is_object || !keys.repeats(rest as usize))?;
                    let of_shape = || keys.of_shape(rest as usize).len() as u64 / 4;
                    open.push((pattern.len(), if is_object { of_shape() } else { rest }));
                    pattern.extend([cell(word_kind, rest as u32), 0]);
                }
                NULL => pattern.push(cell(NULL, 0)),
                _ => return Err(ImageError::Damaged),
            }
            while let Some(&(at, 0)) = open.last() {
                pattern[at + 1] = (pattern.len() - at) as u32;
                open.pop();
            }
            if open.is_empty() {
                return Ok(leaves);
            }
        }
    }
}

/// Whether bytes are UTF-8, but for lone halves of characters.
fn is_text(mut bytes: &[u8]) -> bool {
    while let Err(error) = std::str::from_utf8(bytes) {
        match &bytes[error.valid_up_to()..] {
            [0xed, 0xa0..=0xbf, 0x80..=0xbf, rest @ ..] => bytes = rest,
            _ => return false,
        }
    }
    true
}

impl Document {
    /// The document as bytes that [`Document::from_image`] reads faster than JSON. What edits left behind is not in them, and [`NodeId`](crate::NodeId)s do not survive.
    ///
    /// Unstable: only the same version of this library reads them for sure. To keep or exchange a document, write JSON.
    ///
    /// ```
    /// # let json = br#"{"@graph":[{"type":"Person","name":"Ann"}]}"#;
    /// use spdx3_rs::{Document, ImageError};
    ///
    /// let image = Document::from_slice(json)?.to_image();
    /// let document = Document::from_image(&image)?;
    /// assert_eq!(document.nodes().next().unwrap().object().text("name").unwrap(), "Ann");
    /// assert_eq!(Document::from_image(&image[1..]).unwrap_err(), ImageError::Damaged);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn to_image(&self) -> Vec<u8> {
        if !self.edited.is_empty() || !self.renamed.is_empty() {
            return self.rebuilt().to_image();
        }
        let base = &self.base;
        let mut out = MAGIC.to_vec();
        push(&mut out, LAYOUT);
        out.extend(REFERENCE_KEYS_HASH.to_le_bytes());
        push(&mut out, u64::from(self.report.replaced_utf8));
        push(&mut out, self.report.inexact_numbers);
        push(&mut out, self.report.repeated_keys);
        push_strings(&mut out, self.root_json().map(str::as_bytes).into_iter());
        let names: Vec<_> = (0..self.keys.len() as u32)
            .map(|key| self.keys.bytes(key))
            .collect();
        push_strings(&mut out, names.iter().copied());
        push(&mut out, self.keys.shape_count() as u64);
        for shape in 0..self.keys.shape_count() {
            let keys = keys_of(self.keys.of_shape(shape));
            push(&mut out, keys.len() as u64);
            keys.for_each(|key| push(&mut out, key.into()));
        }
        let mut ids = Order::new(base.tails.count);
        let mut texts = Order::new(base.texts.count);
        let mut values = Vec::new();
        for top in &base.groups {
            let end = after(&self.pattern, top.slot as usize);
            let mut from = top.first as usize;
            let mut slot = top.slot as usize;
            while slot < end {
                let word = self.pattern[slot];
                slot += 1 + usize::from(is_container(word));
                if is_leaf(word) {
                    let order = if kind(word) == ID {
                        &mut ids
                    } else {
                        &mut texts
                    };
                    let mut last = 0;
                    for at in from..from + top.rows as usize {
                        push_near(&mut values, &mut last, order.place(base.values.get(at)));
                    }
                    from += top.rows as usize;
                }
            }
        }
        push_strings(&mut out, base.prefixes.iter());
        push_strings(
            &mut out,
            ids.codes.iter().map(|&id| base.tails.get(id as usize)),
        );
        let mut last = 0;
        for &id in &ids.codes {
            push_near(&mut out, &mut last, base.prefix_of.get(id as usize));
        }
        push_strings(
            &mut out,
            texts
                .codes
                .iter()
                .map(|&text| base.texts.get(text as usize)),
        );

        push(&mut out, base.groups.len() as u64);
        for top in &base.groups {
            let mut slot = top.slot as usize;
            let end = after(&self.pattern, slot);
            while slot < end {
                let word = self.pattern[slot];
                let rest = if is_leaf(word) { 0 } else { payload(word) };
                push(&mut out, (rest as u64) << 3 | u64::from(kind(word)));
                slot += 1 + usize::from(is_container(word));
            }
        }
        push(&mut out, base.places.count() as u64);
        for node in 0..base.places.count() {
            push(&mut out, base.places.group(node) as u64);
        }
        out.extend(values);
        out
    }

    /// Reads what [`Document::to_image`] wrote. The bytes are checked: whatever they are, the result is an error or a document that works.
    ///
    /// There is no checksum, so a change inside of a string is not noticed.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn from_image(image: &[u8]) -> Result<Document, ImageError> {
        let mut input = Input(image);
        check(input.take(MAGIC.len())? == MAGIC)?;
        if input.number()? != LAYOUT || input.take(8)? != REFERENCE_KEYS_HASH.to_le_bytes() {
            return Err(ImageError::Version);
        }
        let mut report = ReadReport {
            replaced_utf8: input.number()? != 0,
            inexact_numbers: input.number()?,
            repeated_keys: input.number()?,
            standard_context: false,
        };
        let root = input.strings()?;
        let seed = random_seed();
        let keys = input.keys(seed)?;
        let prefixes = input.strings()?;
        let tails = input.strings()?;
        let mut last = 0;
        let prefix_of: Column = (0..tails.count)
            .map(|_| input.near(&mut last, prefixes.count))
            .collect::<Read<_>>()?;
        let texts = input.strings()?;

        let depth = if root.count > 0 { 2 } else { 0 };
        let mut pattern = Vec::new();
        let mut groups = Vec::new();
        for _ in 0..input.count(NODES)? {
            let slot = pattern.len() as u32;
            groups.push((slot, input.pattern(&keys, depth, &mut pattern)?));
        }
        let node_count = input.count(NODES)?;
        let group_of = (0..node_count).map(|_| input.below(groups.len()));
        let group_of = group_of.collect::<Read<Vec<_>>>()?;
        let mut rows = vec![0; groups.len()];
        group_of.iter().for_each(|&group| rows[group as usize] += 1);

        let mut literals = Bits::new(texts.count);
        let mut values = Packer::new();
        let mut first = 0;
        let mut cells = 0;
        let mut tops = Vec::with_capacity(groups.len());
        for ((slot, leaves), &rows) in groups.iter().zip(&rows) {
            check(rows > 0)?;
            tops.push(Spot {
                slot: *slot,
                first,
                rows,
            });
            cells += u64::from(rows) * u64::from(pattern[*slot as usize + 1]);
            check(cells <= VALUES as u64)?;
            for &leaf in leaves {
                check(rows as usize <= input.0.len())?;
                first += rows;
                let end = if leaf == ID { tails.count } else { texts.count };
                let mut last = 0;
                for _ in 0..rows {
                    let code = input.near(&mut last, end)?;
                    values.push(code);
                    if leaf == LITERAL {
                        literals.set(code as usize);
                    }
                }
            }
        }
        check(input.0.is_empty())?;
        for text in literals.list() {
            let text = std::str::from_utf8(texts.get(text as usize));
            let is_literal = |text| matches!(text, "true" | "false") || is_number(text);
            check(text.is_ok_and(is_literal))?;
        }

        let base = Base {
            places: Places::new(&group_of, groups.len()),
            groups: tops,
            values: values.finish(),
            texts,
            tails,
            prefix_of,
            prefixes,
        };
        let mut document = Document::from_base(base, keys, pattern, cells as usize, seed);
        if root.count == 1 {
            let read = Document::from_slice(root.get(0)).map_err(|_| ImageError::Damaged)?;
            check(read.is_empty() && read.root.is_some())?;
            document.root = read.root;
        } else {
            // Without a root, the document is its one node.
            check(root.count == 0 && node_count == 1)?;
            let top = document.base.groups[0];
            check(document.can_be_root(top))?;
        }
        report.standard_context = document.has_standard_context();
        document.report = report;
        Ok(document)
    }
}
