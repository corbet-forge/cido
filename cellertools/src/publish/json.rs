//! A small ordered JSON model and printer, printing exactly as `jq` does (jq 1.8):
//! two-space indent in the pretty mode, `"key": value`, empty array `[]`, empty object `{}`, a
//! trailing newline; and as `jq -S` (keys sorted) and `jq -c` (compact).
//!
//! The reader keeps insertion order and the literal text of numbers (jq keeps a number's
//! decimal form for the values it reads and prints it back, e.g. `2.0` stays `2.0`). A
//! duplicate key keeps its first position and takes the last value, as jq does.
//!
//! String escaping is jq's: non-ASCII is written raw, `/` is not escaped, `"` and `\` are
//! escaped, `\n \t \r \b \f` use the short forms, other control characters and U+007F use
//! `\u00xx` with lowercase hex.

/// One JSON value. Object entries keep insertion order.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// The literal text of the number as read, or as constructed by [`Json::int`].
    Number(String),
    Str(String),
    Array(Vec<Json>),
    /// (key, value) pairs in insertion order; keys are unique.
    Object(Vec<(String, Json)>),
}

impl Json {
    pub fn int(n: i64) -> Json {
        Json::Number(n.to_string())
    }

    pub fn null() -> Json {
        Json::Null
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn as_object(&self) -> Option<&Vec<(String, Json)>> {
        match self {
            Json::Object(pairs) => Some(pairs),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Vec<(String, Json)>> {
        match self {
            Json::Object(pairs) => Some(pairs),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.as_object()
            .and_then(|pairs| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v))
    }

    /// `.[key] = value` as jq does it: an existing key keeps its position, a new key is appended.
    pub fn set(&mut self, key: &str, value: Json) {
        if let Json::Object(pairs) = self {
            if let Some(slot) = pairs.iter_mut().find(|(k, _)| k == key) {
                slot.1 = value;
            } else {
                pairs.push((key.to_owned(), value));
            }
        }
    }

    /// `jq -c` with keys sorted, without a trailing newline: the canonical bytes the descriptor
    /// hashes and the artifact's closure digest hashes.
    pub fn compact_sorted(&self) -> String {
        let mut out = String::new();
        self.write_compact(&mut out, true);
        out
    }

    /// `jq -c` without a trailing newline.
    pub fn compact(&self) -> String {
        let mut out = String::new();
        self.write_compact(&mut out, false);
        out
    }

    /// Pretty printing like `jq` (two spaces per level), without a trailing newline.
    pub fn pretty(&self) -> String {
        let mut out = String::new();
        self.write_pretty(&mut out, 0, false);
        out
    }

    /// Pretty printing like `jq -S` (keys sorted at every level), without a trailing newline.
    pub fn pretty_sorted(&self) -> String {
        let mut out = String::new();
        self.write_pretty(&mut out, 0, true);
        out
    }

    fn write_compact(&self, out: &mut String, sorted: bool) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Number(n) => out.push_str(n),
            Json::Str(s) => write_string(out, s),
            Json::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_compact(out, sorted);
                }
                out.push(']');
            }
            Json::Object(pairs) => {
                out.push('{');
                let ordered: Vec<&(String, Json)> = sorted_keys(pairs, sorted);
                for (i, (k, v)) in ordered.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(out, k);
                    out.push(':');
                    v.write_compact(out, sorted);
                }
                out.push('}');
            }
        }
    }

    fn write_pretty(&self, out: &mut String, depth: usize, sorted: bool) {
        match self {
            Json::Array(items) if !items.is_empty() => {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    indent(out, depth + 1);
                    item.write_pretty(out, depth + 1, sorted);
                    if i + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                indent(out, depth);
                out.push(']');
            }
            Json::Object(pairs) if !pairs.is_empty() => {
                out.push_str("{\n");
                let ordered = sorted_keys(pairs, sorted);
                let last = ordered.len() - 1;
                for (i, (k, v)) in ordered.iter().enumerate() {
                    indent(out, depth + 1);
                    write_string(out, k);
                    out.push_str(": ");
                    v.write_pretty(out, depth + 1, sorted);
                    if i < last {
                        out.push(',');
                    }
                    out.push('\n');
                }
                indent(out, depth);
                out.push('}');
            }
            _ => self.write_compact(out, sorted),
        }
    }
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

