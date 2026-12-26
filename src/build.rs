// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Turns the events of the parser into the tables of a document.

use std::io::Read;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use crate::intern::Interner;
use crate::limits::{ID_BYTES, NAME_BYTES, NAMES, NODES, PROPERTIES, TYPES, VALUES};
use crate::number::write_javascript;
use crate::read::{Consumer, Event, Limit, Parser, ReadError};
use crate::schema;
use crate::steps::{Pace, STEP, next_step, run};
use crate::store::*;

/// What a key says about the value under it.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Role {
    Type,
    /// `spdxId` or `@id`: the id of the object.
    Id,
    Reference,
    #[default]
    Other,
}

impl Role {
    fn holds_ids(self) -> bool {
        matches!(self, Role::Id | Role::Reference)
    }

    pub fn inside(self) -> Role {
        match self {
            Role::Id => Role::Reference,
            Role::Type => Role::Other,
            role => role,
        }
    }
}

/// The names of the properties, and the lists of keys that objects have.
#[derive(Clone)]
pub struct Keys {
    names: Interner,
    roles: Vec<Role>,
    shapes: Interner,
}

impl Keys {
    pub fn new() -> Keys {
        Keys {
            names: Interner::new(),
            roles: Vec::new(),
            shapes: Interner::new(),
        }
    }

    pub fn code(&mut self, name: &[u8]) -> Result<u32, Limit> {
        if name.len() > NAME_BYTES {
            return Err(Limit::NameBytes);
        }
        if self.len() == NAMES && self.names.find(name, 0).is_none() {
            return Err(Limit::Names);
        }
        let code = self.names.code(name, 0)?;
        if code as usize == self.roles.len() {
            let role = match self.name(code) {
                "type" => Role::Type,
                "spdxId" | "@id" => Role::Id,
                key if schema::is_reference(key) => Role::Reference,
                _ => Role::Other,
            };
            self.roles.push(role);
        }
        Ok(code)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Takes in the names of other keys, but not their shapes.
    pub fn add_names(&mut self, other: &Keys) -> Result<(), Limit> {
        (0..other.len() as u32).try_for_each(|key| self.code(other.name(key).as_bytes()).map(drop))
    }

    pub fn find(&self, name: &str) -> Option<u32> {
        self.names.find(name.as_bytes(), 0)
    }

    pub fn role(&self, key: u32) -> Role {
        self.roles[key as usize]
    }

    pub fn name(&self, key: u32) -> &str {
        std::str::from_utf8(self.names.text(key)).expect("it was a string")
    }

    /// The code of a list of keys, each as 4 bytes.
    pub fn shape(&mut self, keys: &[u8]) -> Result<u32, Limit> {
        if keys.len() > 4 * PROPERTIES {
            return Err(Limit::Properties);
        }
        self.shapes.code(keys, 0)
    }

    pub fn truncate(&mut self, names: usize, shapes: usize) {
        self.names.truncate(names);
        self.roles.truncate(names);
        self.shapes.truncate(shapes);
    }

    pub fn shape_count(&self) -> usize {
        self.shapes.len()
    }

    pub fn of_shape(&self, shape: usize) -> &[u8] {
        self.shapes.text(shape as u32)
    }
}

pub fn keys_of(shape: &[u8]) -> impl ExactSizeIterator<Item = u32> + DoubleEndedIterator {
    shape
        .as_chunks()
        .0
        .iter()
        .map(|&key| u32::from_le_bytes(key))
}

/// Gives codes to the strings of a value.
pub trait Codes {
    fn keys(&mut self) -> &mut Keys;
    /// For strings that are no ids, for numbers, and for true and false.
    fn text(&mut self, text: &[u8]) -> Result<u32, Limit>;
    fn id(&mut self, text: &[u8]) -> Result<u32, Limit>;
}

/// One JSON value as cells, in the order of the text. The cell of an object or an array is followed by the number of its cells.
#[derive(Default)]
pub struct Cells {
    pub cells: Vec<u32>,
    open: Vec<Open>,
    /// The keys of the open objects, each as 4 bytes.
    keys: Vec<u8>,
    /// What the last key says about the values after it.
    role: Role,
    /// Set by [`Reader::javascript_numbers`].
    javascript_numbers: bool,
}

struct Open {
    /// The place of its cell.
    at: usize,
    /// Where its keys start in `keys`, or None for an array.
    keys: Option<usize>,
    items: u32,
    role: Role,
}

impl Cells {
    /// For the value of a property.
    pub fn under(role: Role) -> Cells {
        Cells {
            role,
            ..Cells::default()
        }
    }

