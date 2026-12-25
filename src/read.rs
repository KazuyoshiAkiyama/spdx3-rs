// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads JSON that arrives in pieces and hands it on as events.

use std::borrow::Cow;
use std::fmt;

use crate::block;
use crate::number;

/// Objects and arrays inside each other, the root included.
pub const MAX_DEPTH: usize = 2000;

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
    /// The root has a key twice.
    RepeatedRootKey,
    /// An item of `@graph` is not an object.
    NodeNotObject {
        /// The place of the item in `@graph`, from 0 on.
        position: u64,
    },
    /// More than 2,000 objects and arrays lie inside each other.
    TooDeep {
        /// The place in bytes of the bracket that opens one level too many.
        offset: u64,
    },
    /// The input is past a limit of this library, or past [`Reader::max_bytes`](crate::Reader::max_bytes).
    TooLarge(Limit),
}

/// The limit that an input is past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Limit {
    /// The bytes that [`Reader::max_bytes`](crate::Reader::max_bytes) allows.
    InputBytes,
    /// 268,435,455 nodes.
    Nodes,
    /// 268,435,455 different ids, or as many different other strings and numbers.
    Strings,
    /// 4 GiB of different ids, or of different other strings and numbers. Where addresses have 32 bits, the memory ends before.
    TextBytes,
    /// 268,435,455 values.
    Values,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Io(error) => write!(f, "the input could not be read: {error}"),
            ReadError::Syntax { offset } => write!(f, "not JSON at byte {offset}"),
            ReadError::RootNotObject => f.write_str("the JSON value is not an object"),
            ReadError::GraphNotArray => f.write_str("@graph is not an array"),
            ReadError::NoGraphOrType => f.write_str("the root has neither @graph nor type"),
            ReadError::RepeatedRootKey => f.write_str("the root has a key twice"),
            ReadError::NodeNotObject { position } => {
                write!(f, "item {position} of @graph is not an object")
            }
            ReadError::TooDeep { offset } => {
                write!(f, "more than {MAX_DEPTH} levels at byte {offset}")
            }
            ReadError::TooLarge(limit) => write!(f, "past the limit of {limit:?}"),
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

