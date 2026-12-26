// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tables of a document as bytes, which are faster to read than JSON.

use std::fmt;
use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

use crate::build::{Keys, Reader, Role, keys_of};
use crate::column::{Bits, Column, Packer, fold, unfold};
use crate::limits::*;
use crate::number::is_number;
use crate::schema_table::REFERENCE_KEYS;
use crate::store::*;
use crate::write::WriteOptions;

const MAGIC: &[u8; 8] = b"spdx3-rs";
/// Counts up with each change of the format.
const LAYOUT: u64 = 2;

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
    push(out, fold(distance));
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
fn is_hash(text: &str) -> bool {
    text.len() >= 32
        && text.len().is_multiple_of(2)
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl Strings {
    fn iter(&self) -> impl ExactSizeIterator<Item = &str> + Clone {
        (0..self.count).map(|at| self.get(at))
    }
}

/// A step ends after the column with which it has read more numbers than this.
const READ_STEP: usize = 1 << 21;

/// Ends a step.
async fn pause() {
    let mut is_over = false;
    poll_fn(|_| match std::mem::replace(&mut is_over, true) {
        true => Poll::Ready(()),
        false => Poll::Pending,
    })
    .await;
}

/// Goes on to the next `pause`, or to the end.
fn next_step<T>(work: Pin<&mut (impl Future<Output = T> + ?Sized)>) -> Option<T> {
    match work.poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(read) => Some(read),
        Poll::Pending => None,
    }
}

/// The work of a step of the writer. A number counts as 1, and so do 8 bytes of a string and 1 byte of JSON.
const WRITE_STEP: usize = 1 << 18;

/// Calls `write` for each item until the work that it returns reaches `left`. False then, even after the last item.
fn fill<T>(
    out: &mut Vec<u8>,
    left: &mut usize,
    items: &mut impl Iterator<Item = T>,
    write: &mut impl FnMut(&mut Vec<u8>, T) -> usize,
) -> bool {
    let mut rest = *left;
    for item in items {
        let work = write(out, item);
        if work >= rest {
            return false;
        }
        rest -= work;
    }
    *left = rest;
    true
}

fn swap(bytes: &mut Vec<u8>, shared: &Mutex<Vec<u8>>) {
    std::mem::swap(bytes, &mut *shared.lock().expect("no holder panics"));
}

/// Where the writer puts its bytes, and the work left in the step.
struct Output {
    /// The bytes of the caller during a step.
    bytes: Vec<u8>,
    /// Hands the bytes of the caller over at the start and the end of a step.
    shared: Arc<Mutex<Vec<u8>>>,
    /// The work of a step.
    step: usize,
    /// What is left of it in this step.
    left: usize,
}

impl Output {
    async fn end_step(&mut self) {
        swap(&mut self.bytes, &self.shared);
        pause().await;
        swap(&mut self.bytes, &self.shared);
        self.left = self.step;
    }

    async fn each<T>(
        &mut self,
        mut items: impl Iterator<Item = T>,
        mut write: impl FnMut(&mut Vec<u8>, T) -> usize,
    ) {
        while !fill(&mut self.bytes, &mut self.left, &mut items, &mut write) {
            self.end_step().await;
        }
    }

    async fn strings<'a>(&mut self, strings: impl ExactSizeIterator<Item = &'a str> + Clone) {
        let work = |text: &str| 1 + text.len() / 8;
        push(&mut self.bytes, strings.len() as u64);
        self.each(strings.clone(), |out, text| {
            push(out, (text.len() as u64) << 1 | u64::from(is_hash(text)));
            work(text)
        })
        .await;
        self.each(strings, |out, text| {
            if is_hash(text) {
                let digit = |digit: u8| {
                    if digit < b'a' {
                        digit - b'0'
                    } else {
                        digit - b'a' + 10
                    }
                };
                let pairs = text.as_bytes().as_chunks::<2>().0.iter();
                out.extend(pairs.map(|&[high, low]| digit(high) << 4 | digit(low)));
            } else {
                out.extend_from_slice(text.as_bytes());
            }
            work(text)
        })
        .await;
    }
}