    pub fn depth(&self) -> usize {
        self.open.len()
    }

    /// Whether the value is whole after this event.
    pub fn event(
        &mut self,
        event: Event<'_>,
        offset: u64,
        codes: &mut impl Codes,
    ) -> Result<bool, ReadError> {
        let is_whole = self.add(event, codes).map_err(|limit| limit.at(offset))?;
        if matches!(event, Event::Key(_)) && self.repeats_last_key() {
            return Err(ReadError::RepeatedName { offset });
        }
        Ok(is_whole)
    }

    fn repeats_last_key(&self) -> bool {
        let from = self.open.last().and_then(|open| open.keys);
        let mut keys = keys_of(&self.keys[from.unwrap_or_default()..]);
        let last = keys.next_back();
        keys.any(|key| Some(key) == last)
    }

    fn add(&mut self, event: Event<'_>, codes: &mut impl Codes) -> Result<bool, Limit> {
        if self.cells.len() > VALUES {
            return Err(Limit::Values);
        }
        let word = match event {
            Event::Key(name) => {
                let from = self.open.last().and_then(|open| open.keys);
                if from.is_some_and(|from| self.keys.len() - from == 4 * PROPERTIES) {
                    return Err(Limit::Properties);
                }
                let key = codes.keys().code(name)?;
                self.role = codes.keys().role(key);
                self.keys.extend(key.to_le_bytes());
                return Ok(false);
            }
            Event::StartObject => return self.start(Some(self.keys.len())),
            Event::StartArray => return self.start(None),
            Event::EndObject | Event::EndArray => {
                let Some(open) = self.open.pop() else {
                    return Ok(true);
                };
                self.cells[open.at] = match open.keys {
                    None => cell(ARRAY, open.items),
                    Some(from) => {
                        let shape = codes.keys().shape(&self.keys[from..])?;
                        self.keys.truncate(from);
                        cell(OBJECT, shape)
                    }
                };
                self.cells[open.at + 1] = (self.cells.len() - open.at) as u32;
                self.role = open.role;
                return Ok(self.open.is_empty());
            }
            Event::Text(text) if self.role == Role::Id && text.len() > ID_BYTES => {
                return Err(Limit::IdBytes);
            }
            Event::Text(text) if self.role.holds_ids() => cell(ID, codes.id(text)?),
            Event::Text(text) => cell(TEXT, codes.text(text)?),
            Event::Number(text) if self.javascript_numbers => {
                let mut written = Vec::new();
                write_javascript(&mut written, text);
                match &written[..] {
                    b"null" => cell(NULL, 0),
                    number => cell(LITERAL, codes.text(number)?),
                }
            }
            Event::Number(text) => cell(LITERAL, codes.text(text.as_bytes())?),
            Event::Bool(value) => {
                cell(LITERAL, codes.text(if value { b"true" } else { b"false" })?)
            }
            Event::Null => cell(NULL, 0),
        };
        self.count_item()?;
        self.cells.push(word);
        Ok(self.open.is_empty())
    }

    fn start(&mut self, keys: Option<usize>) -> Result<bool, Limit> {
        self.count_item()?;
        self.open.push(Open {
            at: self.cells.len(),
            keys,
            items: 0,
            role: self.role,
        });
        self.role = self.role.inside();
        self.cells.extend([0, 0]);
        Ok(false)
    }

    fn count_item(&mut self) -> Result<(), Limit> {
        if let Some(open) = self.open.last_mut() {
            let has_types = open.keys.is_none() && open.role == Role::Type;
            if has_types && open.items as usize == TYPES {
                return Err(Limit::Types);
            }
            open.items += 1;
        }
        Ok(())
    }
}

/// The strings of a document while it is read.
struct Interners {
    keys: Keys,
    texts: Interner,
    prefixes: Interner,
    /// The part of each id behind its last `/` or `#`, beside the code of the part before.
    tails: Interner,
    last_prefix: u32,
}

impl Codes for Interners {
    fn keys(&mut self) -> &mut Keys {
        &mut self.keys
    }

    fn text(&mut self, text: &[u8]) -> Result<u32, Limit> {
        self.texts.code(text, 0)
    }

