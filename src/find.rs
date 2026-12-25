// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The search for a text in all values.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use crate::block::find_text;
use crate::change::Revision;
use crate::column::Bits;
use crate::store::*;
use crate::value::{Node, NodeId, TextId};

/// What [`Document::find`] found. It belongs to one state of the document.
///
/// ```
/// use spdx3_rs::{Change, Document};
///
/// let json = br#"{"@graph": [{"type": "Person", "name": "Ann"}, {"type": "Person", "name": "Bo"}]}"#;
/// let mut document = Document::from_slice(json)?;
/// let hits = document.find("AN");
/// assert_eq!(hits.nodes(&document).unwrap().count(), 1);
///
/// let mut change = Change::new();
/// change.append(r#"{"type": "Person", "name": "Dan"}"#);
/// document.apply(change)?;
/// assert!(hits.nodes(&document).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Hits {
    revision: Revision,
    texts: Bits,
    ids: Bits,
    nodes: Vec<u32>,
}

/// The document is not in the state that a value was made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongRevision;

impl fmt::Display for WrongRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the document has changed since, or it is another one")
    }
}

impl std::error::Error for WrongRevision {}

impl Hits {
    /// The nodes with a value that holds the text, in the order of `@graph`.
    pub fn nodes<'a>(
        &self,
        document: &'a Document,
    ) -> Result<impl Iterator<Item = Node<'a>>, WrongRevision> {
        self.check(document)?;
        let nodes = self.nodes.iter();
        Ok(nodes.filter_map(|&node| document.node(NodeId::from(node))))
    }

    /// Whether a string holds the text.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn contains(&self, document: &Document, text: TextId) -> Result<bool, WrongRevision> {
        self.check(document)?;
        Ok(self.has(document.current_word(text.into())))
    }

    fn check(&self, document: &Document) -> Result<(), WrongRevision> {
        let is_same = self.revision == document.revision();
        is_same.then_some(()).ok_or(WrongRevision)
    }

    #[inline(always)]
    fn has(&self, word: u32) -> bool {
        match kind(word) {
            TEXT | LITERAL => self.texts.has(payload(word)),
            ID => self.ids.has(payload(word)),
            _ => false,
        }
    }
}

/// The strings of `Base` whose lower case is not that of their ASCII letters.
pub struct Lowered(Vec<(u32, Vec<u8>)>);

impl Lowered {
    fn new(base: &Base) -> Lowered {
        let mut found = Vec::new();
        let mut add = |word, text: &[u8]| {
            let lower = lower(text);
            if !lower.eq_ignore_ascii_case(text) {
                found.push((word, lower));
            }
        };
        each_wide(&base.texts, |code| {
            add(cell(TEXT, code as u32), base.texts.get(code));
        });
        let mut is_wide = Bits::new(base.prefixes.count);
        each_wide(&base.prefixes, |prefix| is_wide.set(prefix));
        let mut ids = Bits::new(base.tails.count);
        each_wide(&base.tails, |id| ids.set(id));
        let summary = is_wide.summary();
        for (part, low, high) in base.prefix_of.parts(0..base.tails.count) {
            if summary.may_have(low as usize, high as usize) {
                let prefixes = base.prefix_of.numbers(part.clone());
                let wide = part
                    .zip(prefixes)
                    .filter(|&(_, prefix)| is_wide.has(prefix as usize));
                wide.for_each(|(id, _)| ids.set(id));
            }
        }
        for id in ids.list() {
            let prefix = base.prefixes.get(base.prefix_of.get(id as usize) as usize);
            add(
                cell(ID, id),
                &[prefix, base.tails.get(id as usize)].concat(),
            );
        }
        Lowered(found)
    }
}