/// The bytes of [`Document::to_image`] in pieces, for a program that does other work between them.
///
/// Unstable: it can change before version 1.0.
///
/// ```
/// # let json = br#"{"@graph":[{"type":"Person","name":"Ann"}]}"#;
/// use spdx3_rs::Document;
///
/// let document = Document::from_slice(json)?;
/// // The user can go on with `document` while the image of its clone is made.
/// let mut pieces = document.clone().into_image_pieces();
/// let mut image = Vec::new();
/// while pieces.next(&mut image) {}
/// assert_eq!(image, document.to_image());
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
pub struct ImagePieces {
    writing: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    /// Hands the bytes of the caller over at the start and the end of a step.
    shared: Arc<Mutex<Vec<u8>>>,
}

impl ImagePieces {
    /// Does the next step and appends the bytes that are ready to `out`. Often there are none, so look before you send a piece as a chunk of HTTP, where an empty one is the end. False if nothing was left.
    ///
    /// A step is short in a large document too, unless one node has millions of values. But after a change, even one that was undone, the document is first written as JSON and read again, and the end of that reading, [`Reader::finish`], is one long step.
    pub fn next(&mut self, out: &mut Vec<u8>) -> bool {
        let Some(writing) = &mut self.writing else {
            return false;
        };
        swap(out, &self.shared);
        let is_over = next_step(writing.as_mut()).is_some();
        swap(out, &self.shared);
        if is_over {
            self.writing = None;
        }
        true
    }
}

/// Reads an image as [`Document::from_image`] does, but in steps, for a program that has other work on the same thread, such as a web page.
///
/// Unstable: it can change before version 1.0.
///
/// ```
/// # let json = br#"{"@graph":[{"type":"Person","name":"Ann"}]}"#;
/// use spdx3_rs::{Document, ImageReader};
///
/// let mut reader = ImageReader::new(Document::from_slice(json)?.to_image());
/// let mut steps = 1;
/// let document = loop {
///     match reader.step() {
///         Some(document) => break document?,
///         None => steps += 1,
///     }
/// };
/// assert!(steps > 1 && document.len() == 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct ImageReader(Pin<Box<dyn Future<Output = Result<Document, ImageError>> + Send>>);

impl ImageReader {
    /// Has read nothing yet.
    pub fn new(image: Vec<u8>) -> ImageReader {
        ImageReader(Box::pin(async move { Document::read_image(&image).await }))
    }