    fn id(&mut self, text: &[u8]) -> Result<u32, Limit> {
        let (prefix, tail) = text.split_at(prefix_length(text));
        if self.last_prefix as usize == self.prefixes.len()
            || self.prefixes.text(self.last_prefix) != prefix
        {
            self.last_prefix = self.prefixes.code(prefix, 0)?;
        }
        self.tails.code(tail, self.last_prefix)
    }
}

/// Nodes on their way into a document. Nodes of one structure and type are a group.
struct Builder {
    codes: Interners,
    value: Cells,
    /// Each pattern once: the cells of a node with the numbers from 0 on in place of the strings, and behind them the cells of its type.
    patterns: Interner,
    pattern: Vec<u8>,
    /// Group -> the strings of each of its nodes.
    widths: Vec<u32>,
    group_of: Vec<u32>,
    /// The codes of the strings of all nodes, in the order of the text.
    leaves: Vec<u32>,
    /// The cells of all nodes.
    cells: usize,
}

impl Builder {
    fn new() -> Builder {
        Builder {
            codes: Interners {
                keys: Keys::new(),
                texts: Interner::new(),
                prefixes: Interner::new(),
                tails: Interner::new(),
                last_prefix: 0,
            },
            value: Cells::default(),
            patterns: Interner::new(),
            pattern: Vec::new(),
            widths: Vec::new(),
            group_of: Vec::new(),
            leaves: Vec::new(),
            cells: 0,
        }
    }

    /// Takes the events of nodes, one node after the other.
    fn event(&mut self, event: Event<'_>, offset: u64) -> Result<(), ReadError> {
        if self.value.event(event, offset, &mut self.codes)? {
            self.add_node().map_err(|limit| limit.at(offset))?;
            self.value.cells.clear();
        }
        Ok(())
    }

    fn add_node(&mut self) -> Result<(), Limit> {
        let cells = &self.value.cells;
        let first = self.leaves.len();
        self.pattern.clear();
        let mut at = 0;
        while let Some(&word) = cells.get(at) {
            at += 1;
            if is_container(word) {
                self.pattern.extend(word.to_le_bytes());
                self.pattern.extend(cells[at].to_le_bytes());
                at += 1;
            } else if is_leaf(word) {
                let number = (self.leaves.len() - first) as u32;
                self.pattern.extend(cell(kind(word), number).to_le_bytes());
                self.leaves.push(payload(word) as u32);
            } else {
                self.pattern.extend(word.to_le_bytes());
            }
        }
        let mut at = 2;
        for key in keys_of(self.codes.keys.of_shape(payload(cells[0]))) {
            let end = after(cells, at);
            if self.codes.keys.role(key) == Role::Type {
                self.pattern
                    .extend(cells[at..end].iter().flat_map(|word| word.to_le_bytes()));
            }
            at = end;
        }
        self.cells += cells.len();
        if self.cells > VALUES {
            return Err(Limit::Values);
        }
        let group = self.patterns.code(&self.pattern, 0)?;
        if group as usize == self.widths.len() {
            self.widths.push((self.leaves.len() - first) as u32);
        }
        self.group_of.push(group);
        Ok(())
    }