/// Visits the strings that are not ASCII.
fn each_wide(strings: &Strings, mut visit: impl FnMut(usize)) {
    for (part, ..) in strings.starts.parts(0..strings.count) {
        let bytes = strings.starts.get(part.start)..strings.starts.get(part.end);
        if !strings.bytes[bytes.start as usize..bytes.end as usize].is_ascii() {
            part.filter(|&at| !strings.get(at).is_ascii())
                .for_each(&mut visit);
        }
    }
}

/// The lower case, a final sigma as in JavaScript. Halves of characters stay as they are.
fn lower(text: &[u8]) -> Vec<u8> {
    let mut lower = Vec::with_capacity(text.len());
    for chunk in text.utf8_chunks() {
        lower.extend_from_slice(chunk.valid().to_lowercase().as_bytes());
        lower.extend_from_slice(chunk.invalid());
    }
    lower
}

/// Calls `hit` for each string that holds the needle, with ASCII letters equal in both cases.
fn scan(strings: &Strings, needle: &[u8], mut hit: impl FnMut(usize)) {
    let (bytes, starts) = (&strings.bytes, &strings.starts);
    let (mut from, mut string) = (0, 0);
    // In parts, because V8 puts its faster code of a function in place only at the next call.
    while from + needle.len() <= bytes.len() {
        let end = bytes.len().min(from + (1 << 16) + needle.len());
        let Some(found) = find_text(&bytes[..end], from, needle) else {
            from = end + 1 - needle.len();
            continue;
        };
        string = starts.place_of(found as u32, string..strings.count + 1);
        // If the needle lies over the end of the string, so do all later places in it.
        from = starts.get(string + 1) as usize;
        if found + needle.len() <= from {
            hit(string);
        }
    }
}

impl Document {
    /// Finds the strings, numbers, `true` and `false` that hold a text, in any case, and the nodes with such a value.
    ///
    /// Names of properties are not searched, and an empty text is in every value.
    ///
    /// The text and the values are compared in lower case, as `value.toLowerCase().includes(text.toLowerCase())` of JavaScript does.
    /// So a `Σ` that ends a word becomes `ς`: `ΟΣ` is found in `ΟΔΟΣ`, but not in `ΟΣΑ`. Only characters that one of both does not know yet can differ.
    ///
    /// The time can grow with the product of both lengths if a long text almost fits at many places, as among many equal letters.
    pub fn find(&self, text: &str) -> Hits {
        let needle = lower(text.as_bytes());
        let base = &self.base;
        let mut hits = Hits {
            revision: self.revision(),
            texts: Bits::new(base.texts.count + self.more_texts.len()),
            ids: Bits::new(self.id_count()),
            nodes: Vec::new(),
        };
        if needle.is_empty() {
            hits.texts.fill(0..base.texts.count + self.more_texts.len());
            hits.ids.fill(0..self.id_count());
            hits.nodes = self.nodes().map(|node| node.at().into()).collect();
            return hits;
        }
        scan(&base.texts, &needle, |text| hits.texts.set(text));
        self.find_ids(&needle, &mut hits.ids);
        let lowered = self.lowered.get_or_init(|| Arc::new(Lowered::new(base)));
        let holds = |text: &[u8]| find_text(text, 0, &needle).is_some();
        for (word, _) in lowered.0.iter().filter(|(_, text)| holds(text)) {
            match kind(*word) {
                ID => hits.ids.set(payload(*word)),
                _ => hits.texts.set(payload(*word)),
            }
        }
        for (more, first, bits) in [
            (&self.more_texts, base.texts.count, &mut hits.texts),
            (&self.more_ids, base.tails.count, &mut hits.ids),
        ] {
            for (at, _) in (first..).zip(more).filter(|(_, text)| holds(&lower(text))) {
                bits.set(at);
            }
        }
        self.move_hits(&mut hits.ids);
        hits.nodes = self.nodes_with(&hits);
        hits
    }

