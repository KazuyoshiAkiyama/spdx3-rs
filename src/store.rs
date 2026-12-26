// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The tables of a document. What was read stays as it is in `Base`, and an edited node is written anew at the end of `Document::pattern`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::block::{count, string_stop};
use crate::build::{Keys, Role, keys_of};
use crate::change::Revision;
use crate::column::{Bits, Column};
use crate::find::Lowered;
use crate::intern::Table;
use crate::links::Index;
use crate::schema;
use crate::steps::Pace;
use crate::value::{Node, NodeId};
use crate::write::array_index;

// The kinds of a cell. The first three are leaves: strings and ids by their code, and the text of a number, true or false.
pub const TEXT: u32 = 0;
pub const ID: u32 = 1;
pub const LITERAL: u32 = 2;
/// With the code of its shape. The next cell has the number of cells of the whole object, and then its values follow.
pub const OBJECT: u32 = 3;
/// With its length. The next cell has the number of cells of the whole array, and then its items follow.
pub const ARRAY: u32 = 4;
pub const NULL: u32 = 5;
/// A value that is elsewhere, at a place in `Document::moved_values`.
pub const ELSEWHERE: u32 = 6;
/// An array that an edit made longer, at a place in `Document::grown`.
pub const GROWN: u32 = 7;

pub const PAYLOAD: u32 = 0x1fff_ffff;
pub const NONE: u32 = u32::MAX;

pub const fn cell(kind: u32, payload: u32) -> u32 {
    kind << 29 | payload
}

pub const fn kind(word: u32) -> u32 {
    word >> 29
}

pub const fn payload(word: u32) -> usize {
    (word & PAYLOAD) as usize
}

pub const fn is_leaf(word: u32) -> bool {
    kind(word) <= LITERAL
}

pub const fn is_container(word: u32) -> bool {
    matches!(kind(word), OBJECT | ARRAY)
}

/// The place behind the value at `at`.
pub fn after(cells: &[u32], at: usize) -> usize {
    at + if is_container(cells[at]) {
        cells[at + 1] as usize
    } else {
        1
    }
}

/// The length of the part of an id that is stored once for many ids.
pub fn prefix_length(id: &[u8]) -> usize {
    let cut = id.iter().rposition(|byte| matches!(byte, b'/' | b'#'));
    cut.map_or(0, |at| at + 1)
}

pub fn string_of(text: &[u8]) -> String {
    String::from_utf8(text.to_vec()).expect("the strings of events are UTF-8")
}

pub struct Strings {
    pub count: usize,
    pub starts: Column,
    pub text: String,
}

impl Strings {
    pub fn get(&self, at: usize) -> &str {
        &self.text[self.starts.range(at)]
    }
}

/// Where a value is. The leaves of a pattern in `Base` are numbers of columns, and the row says which value of the column it is.
#[derive(Clone, Copy)]
pub struct Spot {
    /// The place in `Document::pattern`.
    pub slot: u32,
    /// The place in `Base::values` of the row in the first column of the group.
    pub first: u32,
    /// The length of a column, or 0 if the leaves in the pattern are the values.
    pub rows: u32,
}

impl Spot {
    /// A place in the pattern whose leaves are the values.
    pub fn own(slot: u32) -> Spot {
        Spot {
            slot,
            first: 0,
            rows: 0,
        }
    }
}

/// The group and the row of each node. A block of 128 nodes has a table of its groups, each with the row where the block begins, and a node has the number of its group in that table.
pub struct Places {
    local: Vec<u8>,
    tables: Vec<u32>,
    groups: Vec<[u32; 2]>,
    /// The members of a group are at `starts[group]..starts[group + 1]`, in ascending order.
    starts: Vec<u32>,
    pub members: Column,
}

const BLOCK: usize = 128;