    /// Does the next step. `None` means that more steps follow; the last one gives the document or the error. A step has no fixed length: it grows with the document.
    ///
    /// # Panics
    ///
    /// If it is called again after the last step.
    pub fn step(&mut self) -> Option<Result<Document, ImageError>> {
        next_step(self.0.as_mut())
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

    /// Strings of at most `most` bytes each, and the length of the longest one.
    fn strings(&mut self, most: usize) -> Read<(Strings, usize)> {
        let count = self.count(STRINGS)?;
        let mut lengths = Input(self.0);
        let mut total = 0;
        for _ in 0..count {
            total = (self.number()? >> 1).saturating_add(total);
        }
        let mut starts = Packer::new();
        let mut bytes = Vec::with_capacity(self.0.len().min(total as usize));
        let mut longest = 0;
        for _ in 0..count {
            starts.push(bytes.len() as u32);
            let number = lengths.number()?;
            let length = usize::try_from(number >> 1).map_err(|_| ImageError::Damaged)?;
            longest = longest.max(length);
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
        check(longest <= most)?;
        starts.push(bytes.len() as u32);
        bytes.shrink_to_fit();
        let strings = Strings {
            count,
            starts: starts.finish(),
            text: String::from_utf8(bytes).map_err(|_| ImageError::Damaged)?,
        };
        let mut starts = (0..count).map(|at| strings.starts.get(at) as usize);
        check(starts.all(|start| strings.text.is_char_boundary(start)))?;
        Ok((strings, longest))
    }

    fn keys(&mut self) -> Read<Keys> {
        let mut keys = Keys::new();
        let (names, _) = self.strings(NAME_BYTES)?;
        for (at, name) in (0..).zip(names.iter()) {
            check(keys.code(name.as_bytes()).is_ok_and(|code| code == at))?;
        }
        for shape in 0..self.count(STRINGS)? as u32 {
            let mut list = Vec::new();
            for _ in 0..self.count(PROPERTIES)? {
                let key = self.below(names.count)?;
                check(keys_of(&list).all(|other| other != key))?;
                list.extend(key.to_le_bytes());
            }
            check(keys.shape(&list).is_ok_and(|code| code == shape))?;
        }
        Ok(keys)
    }

    /// Reads the cells of a value that stands inside `depth` objects and arrays, under a key with a role. Of each string, `leaves` gets the kind, and whether it is the id of an object.
    fn pattern(
        &mut self,
        keys: &Keys,
        depth: usize,
        role: Role,
        pattern: &mut Vec<u32>,
        leaves: &mut Vec<(u32, bool)>,
    ) -> Read<()> {
        let number = self.number()?;
        let (word_kind, rest) = ((number & 7) as u32, number >> 3);
        let at = pattern.len();
        match word_kind {
            TEXT | ID | LITERAL => {
                check(word_kind != TEXT || role != Role::Id)?;
                pattern.push(cell(word_kind, leaves.len() as u32));
                leaves.push((word_kind, role == Role::Id));
                return Ok(());
            }
            NULL => {
                pattern.push(cell(NULL, 0));
                return Ok(());
            }
            OBJECT => {
                check(depth < DEPTH && rest < keys.shape_count() as u64)?;
                pattern.extend([cell(OBJECT, rest as u32), 0]);
                for key in keys_of(keys.of_shape(rest as usize)) {
                    self.pattern(keys, depth + 1, keys.role(key), pattern, leaves)?;
                }
            }
            ARRAY => {
                check(depth < DEPTH && rest < VALUES as u64)?;
                check(rest <= TYPES as u64 || role != Role::Type)?;
                pattern.extend([cell(ARRAY, rest as u32), 0]);
                for _ in 0..rest {
                    self.pattern(keys, depth + 1, Role::Other, pattern, leaves)?;
                }
            }
            _ => return Err(ImageError::Damaged),
        }
        pattern[at + 1] = (pattern.len() - at) as u32;
        Ok(())
    }
}

impl Document {
    /// The document as bytes that [`Document::from_image`] reads faster than JSON. What was undone or replaced is not in them, and [`NodeId`](crate::NodeId)s do not survive.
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
        let mut pieces = self.clone().into_image_pieces();
        let mut image = Vec::new();
        while pieces.next(&mut image) {}
        image
    }

    /// Gives the bytes of [`Document::to_image`] in pieces.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn into_image_pieces(self) -> ImagePieces {
        self.image_pieces(WRITE_STEP)
    }

    pub(crate) fn image_pieces(self, step: usize) -> ImagePieces {
        let shared = Arc::default();
        ImagePieces {
            writing: Some(Box::pin(self.write_image(Arc::clone(&shared), step))),
            shared,
        }
    }

