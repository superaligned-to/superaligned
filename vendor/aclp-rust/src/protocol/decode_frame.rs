use std::collections::HashSet;

use serde::Deserialize;
use serde_json::Value;

use super::primitives::MAX_SAFE_INTEGER;
use super::rpc_envelope::RpcEnvelope;

pub const DEFAULT_MAX_FRAME_BYTES: usize = 65_536;
pub const DEFAULT_MAX_DEPTH: usize = 64;
pub const MAX_DEPTH_LIMIT: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid_limits")]
    InvalidLimits,
    #[error("frame_too_large")]
    FrameTooLarge,
    #[error("invalid_utf8")]
    InvalidUtf8,
    #[error("invalid_unicode")]
    InvalidUnicode,
    #[error("invalid_json")]
    InvalidJson,
    #[error("duplicate_key")]
    DuplicateKey,
    #[error("max_depth")]
    MaxDepth,
    #[error("nonfinite_number")]
    NonfiniteNumber,
    #[error("invalid_envelope")]
    InvalidEnvelope,
    #[error("reader_closed")]
    ReaderClosed,
    #[error("unterminated_frame")]
    UnterminatedFrame,
    #[error("transport_closed")]
    TransportClosed,
}

impl ProtocolError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidLimits => "invalid_limits",
            Self::FrameTooLarge => "frame_too_large",
            Self::InvalidUtf8 => "invalid_utf8",
            Self::InvalidUnicode => "invalid_unicode",
            Self::InvalidJson => "invalid_json",
            Self::DuplicateKey => "duplicate_key",
            Self::MaxDepth => "max_depth",
            Self::NonfiniteNumber => "nonfinite_number",
            Self::InvalidEnvelope => "invalid_envelope",
            Self::ReaderClosed => "reader_closed",
            Self::UnterminatedFrame => "unterminated_frame",
            Self::TransportClosed => "transport_closed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeOptions {
    pub max_frame_bytes: usize,
    pub max_depth: usize,
}

impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedFrame {
    pub message: RpcEnvelope,
    pub frame_bytes: usize,
    pub items_array_bytes: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Path {
    Root,
    Result,
    ResultItems,
    Other,
}

struct Scanner<'a> {
    src: &'a [u8],
    pos: usize,
    max_depth: usize,
    items: Option<usize>,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let b = self.peek();
        self.pos += 1;
        b
    }

    fn whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn hex4(&mut self) -> Result<u32, ProtocolError> {
        let hex = self
            .src
            .get(self.pos..self.pos + 4)
            .ok_or(ProtocolError::InvalidJson)?;
        let text = std::str::from_utf8(hex).map_err(|_| ProtocolError::InvalidJson)?;
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ProtocolError::InvalidJson);
        }
        self.pos += 4;
        u32::from_str_radix(text, 16).map_err(|_| ProtocolError::InvalidJson)
    }

    fn string(&mut self) -> Result<String, ProtocolError> {
        self.pos += 1;
        let mut out = String::new();
        let mut ill_formed = false;

        loop {
            let b = self.next().ok_or(ProtocolError::InvalidJson)?;
            match b {
                b'"' => {
                    if ill_formed {
                        return Err(ProtocolError::InvalidUnicode);
                    }
                    return Ok(out);
                }
                b'\\' => {
                    let c = match self.next().ok_or(ProtocolError::InvalidJson)? {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode_escape(&mut ill_formed)?,
                        _ => return Err(ProtocolError::InvalidJson),
                    };
                    out.push(c);
                }
                0..=0x1f => return Err(ProtocolError::InvalidJson),
                _ => {
                    let start = self.pos - 1;
                    let len = match b {
                        0xf0.. => 4,
                        0xe0.. => 3,
                        0xc0.. => 2,
                        _ => 1,
                    };
                    let ch = std::str::from_utf8(&self.src[start..start + len])
                        .map_err(|_| ProtocolError::InvalidUtf8)?;
                    out.push_str(ch);
                    self.pos = start + len;
                }
            }
        }
    }

    fn unicode_escape(&mut self, ill_formed: &mut bool) -> Result<char, ProtocolError> {
        let hi = self.hex4()?;
        if (0xdc00..0xe000).contains(&hi) {
            *ill_formed = true;
            return Ok(char::REPLACEMENT_CHARACTER);
        }
        if !(0xd800..0xdc00).contains(&hi) {
            return char::from_u32(hi).ok_or(ProtocolError::InvalidJson);
        }
        if self.src.get(self.pos..self.pos + 2) == Some(b"\\u") {
            let save = self.pos;
            self.pos += 2;
            let lo = self.hex4()?;
            if (0xdc00..0xe000).contains(&lo) {
                let cp = 0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00);
                return char::from_u32(cp).ok_or(ProtocolError::InvalidJson);
            }
            self.pos = save;
        }
        *ill_formed = true;
        Ok(char::REPLACEMENT_CHARACTER)
    }

    fn value(&mut self, depth: usize, path: Path) -> Result<(), ProtocolError> {
        if depth > self.max_depth {
            return Err(ProtocolError::MaxDepth);
        }

        self.whitespace();
        let start = self.pos;

        match self.peek() {
            Some(b'{') => self.object(depth, path),
            Some(b'[') => {
                self.array(depth)?;
                if path == Path::ResultItems {
                    self.items = Some(self.pos - start);
                }
                Ok(())
            }
            Some(b'"') => self.string().map(|_| ()),
            _ => self.primitive(start),
        }
    }

    fn object(&mut self, depth: usize, path: Path) -> Result<(), ProtocolError> {
        self.pos += 1;
        self.whitespace();
        let mut keys = HashSet::new();

        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }

        loop {
            if self.peek() != Some(b'"') {
                return Err(ProtocolError::InvalidJson);
            }

            let key = self.string()?;
            let child = match (path, key.as_str()) {
                (Path::Root, "result") => Path::Result,
                (Path::Result, "items") => Path::ResultItems,
                _ => Path::Other,
            };

            if !keys.insert(key) {
                return Err(ProtocolError::DuplicateKey);
            }

            self.whitespace();

            if self.next() != Some(b':') {
                return Err(ProtocolError::InvalidJson);
            }

            self.value(depth + 1, child)?;
            self.whitespace();

            match self.next() {
                Some(b'}') => return Ok(()),
                Some(b',') => self.whitespace(),
                _ => return Err(ProtocolError::InvalidJson),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<(), ProtocolError> {
        self.pos += 1;
        self.whitespace();

        if self.peek() != Some(b']') {
            loop {
                self.value(depth + 1, Path::Other)?;
                self.whitespace();

                if self.peek() == Some(b']') {
                    break;
                }

                if self.next() != Some(b',') {
                    return Err(ProtocolError::InvalidJson);
                }
            }
        }

        self.pos += 1;
        Ok(())
    }

    fn primitive(&mut self, start: usize) -> Result<(), ProtocolError> {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b',' | b']' | b'}') {
                break;
            }
            self.pos += 1;
        }

        let text = &self.src[start..self.pos.min(self.src.len())];

        if text.is_empty() {
            return Err(ProtocolError::InvalidJson);
        }

        if matches!(text, b"true" | b"false" | b"null") {
            return Ok(());
        }

        if !is_number(text) {
            return Err(ProtocolError::InvalidJson);
        }

        let n: f64 = std::str::from_utf8(text)
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or(ProtocolError::InvalidJson)?;

        if !n.is_finite() {
            return Err(ProtocolError::NonfiniteNumber);
        }

        Ok(())
    }
}

fn is_number(text: &[u8]) -> bool {
    let digits = |s: &[u8], i: usize| s[i..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut i = usize::from(text.first() == Some(&b'-'));

    match text.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => i += digits(text, i),
        _ => return false,
    }

    if text.get(i) == Some(&b'.') {
        let n = digits(text, i + 1);
        if n == 0 {
            return false;
        }
        i += 1 + n;
    }

    if matches!(text.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(text.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let n = digits(text, i);
        if n == 0 {
            return false;
        }
        i += n;
    }

    i == text.len()
}

pub fn decode_frame(bytes: &[u8], opts: DecodeOptions) -> Result<DecodedFrame, ProtocolError> {
    if opts.max_frame_bytes < 1
        || opts.max_frame_bytes as u64 > MAX_SAFE_INTEGER
        || opts.max_depth < 1
        || opts.max_depth > MAX_DEPTH_LIMIT
    {
        return Err(ProtocolError::InvalidLimits);
    }

    if bytes.len() > opts.max_frame_bytes {
        return Err(ProtocolError::FrameTooLarge);
    }

    let src = std::str::from_utf8(bytes).map_err(|_| ProtocolError::InvalidUtf8)?;
    let mut scanner = Scanner {
        src: bytes,
        pos: 0,
        max_depth: opts.max_depth,
        items: None,
    };

    scanner.value(0, Path::Root)?;
    scanner.whitespace();

    if scanner.pos != bytes.len() {
        return Err(ProtocolError::InvalidJson);
    }

    let mut de = serde_json::Deserializer::from_str(src);
    de.disable_recursion_limit();
    let raw = Value::deserialize(&mut de).map_err(|_| ProtocolError::InvalidJson)?;
    let message = RpcEnvelope::deserialize(raw).map_err(|_| ProtocolError::InvalidEnvelope)?;

    Ok(DecodedFrame {
        message,
        frame_bytes: bytes.len(),
        items_array_bytes: scanner.items,
    })
}