impl Places {
    pub async fn new(group_of: &[u32], group_count: usize, pace: &mut Pace) -> Places {
        let mut local = Vec::with_capacity(group_of.len());
        let (mut tables, mut groups) = (Vec::new(), Vec::<[u32; 2]>::new());
        let mut starts = vec![0; group_count + 1];
        // Group -> its last entry in `groups`.
        let mut entry_of = vec![usize::MAX; group_count];
        pace.each(group_of.chunks(BLOCK), |block| {
            let table = groups.len();
            tables.push(table as u32);
            for &group in block {
                let entry = &mut entry_of[group as usize];
                if *entry == usize::MAX || *entry < table {
                    *entry = groups.len();
                    groups.push([group, starts[group as usize]]);
                }
                local.push((*entry - table) as u8);
                starts[group as usize] += 1;
            }
            block.len()
        })
        .await;
        groups.shrink_to_fit();
        let mut sum = 0;
        for start in &mut starts {
            sum += std::mem::replace(start, sum);
        }
        let mut next = starts.clone();
        let mut members = vec![0; group_of.len()];
        pace.each((0..).zip(group_of), |(node, &group)| {
            members[next[group as usize] as usize] = node;
            next[group as usize] += 1;
            1
        })
        .await;
        Places {
            local,
            tables,
            groups,
            starts,
            members: pace.column(members).await,
        }
    }

    pub fn count(&self) -> usize {
        self.local.len()
    }

    #[inline(always)]
    fn entry(&self, node: usize) -> [u32; 2] {
        self.groups[self.tables[node / BLOCK] as usize + usize::from(self.local[node])]
    }

    #[inline(always)]
    pub fn group(&self, node: usize) -> usize {
        self.entry(node)[0] as usize
    }

    /// The row at the start of the block, and one for each earlier node of the group in the block.
    fn row(&self, node: usize) -> u32 {
        let earlier = &self.local[node / BLOCK * BLOCK..node];
        self.entry(node)[1] + count(earlier, self.local[node])
    }

    /// The places in `members` of the nodes of a group.
    pub fn range(&self, group: usize) -> Range<usize> {
        self.starts[group] as usize..self.starts[group + 1] as usize
    }
}

/// What was read.
pub struct Base {
    pub places: Places,
    /// The first node of each group.
    pub groups: Vec<Spot>,
    /// The codes of the strings, one column after the other.
    pub values: Column,
    pub texts: Strings,
    pub tails: Strings,
    /// Id -> its string in `prefixes`.
    pub prefix_of: Column,
    pub prefixes: Strings,
    /// JSON writes all ids as they are. Found out by the first text that is written.
    pub plain_ids: OnceLock<bool>,
}

impl Base {
    pub fn has_plain_ids(&self) -> bool {
        *self.plain_ids.get_or_init(|| {
            let is_plain = |text: &str| string_stop(text.as_bytes(), 0, &mut true) == text.len();
            is_plain(&self.prefixes.text) && is_plain(&self.tails.text)
        })
    }
}

/// The root object without its nodes.
pub struct Root {
    /// Has the root as its one node.
    pub document: Document,
    json: String,
    context: Option<String>,
}

impl Root {
    pub fn new(document: Document) -> Root {
        Root {
            json: document
                .nodes()
                .map(|node| node.object().to_string())
                .collect(),
            context: document.context(),
            document,
        }
    }
}

/// What the reader noticed. It stays as it is when the document changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReadReport {
    /// Bytes that are not UTF-8 were read as U+FFFD.
    pub replaced_utf8: bool,
    /// Lone surrogates, such as the escape `\ud800` without its second half. Each was read as U+FFFD, in strings and in names.
    pub replaced_surrogates: u64,
    /// Numbers whose value changes in a 64-bit floating-point number and back. [`JsonForm::Source`](crate::JsonForm::Source) keeps them, and [`JsonForm::JavaScript`](crate::JsonForm::JavaScript) does not.
    pub inexact_numbers: u64,
    /// `@context` is the official one of a version in [`schema::VERSIONS`]. With another context, names and ids can stand for something else: they are not expanded.
    pub standard_context: bool,
}

/// Tells documents apart. A clone has a number of its own, because its next edit gives new codes another meaning.
#[derive(PartialEq)]
pub struct Identity(u64);

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A number that no other call gives.
pub fn unique() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Clone for Identity {
    fn clone(&self) -> Identity {
        Identity(unique())
    }
}

impl Identity {
    pub fn number(&self) -> u64 {
        self.0
    }
}