/// The pairs in print order: insertion order, or sorted by key like jq's sort (byte order).
fn sorted_keys(pairs: &[(String, Json)], sorted: bool) -> Vec<&(String, Json)> {
    let mut ordered: Vec<&(String, Json)> = pairs.iter().collect();
    if sorted {
        ordered.sort_by(|a, b| a.0.cmp(&b.0));
    }
    ordered
}

/// A JSON string literal exactly as jq writes it.
fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Parse one JSON document. Trailing non-whitespace is an error.
pub fn parse(text: &str) -> Result<Json, String> {
    let mut p = Parser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = p.value()?;
    p.ws();
    if p.pos != p.bytes.len() {
        return Err(format!("trailing characters at byte {}", p.pos));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Result<u8, String> {
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "unexpected end of input".to_string())
    }

    fn value(&mut self) -> Result<Json, String> {
        self.ws();
        match self.peek()? {
            b'n' => self.literal("null", Json::Null),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'"' => Ok(Json::Str(self.string()?)),
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                self.ws();
                if self.peek()? == b']' {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    items.push(self.value()?);
                    self.ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
                    }
                }
            }
            b'{' => {
                self.pos += 1;
                let mut pairs: Vec<(String, Json)> = Vec::new();
                self.ws();
                if self.peek()? == b'}' {
                    self.pos += 1;
                    return Ok(Json::Object(pairs));
                }
                loop {
                    self.ws();
                    if self.peek()? != b'"' {
                        return Err(format!("expected object key at byte {}", self.pos));
                    }
                    let key = self.string()?;
                    self.ws();
                    if self.peek()? != b':' {
                        return Err(format!("expected ':' at byte {}", self.pos));
                    }
                    self.pos += 1;
                    let value = self.value()?;
                    // jq keeps the first position of a duplicated key and its last value.
                    if let Some(slot) = pairs.iter_mut().find(|(k, _)| *k == key) {
                        slot.1 = value;
                    } else {
                        pairs.push((key, value));
                    }
                    self.ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Ok(Json::Object(pairs));
                        }
                        _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
                    }
                }
            }
            b'-' | b'0'..=b'9' => self.number(),
            c => Err(format!(
                "unexpected character {:?} at byte {}",
                (c as char),
                self.pos
            )),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek()? == b'-' {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at byte {start}")),
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            if self.pos >= self.bytes.len() || !self.bytes[self.pos].is_ascii_digit() {
                return Err(format!("invalid number at byte {start}"));
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self.pos >= self.bytes.len() || !self.bytes[self.pos].is_ascii_digit() {
                return Err(format!("invalid number at byte {start}"));
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        // The literal is kept as read, as jq prints a number it has only parsed.
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number".to_string())?
            .to_owned();
        Ok(Json::Number(text))
    }

    fn string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            let b = self.peek()?;
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => out.push(self.escape()?),
                0x00..=0x1f => {
                    return Err(format!(
                        "control character in string at byte {}",
                        self.pos - 1
                    ))
                }
                _ => {
                    // copy the whole UTF-8 scalar; the input is &str, so decode from the bytes
                    let start = self.pos - 1;
                    let width = utf8_len(b);
                    let end = start + width;
                    if end > self.bytes.len() {
                        return Err("truncated UTF-8 in string".to_string());
                    }
                    match std::str::from_utf8(&self.bytes[start..end]) {
                        Ok(s) => out.push_str(s),
                        Err(_) => return Err("invalid UTF-8 in string".to_string()),
                    }
                    self.pos = end;
                }
            }
        }
    }

    fn escape(&mut self) -> Result<char, String> {
        let b = self.peek()?;
        self.pos += 1;
        match b {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'/' => Ok('/'),
            b'b' => Ok('\u{0008}'),
            b'f' => Ok('\u{000c}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => {
                let hi = self.hex4()?;
                if (0xd800..0xdc00).contains(&hi) {
                    // a high surrogate: a low one must follow
                    if self.bytes.get(self.pos) == Some(&b'\\')
                        && self.bytes.get(self.pos + 1) == Some(&b'u')
                    {
                        self.pos += 2;
                        let lo = self.hex4()?;
                        if !(0xdc00..0xe000).contains(&lo) {
                            return Err("invalid surrogate pair in string".to_string());
                        }
                        let cp = 0x10000 + (((hi - 0xd800) as u32) << 10) + (lo - 0xdc00) as u32;
                        char::from_u32(cp).ok_or_else(|| "invalid code point in string".to_string())
                    } else {
                        Err("unpaired surrogate in string".to_string())
                    }
                } else if (0xdc00..0xe000).contains(&hi) {
                    Err("unpaired surrogate in string".to_string())
                } else {
                    char::from_u32(hi as u32)
                        .ok_or_else(|| "invalid code point in string".to_string())
                }
            }
            _ => Err(format!("invalid escape at byte {}", self.pos - 1)),
        }
    }

    fn hex4(&mut self) -> Result<u16, String> {
        let mut v: u16 = 0;
        for _ in 0..4 {
            let b = self.peek()?;
            self.pos += 1;
            let d = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(format!("invalid \\u escape at byte {}", self.pos - 1)),
            };
            v = (v << 4) | u16::from(d);
        }
        Ok(v)
    }
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn print_modes_match_jq() {
        let v =
            parse("{\"b\":1,\"a\":[true,null,\"x\",[],{}],\"c\":{\"z\":2.0,\"y\":-0.0}}").unwrap();
        assert_eq!(
            v.compact(),
            "{\"b\":1,\"a\":[true,null,\"x\",[],{}],\"c\":{\"z\":2.0,\"y\":-0.0}}"
        );
        assert_eq!(
            v.compact_sorted(),
            "{\"a\":[true,null,\"x\",[],{}],\"b\":1,\"c\":{\"y\":-0.0,\"z\":2.0}}"
        );
        assert_eq!(
            v.pretty(),
            "{\n  \"b\": 1,\n  \"a\": [\n    true,\n    null,\n    \"x\",\n    [],\n    {}\n  ],\n  \"c\": {\n    \"z\": 2.0,\n    \"y\": -0.0\n  }\n}"
        );
        assert_eq!(
            v.pretty_sorted(),
            "{\n  \"a\": [\n    true,\n    null,\n    \"x\",\n    [],\n    {}\n  ],\n  \"b\": 1,\n  \"c\": {\n    \"y\": -0.0,\n    \"z\": 2.0\n  }\n}"
        );
    }

    #[test]
    fn empty_containers_print_inline() {
        let v = parse("{\"a\":[],\"b\":{}}").unwrap();
        assert_eq!(v.pretty(), "{\n  \"a\": [],\n  \"b\": {}\n}");
        assert_eq!(parse("[]").unwrap().pretty(), "[]");
        assert_eq!(parse("{}").unwrap().pretty(), "{}");
    }

    #[test]
    fn duplicate_key_keeps_first_position_and_last_value() {
        let v = parse("{\"b\":1,\"a\":2,\"b\":3}").unwrap();
        assert_eq!(v.compact(), "{\"b\":3,\"a\":2}");
    }

    #[test]
    fn string_escaping_is_jqs() {
        // Every character jq treats specially, checked against jq 1.8.2 on the builder's host
        // (`jq -cn --arg s '<...>' '$s'`): quote, backslash, slash, the short escapes, other
        // control characters, DEL and non-ASCII (written raw).
        let s = "\"\\/\n\t\r\u{0008}\u{000c}\u{0001}\u{001f}\u{007f}é\u{4e2d}";
        let v = Json::Str(s.to_owned());
        assert_eq!(
            v.compact(),
            "\"\\\"\\\\/\\n\\t\\r\\b\\f\\u0001\\u001f\\u007fé\u{4e2d}\""
        );
        // and the same bytes come back when read
        assert_eq!(parse(&v.compact()).unwrap(), v);
    }

    #[test]
    fn escapes_read_back() {
        let v = parse("\"a\\u0041\\n\\/\\u007f\\ud83d\\ude00\"").unwrap();
        assert_eq!(v.as_str(), Some("aA\n/\u{007f}\u{1f600}"));
    }
}
