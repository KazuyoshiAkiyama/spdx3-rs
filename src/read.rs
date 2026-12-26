// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads JSON that arrives in pieces and hands it on as events.

use std::borrow::Cow;
use std::fmt;

use crate::block;
use crate::limits::*;
use crate::number;

/// Why a text is not read as an SPDX 3 document.
#[derive(Debug)]
#[non_exhaustive]
pub enum ReadError {
    /// The input could not be read.
    Io(std::io::Error),
    /// The text is not JSON.
    Syntax {
        /// The place in bytes of the token that does not fit there, of the wrong character or escape in a string, or of the end of the input.
        offset: u64,
    },
    /// The JSON value is not an object.
    RootNotObject,
    /// `@graph` is not an array.
    GraphNotArray,
    /// The root has neither `@graph` nor `type`.
    NoGraphOrType,
    /// An object has two properties with one name, compared after escapes are resolved and lone surrogates are replaced.
    RepeatedName {
        /// The place in bytes of the second one.
        offset: u64,
    },
    /// An item of `@graph` is not an object.
    NodeNotObject {
        /// The place of the item in `@graph`, from 0 on.
        position: u64,
    },
    /// An earlier call of this [`Reader`](crate::Reader) gave an error.
    Failed,
    /// The input is past a limit of this library, or past [`Reader::max_bytes`](crate::Reader::max_bytes).
    TooLarge {
        /// The limit.
        limit: Limit,
        /// The place in bytes where the text goes past the limit: the start of a string, a number, a word such as `true` or a bracket, or the first byte past `max_bytes`.
        offset: u64,
    },
}

/// The limit that an input or a change is past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Limit {
    /// What [`Reader::max_bytes`](crate::Reader::max_bytes) allows.
    InputBytes,
    /// [`limits::DEPTH`](crate::limits::DEPTH)
    Depth,
    /// [`limits::STRING_BYTES`](crate::limits::STRING_BYTES)
    StringBytes,
    /// [`limits::ID_BYTES`](crate::limits::ID_BYTES)
    IdBytes,
    /// [`limits::NAME_BYTES`](crate::limits::NAME_BYTES)
    NameBytes,
    /// [`limits::NUMBER_CHARS`](crate::limits::NUMBER_CHARS)
    NumberChars,
    /// [`limits::PROPERTIES`](crate::limits::PROPERTIES)
    Properties,
    /// [`limits::TYPES`](crate::limits::TYPES)
    Types,
    /// [`limits::NAMES`](crate::limits::NAMES)
    Names,
    /// [`limits::NODES`](crate::limits::NODES)
    Nodes,
    /// [`limits::STRINGS`](crate::limits::STRINGS)
    Strings,
    /// [`limits::TEXT_BYTES`](crate::limits::TEXT_BYTES)
    TextBytes,
    /// [`limits::VALUES`](crate::limits::VALUES)
    Values,
}

