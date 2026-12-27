// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The search for a text in the values of nodes.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use crate::block::find_text;
use crate::change::Revision;
use crate::column::{Bits, Summary};
use crate::store::*;
use crate::value::{Node, NodeId, TextId};

/// What [`Document::find`] or [`Document::find_in`] found. It belongs to one state of the document.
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
    strings: Matches,
    nodes: Vec<u32>,
}

enum Matches {
    Found {
        texts: Bits,
        ids: Bits,
    },
    /// The text in lower case. Each string is tested when it is asked for.
    Tested(String),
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
    /// The nodes that were found, in the order of `@graph`.
    ///
    /// The iterator borrows the hits too, so keep them in a variable of their own.
    pub fn nodes<'a>(
        &self,
        document: &'a Document,
    ) -> Result<impl Iterator<Item = Node<'a>>, WrongRevision> {
        self.check(document)?;
        let nodes = self.nodes.iter();
        Ok(nodes.filter_map(|&node| document.node(NodeId::from(node))))
    }

    /// Whether a string of the document holds the text, also if it is in no found node. False if no string has the number.
    ///
    /// Unstable: it can change before version 1.0.
    pub fn contains(&self, document: &Document, text: TextId) -> Result<bool, WrongRevision> {
        self.check(document)?;
        Ok(document.text(text).is_some() && self.strings.has(document, text.into()))
    }

    fn check(&self, document: &Document) -> Result<(), WrongRevision> {
        let is_same = self.revision == document.revision();
        is_same.then_some(()).ok_or(WrongRevision)
    }
}

impl Matches {
    #[inline(always)]
    fn has(&self, document: &Document, word: u32) -> bool {
        let word = document.current_word(word);
        match self {
            _ if !is_leaf(word) => false,
            Matches::Found { ids, .. } if kind(word) == ID => ids.has(payload(word)),
            Matches::Found { texts, .. } => texts.has(payload(word)),
            Matches::Tested(needle) => match document.parts(word) {
                (text, "") | ("", text) => holds_text(text, needle),
                (start, end) => holds_text(&[start, end].concat(), needle),
            },
        }
    }
}

/// The strings of `Base` whose lower case is not that of their ASCII letters.
pub struct Lowered(Vec<(u32, String)>);

