//! The JSON reader of the nightly (LA-C085).
//!
//! `agent-lessons` has no dependencies, so it reads JSON itself. It is a plain recursive descent
//! over the shapes `status.json`, `jobs.json` and `ids.jsonl` actually use, and it never panics on
//! input it does not like: a record the nightly cannot read is a number in the report, never a
//! missing night.
//!
//! Errors say where, never what: an offset and the shape that was expected. Nothing from the text
//! of a file can reach an error message, because no message quotes the text.

/// Nested values past this depth are not read. A lane status is a handful of levels deep;
/// anything deeper is a corrupt or hostile file, and the recursion has to stop somewhere.
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Value>),
    /// An object as the file wrote it. Kept in order and searched from the end, so a duplicate
    /// key reads as the value that wins in every other JSON reader.
    Obj(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Obj(fields) => fields.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// A number as an integer: `duration_s` of an attempt is written both as `12` and as `12.4`,
    /// and the nightly counts whole seconds either way.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Float(f) if f.is_finite() => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Int(i) => u64::try_from(*i).ok(),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Arr(a) => Some(a),
            _ => None,
        }
    }

    /// An array's length, or 0 for anything that is not one: a field `lane` may write as `null`
    /// reads as "nothing there", which is what it means.
    pub fn count(&self) -> usize {
        self.as_array().map_or(0, <[Value]>::len)
    }

    /// A string field that is there and not empty.
    pub fn text(&self) -> Option<&str> {
        match self.as_str().map(str::trim) {
            Some(s) if !s.is_empty() => Some(s),
            _ => None,
        }
    }

    /// A bool field that is there, reading `null` and an absent field as `false`.
    pub fn flag(&self) -> bool {
        self.as_bool().unwrap_or(false)
    }
}

