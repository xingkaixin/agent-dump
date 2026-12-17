use crate::session::{ImagePart, Part};
use regex::Regex;
use serde_json::{Map, Number, Value};
use std::collections::HashMap;
use std::sync::LazyLock;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub struct Call {
    pub name: String,
    pub args: Value,
}

/// Splits `mcp__server__tool` into `(tool, "mcp__server")`.
pub fn split_tool_name(name: &str) -> (&str, &str) {
    if name.starts_with("mcp__")
        && let Some(separator) = name.rfind("__")
        && separator > 4
        && separator + 2 < name.len()
    {
        return (&name[separator + 2..], &name[..separator]);
    }
    (name, "")
}

/// The output belongs to the last call that is not bookkeeping.
pub fn output_target(calls: &[Call]) -> Option<usize> {
    calls
        .iter()
        .rposition(|call| {
            !matches!(
                split_tool_name(&call.name).0,
                "apply_patch" | "update_plan"
            )
        })
        .or_else(|| calls.len().checked_sub(1))
}

pub fn patch_text(args: &Value) -> &str {
    args.as_str()
        .or_else(|| args.get("patch").and_then(Value::as_str))
        .unwrap_or("")
}

fn item_text(item: &Value) -> Option<&str> {
    item.as_str().or_else(|| item["text"].as_str())
}

pub fn running_cell_id(value: &Value) -> Option<String> {
    let first = match value {
        Value::String(text) => text.as_str(),
        Value::Array(items) => items.iter().find_map(item_text)?,
        _ => return None,
    };
    let rest = first.strip_prefix("Script running with cell ID ")?;
    let id = rest.split_whitespace().next()?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

pub fn image_part(url: &str, time: i64) -> Part {
    let (mime_type, data) = url
        .strip_prefix("data:")
        .and_then(|url| url.split_once(";base64,"))
        .map_or((None, url), |(mime, data)| (Some(mime.into()), data));
    Part::Image(ImagePart {
        mime_type,
        data: data.into(),
        time_created: time,
    })
}

/// Tool output blocks and the status they report.
pub fn output(value: &Value, time: i64) -> (Vec<Part>, &'static str) {
    static ENVELOPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\AScript (?:completed|failed)\nWall time [^\n]*\nOutput:\n?",
        )
        .unwrap()
    });
    let items = match value {
        Value::Array(items) => items.as_slice(),
        Value::Null => &[],
        _ => std::slice::from_ref(value),
    };
    let first = items.iter().find_map(item_text).unwrap_or("");
    let status =
        if first.starts_with("Script failed\n") || first == "Script failed" {
            "error"
        } else if first.starts_with("Script running with cell ID ") {
            "running"
        } else {
            "completed"
        };
    let text: String = items.iter().filter_map(item_text).collect();
    let text = ENVELOPE.replace(&text, "");
    let mut parts = Vec::new();
    if !text.trim().is_empty() {
        parts.push(Part::text(text.into_owned(), time));
    }
    for item in items {
        if item.is_null() || item_text(item).is_some() {
            continue;
        }
        if item["type"] == "input_image"
            && let Some(url) = item["image_url"].as_str()
        {
            parts.push(image_part(url, time));
            continue;
        }
        let text = match item {
            Value::Object(_) | Value::Array(_) => {
                crate::compat::value::pretty_json(item)
            }
            _ => crate::compat::value::string(item),
        };
        parts.push(Part::text(text, time));
    }
    (parts, status)
}

/// Reads literal `tools.*` calls from exec code without running it.
pub fn decode(input: &Value) -> Vec<Call> {
    static ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*")
            .unwrap()
    });
    static CALL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"tools\.([A-Za-z_$][A-Za-z0-9_$]*)\s*\(").unwrap()
    });
    let Some(input) = input.as_str().filter(|input| input.contains("tools."))
    else {
        return Vec::new();
    };
    let code_mask = code_byte_mask(input);
    let mut scope = HashMap::new();
    let mut pos = 0;
    while let Some(capture) = ASSIGN.captures_at(input, pos) {
        let matched = capture.get(0).unwrap();
        pos = matched.end();
        if !code_mask[matched.start()] {
            continue;
        }
        let mut reader = Reader::new(input, pos, &scope);
        let value = reader.value(0);
        let end = reader.pos;
        if let Some(value) = value {
            pos = end;
            if let Literal::Value(Value::String(value)) = value {
                scope.insert(capture[1].to_owned(), value);
            }
        }
    }
    let mut calls = Vec::new();
    pos = 0;
    while let Some(capture) = CALL.captures_at(input, pos) {
        let matched = capture.get(0).unwrap();
        pos = matched.end();
        if !code_mask[matched.start()] {
            continue;
        }
        let mut reader = Reader::new(input, pos, &scope);
        if let Some(args) = reader.value(0) {
            calls.push(Call {
                name: capture[1].to_owned(),
                args: match args {
                    Literal::Value(value) => value,
                    Literal::Undefined => Value::Null,
                },
            });
            pos = reader.pos;
        }
    }
    calls
}