/// The parts of a JSON text in its order. Strings and keys are UTF-8, except that a lone surrogate is 3 bytes in the same scheme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event<'a> {
    StartObject,
    EndObject,
    StartArray,
    EndArray,
    Key(&'a [u8]),
    /// In two parts, of which the parser leaves the second one empty.
    Text(&'a [u8], &'a [u8]),
    /// The text of the number in the input.
    Number(&'a str),
    Bool(bool),
    Null,
}

pub trait Consumer {
    fn event(&mut self, event: Event<'_>) -> Result<(), ReadError>;
}

#[derive(Debug, Default, PartialEq)]
pub struct Counts {
    /// Bytes that are not UTF-8 became U+FFFD.
    pub replaced_utf8: bool,
    /// Numbers whose value an `f64` does not keep, those under repeated keys included.
    pub inexact_numbers: u64,
}

#[derive(Clone, Copy, PartialEq)]
enum Container {
    Object,
    Array,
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

/// What the scan of the present token found.
struct Token {
    /// The last byte is a backslash that waits for the character after it.
    in_escape: bool,
    escapes: bool,
    ascii: bool,
}

const NEW_TOKEN: Token = Token {
    in_escape: false,
    escapes: false,
    ascii: true,
};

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
    open: Vec<Container>,
    /// The start of a token that the last piece cut.
    pending: Vec<u8>,
    token: Token,
    unescaped: Vec<u8>,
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
            token: NEW_TOKEN,
            unescaped: Vec::new(),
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
            let start = self.before - token.len() as u64;
            token.extend_from_slice(&piece[..end.unwrap_or(piece.len())]);
            match end {
                Some(end) => {
                    self.finish_token(&token, start, to)?;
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
                    self.token = NEW_TOKEN;
                    let Some(end) = self.token_end(byte, piece, at + 1)? else {
                        self.pending.extend_from_slice(&piece[at..]);
                        break;
                    };
                    self.finish_token(&piece[at..end], offset, to)?;
                    at = end;
                    continue;
                }
                (Next::Value | Next::ValueOrEnd, b'{' | b'[') => {
                    if self.depth + self.open.len() == MAX_DEPTH {
                        return Err(ReadError::TooDeep { offset });
                    }
                    let (container, next, event) = if byte == b'{' {
                        (Container::Object, Next::KeyOrEnd, Event::StartObject)
                    } else {
                        (Container::Array, Next::ValueOrEnd, Event::StartArray)
                    };
                    self.open.push(container);
                    self.next = next;
                    to.event(event)?;
                }
                (Next::KeyOrEnd | Next::CommaOrEnd, b'}')
                    if self.open.last() == Some(&Container::Object) =>
                {
                    self.open.pop();
                    self.next = self.after_value();
                    to.event(Event::EndObject)?;
                }
                (Next::ValueOrEnd | Next::CommaOrEnd, b']')
                    if self.open.last() == Some(&Container::Array) =>
                {
                    self.open.pop();
                    self.next = self.after_value();
                    to.event(Event::EndArray)?;
                }
                (Next::Colon, b':') => self.next = Next::Value,
                (Next::CommaOrEnd, b',') => {
                    self.next = match self.open.last() {
                        Some(Container::Object) => Next::Key,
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
            return Ok(end.map(|length| from + length));
        }
        let mut at = from + usize::from(self.token.in_escape);
        self.token.in_escape = false;
        loop {
            at = block::string_stop(piece, at, &mut self.token.ascii);
            match piece.get(at) {
                None => return Ok(None),
                Some(b'"') => return Ok(Some(at + 1)),
                Some(b'\\') => {
                    self.token.escapes = true;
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
    fn finish_token(
        &mut self,
        token: &[u8],
        offset: u64,
        to: &mut impl Consumer,
    ) -> Result<(), ReadError> {
        if token[0] != b'"' {
            self.next = self.after_value();
            return to.event(match token {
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
            });
        }
        let inside = &token[1..token.len() - 1];
        let is_plain =
            !self.token.escapes && (self.token.ascii || std::str::from_utf8(inside).is_ok());
        let text = if is_plain {
            inside
        } else {
            self.unescaped.clear();
            self.counts.replaced_utf8 |=
                unescape(&mut self.unescaped, inside).map_err(|at| ReadError::Syntax {
                    offset: offset + 1 + at as u64,
                })?;
            &self.unescaped
        };
        if matches!(self.next, Next::Key | Next::KeyOrEnd) {
            self.next = Next::Colon;
            to.event(Event::Key(text))
        } else {
            self.next = self.after_value();
            to.event(Event::Text(text, b""))
        }
    }
}

/// Appends the text that the inside of a JSON string stands for, and tells whether it replaced bytes that are not UTF-8.
/// The error is the place of a wrong escape.
fn unescape(out: &mut Vec<u8>, inside: &[u8]) -> Result<bool, usize> {
    let mut replaced = false;
    let mut at = 0;
    loop {
        let rest = &inside[at..];
        let plain = rest.iter().position(|&byte| byte == b'\\');
        let plain = &rest[..plain.unwrap_or(rest.len())];
        let text = String::from_utf8_lossy(plain);
        replaced |= matches!(text, Cow::Owned(_));
        out.extend_from_slice(text.as_bytes());
        at += plain.len();
        let Some(&escape) = inside.get(at + 1) else {
            return Ok(replaced);
        };
        let mut length = 2;
        match escape {
            b'"' | b'\\' | b'/' => out.push(escape),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                let first = unit(&inside[at..]).ok_or(at)?;
                let second = unit(&inside[at + 6..]).filter(|_| (0xd800..0xdc00).contains(&first));
                length = 6;
                match second {
                    Some(second @ 0xdc00..0xe000) => {
                        push_code(out, 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00));
                        length = 12;
                    }
                    _ => push_code(out, first),
                }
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

fn push_code(out: &mut Vec<u8>, code: u32) {
    match char::from_u32(code) {
        Some(char) => out.extend_from_slice(char.encode_utf8(&mut [0; 4]).as_bytes()),
        None => out.extend([
            0xe0 | (code >> 12) as u8,
            0x80 | (code >> 6 & 63) as u8,
            0x80 | (code & 63) as u8,
        ]),
    }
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
        fn event(&mut self, event: Event<'_>) -> Result<(), ReadError> {
            let line = match event {
                Event::Key(text) => format!("key {}", text.escape_ascii()),
                Event::Text(text, _) => format!("text {}", text.escape_ascii()),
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
            assert_eq!(outcome.is_ok(), case.written.is_some(), "{}", case.input);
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
                inexact_numbers: 0,
            };
            replaced += u32::from(counts.replaced_utf8);
            assert_eq!(read_whole(&text), Ok((events, counts)));
        }
        assert!((1_000..19_000).contains(&replaced));
    }

    #[test]
    fn a_lone_surrogate_is_three_bytes_and_a_pair_is_four() {
        for (text, bytes) in [
            (r#""\ud800""#, "\\xed\\xa0\\x80"),
            (r#""\uDFFFx""#, "\\xed\\xbf\\xbfx"),
            (r#""\ud83d\ude00""#, "\\xf0\\x9f\\x98\\x80"),
            (r#""\ud83d\udfff""#, "\\xf0\\x9f\\x9f\\xbf"),
            (r#""\ude00\ud83d""#, "\\xed\\xb8\\x80\\xed\\xa0\\xbd"),
            (
                r#""\ud83d\ud83d\ude00""#,
                "\\xed\\xa0\\xbd\\xf0\\x9f\\x98\\x80",
            ),
            (r#""\ud83d\n""#, "\\xed\\xa0\\xbd\\n"),
        ] {
            let (events, _) = read_whole(text.as_bytes()).unwrap();
            assert_eq!(events, format!("text {bytes}\n"), "{text}");
        }
    }

    #[test]
    fn numbers_that_an_f64_changes_are_counted() {
        let text = br#"{"a": [1.0, 1e400, 12345678901234567890], "a": 9007199254740993}"#;
        let (events, counts) = read_whole(text).unwrap();
        assert_eq!(counts.inexact_numbers, 3);
        assert!(events.contains("number 12345678901234567890\n"));
    }

    #[test]
    fn the_depth_has_a_limit() {
        let nested = |depth| ["[".repeat(depth), "]".repeat(depth)].concat();
        assert!(read_whole(nested(MAX_DEPTH).as_bytes()).is_ok());
        let offset = MAX_DEPTH as u64;
        let too_deep = Err(ReadError::TooDeep { offset });
        assert_eq!(read_whole(nested(MAX_DEPTH + 1).as_bytes()), too_deep);
        assert_eq!(read_whole("[".repeat(4 << 20).as_bytes()), too_deep);
    }

    /// Rescanning a long token for each piece would take many minutes.
    #[test]
    fn a_long_token_in_small_pieces_takes_time_in_proportion_to_its_length() {
        struct Length(usize);
        impl Consumer for Length {
            fn event(&mut self, event: Event<'_>) -> Result<(), ReadError> {
                self.0 += match event {
                    Event::Number(text) => text.len(),
                    Event::Text(text, _) => text.len(),
                    _ => 1,
                };
                Ok(())
            }
        }
        let length = 1 << 20;
        let nested = [
            "[".repeat(1900),
            "1,".repeat(length / 2),
            "1".into(),
            "]".repeat(1900),
        ]
        .concat();
        for (text, expected) in [
            ("7".repeat(length), length),
            (format!("\"{}\"", "\\\\".repeat(length / 2)), length / 2),
            (
                format!("\"{}\"", "\\u00e9".repeat(length / 6)),
                length / 6 * 2,
            ),
            (nested, 2 * 1900 + length / 2 + 1),
        ] {
            let (mut parser, mut total) = (Parser::new(), Length(0));
            for piece in text.as_bytes().chunks(1) {
                parser.push(piece, &mut total).unwrap();
            }
            parser.finish(&mut total).unwrap();
            assert_eq!(total.0, expected);
        }
    }
}