/// An SPDX 3 document: the objects of `@graph`, which are called nodes here.
///
/// It can be shared between threads. A clone shares most of what was read.
///
/// ```
/// use spdx3_rs::Document;
///
/// let json = br#"{"@graph": [
///     {"type": "software_Package", "spdxId": "urn:a", "name": "zlib"},
///     {"type": "Relationship", "spdxId": "urn:r", "relationshipType": "dependsOn", "from": "urn:b", "to": ["urn:a"]}
/// ]}"#;
/// let document = Document::from_slice(json)?;
/// let package = document.get("urn:a").unwrap();
/// assert_eq!(package.object().text("name").unwrap(), "zlib");
/// assert_eq!(package.referrers().count(), 1);
/// # Ok::<(), spdx3_rs::ReadError>(())
/// ```
#[derive(Clone)]
pub struct Document {
    pub(crate) base: Arc<Base>,
    pub(crate) keys: Keys,
    pub(crate) pattern: Vec<u32>,
    /// The cells of all nodes that were read, and of all edits.
    pub(crate) cells: usize,
    pub(crate) moved_values: Vec<Spot>,
    pub(crate) grown: Vec<Grown>,
    /// The strings that edits brought. Their codes follow those of `base`.
    pub(crate) more_texts: Vec<String>,
    pub(crate) more_ids: Vec<String>,
    pub(crate) more_bytes: usize,
    /// No change was ever made, so the tables hold nothing that was undone.
    pub(crate) is_as_read: bool,
    /// All nodes there ever were.
    pub(crate) node_count: u32,
    /// Edited node -> the place of its object in `pattern`, or NONE if it is removed.
    pub(crate) edited: BTreeMap<u32, u32>,
    /// The removed nodes, ascending.
    pub(crate) removed: Vec<u32>,
    /// The code of an id in the cells -> the code of the id that took its place.
    pub(crate) renamed: BTreeMap<u32, u32>,
    pub(crate) root: Option<Arc<Root>>,
    pub(crate) report: ReadReport,
    pub(crate) identity: Identity,
    pub(crate) revision: Revision,
    pub(crate) index: OnceLock<Arc<Index>>,
    /// The codes of all ids.
    pub(crate) id_table: OnceLock<Table>,
    pub(crate) lowered: OnceLock<Arc<Lowered>>,
}

/// `last` behind the items of the array at `before`. A value that is no array counts as an array with one item.
#[derive(Clone, Copy)]
pub struct Grown {
    pub before: Spot,
    pub last: Spot,
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Document({} nodes)", self.len())
    }
}

impl Default for Document {
    fn default() -> Document {
        Document::new()
    }
}

impl Document {
    /// A document without nodes and with the context of SPDX 3.0.1.
    pub fn new() -> Document {
        let json = format!(r#"{{"@context":"{}","@graph":[]}}"#, context_of("3.0.1"));
        Document::from_slice(json.as_bytes()).expect("this is a document")
    }

    pub(crate) fn from_base(base: Base, keys: Keys, pattern: Vec<u32>, cells: usize) -> Document {
        Document {
            node_count: base.places.count() as u32,
            base: Arc::new(base),
            keys,
            pattern,
            cells,
            moved_values: Vec::new(),
            grown: Vec::new(),
            more_texts: Vec::new(),
            more_ids: Vec::new(),
            more_bytes: 0,
            is_as_read: true,
            edited: BTreeMap::new(),
            removed: Vec::new(),
            renamed: BTreeMap::new(),
            root: None,
            report: ReadReport::default(),
            identity: Identity(unique()),
            revision: Revision::next(),
            index: OnceLock::new(),
            id_table: OnceLock::new(),
            lowered: OnceLock::new(),
        }
    }

    /// What the reader noticed.
    pub fn report(&self) -> &ReadReport {
        &self.report
    }

    /// The root object as JSON, with an empty `@graph`. None if the root is itself the one node, because it has no `@graph`.
    pub fn root_json(&self) -> Option<&str> {
        self.root.as_ref().map(|root| root.json.as_str())
    }

    /// The value of `@context` of the root as JSON.
    pub fn context_json(&self) -> Option<Cow<'_, str>> {
        match &self.root {
            Some(root) => root.context.as_deref().map(Cow::Borrowed),
            None => self.context().map(Cow::Owned),
        }
    }