impl Limit {
    pub(crate) fn at(self, offset: u64) -> ReadError {
        ReadError::TooLarge {
            limit: self,
            offset,
        }
    }
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (most, of) = match self {
            Limit::InputBytes => return f.write_str("more bytes than Reader::max_bytes allows"),
            Limit::Depth => (DEPTH, "objects and arrays inside each other"),
            Limit::StringBytes => (STRING_BYTES, "bytes in a string"),
            Limit::IdBytes => (ID_BYTES, "bytes in an id"),
            Limit::NameBytes => (NAME_BYTES, "bytes in the name of a property"),
            Limit::NumberChars => (NUMBER_CHARS, "characters in a number"),
            Limit::Properties => (PROPERTIES, "properties in an object"),
            Limit::Types => (TYPES, "types of an object"),
            Limit::Names => (NAMES, "different names of properties"),
            Limit::Nodes => (NODES, "nodes"),
            Limit::Strings => (STRINGS, "different strings"),
            Limit::TextBytes => (TEXT_BYTES, "bytes in all strings, or than the memory holds"),
            Limit::Values => (VALUES, "values"),
        };
        write!(f, "more than {most} {of}")
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Io(error) => write!(f, "the input could not be read: {error}"),
            ReadError::Syntax { offset } => write!(f, "not JSON at byte {offset}"),
            ReadError::RootNotObject => f.write_str("the JSON value is not an object"),
            ReadError::GraphNotArray => f.write_str("@graph is not an array"),
            ReadError::NoGraphOrType => f.write_str("the root has neither @graph nor type"),
            ReadError::RepeatedName { offset } => {
                write!(f, "an object has a property twice, at byte {offset}")
            }
            ReadError::NodeNotObject { position } => {
                write!(f, "item {position} of @graph is not an object")
            }
            ReadError::Failed => f.write_str("the reader gave an error before"),
            ReadError::TooLarge { limit, offset } => write!(f, "{limit}, at byte {offset}"),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// `std::io::Error` has no `PartialEq`.
#[cfg(test)]
impl PartialEq for ReadError {
    fn eq(&self, other: &ReadError) -> bool {
        format!("{self:?}") == format!("{other:?}")
    }
}

/// The parts of a JSON text in its order. Strings and keys are bytes that are known to be UTF-8.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event<'a> {
    StartObject,
    EndObject,
    StartArray,
    EndArray,
    Key(&'a [u8]),
    Text(&'a [u8]),
    /// The text of the number in the input.
    Number(&'a str),
    Bool(bool),
    Null,
}

pub trait Consumer {
    /// `offset` is the place in bytes where the token of the event starts.
    fn event(&mut self, event: Event<'_>, offset: u64) -> Result<(), ReadError>;
}

#[derive(Debug, Default, PartialEq)]
pub struct Counts {
    /// Bytes that are not UTF-8 became U+FFFD.
    pub replaced_utf8: bool,
    /// Lone surrogates, each of which became U+FFFD.
    pub replaced_surrogates: u64,
    /// Numbers whose value an `f64` does not keep.
    pub inexact_numbers: u64,
}

/// What the grammar allows next.
#[derive(Clone, Copy)]
enum Next {
    Value,
    ValueOrEnd,
    Key,
    KeyOrEnd,
    Colon,
    CommaOrEnd,
    End,
}

/// The present token, and what its scan found.
struct Token {
    /// The place of its first byte in the text.
    start: u64,
    /// The last byte is a backslash that waits for the character after it.
    in_escape: bool,
    escapes: u64,
    ascii: bool,
}

impl Token {
    fn new(start: u64) -> Token {
        Token {
            start,
            in_escape: false,
            escapes: 0,
            ascii: true,
        }
    }

    fn check(&self, length: u64, limit: Limit, most: usize) -> Result<(), ReadError> {
        if length > most as u64 {
            return Err(limit.at(self.start));
        }
        Ok(())
    }
}

const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

/// After an error the parser is of no more use.
pub struct Parser {
    /// The bytes of the pieces before the present one.
    before: u64,
    /// The bytes of a byte order mark that may still come.
    mark: &'static [u8],
    next: Next,
    /// The levels around the text.
    depth: usize,
    /// The closing bracket of each open object and array.
    open: Vec<u8>,
    /// The start of a token that the last piece cut.
    pending: Vec<u8>,
    token: Token,
    unescaped: String,
    counts: Counts,
}

impl Parser {
    pub fn new() -> Parser {
        Parser::at_depth(0)
    }

    /// For a text that will stand inside `depth` objects and arrays.
    pub fn at_depth(depth: usize) -> Parser {
        Parser {
            depth,
            before: 0,
            mark: BYTE_ORDER_MARK,
            next: Next::Value,
            open: Vec::new(),
            pending: Vec::new(),
            token: Token::new(0),
            unescaped: String::new(),
            counts: Counts::default(),
        }
    }

    pub fn push(&mut self, piece: &[u8], to: &mut impl Consumer) -> Result<(), ReadError> {
        if piece.is_empty() {
            return Ok(());
        }
        let mut at = 0;
        while let Some((&expected, rest)) = self.mark.split_first() {
            match piece.get(at) {
                None => break,
                Some(&byte) if byte == expected => {
                    self.mark = rest;
                    at += 1;
                }
                Some(_) if self.mark == BYTE_ORDER_MARK => self.mark = &[],
                Some(_) => return Err(ReadError::Syntax { offset: 0 }),
            }
        }
        if !self.pending.is_empty() {
            let end = self.token_end(self.pending[0], piece, 0)?;
            let mut token = std::mem::take(&mut self.pending);
            token.extend_from_slice(&piece[..end.unwrap_or(piece.len())]);
            match end {
                Some(end) => {
                    self.finish_token(&token, to)?;
                    at = end;
                }
                None => {
                    self.pending = token;
                    at = piece.len();
                }
            }
        }
        while let Some(&byte) = piece.get(at) {
            if matches!(byte, b' ' | b'\n' | b'\r' | b'\t') {
                at += 1;
                continue;
            }
            let offset = self.before + at as u64;
            match (self.next, byte) {
                (Next::Value | Next::ValueOrEnd, b'"' | b'-' | b'0'..=b'9' | b'a'..=b'z')
                | (Next::Key | Next::KeyOrEnd, b'"') => {
                    self.token = Token::new(offset);
                    let Some(end) = self.token_end(byte, piece, at + 1)? else {
                        self.pending.extend_from_slice(&piece[at..]);
                        break;
                    };
                    self.finish_token(&piece[at..end], to)?;
                    at = end;
                    continue;
                }
                (Next::Value | Next::ValueOrEnd, b'{' | b'[') => {
                    if self.depth + self.open.len() == DEPTH {
                        return Err(Limit::Depth.at(offset));
                    }
                    let (close, next, event) = if byte == b'{' {
                        (b'}', Next::KeyOrEnd, Event::StartObject)
                    } else {
                        (b']', Next::ValueOrEnd, Event::StartArray)
                    };
                    self.open.push(close);
                    self.next = next;
                    to.event(event, offset)?;
                }
                (Next::KeyOrEnd | Next::ValueOrEnd | Next::CommaOrEnd, _)
                    if self.open.last() == Some(&byte) =>
                {
                    self.open.pop();
                    self.next = self.after_value();
                    let event = match byte {
                        b'}' => Event::EndObject,
                        _ => Event::EndArray,
                    };
                    to.event(event, offset)?;
                }
                (Next::Colon, b':') => self.next = Next::Value,
                (Next::CommaOrEnd, b',') => {
                    self.next = match self.open.last() {
                        Some(b'}') => Next::Key,
                        _ => Next::Value,
                    }
                }
                _ => return Err(ReadError::Syntax { offset }),
            }
            at += 1;
        }
        self.before += piece.len() as u64;
        Ok(())
    }

    pub fn finish(mut self, to: &mut impl Consumer) -> Result<Counts, ReadError> {
        // White space ends a number at the end of the input and changes nothing else.
        let offset = self.before;
        self.push(b" ", to)?;
        match self.next {
            Next::End => Ok(self.counts),
            _ => Err(ReadError::Syntax { offset }),
        }
    }

    fn after_value(&self) -> Next {
        if self.open.is_empty() {
            Next::End
        } else {
            Next::CommaOrEnd
        }
    }

    /// The end of the token that starts with the byte `first`, or None if the piece ends before. Looks at no byte before `from`.
    /// Refuses a token that is too long before the next piece comes.
    fn token_end(
        &mut self,
        first: u8,
        piece: &[u8],
        from: usize,
    ) -> Result<Option<usize>, ReadError> {
        if first != b'"' {
            let end = piece[from..].iter().position(|byte| {
                !matches!(byte, b'-' | b'+' | b'.') && !byte.is_ascii_alphanumeric()
            });
            let end = end.map(|length| from + length);
            let length = self.before + end.unwrap_or(piece.len()) as u64 - self.token.start;
            if matches!(first, b'-' | b'0'..=b'9') {
                self.token.check(length, Limit::NumberChars, NUMBER_CHARS)?;
            } else if length > "false".len() as u64 {
                let offset = self.token.start;
                return Err(ReadError::Syntax { offset });
            }
            return Ok(end);
        }
        let mut at = from + usize::from(self.token.in_escape);
        self.token.in_escape = false;
        loop {
            at = block::string_stop(piece, at, &mut self.token.ascii);
            // An escape has at most 6 bytes and stands for at least 1.
            let least = (self.before + at as u64 - self.token.start - 1)
                .saturating_sub(5 * self.token.escapes);
            self.token.check(least, Limit::StringBytes, STRING_BYTES)?;
            match piece.get(at) {
                None => return Ok(None),
                Some(b'"') => return Ok(Some(at + 1)),
                Some(b'\\') => {
                    self.token.escapes += 1;
                    self.token.in_escape = at + 1 == piece.len();
                    at += 2;
                }
                Some(_) => {
                    let offset = self.before + at as u64;
                    return Err(ReadError::Syntax { offset });
                }
            }
        }
    }

    /// Hands on a whole token, a string with its quotes.
    fn finish_token(&mut self, token: &[u8], to: &mut impl Consumer) -> Result<(), ReadError> {
        let offset = self.token.start;
        if token[0] != b'"' {
            self.next = self.after_value();
            let event = match token {
                b"true" => Event::Bool(true),
                b"false" => Event::Bool(false),
                b"null" => Event::Null,
                _ => {
                    let text = std::str::from_utf8(token).ok();
                    let text = text.filter(|text| number::is_number(text));
                    let text = text.ok_or(ReadError::Syntax { offset })?;
                    self.counts.inexact_numbers += u64::from(!number::is_exact(text));
                    Event::Number(text)
                }
            };
            return to.event(event, offset);
        }
        let inside = &token[1..token.len() - 1];
        let is_plain =
            self.token.escapes == 0 && (self.token.ascii || std::str::from_utf8(inside).is_ok());
        let text = if is_plain {
            inside
        } else {
            self.unescaped.clear();
            unescape(&mut self.unescaped, inside, &mut self.counts).map_err(|at| {
                ReadError::Syntax {
                    offset: offset + 1 + at as u64,
                }
            })?;
            self.unescaped.as_bytes()
        };
        self.token
            .check(text.len() as u64, Limit::StringBytes, STRING_BYTES)?;
        if matches!(self.next, Next::Key | Next::KeyOrEnd) {
            self.next = Next::Colon;
            to.event(Event::Key(text), offset)
        } else {
            self.next = self.after_value();
            to.event(Event::Text(text), offset)
        }
    }
}

/// Appends the text that the inside of a JSON string stands for, and counts what it replaced.
/// The error is the place of a wrong escape.
fn unescape(out: &mut String, inside: &[u8], counts: &mut Counts) -> Result<(), usize> {
    let mut at = 0;
    loop {
        let rest = &inside[at..];
        let plain = rest.iter().position(|&byte| byte == b'\\');
        let plain = &rest[..plain.unwrap_or(rest.len())];
        let text = String::from_utf8_lossy(plain);
        counts.replaced_utf8 |= matches!(text, Cow::Owned(_));
        out.push_str(&text);
        at += plain.len();
        let Some(&escape) = inside.get(at + 1) else {
            return Ok(());
        };
        let mut length = 2;
        match escape {
            b'"' | b'\\' | b'/' => out.push(escape.into()),
            b'b' => out.push('\x08'),
            b'f' => out.push('\x0c'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                let first = unit(&inside[at..]).ok_or(at)?;
                length = 6;
                let code = match (first, unit(&inside[at + 6..])) {
                    (0xd800..0xdc00, Some(second @ 0xdc00..0xe000)) => {
                        length = 12;
                        0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
                    }
                    _ => first,
                };
                counts.replaced_surrogates += u64::from((0xd800..0xe000).contains(&code));
                out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            _ => return Err(at),
        }
        at += length;
    }
}

/// The number in an escape such as `\u00e9` at the start of `text`.
fn unit(text: &[u8]) -> Option<u32> {
    let digits = text.strip_prefix(b"\\u")?.first_chunk::<4>()?;
    digits.iter().try_fold(0, |unit, &digit| {
        Some(unit << 4 | char::from(digit).to_digit(16)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::{cases, fixtures};
    use crate::random::Random;

    /// The events as text, one in each line.
    #[derive(Default)]
    struct Log(String);

    impl Consumer for Log {
        fn event(&mut self, event: Event<'_>, _: u64) -> Result<(), ReadError> {
            let shown = |text| std::str::from_utf8(text).unwrap().escape_debug();
            let line = match event {
                Event::Key(text) => format!("key {}", shown(text)),
                Event::Text(text) => format!("text {}", shown(text)),
                Event::Number(text) => format!("number {text}"),
                other => format!("{other:?}"),
            };
            self.0 += &line;
            self.0.push('\n');
            Ok(())
        }
    }

    type Outcome = Result<(String, Counts), ReadError>;

    fn read<'a>(pieces: impl IntoIterator<Item = &'a [u8]>) -> Outcome {
        let (mut parser, mut log) = (Parser::new(), Log::default());
        for piece in pieces {
            parser.push(piece, &mut log)?;
        }
        let counts = parser.finish(&mut log)?;
        Ok((log.0, counts))
    }

    fn read_whole(text: &[u8]) -> Outcome {
        read([text])
    }

    fn syntax<T>(offset: u64) -> Result<T, ReadError> {
        Err(ReadError::Syntax { offset })
    }

    #[test]
    fn events_come_in_the_order_of_the_text() {
        let text = br#" {"a": [1.50, "x\n", {}], "b" :null, "a": [true, false, []]} "#;
        let events = "StartObject\nkey a\nStartArray\nnumber 1.50\ntext x\\n\nStartObject\nEndObject\nEndArray\n\
            key b\nNull\nkey a\nStartArray\nBool(true)\nBool(false)\nStartArray\nEndArray\nEndArray\nEndObject\n";
        assert_eq!(read_whole(text), Ok((events.into(), Counts::default())));
        assert_eq!(
            read_whole(b"-0"),
            Ok(("number -0\n".into(), Counts::default()))
        );
    }

    #[test]
    fn the_cuts_between_pieces_change_nothing() {
        let mut random = Random(4);
        let marked = b"\xef\xbb\xbf{\"\xc3\xa9\\ud83d\\ude00\\\\\": -12.5e+3, \"\xe2\x82\": \"\xf0\x9f\x98\x80\"}".to_vec();
        let texts = cases()
            .into_iter()
            .map(|case| case.input.into_bytes())
            .chain(fixtures().into_iter().map(|(_, bytes)| bytes))
            .chain([marked]);
        for text in texts {
            let whole = read_whole(&text);
            assert_eq!(read(text.chunks(1)), whole);
            let longest = 1 + random.below(100);
            let mut rest = &text[..];
            let pieces = std::iter::from_fn(|| {
                let (piece, after) = rest.split_at(random.below(longest + 1).min(rest.len()));
                let more = !rest.is_empty();
                rest = after;
                more.then_some(piece)
            });
            assert_eq!(read(pieces), whole);
        }
    }

    #[test]
    fn the_parser_refuses_what_javascript_refuses() {
        let mut refused = 0;
        for case in cases() {
            let outcome = read_whole(case.input.as_bytes());
            let accepted = case.repeats || case.written.is_some();
            assert_eq!(outcome.is_ok(), accepted, "{}", case.input);
            refused += u32::from(outcome.is_err());
        }
        assert!((100..500).contains(&refused));
    }

    #[test]
    fn an_error_names_its_place() {
        for (text, offset) in [
            ("", 0),
            ("  ", 2),
            ("{", 1),
            ("[1", 2),
            ("[\"ab", 4),
            ("[1 2]", 3),
            ("[1,]", 3),
            ("[,1]", 1),
            ("{\"a\":1,}", 7),
            ("{\"a\" 1}", 5),
            ("{\"a\"}", 4),
            ("{1:2}", 1),
            ("{\"a\":1]", 6),
            ("[}", 1),
            ("{]", 1),
            ("[1}", 2),
            ("{} {}", 3),
            ("[nul]", 1),
            ("[truefalse]", 1),
            ("[NaN]", 1),
            ("[ 01]", 2),
            ("[1.]", 1),
            ("[\"ab\tc\"]", 4),
            ("[\"ab\\x\"]", 4),
            ("[\"ab\\u12g4\"]", 4),
            ("[\"\\ud83d\\u12\"]", 8),
            ("['a']", 1),
        ] {
            assert_eq!(read_whole(text.as_bytes()), syntax(offset), "{text}");
        }
        assert_eq!(read_whole(b"\xef\xbb"), syntax(0));
        assert_eq!(read_whole(b"\xef{}"), syntax(0));
        assert_eq!(read_whole(b" \xef\xbb\xbf{}"), syntax(1));
        assert_eq!(read_whole(b"\xef\xbb\xbf{]"), syntax(4));
        assert_eq!(read_whole(b"[\"\xff\xff\", x]"), syntax(7));
        assert_eq!(read_whole(b"[\"\xff\\x\"]"), syntax(3));
    }

    #[test]
    fn bytes_that_are_not_utf_8_are_replaced_as_a_text_decoder_does() {
        let mut random = Random(5);
        let mut replaced = 0;
        for _ in 0..20_000 {
            let parts: [&[u8]; 9] = [
                b"a",
                b"\\n",
                b"\\ud800",
                b"\x80",
                b"\xc3\xa9",
                b"\xe2\x82",
                b"\xf0\x9f\x98",
                b"\xed\xa0\x80",
                b"\xff",
            ];
            let inside: Vec<_> = (0..random.below(30))
                .map(|_| parts[random.below(9)])
                .collect();
            let text = [b"[\"", &inside.concat()[..], b"\"]"].concat();
            let decoded = String::from_utf8_lossy(&text);
            let (events, _) = read_whole(decoded.as_bytes()).unwrap();
            let counts = Counts {
                replaced_utf8: matches!(decoded, Cow::Owned(_)),
                replaced_surrogates: decoded.matches("\\ud800").count() as u64,
                inexact_numbers: 0,
            };
            replaced += u32::from(counts.replaced_utf8);
            assert_eq!(read_whole(&text), Ok((events, counts)));
        }
        assert!((1_000..19_000).contains(&replaced));
    }

    #[test]
    fn a_lone_surrogate_is_replaced_and_counted() {
        for (inside, expected, count) in [
            (r"\ud800", "\u{fffd}", 1),
            (r"\uDFFFx", "\u{fffd}x", 1),
            (r"\ud83d\ude00", "\u{1f600}", 0),
            (r"\ud83d\udfff", "\u{1f7ff}", 0),
            (r"\ude00\ud83d", "\u{fffd}\u{fffd}", 2),
            (r"\ud83d\ud83d\ude00", "\u{fffd}\u{1f600}", 1),
            (r"\ud83d\n", "\u{fffd}\n", 1),
            (r"\ud83dude00", "\u{fffd}ude00", 1),
            (r"\\ud83d", r"\ud83d", 0),
            (r"\ufffd", "\u{fffd}", 0),
        ] {
            let text = format!(r#"{{"{inside}":"{inside}"}}"#);
            let expected = expected.escape_debug();
            let expected = format!("StartObject\nkey {expected}\ntext {expected}\nEndObject\n");
            for length in [text.len(), 5, 1] {
                let (events, counts) = read(text.as_bytes().chunks(length)).unwrap();
                assert_eq!(events, expected);
                assert_eq!(counts.replaced_surrogates, 2 * count, "{text}");
                assert!(!counts.replaced_utf8);
            }
        }
    }

    #[test]
    fn numbers_that_an_f64_changes_are_counted() {
        let text = br#"{"a": [1.0, 1e400, 12345678901234567890], "a": 9007199254740993}"#;
        let (events, counts) = read_whole(text).unwrap();
        assert_eq!(counts.inexact_numbers, 3);
        assert!(events.contains("number 12345678901234567890\n"));
    }

    fn too_large<T>(limit: Limit, offset: u64) -> Result<T, ReadError> {
        Err(ReadError::TooLarge { limit, offset })
    }

    /// Each as the only item of an array, whole and in pieces.
    #[test]
    fn a_token_and_the_depth_have_limits() {
        let text = |inside: &str, count| format!("[\"{}\"]", inside.repeat(count));
        // They stand for 1,007 bytes.
        let escapes = "\\u0061".repeat(1000) + "\\n\\u00e9\\ud83d\\ude00";
        let escaped = |bytes| format!("[\"{escapes}{}\"]", "a".repeat(bytes - 1007));
        let nested = |depth| ["[".repeat(depth), "]".repeat(depth)].concat();
        let number = |start: &str, zeros| format!("[{start}{}]", "0".repeat(zeros));
        let (string, half) = (Limit::StringBytes, STRING_BYTES / 2);
        for (most, more, limit, offset) in [
            (text("a", 2 * half), text("a", 2 * half + 1), string, 1),
            (text("é", half), text("é", half + 1), string, 1),
            (escaped(2 * half), escaped(2 * half + 1), string, 1),
            (number("1", 63), number("1", 64), Limit::NumberChars, 1),
            (number("-0.", 61), number("-0.", 62), Limit::NumberChars, 1),
            (nested(DEPTH), nested(DEPTH + 1), Limit::Depth, DEPTH as u64),
        ] {
            for piece in [usize::MAX, 65_537, 11] {
                assert!(read(most.as_bytes().chunks(piece)).is_ok());
                assert_eq!(
                    read(more.as_bytes().chunks(piece)),
                    too_large(limit, offset)
                );
            }
        }
    }

    /// What does not end is refused at its limit.
    #[test]
    fn a_token_without_an_end_is_refused_while_it_is_read() {
        for (start, more, most, error) in [
            ("\"", "a", STRING_BYTES, too_large(Limit::StringBytes, 1)),
            (
                "\"",
                "\\u0061",
                6 * STRING_BYTES,
                too_large(Limit::StringBytes, 1),
            ),
            ("1", "0", NUMBER_CHARS, too_large(Limit::NumberChars, 1)),
            ("t", "r", 5, syntax(1)),
        ] {
            let (mut parser, mut log) = (Parser::new(), Log::default());
            parser.push(b"[", &mut log).unwrap();
            parser.push(start.as_bytes(), &mut log).unwrap();
            let piece = more.repeat(1000);
            let mut pushed = 0;
            let refused: Result<(), _> = loop {
                match parser.push(piece.as_bytes(), &mut log) {
                    Ok(()) => pushed += piece.len(),
                    Err(error) => break Err(error),
                }
                assert!(parser.pending.len() <= most + 1);
            };
            assert_eq!(refused, error);
            assert!(pushed <= most && pushed + piece.len() >= most);
        }
    }

    /// Rescanning a long string for each piece would take many minutes.
    #[test]
    fn a_long_string_in_small_pieces_takes_time_in_proportion_to_its_length() {
        struct Length(usize);
        impl Consumer for Length {
            fn event(&mut self, event: Event<'_>, _: u64) -> Result<(), ReadError> {
                if let Event::Text(text) = event {
                    self.0 += text.len();
                }
                Ok(())
            }
        }
        let count = 1 << 19;
        for (inside, length) in [("\\\\", 1), ("\\u00e9", 2)] {
            let text = format!("\"{}\"", inside.repeat(count));
            let (mut parser, mut total) = (Parser::new(), Length(0));
            for piece in text.as_bytes().chunks(1) {
                parser.push(piece, &mut total).unwrap();
            }
            parser.finish(&mut total).unwrap();
            assert_eq!(total.0, count * length);
        }
    }
}
