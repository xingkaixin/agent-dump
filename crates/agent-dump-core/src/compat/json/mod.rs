mod diagnostic;
mod encoding;
pub use diagnostic::{Error, invalid_utf8};
pub use encoding::from_bytes;

use serde_json::{Number, Value};
use std::io::{self, Write};

// serde_json has no non-finite variant. Normalize input overflows before using
// these valid number encodings internally; JSON output restores Python spellings.
const NAN: &str = "1e+9999";
const INFINITY: &str = "1e+999";
const NEG_INFINITY: &str = "-1e+999";
pub fn float(number: f64) -> Number {
    Number::from_f64(number).unwrap_or_else(|| {
        let text = if number.is_nan() {
            NAN
        } else if number.is_sign_negative() {
            NEG_INFINITY
        } else {
            INFINITY
        };
        text.parse().unwrap()
    })
}
pub fn nonfinite(number: &Number) -> Option<f64> {
    match number.as_str() {
        NAN => Some(f64::NAN),
        INFINITY => Some(f64::INFINITY),
        NEG_INFINITY => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

pub(crate) fn normalize(value: &mut Value) {
    match value {
        Value::Number(number) if number.as_str().contains(['.', 'e', 'E']) => {
            if let Ok(value) = number.as_str().parse::<f64>()
                && !value.is_finite()
            {
                *number = float(value);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize),
        Value::Object(items) => items.values_mut().for_each(normalize),
        _ => {}
    }
}

pub(crate) fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    let first = needle[0];
    let Some(limit) = haystack.len().checked_sub(needle.len()) else {
        return false;
    };
    let mut pos = 0;
    while pos <= limit {
        let Some(offset) =
            haystack[pos..=limit].iter().position(|&b| b == first)
        else {
            return false;
        };
        let start = pos + offset;
        if &haystack[start..start + needle.len()] == needle {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn rewrite_nonfinite(bytes: &[u8]) -> Option<Vec<u8>> {
    // Non-finite rewrites can only trigger when NaN or Infinity appears verbatim.
    if !contains_bytes(bytes, b"NaN") && !contains_bytes(bytes, b"Infinity") {
        return None;
    }
    let mut encoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    let mut changed = false;
    while index < bytes.len() {
        let start = index;
        if bytes[index] == b'"' {
            index += 1;
            while index < bytes.len() {
                let byte = bytes[index];
                index += 1;
                if byte == b'\\' {
                    index = (index + 1).min(bytes.len());
                } else if byte == b'"' {
                    break;
                }
            }
            encoded.extend_from_slice(&bytes[start..index]);
        } else if b"{}[],: \r\n\t".contains(&bytes[index]) {
            encoded.push(bytes[index]);
            index += 1;
        } else {
            while index < bytes.len()
                && !b"{}[],: \r\n\t\"".contains(&bytes[index])
            {
                index += 1;
            }
            let token = &bytes[start..index];
            let replacement = match token {
                b"NaN" => Some(NAN),
                b"Infinity" => Some(INFINITY),
                b"-Infinity" => Some(NEG_INFINITY),
                _ => None,
            };
            if let Some(replacement) = replacement {
                changed = true;
                encoded.extend_from_slice(replacement.as_bytes());
            } else if let Ok(mut value) = serde_json::from_slice::<Value>(token)
            {
                normalize(&mut value);
                if let Value::Number(number) = value {
                    encoded.extend_from_slice(number.as_str().as_bytes());
                } else {
                    encoded.extend_from_slice(token);
                }
            } else {
                encoded.extend_from_slice(token);
            }
        }
    }
    changed.then_some(encoded)
}

pub fn from_slice(bytes: &[u8]) -> crate::Result<Value> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| diagnostic::invalid_utf8(bytes, error))?;
    let original = serde_json::from_str::<Value>(text);
    if let Ok(mut value) = original {
        normalize(&mut value);
        return Ok(value);
    }
    if let Some(encoded) = rewrite_nonfinite(bytes) {
        serde_json::from_slice(&encoded).map_err(|_| {
            diagnostic::syntax(text, &original.unwrap_err()).into()
        })
    } else {
        original.map_err(|error| diagnostic::syntax(text, &error).into())
    }
}

pub fn from_slice_opt(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    if let Ok(mut value) = serde_json::from_str::<Value>(text) {
        normalize(&mut value);
        return Some(value);
    }
    let encoded = rewrite_nonfinite(bytes)?;
    serde_json::from_slice(&encoded).ok()
}

pub fn from_str(text: &str) -> crate::Result<Value> {
    from_slice(text.as_bytes())
}

pub fn from_str_opt(text: &str) -> Option<Value> {
    from_slice_opt(text.as_bytes())
}

pub fn number_str(number: &Number) -> &str {
    match nonfinite(number) {
        Some(value) if value.is_nan() => "NaN",
        Some(value) if value.is_sign_negative() => "-Infinity",
        Some(_) => "Infinity",
        None => number.as_str(),
    }
}

pub fn number_text(number: &Number) -> String {
    number_str(number).to_owned()
}

#[derive(Default)]
pub struct Formatter(serde_json::ser::PrettyFormatter<'static>);

macro_rules! delegate {
    ($($name:ident($($argument:ident: $type:ty),*));* $(;)?) => {
        $(fn $name<W: ?Sized + Write>(
            &mut self,
            writer: &mut W,
            $($argument: $type),*
        ) -> io::Result<()> {
            self.0.$name(writer, $($argument),*)
        })*
    };
}

impl serde_json::ser::Formatter for Formatter {
    delegate! {
        begin_array(); end_array(); begin_array_value(first: bool); end_array_value();
        begin_object(); end_object(); begin_object_key(first: bool);
        begin_object_value(); end_object_value();
    }
    fn write_number_str<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        value: &str,
    ) -> io::Result<()> {
        let output = match value {
            NAN => "NaN",
            INFINITY => "Infinity",
            NEG_INFINITY => "-Infinity",
            _ => value,
        };
        writer.write_all(output.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_nesting_reports_error_without_overflow() {
        let error = from_str(&"[".repeat(100_000)).unwrap_err();

        assert!(error.to_string().starts_with("recursion limit exceeded"));
    }

    #[test]
    fn from_slice_opt_matches_from_slice_on_valid_nonfinite_and_invalid() {
        assert_eq!(from_str_opt(r#"{"a": 1}"#), from_str(r#"{"a": 1}"#).ok());
        assert_eq!(
            from_str_opt(r#"{"x": NaN, "y": -Infinity}"#),
            from_str(r#"{"x": NaN, "y": -Infinity}"#).ok()
        );
        assert_eq!(from_str_opt(r#"{"truncated": "#), None);
        assert_eq!(from_slice_opt(&[0xff, 0xfe]), None);
    }
}
