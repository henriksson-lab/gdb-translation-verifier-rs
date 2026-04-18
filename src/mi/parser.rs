//! GDB/MI output parser.
//!
//! Grammar reference: <https://sourceware.org/gdb/current/onlinedocs/gdb.html/GDB_002fMI-Output-Syntax.html>

use super::record::{AsyncKind, Record, ResultClass, StreamKind, Value};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("unexpected end of input at position {0}")]
    Eof(usize),
    #[error("expected {expected:?} at position {pos}, found {found:?}")]
    Expected {
        expected: String,
        found: String,
        pos: usize,
    },
    #[error("unknown result class: {0}")]
    UnknownResultClass(String),
    #[error("invalid escape sequence at position {0}")]
    BadEscape(usize),
}

/// Parse a single MI output line (without the trailing newline).
pub fn parse_line(line: &str) -> Result<Record, ParseError> {
    // Strip trailing CR just in case.
    let line = line.strip_suffix('\r').unwrap_or(line);

    if line == "(gdb)" || line == "(gdb) " {
        return Ok(Record::Prompt);
    }

    let mut p = Parser::new(line);
    p.parse_record()
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Parser {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn expect(&mut self, b: u8) -> Result<(), ParseError> {
        match self.peek() {
            Some(c) if c == b => {
                self.pos += 1;
                Ok(())
            }
            Some(c) => Err(ParseError::Expected {
                expected: (b as char).to_string(),
                found: (c as char).to_string(),
                pos: self.pos,
            }),
            None => Err(ParseError::Eof(self.pos)),
        }
    }

    fn parse_record(&mut self) -> Result<Record, ParseError> {
        let token = self.parse_token();
        let marker = self.peek().ok_or(ParseError::Eof(self.pos))?;
        match marker {
            b'^' => {
                self.pos += 1;
                let class_str = self.parse_identifier();
                let class = ResultClass::parse(&class_str)
                    .ok_or(ParseError::UnknownResultClass(class_str))?;
                let payload = self.parse_result_trailer()?;
                Ok(Record::Result {
                    token,
                    class,
                    payload,
                })
            }
            b'*' | b'+' | b'=' => {
                self.pos += 1;
                let kind = match marker {
                    b'*' => AsyncKind::Exec,
                    b'+' => AsyncKind::Status,
                    _ => AsyncKind::Notify,
                };
                let class = self.parse_identifier();
                let payload = self.parse_result_trailer()?;
                Ok(Record::Async {
                    token,
                    kind,
                    class,
                    payload,
                })
            }
            b'~' | b'@' | b'&' => {
                self.pos += 1;
                let kind = match marker {
                    b'~' => StreamKind::Console,
                    b'@' => StreamKind::Target,
                    _ => StreamKind::Log,
                };
                let text = self.parse_c_string()?;
                Ok(Record::Stream { kind, text })
            }
            other => Err(ParseError::Expected {
                expected: "^*+=~@&".into(),
                found: (other as char).to_string(),
                pos: self.pos,
            }),
        }
    }

    fn parse_token(&mut self) -> Option<u32> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            None
        } else {
            self.src[start..self.pos].parse().ok()
        }
    }

    fn parse_identifier(&mut self) -> String {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        self.src[start..self.pos].to_string()
    }

    /// Parse zero or more `,name=value` pairs until end of input.
    fn parse_result_trailer(&mut self) -> Result<BTreeMap<String, Value>, ParseError> {
        let mut out = BTreeMap::new();
        while self.peek() == Some(b',') {
            self.pos += 1;
            let (k, v) = self.parse_result()?;
            // MI can repeat the same key (rare); last write wins — keep simple.
            out.insert(k, v);
        }
        Ok(out)
    }

    fn parse_result(&mut self) -> Result<(String, Value), ParseError> {
        let name = self.parse_identifier();
        self.expect(b'=')?;
        let value = self.parse_value()?;
        Ok((name, value))
    }

    fn parse_value(&mut self) -> Result<Value, ParseError> {
        match self.peek() {
            Some(b'"') => Ok(Value::Const(self.parse_c_string()?)),
            Some(b'{') => self.parse_tuple(),
            Some(b'[') => self.parse_list(),
            Some(c) => Err(ParseError::Expected {
                expected: "\" { or [".into(),
                found: (c as char).to_string(),
                pos: self.pos,
            }),
            None => Err(ParseError::Eof(self.pos)),
        }
    }

    fn parse_tuple(&mut self) -> Result<Value, ParseError> {
        self.expect(b'{')?;
        let mut out = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Tuple(out));
        }
        loop {
            let (k, v) = self.parse_result()?;
            out.insert(k, v);
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                Some(c) => {
                    return Err(ParseError::Expected {
                        expected: ", or }".into(),
                        found: (c as char).to_string(),
                        pos: self.pos,
                    });
                }
                None => return Err(ParseError::Eof(self.pos)),
            }
        }
        Ok(Value::Tuple(out))
    }

    fn parse_list(&mut self) -> Result<Value, ParseError> {
        self.expect(b'[')?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::ValueList(Vec::new()));
        }

        // Decide result-list vs value-list by looking ahead: a result starts with
        // an identifier followed by `=`. Values start with `"`, `{`, or `[`.
        let save = self.pos;
        let looks_like_result = {
            // identifier chars then '='
            let mut i = self.pos;
            while i < self.bytes.len() {
                let b = self.bytes[i];
                if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                    i += 1;
                } else {
                    break;
                }
            }
            i > save && self.bytes.get(i) == Some(&b'=')
        };

        if looks_like_result {
            let mut items = Vec::new();
            loop {
                items.push(self.parse_result()?);
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.pos += 1;
                        break;
                    }
                    Some(c) => {
                        return Err(ParseError::Expected {
                            expected: ", or ]".into(),
                            found: (c as char).to_string(),
                            pos: self.pos,
                        });
                    }
                    None => return Err(ParseError::Eof(self.pos)),
                }
            }
            Ok(Value::ResultList(items))
        } else {
            let mut items = Vec::new();
            loop {
                items.push(self.parse_value()?);
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.pos += 1;
                        break;
                    }
                    Some(c) => {
                        return Err(ParseError::Expected {
                            expected: ", or ]".into(),
                            found: (c as char).to_string(),
                            pos: self.pos,
                        });
                    }
                    None => return Err(ParseError::Eof(self.pos)),
                }
            }
            Ok(Value::ValueList(items))
        }
    }

    fn parse_c_string(&mut self) -> Result<String, ParseError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err(ParseError::Eof(self.pos)),
                Some(b'"') => return Ok(out),
                Some(b'\\') => {
                    let esc = self.bump().ok_or(ParseError::Eof(self.pos))?;
                    match esc {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'\\' => out.push('\\'),
                        b'"' => out.push('"'),
                        b'\'' => out.push('\''),
                        b'0' => out.push('\0'),
                        b'a' => out.push('\x07'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'v' => out.push('\x0b'),
                        // Octal \NNN up to 3 digits
                        c if (b'0'..=b'7').contains(&c) => {
                            let mut n = (c - b'0') as u32;
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d) if (b'0'..=b'7').contains(&d) => {
                                        n = n * 8 + (d - b'0') as u32;
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            if let Some(ch) = char::from_u32(n) {
                                out.push(ch);
                            } else {
                                return Err(ParseError::BadEscape(self.pos));
                            }
                        }
                        // Hex \xNN
                        b'x' => {
                            let mut n = 0u32;
                            let mut any = false;
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(d) if d.is_ascii_hexdigit() => {
                                        n = n * 16 + (d as char).to_digit(16).unwrap();
                                        self.pos += 1;
                                        any = true;
                                    }
                                    _ => break,
                                }
                            }
                            if !any {
                                return Err(ParseError::BadEscape(self.pos));
                            }
                            if let Some(ch) = char::from_u32(n) {
                                out.push(ch);
                            } else {
                                return Err(ParseError::BadEscape(self.pos));
                            }
                        }
                        _ => return Err(ParseError::BadEscape(self.pos)),
                    }
                }
                Some(b) => {
                    // Push raw byte as UTF-8 char if possible. For non-ASCII
                    // bytes we need to decode a full UTF-8 sequence that was
                    // already split into bytes; handle via src slice instead.
                    if b < 0x80 {
                        out.push(b as char);
                    } else {
                        // Re-read the UTF-8 char starting at (pos-1).
                        let start = self.pos - 1;
                        // Find end of UTF-8 sequence.
                        let mut end = start + 1;
                        while end < self.bytes.len() && (self.bytes[end] & 0xC0) == 0x80 {
                            end += 1;
                        }
                        if let Ok(s) = std::str::from_utf8(&self.bytes[start..end]) {
                            out.push_str(s);
                            self.pos = end;
                        } else {
                            return Err(ParseError::BadEscape(start));
                        }
                    }
                }
            }
        }
    }
}
