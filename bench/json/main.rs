// JSON: generate a document of records as text, parse it into a tree of
// enum values, gather statistics, transform it, and write it back out, then
// parse that again to check it. The same algorithm as main.pithy, in
// idiomatic safe Rust: `write!` for numbers, the tree moved rather than
// cloned where it is used up.

use std::collections::HashMap;
use std::fmt::Write;

const RECORDS: usize = 20000;
const ROUNDS: usize = 5;
const CITIES: [&str; 7] = ["Auckland", "Wellington", "Tokyo", "Lisbon", "Oslo", "Lima", "Accra"];
const TAGS: [&str; 7] = ["new", "vip", "returning", "trial", "beta", "admin", "staff"];

#[derive(Clone, PartialEq)]
enum Value {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    List(Vec<Value>),
    Obj(Vec<Field>),
}

#[derive(Clone, PartialEq)]
struct Field {
    key: String,
    value: Value,
}

// The position is for a caller that reports it; this one does not.
#[allow(dead_code)]
enum ParseError {
    End,
    Unexpected(usize),
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
}

struct Rng {
    state: u64,
}

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.state >> 33) % n as u64) as usize
    }
}

fn generate(r: &mut Rng) -> String {
    let mut out = String::from("[");
    for i in 0..RECORDS {
        if i > 0 {
            out.push(',');
        }
        write!(out, "{{\"id\":{i}").unwrap();
        write!(out, ",\"name\":\"user{}", r.next(100000)).unwrap();
        out.push_str("\",\"active\":");
        out.push_str(if r.next(4) == 0 { "false" } else { "true" });
        write!(out, ",\"score\":{}", r.next(2000) as i64 - 1000).unwrap();
        out.push_str(",\"tags\":[");
        let n = r.next(4);
        for t in 0..n {
            if t > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(TAGS[r.next(TAGS.len())]);
            out.push('"');
        }
        out.push_str("],\"address\":{\"city\":\"");
        out.push_str(CITIES[r.next(CITIES.len())]);
        write!(out, "\",\"zip\":{}", 1000 + r.next(9000)).unwrap();
        out.push_str("},\"note\":");
        match r.next(3) {
            0 => out.push_str("null"),
            1 => out.push_str("\"line one\\nline \\\"two\\\"\""),
            _ => out.push_str("\"plain note\""),
        }
        out.push('}');
    }
    out.push(']');
    out
}