    pub(crate) fn context(&self) -> Option<String> {
        let value = self.nodes().next()?.object().get("@context")?;
        Some(value.to_string())
    }

    pub(crate) fn has_standard_context(&self) -> bool {
        let context = self.context_json();
        let standard = |version| {
            let url = format!("\"{}\"", context_of(version));
            context.as_deref() == Some(url.as_str())
        };
        schema::VERSIONS.iter().any(|version| standard(version))
    }

    /// The objects and arrays around a node.
    pub(crate) fn node_depth(&self) -> usize {
        if self.root.is_some() { 2 } else { 0 }
    }

    /// Whether an object can stand as the root without a `@graph`.
    pub(crate) fn can_be_root(&self, top: Spot) -> bool {
        self.named(top, "type").is_some() && self.named(top, "@graph").is_none()
    }

    /// The number of nodes.
    pub fn len(&self) -> usize {
        self.node_count as usize - self.removed.len()
    }

    /// Whether there is no node.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All nodes in the order of `@graph`.
    pub fn nodes(&self) -> impl ExactSizeIterator<Item = Node<'_>> {
        (0..self.len()).map(|position| self.node_at(position))
    }

    /// The node with a number, or None if there is none.
    pub fn node(&self, at: NodeId) -> Option<Node<'_>> {
        let is_there = at.0 < self.node_count && self.edited.get(&at.0) != Some(&NONE);
        is_there.then(|| Node::new(self, at.0))
    }

    /// The place of a node in `@graph`, from 0 on. It becomes smaller when a node before it is removed.
    pub fn position(&self, at: NodeId) -> Option<usize> {
        self.top(at.0)?;
        Some(at.0 as usize - self.removed.partition_point(|&removed| removed < at.0))
    }

    /// The node at a place in `@graph`.
    pub fn nth(&self, position: usize) -> Option<Node<'_>> {
        (position < self.len()).then(|| self.node_at(position))
    }

    fn node_at(&self, position: usize) -> Node<'_> {
        // Before the removed node at the place n of the list, there are n fewer nodes than its number says.
        let (mut low, mut high) = (0, self.removed.len());
        while low < high {
            let middle = (low + high) / 2;
            if self.removed[middle] as usize - middle <= position {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Node::new(self, (position + low) as u32)
    }

    /// All nodes of a class or of a class that inherits from it, in the order of `@graph`.
    ///
    /// ```
    /// # let json = br#"{"@graph": [{"type": "software_File"}, {"type": "Person"}]}"#;
    /// # let document = spdx3_rs::Document::from_slice(json)?;
    /// assert_eq!(document.of_class("Agent").count(), 1);
    /// assert_eq!(document.of_class("Element").count(), 2);
    /// # Ok::<(), spdx3_rs::ReadError>(())
    /// ```
    pub fn of_class<'a>(&'a self, class: &str) -> impl Iterator<Item = Node<'a>> + use<'a> {
        let mut found = Bits::new(self.node_count as usize);
        let places = &self.base.places;
        // All nodes of a group have equal types.
        for (group, &top) in self.base.groups.iter().enumerate() {
            if self.is_of(top, class) {
                let members = places.range(group);
                members.for_each(|at| found.set(places.members.get(at) as usize));
            }
        }
        self.set_edited(&mut found, |top| self.is_of(top, class));
        let found = found.list().into_iter();
        found.map(|number| Node::new(self, number))
    }

    /// Sets the bits of the edited nodes as `is_hit` says, and unsets those of the removed ones.
    pub(crate) fn set_edited(&self, bits: &mut Bits, is_hit: impl Fn(Spot) -> bool) {
        for &node in self.edited.keys() {
            bits.unset(node as usize);
            if self.top(node).is_some_and(&is_hit) {
                bits.set(node as usize);
            }
        }
    }

    pub(crate) fn is_of(&self, top: Spot, class: &str) -> bool {
        self.types(top)
            .any(|word| schema::is_subclass(self.parts(word).0, class))
    }

    /// The object of a node, or None after its removal.
    pub(crate) fn top(&self, node: u32) -> Option<Spot> {
        match self.edited.get(&node) {
            Some(&NONE) => None,
            Some(&slot) => Some(Spot::own(slot)),
            None => {
                let places = &self.base.places;
                let at = node as usize;
                (at < places.count()).then(|| {
                    let group = self.base.groups[places.group(at)];
                    Spot {
                        first: group.first + places.row(at),
                        ..group
                    }
                })
            }
        }
    }

    /// The cell of a value, a leaf with the code of its string.
    #[inline(always)]
    pub(crate) fn word(&self, at: Spot) -> u32 {
        let word = self.pattern[at.slot as usize];
        if at.rows > 0 && is_leaf(word) {
            let place = at.first as usize + payload(word) * at.rows as usize;
            cell(kind(word), self.base.values.get(place))
        } else {
            word
        }
    }

    /// The cells of the pattern of a group, without the numbers of cells of its objects and arrays.
    pub(crate) fn group_cells(&self, group: &Spot) -> impl Iterator<Item = u32> {
        let mut slot = group.slot as usize;
        let end = after(&self.pattern, slot);
        std::iter::from_fn(move || {
            let word = *self.pattern[..end].get(slot)?;
            slot += 1 + usize::from(is_container(word));
            Some(word)
        })
    }

    /// The columns of a group: the kind of the strings, and their places in `Base::values`.
    pub(crate) fn columns(&self, group: &Spot) -> impl Iterator<Item = (u32, Range<usize>)> {
        let Spot { first, rows, .. } = *group;
        let leaves = self.group_cells(group).filter(|&word| is_leaf(word));
        leaves.map(move |word| {
            let start = first as usize + payload(word) * rows as usize;
            (kind(word), start..start + rows as usize)
        })
    }

    /// The code that an id in the cells has now.
    #[inline(always)]
    pub(crate) fn current(&self, mut id: u32) -> u32 {
        while let Some(&now) = self.renamed.get(&id) {
            id = now;
        }
        id
    }

    pub(crate) fn id_count(&self) -> usize {
        self.base.tails.count + self.more_ids.len()
    }

    /// The two parts of the string of a leaf.
    pub(crate) fn parts(&self, word: u32) -> (&str, &str) {
        let (base, code) = (&*self.base, payload(word));
        if kind(word) != ID {
            let text = if code < base.texts.count {
                base.texts.get(code)
            } else {
                &self.more_texts[code - base.texts.count]
            };
            (text, "")
        } else if code < base.tails.count {
            let prefix = base.prefixes.get(base.prefix_of.get(code) as usize);
            (prefix, base.tails.get(code))
        } else {
            (&self.more_ids[code - base.tails.count], "")
        }
    }

    /// The members of an object or the items of an array, and nothing of another value.
    pub(crate) fn children(&self, mut at: Spot) -> Children<'_> {
        let mut children = Children {
            document: self,
            keys: &[],
            at,
            left: 0,
            rest: Vec::new(),
        };
        let mut word = self.pattern[at.slot as usize];
        if kind(word) == GROWN {
            while kind(word) == GROWN {
                let grown = self.grown[payload(word)];
                children.rest.push((NONE, grown.last));
                at = grown.before;
                word = self.pattern[at.slot as usize];
            }
            if kind(word) != ARRAY {
                children.rest.push((NONE, at));
            }
        }
        if kind(word) == ARRAY {
            children.left = payload(word);
        } else if kind(word) == OBJECT && children.rest.is_empty() {
            children.keys = self.keys.of_shape(payload(word));
            children.left = children.keys.len() / 4;
        }
        children.at = Spot {
            slot: at.slot + 2,
            ..at
        };
        children
    }

    /// The value under a key of an object.
    pub(crate) fn member(&self, object: Spot, key: u32) -> Option<Spot> {
        let word = self.pattern[object.slot as usize];
        if kind(word) != OBJECT {
            return None;
        }
        // Without `children`, which does more than one lookup needs.
        let mut keys = keys_of(self.keys.of_shape(payload(word)));
        let place = keys.position(|other| other == key)?;
        let first = object.slot as usize + 2;
        let slot = (0..place).fold(first, |slot, _| after(&self.pattern, slot));
        Some(self.at_slot(slot, object))
    }

    /// The value at a place in the pattern of an object or array.
    #[inline(always)]
    fn at_slot(&self, slot: usize, within: Spot) -> Spot {
        let word = self.pattern[slot];
        match kind(word) {
            ELSEWHERE => self.moved_values[payload(word)],
            _ => Spot {
                slot: slot as u32,
                ..within
            },
        }
    }

    /// The value under a name in an object.
    pub(crate) fn named(&self, object: Spot, name: &str) -> Option<Spot> {
        self.member(object, self.keys.find(name)?)
    }

    /// Where the id of an object is: under `spdxId`, else under `@id`.
    pub(crate) fn id_of(&self, object: Spot) -> Option<Spot> {
        let ids = self.children(object).filter(|&(key, value)| {
            key != NONE && self.keys.role(key) == Role::Id && kind(self.word(value)) == ID
        });
        ids.max_by_key(|&(key, _)| self.keys.name(key) == "spdxId")
            .map(|(_, value)| value)
    }

    /// The cells of the types of an object.
    pub(crate) fn types(&self, object: Spot) -> impl Iterator<Item = u32> {
        let mut members = self.children(object);
        let value = members.find(|&(key, _)| self.keys.role(key) == Role::Type);
        let value = value.map(|(_, value)| value);
        let one = value.map(|value| self.word(value));
        let array = value.filter(|&value| matches!(kind(self.word(value)), ARRAY | GROWN));
        let items = array.into_iter().flat_map(|value| self.children(value));
        one.into_iter()
            .chain(items.map(|(_, item)| self.word(item)))
            .filter(|&word| kind(word) == TEXT)
    }

    /// The text of a number, of true or of false.
    pub(crate) fn literal(&self, word: u32) -> &str {
        self.parts(word).0
    }

    /// A leaf with the code that its id has now.
    #[inline(always)]
    pub(crate) fn current_word(&self, word: u32) -> u32 {
        if kind(word) == ID && !self.renamed.is_empty() {
            cell(ID, self.current(payload(word) as u32))
        } else {
            word
        }
    }
}