struct Reader<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Reader<'a> {
    fn new(src: &'a [u8]) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
        }
    }

    fn describe(&self, what: &str) -> String {
        format!("json: {what} at byte {}", self.pos)
    }

    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(self.describe(what))
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while matches!(
            self.peek(),
            Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n')
        ) {
            self.pos += 1;
        }
    }

    /// The value at the cursor. Asked for at the top it has to be the whole document: see
    /// [`parse`].
    fn value(&mut self) -> Result<Value, String> {
        self.skip_space();
        let Some(byte) = self.peek() else {
            return self.err("expected a value, found the end of the file");
        };
        match byte {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => self.string().map(Value::Str),
            b't' => self.lit("true", Value::Bool(true)),
            b'f' => self.lit("false", Value::Bool(false)),
            b'n' => self.lit("null", Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => self.err("expected a value"),
        }
    }

    fn lit(&mut self, word: &str, done: Value) -> Result<Value, String> {
        if self.src[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(done)
        } else {
            self.err("expected a literal")
        }
    }

    fn object(&mut self) -> Result<Value, String> {
        if self.depth >= MAX_DEPTH {
            return self.err("nested past the depth the nightly reads");
        }
        self.depth += 1;
        self.pos += 1; // the '{'
        let mut fields = Vec::new();
        self.skip_space();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Value::Obj(fields));
        }
        loop {
            self.skip_space();
            if self.peek() != Some(b'"') {
                self.depth -= 1;
                return self.err("expected a field name");
            }
            let name = self.string()?;
            self.skip_space();
            if self.peek() != Some(b':') {
                self.depth -= 1;
                return self.err("expected ':' after a field name");
            }
            self.pos += 1;
            let value = self.value()?;
            fields.push((name, value));
            self.skip_space();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Value::Obj(fields));
                }
                _ => {
                    self.depth -= 1;
                    return self.err("expected ',' or '}' in an object");
                }
            }
        }
    }

    fn array(&mut self) -> Result<Value, String> {
        if self.depth >= MAX_DEPTH {
            return self.err("nested past the depth the nightly reads");
        }
        self.depth += 1;
        self.pos += 1; // the '['
        let mut items = Vec::new();
        self.skip_space();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Value::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_space();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Value::Arr(items));
                }
                _ => {
                    self.depth -= 1;
                    return self.err("expected ',' or ']' in an array");
                }
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.pos += 1; // the opening '"'
        let mut out = Vec::new();
        loop {
            let Some(byte) = self.peek() else {
                return self.err("unterminated string");
            };
            match byte {
                b'"' => {
                    self.pos += 1;
                    return match String::from_utf8(out) {
                        Ok(s) => Ok(s),
                        Err(_) => self.err("a string that is not UTF-8"),
                    };
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(esc) = self.peek() else {
                        return self.err("unterminated escape");
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => self.unicode_escape(&mut out)?,
                        _ => return self.err("unknown escape"),
                    }
                }
                // A raw control character is what JSON forbids inside a string. A newline, a tab
                // and a carriage return are kept: a note written across lines is a real thing in
                // these files, and refusing the record would lose its numbers too.
                0x00..=0x1f => {
                    if !matches!(byte, b'\n' | b'\r' | b'\t') {
                        return self.err("a control character in a string");
                    }
                    out.push(byte);
                    self.pos += 1;
                }
                _ => {
                    out.push(byte);
                    self.pos += 1;
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.src.len() {
            return self.err("a short \\u escape");
        }
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.src[self.pos];
            let Some(digit) = (byte as char).to_digit(16) else {
                return self.err("a bad hex digit in a \\u escape");
            };
            value = value * 16 + digit;
            self.pos += 1;
        }
        Ok(value)
    }

    fn unicode_escape(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        let first = self.hex4()?;
        let code = match first {
            0xd800..=0xdbff => {
                // A lead surrogate is only ever the first half of a pair.
                if self.peek() != Some(b'\\') || self.src.get(self.pos + 1) != Some(&b'u') {
                    return self.err("a surrogate with no pair");
                }
                self.pos += 2;
                let second = self.hex4()?;
                if !(0xdc00..=0xdfff).contains(&second) {
                    return self.err("a surrogate pair whose second half is not a trail");
                }
                0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
            }
            0xdc00..=0xdfff => return self.err("a trail surrogate with no lead"),
            other => other,
        };
        let Some(ch) = char::from_u32(code) else {
            return self.err("an escape that is not a character");
        };
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        Ok(())
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits {
            return self.err("a number with no digits");
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let after = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == after {
                return self.err("a '.' with no fraction");
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            let after = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == after {
                return self.err("an exponent with no digits");
            }
        }
        let text = match std::str::from_utf8(&self.src[start..self.pos]) {
            Ok(t) => t,
            Err(_) => return self.err("a number that is not text"),
        };
        if is_float {
            return text
                .parse::<f64>()
                .map(Value::Float)
                .map_err(|_| self.describe("a number that is not a float"));
        }
        match text.parse::<i64>() {
            Ok(i) => Ok(Value::Int(i)),
            Err(_) => text
                .parse::<f64>()
                .map(Value::Float)
                .map_err(|_| self.describe("a number too large for an integer and not a float")),
        }
    }
}

/// One JSON value, and nothing after it but space.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut reader = Reader::new(text.as_bytes());
    let value = reader.value()?;
    reader.skip_space();
    if reader.pos != reader.src.len() {
        return reader.err("text after the value");
    }
    Ok(value)
}