    /// Gives each renamed id the bit of the id that took its place.
    fn move_hits(&self, hits: &mut Bits) {
        let mut is_done = Bits::new(self.id_count());
        for &id in self.renamed.keys() {
            // An id can be renamed many times, so all on the way get their bit at once.
            let (mut way, mut now) = (Vec::new(), id);
            while !is_done.has(now as usize)
                && let Some(&next) = self.renamed.get(&now)
            {
                way.push(now as usize);
                now = next;
            }
            for id in way {
                is_done.set(id);
                match hits.has(now as usize) {
                    true => hits.set(id),
                    false => hits.unset(id),
                }
            }
        }
    }

    fn find_ids(&self, needle: &[u8], hits: &mut Bits) {
        let base = &self.base;
        // Only the start of an id has `/` or `#`, and it ends with the last one of them.
        let (head, rest) = needle.split_at(prefix_length(needle));
        if head.is_empty() {
            scan(&base.tails, needle, |id| hits.set(id));
        }
        let mut whole = Bits::new(base.prefixes.count);
        scan(&base.prefixes, needle, |prefix| whole.set(prefix));
        let mut ends = Bits::new(base.prefixes.count);
        if !head.is_empty() {
            scan(&base.prefixes, head, |prefix| {
                let text = base.prefixes.get(prefix);
                if text[text.len() - head.len()..].eq_ignore_ascii_case(head) {
                    ends.set(prefix);
                }
            });
        }
        let (some_whole, some_end) = (whole.summary(), ends.summary());
        for (part, low, high) in base.prefix_of.parts(0..base.tails.count) {
            let (low, high) = (low as usize, high as usize);
            if !some_whole.may_have(low, high) && !some_end.may_have(low, high) {
                continue;
            }
            for (id, prefix) in part.clone().zip(base.prefix_of.numbers(part)) {
                let starts = |tail: &[u8]| {
                    let start = tail.get(..rest.len());
                    start.is_some_and(|start| start.eq_ignore_ascii_case(rest))
                };
                if whole.has(prefix as usize)
                    || ends.has(prefix as usize) && starts(base.tails.get(id))
                {
                    hits.set(id);
                }
            }
        }
    }

    fn nodes_with(&self, hits: &Hits) -> Vec<u32> {
        let base = &self.base;
        let mut found = Bits::new(self.node_count as usize);
        let (texts, ids) = (hits.texts.summary(), hits.ids.summary());
        for (group, top) in base.groups.iter().enumerate() {
            let end = after(&self.pattern, top.slot as usize);
            let mut slot = top.slot as usize;
            while slot < end {
                let word = self.pattern[slot];
                slot += 1 + usize::from(is_container(word));
                if is_leaf(word) {
                    let (bits, summary) = match kind(word) {
                        ID => (&hits.ids, &ids),
                        _ => (&hits.texts, &texts),
                    };
                    let from = top.first as usize + payload(word) * top.rows as usize;
                    let members = base.places.range(group);
                    self.column_hits(from, members, bits, summary, &mut found);
                }
            }
        }
        self.set_edited(&mut found, |top| {
            let mut open = vec![self.children(top)];
            while let Some(children) = open.last_mut() {
                let Some((_, value)) = children.next() else {
                    open.pop();
                    continue;
                };
                if hits.has(self.word(value)) {
                    return true;
                }
                open.push(self.children(value));
            }
            false
        });
        found.list()
    }

    /// `members` are the places of the nodes in `Places::members`, and their values start at `from`.
    fn column_hits(
        &self,
        from: usize,
        members: Range<usize>,
        hits: &Bits,
        summary: &Bits,
        found: &mut Bits,
    ) {
        let base = &self.base;
        for (part, low, high) in base.values.parts(from..from + members.len()) {
            if !summary.may_have(low as usize, high as usize) {
                continue;
            }
            let first = members.start + part.start - from;
            for (member, value) in (first..).zip(base.values.numbers(part)) {
                if hits.has(value as usize) {
                    found.set(base.places.members.get(member) as usize);
                }
            }
        }
    }
}