impl Lowered {
    fn new(base: &Base) -> Lowered {
        let mut found = Vec::new();
        let mut add = |word, text: &str| {
            let lower = text.to_lowercase();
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
        if !strings.text.as_bytes()[bytes.start as usize..bytes.end as usize].is_ascii() {
            part.filter(|&at| !strings.get(at).is_ascii())
                .for_each(&mut visit);
        }
    }
}

/// Whether a string holds the needle, which is in lower case.
fn holds_text(text: &str, needle: &str) -> bool {
    let is_in = |text: &str| {
        needle.is_empty() || find_text(text.as_bytes(), 0, needle.as_bytes()).is_some()
    };
    if text.is_ascii() {
        is_in(text)
    } else {
        is_in(&text.to_lowercase())
    }
}

/// Calls `hit` for each string that holds the needle, with ASCII letters equal in both cases.
fn scan(strings: &Strings, needle: &str, mut hit: impl FnMut(usize)) {
    let (bytes, starts) = (strings.text.as_bytes(), &strings.starts);
    let (mut from, mut string) = (0, 0);
    // In parts, because V8 puts its faster code of a function in place only at the next call.
    while from + needle.len() <= bytes.len() {
        let end = bytes.len().min(from + (1 << 16) + needle.len());
        let Some(found) = find_text(&bytes[..end], from, needle.as_bytes()) else {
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
    /// Names of properties are not searched. An empty text is in every value, and finds every node.
    ///
    /// The text and the values are compared in lower case, as `value.toLowerCase().includes(text.toLowerCase())` of JavaScript does.
    /// So a `Σ` that ends a word becomes `ς`: `ΟΣ` is found in `ΟΔΟΣ`, but not in `ΟΣΑ`. Only characters that one of both does not know yet can differ.
    ///
    /// The time can grow with the product of both lengths if a long text almost fits at many places, as among many equal letters.
    pub fn find(&self, text: &str) -> Hits {
        let needle = text.to_lowercase();
        let base = &self.base;
        if needle.is_empty() {
            return self.find_in(text, self.nodes().map(|node| node.at()));
        }
        let mut texts = Bits::new(base.texts.count + self.more_texts.len());
        let mut ids = Bits::new(self.id_count());
        scan(&base.texts, &needle, |text| texts.set(text));
        self.find_ids(&needle, &mut ids);
        let lowered = self.lowered.get_or_init(|| Arc::new(Lowered::new(base)));
        let holds = |text: &str| find_text(text.as_bytes(), 0, needle.as_bytes()).is_some();
        for (word, _) in lowered.0.iter().filter(|(_, text)| holds(text)) {
            match kind(*word) {
                ID => ids.set(payload(*word)),
                _ => texts.set(payload(*word)),
            }
        }
        for (more, first, bits) in [
            (&self.more_texts, base.texts.count, &mut texts),
            (&self.more_ids, base.tails.count, &mut ids),
        ] {
            for (at, _) in (first..)
                .zip(more)
                .filter(|(_, text)| holds_text(text, &needle))
            {
                bits.set(at);
            }
        }
        self.move_hits(&mut ids);
        let mut nodes = self.nodes_with(&texts, &ids);
        let strings = Matches::Found { texts, ids };
        self.set_edited(&mut nodes, |top| self.holds(top, &strings));
        Hits {
            revision: self.revision(),
            strings,
            nodes: nodes.list(),
        }
    }

    /// Finds the same as [`Document::find`], but only among the given nodes.
    ///
    /// It reads only the values of these nodes if that is less work than the scan of `find`: if they are few, or if most hold the text in their first value.
    /// A node that is given twice is found once, and one that the document does not have is ignored.
    ///
    /// ```
    /// # use spdx3_rs::Document;
    /// # let json = br#"{"@graph": [{"type": "Person", "name": "Ann"}, {"type": "Tool", "name": "an"}, {"type": "Person", "name": "Bo"}]}"#;
    /// # let document = Document::from_slice(json)?;
    /// let people = document.of_class("Person").map(|node| node.at());
    /// let hits = document.find_in("AN", people);
    /// assert_eq!(hits.nodes(&document)?.count(), 1);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn find_in(&self, text: &str, nodes: impl IntoIterator<Item = NodeId>) -> Hits {
        let needle = text.to_lowercase();
        // An empty text is also in a node without values.
        let is_empty = needle.is_empty();
        let strings = Matches::Tested(needle);
        // Each once, because the search in one can take long.
        let mut asked = Bits::new(self.node_count as usize);
        let known = nodes.into_iter().filter(|node| node.0 < self.node_count);
        known.for_each(|node| asked.set(node.0 as usize));
        let mut nodes = asked.list();
        let top = |&node: &u32| self.top(node);
        let width = |top: Spot| after(&self.pattern, top.slot as usize) - top.slot as usize;
        let cells: usize = nodes.iter().filter_map(top).map(width).sum();
        // A node is read only up to its first hit, so nodes whose first value is a hit cost nothing. Some nodes tell how many are not.
        let some: Vec<Spot> = nodes
            .iter()
            .step_by(nodes.len() / 64 + 1)
            .filter_map(top)
            .collect();
        let is_first = |&top: &Spot| {
            self.children(top)
                .next()
                .is_some_and(|(_, value)| strings.has(self, self.word(value)))
        };
        let late = some.len() - some.iter().filter(|top| is_first(top)).count();
        // Measured: a scan reads 16 to 32 values in the time that one takes here.
        if !is_empty && cells / some.len().max(1) * late > self.base.values.about() / 32 {
            let mut hits = self.find(text);
            hits.nodes.retain(|&node| asked.has(node as usize));
            return hits;
        }
        nodes.retain(|&node| {
            self.top(node)
                .is_some_and(|top| is_empty || self.holds(top, &strings))
        });
        Hits {
            revision: self.revision(),
            strings,
            nodes,
        }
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

    fn find_ids(&self, needle: &str, hits: &mut Bits) {
        let base = &self.base;
        // Only the start of an id has `/` or `#`, and it ends with the last one of them.
        let (head, rest) = needle.split_at(prefix_length(needle.as_bytes()));
        if head.is_empty() {
            scan(&base.tails, needle, |id| hits.set(id));
        }
        let mut whole = Bits::new(base.prefixes.count);
        scan(&base.prefixes, needle, |prefix| whole.set(prefix));
        let mut ends = Bits::new(base.prefixes.count);
        if !head.is_empty() {
            scan(&base.prefixes, head, |prefix| {
                let text = base.prefixes.get(prefix);
                let text = text.as_bytes();
                if text[text.len() - head.len()..].eq_ignore_ascii_case(head.as_bytes()) {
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
                let starts = |tail: &str| {
                    let start = tail.as_bytes().get(..rest.len());
                    start.is_some_and(|start| start.eq_ignore_ascii_case(rest.as_bytes()))
                };
                if whole.has(prefix as usize)
                    || ends.has(prefix as usize) && starts(base.tails.get(id))
                {
                    hits.set(id);
                }
            }
        }
    }

    /// The nodes that can have one of the ids in a value. Any edited node can.
    pub(crate) fn nodes_with_ids(&self, mut ids: Bits) -> Vec<u32> {
        self.move_hits(&mut ids);
        let mut nodes = self.nodes_with(&Bits::new(self.base.texts.count), &ids);
        self.set_edited(&mut nodes, |_| true);
        nodes.list()
    }

    /// The nodes with a value in `texts` or `ids`. Edited and removed nodes can be wrong until `set_edited`.
    fn nodes_with(&self, texts: &Bits, ids: &Bits) -> Bits {
        let base = &self.base;
        let mut found = Bits::new(self.node_count as usize);
        let (some_text, some_id) = (texts.summary(), ids.summary());
        for (group, top) in base.groups.iter().enumerate() {
            for (kind, places) in self.columns(top) {
                let (bits, summary) = match kind {
                    ID => (ids, &some_id),
                    _ => (texts, &some_text),
                };
                let members = base.places.range(group);
                self.column_hits(places.start, members, bits, summary, &mut found);
            }
        }
        found
    }

    /// Whether a value inside of an object or array is a hit.
    fn holds(&self, at: Spot, strings: &Matches) -> bool {
        self.children(at)
            .any(|(_, value)| strings.has(self, self.word(value)) || self.holds(value, strings))
    }

    /// `members` are the places of the nodes in `Places::members`, and their values start at `from`.
    fn column_hits(
        &self,
        from: usize,
        members: Range<usize>,
        hits: &Bits,
        summary: &Summary,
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

#[cfg(test)]
mod tests {
    use crate::{Document, NodeId};

    /// The people stay the same, and the tools move the limit between the two ways of [`Document::find_in`].
    #[test]
    fn finds_the_same_among_few_and_among_most_values() {
        for tools in [0, 10, 100, 200, 300, 1_000, 5_000] {
            let mut nodes: Vec<String> = (0..10)
                .map(|at| format!(r#"{{"type": "Person", "spdxId": "https://a/{at}#Ann", "name": "Straße {at}", "x_in": {{"x_deep": [{at}.5]}}}}"#))
                .collect();
            nodes.extend(
                (0..tools).map(|at| format!(r#"{{"type": "Tool", "name": "ann {at}.5"}}"#)),
            );
            let json = format!(r#"{{"@graph": [{}]}}"#, nodes.join(","));
            let document = Document::from_slice(json.as_bytes()).unwrap();
            let found = |text| -> Vec<u32> {
                let hits = document.find_in(text, (0..10).map(NodeId::from));
                let nodes = hits.nodes(&document).unwrap();
                nodes.map(|node| node.at().into()).collect()
            };
            let all: Vec<u32> = (0..10).collect();
            assert_eq!(found(""), all, "{tools} tools");
            assert_eq!(found("STRASSE"), [], "{tools} tools");
            assert_eq!(found("straße"), all, "{tools} tools");
            assert_eq!(found("/3#ann"), [3], "{tools} tools");
            assert_eq!(found("7.5"), [7], "{tools} tools");
            assert_eq!(found("ann 7.5"), [], "{tools} tools");
        }
    }
}