/// One JSON value per line, the shape `ids.jsonl` uses. Blank lines are counted, and a line that
/// is not one object is kept as an error in the order it came, so the caller can count the rows it
/// could not read without ever seeing what they said.
pub fn lines(text: &str) -> (Vec<Result<Value, String>>, usize) {
    let mut out: Vec<Result<Value, String>> = Vec::new();
    let mut blank = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        out.push(parse(line));
    }
    (out, blank)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Value {
        parse(text).expect("the test document reads")
    }

    fn field(value: &Value, key: &str) -> Option<String> {
        value.get(key).and_then(Value::as_str).map(str::to_string)
    }

    #[test]
    fn an_object_reads_by_field_name() {
        let got = v(r#"{"state":"verified","n":3,"on":true,"off":false,"none":null}"#);
        assert_eq!(field(&got, "state").as_deref(), Some("verified"));
        assert_eq!(got.get("n").and_then(Value::as_i64), Some(3));
        assert_eq!(got.get("on").and_then(Value::as_bool), Some(true));
        assert_eq!(got.get("off").and_then(Value::as_bool), Some(false));
        assert_eq!(got.get("none"), Some(&Value::Null));
        assert!(got.get("absent").is_none());
    }

    #[test]
    fn a_nested_array_of_objects_reads() {
        let got = v(r#"{"attempts":[{"lane":"a","outcome":"ok"},{"lane":"b","outcome":"quota"}]}"#);
        let attempts = got
            .get("attempts")
            .and_then(Value::as_array)
            .expect("attempts");
        assert_eq!(attempts.len(), 2);
        assert_eq!(field(&attempts[1], "outcome").as_deref(), Some("quota"));
        assert_eq!(got.get("attempts").map(Value::count), Some(2));
        assert_eq!(got.get("nothing").map(Value::count), None);
    }

    #[test]
    fn null_and_absent_count_as_nothing() {
        let got = v(r#"{"a":null,"b":[],"c":{},"d":"x","e":"   "}"#);
        assert_eq!(got.get("a").map(Value::count), Some(0));
        assert_eq!(got.get("b").map(Value::count), Some(0));
        assert_eq!(got.get("d").map(Value::count), Some(0));
        assert!(!got.get("a").is_some_and(|x| x.flag()));
        assert_eq!(got.get("a").and_then(Value::text), None);
        assert_eq!(got.get("d").and_then(Value::text), Some("x"));
        assert_eq!(got.get("e").and_then(Value::text), None);
    }

    #[test]
    fn a_number_reads_whole_or_rounded() {
        assert_eq!(v("12").as_i64(), Some(12));
        assert_eq!(v("-3").as_i64(), Some(-3));
        assert_eq!(v("12.7").as_i64(), Some(12));
        assert_eq!(v("1e3").as_i64(), Some(1000));
        assert_eq!(v("12").as_u64(), Some(12));
        assert_eq!(v("-1").as_u64(), None);
    }

    #[test]
    fn escapes_and_utf8_survive_a_round() {
        let got = v(r#"{"s":"a\"b\\c\/d\ne\tf◀é😀"}"#);
        assert_eq!(field(&got, "s").as_deref(), Some("a\"b\\c/d\ne\tf◀é😀"));
        assert_eq!(v(r#""\ud83d\ude00""#).as_str(), Some("😀"));
        assert_eq!(v(r#""\u00e9""#).as_str(), Some("é"));
    }

    #[test]
    fn the_shapes_that_are_not_json_are_refused() {
        for bad in [
            "",
            "{",
            "{\"a\"}",
            "{\"a\":}",
            "[1,]",
            "[1 2]",
            "\"unterminated",
            "tru",
            "{\"a\":1} trailing",
            "{'a':1}",
            "1x",
            "1.5x",
            "1.",
            "1e",
            "{\"a\":0x1}",
            "\"\\q\"",
            "\"\\u00\"",
            "\"\\ud83d\"",
            "\"\\ud83d\\u0041\"",
            "\"\u{1}control\"",
        ] {
            assert!(parse(bad).is_err(), "read as json: {bad:?}");
        }
    }

    #[test]
    fn a_message_names_an_offset_and_never_the_text() {
        let secret = "the owner's sentence that must never be repeated";
        let doc = format!(r#"{{"note":"{secret}" "x":1}}"#);
        let err = parse(&doc).expect_err("a missing comma is not json");
        assert!(err.starts_with("json:"), "{err}");
        assert!(err.contains("byte"), "{err}");
        assert!(!err.contains(secret), "the message repeats the file: {err}");
        assert!(!err.contains("owner"), "{err}");
    }

    #[test]
    fn nesting_past_the_cap_is_refused_rather_than_recurved_to_death() {
        let deep = format!("{}1{}", "[".repeat(400), "]".repeat(400));
        assert!(parse(&deep).is_err());
        let ok = format!("{}1{}", "[".repeat(10), "]".repeat(10));
        assert!(parse(&ok).is_ok());
    }

    #[test]
    fn a_duplicate_key_reads_as_the_last_one() {
        let got = v(r#"{"state":"a","state":"b"}"#);
        assert_eq!(field(&got, "state").as_deref(), Some("b"));
    }

    #[test]
    fn jsonl_lines_are_read_one_by_one_and_blanks_are_counted() {
        let (rows, blank) = lines("{\"id\":\"a\"}\n\n{\"id\":\"b\"}\nnot json\n");
        assert_eq!(blank, 1);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            field(rows[0].as_ref().expect("row"), "id").as_deref(),
            Some("a")
        );
        assert_eq!(
            field(rows[1].as_ref().expect("row"), "id").as_deref(),
            Some("b")
        );
        assert!(rows[2].is_err());
    }

    #[test]
    fn a_top_level_array_reads() {
        let got = v(r#"[{"id":"a"},{"id":"b"}]"#);
        assert_eq!(got.count(), 2);
        let items = got.as_array().expect("array");
        assert_eq!(field(&items[1], "id").as_deref(), Some("b"));
    }
}