// Marks bytes outside JS comments and string/template text so helper strings
// like `store("cmd", "...tools.exec_command(...)...")` are not decoded as calls.
fn code_byte_mask(src: &str) -> Vec<bool> {
    let bytes = src.as_bytes();
    let mut mask = vec![false; bytes.len()];
    let mut i = 0;
    let mut template_expr_depths: Vec<usize> = Vec::new();
    let mut brace_depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len()
                    && !(bytes[i] == b'*' && bytes[i + 1] == b'/')
                {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            quote @ (b'\'' | b'"') => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    let done = bytes[i] == quote;
                    i += 1;
                    if done {
                        break;
                    }
                }
            }
            b'`' => {
                i = scan_template_literal(
                    bytes,
                    i + 1,
                    &mut template_expr_depths,
                    brace_depth,
                );
            }
            b'{' => {
                mask[i] = true;
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                mask[i] = true;
                if template_expr_depths.last().copied() == Some(brace_depth) {
                    template_expr_depths.pop();
                    i = scan_template_literal(
                        bytes,
                        i + 1,
                        &mut template_expr_depths,
                        brace_depth,
                    );
                } else {
                    brace_depth = brace_depth.saturating_sub(1);
                    i += 1;
                }
            }
            _ => {
                mask[i] = true;
                i += 1;
            }
        }
    }
    mask
}

fn scan_template_literal(
    bytes: &[u8],
    mut i: usize,
    template_expr_depths: &mut Vec<usize>,
    brace_depth: usize,
) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'`' {
            return i + 1;
        }
        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
            template_expr_depths.push(brace_depth);
            return i + 2;
        }
        i += 1;
    }
    i
}

enum Literal {
    Undefined,
    Value(Value),
}

struct Reader<'a> {
    src: &'a str,
    pos: usize,
    scope: &'a HashMap<String, String>,
}

impl<'a> Reader<'a> {
    const fn new(
        src: &'a str,
        pos: usize,
        scope: &'a HashMap<String, String>,
    ) -> Self {
        Self { src, pos, scope }
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn variable(&self, name: &str) -> Literal {
        self.scope
            .get(name)
            .cloned()
            .map_or(Literal::Undefined, |value| {
                Literal::Value(Value::String(value))
            })
    }

    fn value(&mut self, depth: usize) -> Option<Literal> {
        if depth > 256 {
            return None;
        }
        self.trivia();
        Some(match self.peek()? {
            b'{' => Literal::Value(self.object(depth + 1)?),
            b'[' => Literal::Value(self.array(depth + 1)?),
            quote @ (b'"' | b'\'' | b'`') => {
                Literal::Value(Value::String(self.string(quote)))
            }
            b'-' | b'+' | b'0'..=b'9' => Literal::Value(self.number()?),
            b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$' => {
                match self.identifier() {
                    "true" => Literal::Value(Value::Bool(true)),
                    "false" => Literal::Value(Value::Bool(false)),
                    "null" => Literal::Value(Value::Null),
                    "undefined" => Literal::Undefined,
                    name => self.variable(name),
                }
            }
            _ => return None,
        })
    }

    /// Consumes a separator and reports whether the container closed.
    fn separator(&mut self, close: u8) -> Option<bool> {
        self.trivia();
        match self.peek()? {
            b',' => {
                self.pos += 1;
                self.trivia();
                if self.peek() != Some(close) {
                    return Some(false);
                }
            }
            byte if byte == close => {}
            _ => return None,
        }
        self.pos += 1;
        Some(true)
    }