    async fn write_image(self, shared: Arc<Mutex<Vec<u8>>>, step: usize) {
        let mut output = Output {
            bytes: Vec::new(),
            shared,
            step,
            left: step,
        };
        swap(&mut output.bytes, &output.shared);
        let document = if self.is_as_read {
            self
        } else {
            self.rebuilt(&mut output).await
        };
        let (base, keys) = (&document.base, &document.keys);

        // The values are written last, but they give the strings their order. One long `Vec` would be copied as a whole when it grows.
        let mut ids = Order::new(base.tails.count);
        let mut texts = Order::new(base.texts.count);
        let mut values = Vec::new();
        let mut part = Vec::new();
        for top in &base.groups {
            for (kind, mut places) in document.columns(top) {
                let order = if kind == ID { &mut ids } else { &mut texts };
                let mut last = 0;
                let mut write = |out: &mut Vec<u8>, at| {
                    push_near(out, &mut last, order.place(base.values.get(at)));
                    1
                };
                while !fill(&mut part, &mut output.left, &mut places, &mut write) {
                    part.shrink_to_fit();
                    values.push(std::mem::take(&mut part));
                    output.end_step().await;
                }
            }
        }
        values.push(part);

        let out = &mut output.bytes;
        out.extend(MAGIC);
        push(out, LAYOUT);
        out.extend(REFERENCE_KEYS_HASH.to_le_bytes());
        push(out, u64::from(document.report.replaced_utf8));
        push(out, document.report.replaced_surrogates);
        push(out, document.report.inexact_numbers);
        output.strings(document.root_json().into_iter()).await;
        let names = (0..keys.len() as u32).map(|key| keys.name(key));
        output.strings(names).await;
        push(&mut output.bytes, keys.shape_count() as u64);
        output
            .each(0..keys.shape_count(), |out, shape| {
                let keys = keys_of(keys.of_shape(shape));
                let work = 1 + keys.len();
                push(out, keys.len() as u64);
                keys.for_each(|key| push(out, key.into()));
                work
            })
            .await;
        output.strings(base.prefixes.iter()).await;
        let tails = ids.codes.iter().map(|&id| base.tails.get(id as usize));
        output.strings(tails).await;
        let mut last = 0;
        output
            .each(ids.codes.iter(), |out, &id| {
                push_near(out, &mut last, base.prefix_of.get(id as usize));
                1
            })
            .await;
        let texts = texts.codes.iter();
        output
            .strings(texts.map(|&text| base.texts.get(text as usize)))
            .await;

        push(&mut output.bytes, base.groups.len() as u64);
        let cells = base.groups.iter().flat_map(|top| document.group_cells(top));
        output
            .each(cells, |out, word| {
                let rest = if is_leaf(word) { 0 } else { payload(word) };
                push(out, (rest as u64) << 3 | u64::from(kind(word)));
                1
            })
            .await;
        push(&mut output.bytes, base.places.count() as u64);
        output
            .each(0..base.places.count(), |out, node| {
                push(out, base.places.group(node) as u64);
                1
            })
            .await;
        for part in values {
            output.end_step().await;
            output.bytes.extend(part);
        }
        swap(&mut output.bytes, &output.shared);
    }

    /// The same document without what edits left behind.
    async fn rebuilt(self, output: &mut Output) -> Document {
        const WITHIN: &str = "a document stays within what the reader accepts";
        let mut reader = Reader::new();
        let mut json = Vec::new();
        let report = self.report.clone();
        let mut pieces = self.into_json_pieces(&WriteOptions::default());
        while pieces.next(&mut json, output.step) {
            for part in json.chunks(output.step) {
                reader.push(part).expect(WITHIN);
                output.end_step().await;
            }
            json.clear();
        }
        let mut document = reader.finish().expect(WITHIN);
        document.report = report;
        document
    }