    async fn finish(self, pace: &mut Pace) -> Document {
        let mut rows = vec![0; self.widths.len()];
        pace.each(self.group_of.iter(), |&group| {
            rows[group as usize] += 1;
            1
        })
        .await;
        let (pattern, starts, _) = self.patterns.into_parts();
        let mut sum = 0;
        let mut groups = Vec::with_capacity(rows.len());
        for ((&rows, width), start) in rows.iter().zip(self.widths).zip(starts) {
            groups.push(Spot {
                slot: start / 4,
                first: sum,
                rows,
            });
            sum += rows * width;
        }
        // Each string of the pattern has a column in `values`, with a row for each node of the group.
        let mut values = vec![0; self.leaves.len()];
        let mut next: Vec<_> = groups.iter().map(|group| group.first as usize).collect();
        let mut leaves = &self.leaves[..];
        pace.each(self.group_of.iter(), |&group| {
            let group = group as usize;
            let end = groups.get(group + 1).map_or(sum, |group| group.first);
            let width = (end - groups[group].first) / rows[group];
            let (row, rest) = leaves.split_at(width as usize);
            for (column, &leaf) in row.iter().enumerate() {
                values[next[group] + column * rows[group] as usize] = leaf;
            }
            next[group] += 1;
            leaves = rest;
            1 + row.len()
        })
        .await;
        drop(self.leaves);
        let codes = self.codes;
        let (tails, prefix_of) = Strings::new(codes.tails, pace).await;
        let base = Base {
            places: Places::new(&self.group_of, groups.len(), pace).await,
            groups,
            values: pace.column(values).await,
            texts: Strings::new(codes.texts, pace).await.0,
            tails,
            prefix_of: pace.column(prefix_of).await,
            prefixes: Strings::new(codes.prefixes, pace).await.0,
            plain_ids: OnceLock::new(),
        };
        let pattern = pattern.as_chunks().0.iter();
        let pattern = pattern.map(|&word| u32::from_le_bytes(word)).collect();
        Document::from_base(base, codes.keys, pattern, self.cells)
    }
}

impl Strings {
    /// With the words beside them.
    async fn new(interner: Interner, pace: &mut Pace) -> (Strings, Vec<u32>) {
        let (mut bytes, starts, besides) = interner.into_parts();
        bytes.shrink_to_fit();
        let text = String::from_utf8(bytes).expect("these were strings");
        let strings = Strings {
            count: starts.len() - 1,
            starts: pace.column(starts).await,
            text,
        };
        (strings, besides)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum At {
    Start,
    /// In the root, outside of `@graph`.
    Root,
    /// Behind the key `@graph`.
    GraphKey,
    Graph,
}

/// Keeps the root apart from the nodes in its `@graph`. Without a `@graph`, the root is the node.
struct RootBuilder {
    at: At,
    root: Builder,
    has_type: bool,
    has_graph: bool,
    nodes: Builder,
}

impl RootBuilder {
    /// The names of the root and of the nodes count together, so both use one table.
    fn swap_keys(&mut self) {
        std::mem::swap(&mut self.root.codes.keys, &mut self.nodes.codes.keys);
    }
}

impl Consumer for RootBuilder {
    fn event(&mut self, event: Event<'_>, offset: u64) -> Result<(), ReadError> {
        match (self.at, event) {
            (At::Start, Event::StartObject) => self.at = At::Root,
            (At::Start, _) => return Err(ReadError::RootNotObject),
            (At::Root, Event::Key(name)) if self.root.value.depth() == 1 => {
                self.has_type |= name == b"type";
                if name == b"@graph" {
                    self.at = At::GraphKey;
                }
            }
            (At::Root, _) => {}
            (At::GraphKey, Event::StartArray) => {
                self.at = At::Graph;
                self.has_graph = true;
                self.swap_keys();
            }
            (At::GraphKey, _) => return Err(ReadError::GraphNotArray),
            (At::Graph, event) if self.nodes.value.depth() > 0 => {
                return self.nodes.event(event, offset);
            }
            (At::Graph, Event::StartObject) if self.nodes.group_of.len() == NODES => {
                return Err(Limit::Nodes.at(offset));
            }
            (At::Graph, Event::StartObject) => return self.nodes.event(event, offset),
            (At::Graph, Event::EndArray) => {
                self.at = At::Root;
                self.swap_keys();
            }
            (At::Graph, _) => {
                let position = self.nodes.group_of.len() as u64;
                return Err(ReadError::NodeNotObject { position });
            }
        }
        let is_end = event == Event::EndObject && self.root.value.depth() == 1;
        if is_end && !self.has_graph && !self.has_type {
            return Err(ReadError::NoGraphOrType);
        }
        self.root.event(event, offset)
    }
}

/// Reads a document that arrives in pieces.
///
/// ```
/// use spdx3_rs::Reader;
///
/// let mut reader = Reader::new().max_bytes(1_000_000);
/// reader.push(br#"{"@graph": [{"type": "Pers"#)?;
/// reader.push(br#"on", "spdxId": "urn:a"}]}"#)?;
/// let document = reader.finish()?;
/// assert!(document.get("urn:a").is_some());
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
pub struct Reader {
    parser: Parser,
    builder: RootBuilder,
    bytes: u64,
    max_bytes: u64,
    failed: bool,
}

impl Default for Reader {
    fn default() -> Reader {
        Reader::new()
    }
}

impl Reader {
    /// A reader that has read nothing.
    pub fn new() -> Reader {
        Reader {
            parser: Parser::new(),
            builder: RootBuilder {
                at: At::Start,
                root: Builder::new(),
                has_type: false,
                has_graph: false,
                nodes: Builder::new(),
            },
            bytes: 0,
            max_bytes: u64::MAX,
            failed: false,
        }
    }

    /// Sets the longest input that is read. Without it there is no such limit.
    ///
    /// This does not bound the memory, which can be many times the size of the text.
    pub fn max_bytes(mut self, bytes: u64) -> Reader {
        self.max_bytes = bytes;
        self
    }

    /// Keeps each number as `JSON.stringify(JSON.parse(input))` of JavaScript writes it, and not as it is spelled: `7.50` as `7.5`, and `1e400` as `null`.
    ///
    /// So [`Document::find`] finds it as a program in JavaScript shows it. The numbers of a [`Change`](crate::Change) stay as they are spelled.
    ///
    /// Unstable: it can change before version 1.0.
    ///
    /// ```
    /// use spdx3_rs::Reader;
    ///
    /// let mut reader = Reader::new().javascript_numbers();
    /// reader.push(br#"{"@graph": [{"type": "Person", "x": 7.50}]}"#)?;
    /// let document = reader.finish()?;
    /// assert_eq!(document.nodes().next().unwrap().object().to_string(), r#"{"type":"Person","x":7.5}"#);
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn javascript_numbers(mut self) -> Reader {
        self.builder.root.value.javascript_numbers = true;
        self.builder.nodes.value.javascript_numbers = true;
        self
    }

    /// Reads the next piece of the text. A piece can end anywhere, also inside a character.
    ///
    /// After an error, each further call gives [`ReadError::Failed`].
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), ReadError> {
        if self.failed {
            return Err(ReadError::Failed);
        }
        self.bytes += chunk.len() as u64;
        let read = if self.bytes > self.max_bytes {
            Err(Limit::InputBytes.at(self.max_bytes))
        } else {
            self.parser.push(chunk, &mut self.builder)
        };
        self.failed = read.is_err();
        read
    }

    /// Ends the text and gives the document.
    pub fn finish(self) -> Result<Document, ReadError> {
        run(self.end(STEP))
    }

    /// Like [`Reader::finish`], but in steps.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn into_finish_steps(self) -> FinishSteps {
        self.finish_steps(STEP)
    }