    fn object(&mut self, depth: usize) -> Option<Value> {
        self.pos += 1;
        let mut result = Map::new();
        self.trivia();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(Value::Object(result));
        }
        loop {
            self.trivia();
            let key = match self.peek()? {
                quote @ (b'"' | b'\'' | b'`') => self.string(quote),
                b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$' => {
                    self.identifier().to_owned()
                }
                _ => return None,
            };
            self.trivia();
            let value = if self.peek() == Some(b':') {
                self.pos += 1;
                self.value(depth)?
            } else {
                self.variable(&key)
            };
            match value {
                Literal::Value(value) => {
                    result.insert(key, value);
                }
                Literal::Undefined => {
                    result.remove(&key);
                }
            }
            if self.separator(b'}')? {
                return Some(Value::Object(result));
            }
        }
    }

    fn array(&mut self, depth: usize) -> Option<Value> {
        self.pos += 1;
        let mut result = Vec::new();
        self.trivia();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(Value::Array(result));
        }
        loop {
            result.push(match self.value(depth)? {
                Literal::Value(value) => value,
                Literal::Undefined => Value::Null,
            });
            if self.separator(b']')? {
                return Some(Value::Array(result));
            }
        }
    }

    fn string(&mut self, quote: u8) -> String {
        self.pos += 1;
        let mut result = Vec::<u16>::new();
        while let Some(byte) = self.peek() {
            if byte == quote {
                self.pos += 1;
                break;
            }
            if byte == b'\\' {
                self.pos += 1;
                let Some(escaped) = self.peek() else { break };
                let replacement = match escaped {
                    b'n' => Some(10),
                    b't' => Some(9),
                    b'r' => Some(13),
                    b'b' => Some(8),
                    b'f' => Some(12),
                    b'v' => Some(11),
                    b'0' => Some(0),
                    _ => None,
                };
                if let Some(replacement) = replacement {
                    self.pos += 1;
                    result.push(replacement);
                    continue;
                }
                if matches!(escaped, b'u' | b'x') {
                    self.pos += 1;
                    let length = if escaped == b'u' { 4 } else { 2 };
                    let code = self
                        .src
                        .get(self.pos..self.pos + length)
                        .filter(|hex| {
                            hex.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                        .and_then(|hex| u16::from_str_radix(hex, 16).ok());
                    if let Some(code) = code {
                        result.push(code);
                        self.pos += length;
                    } else {
                        result.push(u16::from(escaped));
                    }
                    continue;
                }
            }
            let character = self.src[self.pos..].chars().next().unwrap();
            self.pos += character.len_utf8();
            result.extend_from_slice(character.encode_utf16(&mut [0; 2]));
        }
        String::from_utf16_lossy(&result)
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "Integral values are range checked against JavaScript's safe integers"
    )]
    fn number(&mut self) -> Option<Value> {
        static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"\A[-+]?(?:0[xX][0-9a-fA-F]+|(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][-+]?[0-9]+)?)",
            )
            .unwrap()
        });
        let token = NUMBER.find(&self.src[self.pos..])?.as_str();
        self.pos += token.len();
        let number = if let Some(hex) = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
        {
            hex.chars().fold(0.0_f64, |value, digit| {
                value.mul_add(16.0, f64::from(digit.to_digit(16).unwrap()))
            })
        } else {
            token.parse::<f64>().unwrap_or(f64::NAN)
        };
        Some(
            if number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER {
                Value::Number(Number::from(number as i64))
            } else {
                Number::from_f64(number).map_or(Value::Null, Value::Number)
            },
        )
    }

    fn identifier(&mut self) -> &'a str {
        let start = self.pos;
        while self.peek().is_some_and(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
        }) {
            self.pos += 1;
        }
        &self.src[start..self.pos]
    }

    fn trivia(&mut self) {
        loop {
            let rest = &self.src[self.pos..];
            match self.peek() {
                Some(b' ' | b'\t' | b'\n' | b'\r') => self.pos += 1,
                Some(b'/') if rest.starts_with("//") => {
                    self.pos = rest[2..]
                        .find('\n')
                        .map_or(self.src.len(), |offset| self.pos + 3 + offset);
                }
                Some(b'/') if rest.starts_with("/*") => {
                    self.pos = rest[2..]
                        .find("*/")
                        .map_or(self.src.len(), |offset| self.pos + 4 + offset);
                }
                _ => return,
            }
        }
    }
}