impl Parser<'_> {
    fn byte(&self, i: usize) -> u8 {
        self.text.as_bytes()[i]
    }

    fn skip_space(&mut self) {
        while self.pos < self.text.len() {
            let c = self.byte(self.pos);
            if c != b' ' && c != b'\n' && c != b'\t' && c != b'\r' {
                return;
            }
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<Value, ParseError> {
        self.skip_space();
        if self.pos >= self.text.len() {
            return Err(ParseError::End);
        }
        match self.byte(self.pos) {
            b'{' => self.parse_object(),
            b'[' => self.parse_list(),
            b'"' => Ok(Value::Str(self.parse_string()?)),
            b't' => self.literal("true", Value::Bool(true)),
            b'f' => self.literal("false", Value::Bool(false)),
            b'n' => self.literal("null", Value::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(ParseError::Unexpected(self.pos)),
        }
    }

    fn literal(&mut self, word: &str, value: Value) -> Result<Value, ParseError> {
        if !self.text[self.pos..].starts_with(word) {
            return Err(ParseError::Unexpected(self.pos));
        }
        self.pos += word.len();
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Value, ParseError> {
        let mut negative = false;
        if self.byte(self.pos) == b'-' {
            negative = true;
            self.pos += 1;
        }
        let start = self.pos;
        let mut n: i64 = 0;
        while self.pos < self.text.len() {
            let c = self.byte(self.pos);
            if !c.is_ascii_digit() {
                break;
            }
            n = n * 10 + (c - b'0') as i64;
            self.pos += 1;
        }
        if self.pos == start {
            return Err(ParseError::Unexpected(start));
        }
        Ok(Value::Num(if negative { -n } else { n }))
    }

    fn parse_string(&mut self) -> Result<String, ParseError> {
        self.pos += 1;
        let start = self.pos;
        let mut escaped = false;
        loop {
            if self.pos >= self.text.len() {
                return Err(ParseError::End);
            }
            let c = self.byte(self.pos);
            if c == b'"' {
                break;
            }
            if c == b'\\' {
                escaped = true;
                self.pos += 1;
            }
            self.pos += 1;
        }
        let end = self.pos;
        self.pos += 1;
        if !escaped {
            return Ok(self.text[start..end].to_string());
        }
        let mut bytes = Vec::new();
        let mut i = start;
        while i < end {
            let mut c = self.byte(i);
            if c == b'\\' {
                i += 1;
                c = match self.byte(i) {
                    b'n' => b'\n',
                    b't' => b'\t',
                    e => e,
                };
            }
            bytes.push(c);
            i += 1;
        }
        Ok(String::from_utf8(bytes).unwrap())
    }

    fn parse_list(&mut self) -> Result<Value, ParseError> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_space();
        if self.pos < self.text.len() && self.byte(self.pos) == b']' {
            self.pos += 1;
            return Ok(Value::List(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_space();
            if self.pos >= self.text.len() {
                return Err(ParseError::End);
            }
            let c = self.byte(self.pos);
            self.pos += 1;
            if c == b']' {
                return Ok(Value::List(items));
            }
            if c != b',' {
                return Err(ParseError::Unexpected(self.pos - 1));
            }
        }
    }

    fn parse_object(&mut self) -> Result<Value, ParseError> {
        self.pos += 1;
        let mut fields = Vec::new();
        self.skip_space();
        if self.pos < self.text.len() && self.byte(self.pos) == b'}' {
            self.pos += 1;
            return Ok(Value::Obj(fields));
        }
        loop {
            self.skip_space();
            if self.pos >= self.text.len() || self.byte(self.pos) != b'"' {
                return Err(ParseError::Unexpected(self.pos));
            }
            let key = self.parse_string()?;
            self.skip_space();
            if self.pos >= self.text.len() || self.byte(self.pos) != b':' {
                return Err(ParseError::Unexpected(self.pos));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            fields.push(Field { key, value });
            self.skip_space();
            if self.pos >= self.text.len() {
                return Err(ParseError::End);
            }
            let c = self.byte(self.pos);
            self.pos += 1;
            if c == b'}' {
                return Ok(Value::Obj(fields));
            }
            if c != b',' {
                return Err(ParseError::Unexpected(self.pos - 1));
            }
        }
    }
}

fn parse(text: &str) -> Result<Value, ParseError> {
    let mut p = Parser { text, pos: 0 };
    let value = p.parse_value()?;
    p.skip_space();
    if p.pos != text.len() {
        return Err(ParseError::Unexpected(p.pos));
    }
    Ok(value)
}

#[derive(Default)]
struct Stats {
    numbers: i64,
    sum: i64,
    strings: i64,
    keys: HashMap<String, i64>,
}

fn walk(v: &Value, s: &mut Stats) {
    match v {
        Value::Num(n) => {
            s.numbers += 1;
            s.sum += n;
        }
        Value::Str(_) => s.strings += 1,
        Value::List(items) => {
            for x in items {
                walk(x, s);
            }
        }
        Value::Obj(fields) => {
            for f in fields {
                match s.keys.get_mut(&f.key) {
                    Some(count) => *count += 1,
                    None => {
                        s.keys.insert(f.key.clone(), 1);
                    }
                }
                walk(&f.value, s);
            }
        }
        _ => {}
    }
}

// The number under a key of an object, or 0.
fn num(v: &Value, key: &str) -> i64 {
    let Value::Obj(fields) = v else { return 0 };
    for f in fields {
        if f.key == key {
            if let Value::Num(n) = f.value {
                return n;
            }
        }
    }
    0
}

// The active records, with `score` doubled and renamed `points`, `active`
// left out, fields in key order, and records by points, highest first.
fn transform(doc: Value) -> Value {
    let Value::List(records) = doc else { return doc };
    let mut out = Vec::new();
    for r in records {
        let Value::Obj(fields) = r else { continue };
        let active = !fields
            .iter()
            .any(|f| f.key == "active" && f.value == Value::Bool(false));
        if !active {
            continue;
        }
        let mut kept = Vec::new();
        for f in fields {
            if f.key == "score" {
                let Value::Num(n) = f.value else { continue };
                kept.push(Field { key: "points".to_string(), value: Value::Num(n * 2) });
            } else if f.key != "active" {
                kept.push(f);
            }
        }
        kept.sort_by(|a, b| a.key.cmp(&b.key));
        out.push(Value::Obj(kept));
    }
    out.sort_by(|a, b| {
        num(b, "points")
            .cmp(&num(a, "points"))
            .then(num(a, "id").cmp(&num(b, "id")))
    });
    Value::List(out)
}

fn write_value(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Num(n) => write!(out, "{n}").unwrap(),
        Value::Str(s) => write_string(s, out),
        Value::List(items) => {
            out.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(x, out);
            }
            out.push(']');
        }
        Value::Obj(fields) => {
            out.push('{');
            for (i, f) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(&f.key, out);
                out.push(':');
                write_value(&f.value, out);
            }
            out.push('}');
        }
    }
}

fn write_string(s: &str, out: &mut String) {
    out.push('"');
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        let escape = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            _ => continue,
        };
        out.push_str(&s[start..i]);
        out.push_str(escape);
        start = i + 1;
    }
    out.push_str(&s[start..]);
    out.push('"');
}

fn stats(v: &Value) -> Stats {
    let mut s = Stats::default();
    walk(v, &mut s);
    s
}

fn main() {
    let mut rng = Rng { state: 42 };
    let mut last = HashMap::new();
    for _ in 0..ROUNDS {
        let text = generate(&mut rng);
        let Ok(doc) = parse(&text) else {
            println!("parse error");
            return;
        };
        let before = stats(&doc);
        let mut written = String::new();
        write_value(&transform(doc), &mut written);
        let Ok(again) = parse(&written) else {
            println!("parse error in the output");
            return;
        };
        let after = stats(&again);
        println!("{} {} {} {}", text.len(), before.numbers, before.sum, before.strings);
        println!("{} {} {} {}", written.len(), after.numbers, after.sum, after.strings);
        last = after.keys;
    }
    let mut keys: Vec<&String> = last.keys().collect();
    keys.sort();
    for k in keys {
        println!("{} {}", k, last[k]);
    }
}