    pub(crate) fn finish_steps(self, step: usize) -> FinishSteps {
        FinishSteps(Box::pin(self.end(step)))
    }

    async fn end(mut self, step: usize) -> Result<Document, ReadError> {
        self.push(b"")?;
        let counts = self.parser.finish(&mut self.builder)?;
        let RootBuilder {
            root,
            mut nodes,
            has_graph,
            ..
        } = self.builder;
        let mut pace = Pace::new(step);
        let mut document = root.finish(&mut pace).await;
        if has_graph {
            nodes.codes.keys = document.keys.clone();
            let root = Root::new(document);
            document = nodes.finish(&mut pace).await;
            document.root = Some(Arc::new(root));
        }
        document.report = ReadReport {
            replaced_utf8: counts.replaced_utf8,
            replaced_surrogates: counts.replaced_surrogates,
            inexact_numbers: counts.inexact_numbers,
            standard_context: document.has_standard_context(),
        };
        Ok(document)
    }
}

/// Does what [`Reader::finish`] does, but in steps, for a program that has other work on the same thread.
///
/// Unstable: it can change before version 1.0.
///
/// ```
/// use spdx3_rs::Reader;
///
/// let mut reader = Reader::new();
/// reader.push(br#"{"@graph": [{"type": "Person", "spdxId": "urn:a"}]}"#)?;
/// let mut steps = reader.into_finish_steps();
/// let document = loop {
///     if let Some(document) = steps.step() {
///         break document?;
///     }
///     // Other work goes here.
/// };
/// assert_eq!(document.len(), 1);
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
pub struct FinishSteps(Pin<Box<dyn Future<Output = Result<Document, ReadError>> + Send>>);

impl FinishSteps {
    /// Does the next step. `None` means that more steps follow; the last one gives the document or the error. A step is short in a large document too, unless the root or one node has millions of values, or the strings have gigabytes.
    ///
    /// # Panics
    ///
    /// If it is called again after the last step.
    pub fn step(&mut self) -> Option<Result<Document, ReadError>> {
        next_step(self.0.as_mut())
    }
}

impl Document {
    /// Reads a document from a file, a socket or another source of bytes.
    ///
    /// ```
    /// use spdx3_rs::Document;
    ///
    /// let json = r#"{"@graph": [{"type": "Person", "spdxId": "urn:a"}]}"#;
    /// assert_eq!(Document::read(json.as_bytes())?.len(), 1);
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn read(mut input: impl Read) -> Result<Document, ReadError> {
        let mut reader = Reader::new();
        let mut chunk = vec![0; 1 << 16];
        loop {
            match input.read(&mut chunk) {
                Ok(0) => return reader.finish(),
                Ok(length) => reader.push(&chunk[..length])?,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(ReadError::Io(error)),
            }
        }
    }

    /// Reads a document that is in memory.
    pub fn from_slice(json: &[u8]) -> Result<Document, ReadError> {
        let mut reader = Reader::new();
        reader.push(json)?;
        reader.finish()
    }
}