    /// Reads what [`Document::to_image`] wrote. Damaged bytes give an error or a document with wrong content, but no panic. The [`limits`](crate::limits) hold here too.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn from_image(image: &[u8]) -> Result<Document, ImageError> {
        let mut reading = pin!(Document::read_image(image));
        loop {
            if let Some(read) = next_step(reading.as_mut()) {
                return read;
            }
        }
    }

    async fn read_image(image: &[u8]) -> Result<Document, ImageError> {
        let mut input = Input(image);
        check(input.take(MAGIC.len())? == MAGIC)?;
        if input.number()? != LAYOUT || input.take(8)? != REFERENCE_KEYS_HASH.to_le_bytes() {
            return Err(ImageError::Version);
        }
        let mut report = ReadReport {
            replaced_utf8: input.number()? != 0,
            replaced_surrogates: input.number()?,
            inexact_numbers: input.number()?,
            standard_context: false,
        };
        let (root, _) = input.strings(usize::MAX)?;
        let keys = input.keys()?;
        let (prefixes, longest_prefix) = input.strings(STRING_BYTES)?;
        pause().await;
        let (tails, longest_tail) = input.strings(STRING_BYTES)?;
        pause().await;
        let mut last = 0;
        let prefix_of: Column = (0..tails.count)
            .map(|_| input.near(&mut last, prefixes.count))
            .collect::<Read<_>>()?;
        pause().await;
        let (texts, _) = input.strings(STRING_BYTES)?;
        pause().await;

        let depth = if root.count > 0 { 2 } else { 0 };
        let mut pattern = Vec::new();
        let mut groups = Vec::new();
        for _ in 0..input.count(NODES)? {
            let slot = pattern.len() as u32;
            let mut leaves = Vec::new();
            input.pattern(&keys, depth, Role::Other, &mut pattern, &mut leaves)?;
            check(kind(pattern[slot as usize]) == OBJECT)?;
            groups.push((slot, leaves));
        }
        let node_count = input.count(NODES)?;
        let group_of = (0..node_count).map(|_| input.below(groups.len()));
        let group_of = group_of.collect::<Read<Vec<_>>>()?;
        let mut rows = vec![0; groups.len()];
        group_of.iter().for_each(|&group| rows[group as usize] += 1);

        let mut literals = Bits::new(texts.count);
        let mut own_ids = Bits::new(tails.count);
        let mut values = Packer::new();
        let mut first = 0;
        let mut cells = 0;
        let mut since_pause = 0;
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
            for &(leaf, is_own_id) in leaves {
                check(rows as usize <= input.0.len())?;
                first += rows;
                let end = if leaf == ID { tails.count } else { texts.count };
                let mut last = 0;
                for _ in 0..rows {
                    let code = input.near(&mut last, end)?;
                    values.push(code);
                    if leaf == LITERAL {
                        literals.set(code as usize);
                    } else if is_own_id {
                        own_ids.set(code as usize);
                    }
                }
                since_pause += rows as usize;
                if since_pause > READ_STEP {
                    since_pause = 0;
                    pause().await;
                }
            }
        }
        check(input.0.is_empty())?;
        for text in literals.list() {
            let text = texts.get(text as usize);
            check(text.len() <= NUMBER_CHARS)?;
            check(matches!(text, "true" | "false") || is_number(text))?;
        }

        // Else each id is short enough.
        if longest_prefix + longest_tail > ID_BYTES {
            for id in 0..tails.count {
                let prefix = prefixes.starts.range(prefix_of.get(id) as usize);
                let most = if own_ids.has(id) {
                    ID_BYTES
                } else {
                    STRING_BYTES
                };
                check(prefix.len() + tails.starts.range(id).len() <= most)?;
            }
        }

        let base = Base {
            places: Places::new(&group_of, groups.len()),
            groups: tops,
            values: values.finish(),
            texts,
            tails,
            prefix_of,
            prefixes,
            plain_ids: OnceLock::new(),
        };
        let mut document = Document::from_base(base, keys, pattern, cells as usize);
        if root.count == 1 {
            let read =
                Document::from_slice(root.get(0).as_bytes()).map_err(|_| ImageError::Damaged)?;
            check(read.is_empty() && read.root.is_some())?;
            check(document.keys.add_names(&read.keys).is_ok())?;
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