fn context_of(version: &str) -> String {
    format!("https://spdx.org/rdf/{version}/spdx-context.jsonld")
}

/// Values with the codes of their keys, and with NONE for the items of an array.
#[derive(Clone)]
pub struct Children<'a> {
    document: &'a Document,
    /// The keys of the values that are left, each as 4 bytes. Empty for an array.
    keys: &'a [u8],
    /// The next value, of `left` values that follow each other.
    at: Spot,
    left: usize,
    /// The values after that, the next one last.
    rest: Vec<(u32, Spot)>,
}

impl Children<'_> {
    /// In the order of JavaScript, where keys that are array indexes come first.
    pub fn sorted(mut self) -> Self {
        let keys = &self.document.keys;
        let index = |&(key, _): &(u32, Spot)| array_index(keys.name(key)).unwrap_or(u32::MAX);
        if self.clone().any(|member| index(&member) != u32::MAX) {
            self.rest = self.by_ref().collect();
            self.rest.sort_by_key(index);
            self.rest.reverse();
        }
        self
    }
}

impl Iterator for Children<'_> {
    type Item = (u32, Spot);

    #[inline]
    fn next(&mut self) -> Option<(u32, Spot)> {
        if self.left == 0 {
            return self.rest.pop();
        }
        self.left -= 1;
        let mut key = NONE;
        if let Some((first, rest)) = self.keys.split_first_chunk() {
            key = u32::from_le_bytes(*first);
            self.keys = rest;
        }
        let pattern = &self.document.pattern;
        let slot = self.at.slot as usize;
        self.at.slot = after(pattern, slot) as u32;
        Some((key, self.document.at_slot(slot, self.at)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let length = self.left + self.rest.len();
        (length, Some(length))
    }
}

impl ExactSizeIterator for Children<'_> {}
