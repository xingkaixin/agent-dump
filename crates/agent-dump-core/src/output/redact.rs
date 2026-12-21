use regex::{Captures, Regex};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

struct Rule {
    id: &'static str,
    regex: Regex,
    kind: RuleKind,
}

#[derive(Clone, Copy)]
enum RuleKind {
    /// Replace the entire regex match with `[REDACTED:<id>]`.
    Full,
    /// Preserve capture group 1 (prefix) and optional group 3 (suffix),
    /// replacing capture group 2 with `[REDACTED:<id>]`.
    Group2,
    /// Like `Group2`, but only redact when group 2 passes entropy and
    /// false-positive checks.
    Group2Entropy,
}

fn placeholder(id: &str) -> String {
    format!("[REDACTED:{id}]")
}

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            Rule {
                id: "pem-private-key",
                regex: Regex::new(
                    r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY-----[\s\S]*?-----END (?:RSA |EC |DSA |OPENSSH |PGP |ENCRYPTED )?PRIVATE KEY-----",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "anthropic-api-key",
                regex: Regex::new(
                    r"\bsk-ant-(?:api\d{2}|admin\d{2})-[A-Za-z0-9_\-]{20,200}\b",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "openai-api-key",
                regex: Regex::new(
                    r"\bsk-(?:proj|svcacct|admin)-[A-Za-z0-9_\-]{20,200}\b|\bsk-[A-Za-z0-9]{20,}T3BlbkFJ[A-Za-z0-9]{20,}\b|\bsk-[A-Za-z0-9]{40,}\b",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "aws-access-key",
                regex: Regex::new(
                    r"\b(?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}\b",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "aws-secret-key",
                regex: Regex::new(
                    r#"(?i)(\b(?:aws_secret_access_key|aws_secret_key|secret_access_key)\s*[:=]\s*["']?)([A-Za-z0-9/+=]{40})(["']?)"#,
                )
                .unwrap(),
                kind: RuleKind::Group2,
            },
            Rule {
                id: "github-token",
                regex: Regex::new(
                    r"\b(?:(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{36,255}|github_pat_[A-Za-z0-9_]{22,255})\b",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "slack-token",
                regex: Regex::new(
                    r"\bxox(?:b|p|a|r|s|e)-[0-9A-Za-z\-]{10,255}\b",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "google-api-key",
                regex: Regex::new(r"\bAIza[0-9A-Za-z_\-]{35}\b").unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "stripe-key",
                regex: Regex::new(
                    r"\b(?:(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,99}|whsec_[A-Za-z0-9]{24,99})\b",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "database-url",
                regex: Regex::new(
                    r#"(?i)\b((?:postgres(?:ql)?|mysql|mariadb|mongodb(?:\+srv)?|redis|rediss|amqp|amqps|mssql|sqlserver)://[^:\s/@"'`<>]+:)([^@\s"'`<>]+)(@)"#,
                )
                .unwrap(),
                kind: RuleKind::Group2,
            },
            Rule {
                id: "bearer-token",
                regex: Regex::new(
                    r"(?i)(\bBearer\s+)([A-Za-z0-9._~+/=-]{16,})",
                )
                .unwrap(),
                kind: RuleKind::Group2,
            },
            Rule {
                id: "authorization-header",
                regex: Regex::new(
                    r"(?i)(\bAuthorization\s*:\s*Basic\s+)([A-Za-z0-9+/=]{12,})",
                )
                .unwrap(),
                kind: RuleKind::Group2,
            },
            Rule {
                id: "jwt",
                regex: Regex::new(
                    r"\beyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}\b",
                )
                .unwrap(),
                kind: RuleKind::Full,
            },
            Rule {
                id: "generic-secret",
                regex: Regex::new(
                    r#"(?i)\b((?:api[_-]?key|api[_-]?secret|access[_-]?token|auth[_-]?token|secret[_-]?key|client[_-]?secret|private[_-]?key|refresh[_-]?token|session[_-]?token|signing[_-]?key|encryption[_-]?key|password|passwd|pwd|secret|token)\s*[:=]\s*["']?)([A-Za-z0-9/+=._\-]{16,128})(["']?)"#,
                )
                .unwrap(),
                kind: RuleKind::Group2Entropy,
            },
        ]
    })
}

/// Computes the Shannon entropy (in bits per character) of `input`.
pub fn shannon_entropy(input: &str) -> f64 {
    let mut counts: HashMap<char, u32> = HashMap::new();
    let mut total: u32 = 0;
    for ch in input.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        total = total.saturating_add(1);
    }
    if total == 0 {
        return 0.0;
    }
    let total_f = f64::from(total);
    let mut entropy = 0.0;
    for count in counts.values() {
        let p = f64::from(*count) / total_f;
        entropy -= p * p.log2();
    }
    entropy
}

fn is_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_git_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_placeholder_value(s: &str) -> bool {
    const PLACEHOLDERS: &[&str] = &[
        "example",
        "placeholder",
        "changeme",
        "your_",
        "your-",
        "replace_",
        "replace-",
        "dummy",
        "sample",
        "redacted",
    ];
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with('/')
        || lower.starts_with("./")
        || lower.starts_with("../")
    {
        return true;
    }
    PLACEHOLDERS.iter().any(|word| lower.contains(word))
}

fn looks_like_generic_secret(value: &str) -> bool {
    if value.len() < 16
        || is_uuid(value)
        || is_git_sha(value)
        || is_placeholder_value(value)
    {
        return false;
    }
    let has_lower = value.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = value.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = value.bytes().any(|b| b.is_ascii_digit());
    let classes =
        u8::from(has_lower) + u8::from(has_upper) + u8::from(has_digit);
    if classes < 2 {
        return false;
    }
    let threshold = if value.len() >= 20 { 3.5 } else { 3.8 };
    shannon_entropy(value) >= threshold
}

/// Scans `text` for known secret patterns and replaces each match with
/// `[REDACTED:<rule-id>]`, returning the redacted text and the number of
/// replacements performed.
pub fn redact_text(text: &str) -> (String, usize) {
    let mut current = Cow::Borrowed(text);
    let mut total_count = 0usize;

    for rule in rules() {
        let mut rule_count = 0usize;
        let replaced = match rule.kind {
            RuleKind::Full => {
                let tag = placeholder(rule.id);
                rule.regex.replace_all(&current, |_caps: &Captures<'_>| {
                    rule_count += 1;
                    tag.as_str()
                })
            }
            RuleKind::Group2 => {
                let tag = placeholder(rule.id);
                rule.regex.replace_all(&current, |caps: &Captures<'_>| {
                    let prefix = caps.get(1).map_or("", |m| m.as_str());
                    let suffix = caps.get(3).map_or("", |m| m.as_str());
                    rule_count += 1;
                    format!("{prefix}{tag}{suffix}")
                })
            }
            RuleKind::Group2Entropy => {
                let tag = placeholder(rule.id);
                rule.regex.replace_all(&current, |caps: &Captures<'_>| {
                    let secret = caps.get(2).map_or("", |m| m.as_str());
                    if !looks_like_generic_secret(secret) {
                        return caps
                            .get(0)
                            .map_or("", |m| m.as_str())
                            .to_owned();
                    }
                    let prefix = caps.get(1).map_or("", |m| m.as_str());
                    let suffix = caps.get(3).map_or("", |m| m.as_str());
                    rule_count += 1;
                    format!("{prefix}{tag}{suffix}")
                })
            }
        };
        if rule_count > 0 {
            total_count += rule_count;
            current = Cow::Owned(replaced.into_owned());
        }
    }

    (current.into_owned(), total_count)
}

/// Recursively redacts all JSON string values in place, preserving valid JSON
/// structure, key order, and escape sequences. Returns the number of redacted
/// secrets.
pub fn redact_json_value(value: &mut serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(text) => {
            let (redacted, count) = redact_text(text);
            if count > 0 {
                *text = redacted;
            }
            count
        }
        serde_json::Value::Array(items) => {
            items.iter_mut().map(redact_json_value).sum()
        }
        serde_json::Value::Object(map) => {
            map.values_mut().map(redact_json_value).sum()
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_) => 0,
    }
}

/// Redacts a single JSONL line while preserving valid JSON syntax when the
/// line parses as JSON, falling back to plain-text redaction for non-JSON or
/// corrupt lines.
pub fn redact_jsonl_line(line: &str) -> (String, usize) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return (line.to_owned(), 0);
    }
    if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let count = redact_json_value(&mut parsed);
        if count == 0 {
            return (line.to_owned(), 0);
        }
        if let Ok(serialized) = serde_json::to_string(&parsed) {
            return (serialized, count);
        }
    }
    redact_text(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_aws_access_and_secret_keys() {
        let access = format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE");
        let secret =
            format!("{}{}", "wJalrXUtnFEMI/K7MDENG/", "bPxRfiCYEXAMPLEKEY");
        let input = format!(
            "export AWS_ACCESS_KEY_ID={access}\n\
             export AWS_SECRET_ACCESS_KEY={secret}"
        );
        let (out, count) = redact_text(&input);
        assert_eq!(count, 2);
        assert!(out.contains("AWS_ACCESS_KEY_ID=[REDACTED:aws-access-key]"));
        assert!(
            out.contains("AWS_SECRET_ACCESS_KEY=[REDACTED:aws-secret-key]")
        );
    }

    #[test]
    fn redacts_github_tokens() {
        let classic = format!(
            "token {}_{}",
            "ghp", "1234567890abcdef1234567890abcdef1234"
        );
        let (out, count) = redact_text(&classic);
        assert_eq!(count, 1);
        assert_eq!(out, "token [REDACTED:github-token]");

        let fine = format!(
            "{}_{}",
            "github_pat", "11AAAAAA0123456789_abcdefghijklmnopqrstuvwxyz"
        );
        let (out, count) = redact_text(&fine);
        assert_eq!(count, 1);
        assert_eq!(out, "[REDACTED:github-token]");
    }

    #[test]
    fn redacts_openai_and_anthropic_keys_distinctly() {
        let anthropic = format!(
            "{}-{}",
            "sk-ant-api03", "abcdefghijklmnopqrstuvwxyz0123456789ABCDEF"
        );
        let openai = format!(
            "{}-{}",
            "sk-proj", "abcdefghijklmnopqrstuvwxyz0123456789ABCDEF"
        );
        let input = format!("a={anthropic} o={openai}");
        let (out, count) = redact_text(&input);
        assert_eq!(count, 2);
        assert_eq!(
            out,
            "a=[REDACTED:anthropic-api-key] o=[REDACTED:openai-api-key]"
        );
    }

    #[test]
    fn redacts_slack_google_stripe_jwt_auth_and_db_urls() {
        let slack = format!(
            "{}-{}-{}",
            "xoxb", "123456789012-123456789012", "AbCdEfGhIjKlMnOpQrStUvWx"
        );
        let google =
            format!("{}{}", "AIza", "SyD-1234567890abcdef1234567890abcde");
        let stripe = format!("{}_{}", "sk_live", "51AbCdEfGhIjKlMnOpQrStUvWx");
        let jwt = format!(
            "{}.{}.{}",
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            "eyJzdWIiOiIxMjM0NTY3ODkwIn0",
            "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
        );
        let bearer = "Authorization: Bearer tok_9f8e7d6c5b4a3210fedcba";
        let basic = "Authorization: Basic dXNlcjpzZWNyZXRwYXNz";
        let db = "postgres://admin:S3cr3tPass99@db.internal:5432/prod";

        let (out, count) = redact_text(&format!(
            "{slack}\n{google}\n{stripe}\n{jwt}\n{bearer}\n{basic}\n{db}"
        ));
        assert_eq!(count, 7);
        assert!(out.contains("[REDACTED:slack-token]"));
        assert!(out.contains("[REDACTED:google-api-key]"));
        assert!(out.contains("[REDACTED:stripe-key]"));
        assert!(out.contains("[REDACTED:jwt]"));
        assert!(out.contains("Authorization: Bearer [REDACTED:bearer-token]"));
        assert!(
            out.contains(
                "Authorization: Basic [REDACTED:authorization-header]"
            )
        );
        assert!(out.contains(
            "postgres://admin:[REDACTED:database-url]@db.internal:5432/prod"
        ));
    }

    #[test]
    fn redacts_multiline_pem_private_key() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\n\
                   MIIEpAIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AHB7M\n\
                   -----END RSA PRIVATE KEY-----";
        let (out, count) = redact_text(pem);
        assert_eq!(count, 1);
        assert_eq!(out, "[REDACTED:pem-private-key]");
    }

    #[test]
    fn redacts_high_entropy_generic_secret_in_assignment_context() {
        let input = "api_key=\"k9X2mP7qR4vW8zB3nL6cT1yF5hJ0dG\"";
        let (out, count) = redact_text(input);
        assert_eq!(count, 1);
        assert_eq!(out, "api_key=\"[REDACTED:generic-secret]\"");
    }

    #[test]
    fn avoids_false_positives_on_shas_uuids_and_code() {
        let snippets = [
            "commit 4a1b2c3d4e5f67890123456789abcdef01234567",
            "id = \"550e8400-e29b-41d4-a716-446655440000\"",
            "token = \"550e8400-e29b-41d4-a716-446655440000\"",
            "token = \"4a1b2c3d4e5f67890123456789abcdef01234567\"",
            "fn main() { let count = 42; println!(\"hello {}\", count); }",
            "{\"schema_version\": 1, \"kind\": \"context\", \"status\": \"ok\"}",
            "secret = \"your_example_placeholder_value\"",
            "password = \"my_default_password_field\"",
        ];
        for snippet in snippets {
            let (out, count) = redact_text(snippet);
            assert_eq!(count, 0, "unexpected redaction in: {snippet} -> {out}");
            assert_eq!(out, snippet);
        }
    }

    #[test]
    fn redacts_json_and_jsonl_preserving_valid_syntax() {
        let mut doc = serde_json::json!({
            "message": "key \"sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCDEF\"",
            "pem": "-----BEGIN PRIVATE KEY-----\nLINE1\nLINE2\n-----END PRIVATE KEY-----",
            "count": 3
        });
        let count = redact_json_value(&mut doc);
        assert_eq!(count, 2);
        let serialized = serde_json::to_string(&doc).unwrap();
        let reparsed: serde_json::Value =
            serde_json::from_str(&serialized).unwrap();
        assert_eq!(reparsed["message"], "key \"[REDACTED:openai-api-key]\"");
        assert_eq!(reparsed["pem"], "[REDACTED:pem-private-key]");
        assert_eq!(reparsed["count"], 3);

        let raw_line = r#"{"text":"Authorization: Bearer tok_9f8e7d6c5b4a3210fedcba","pem":"-----BEGIN EC PRIVATE KEY-----\nABC\n-----END EC PRIVATE KEY-----"}"#;
        let (redacted_line, line_count) = redact_jsonl_line(raw_line);
        assert_eq!(line_count, 2);
        let reparsed_line: serde_json::Value =
            serde_json::from_str(&redacted_line).unwrap();
        assert_eq!(
            reparsed_line["text"],
            "Authorization: Bearer [REDACTED:bearer-token]"
        );
        assert_eq!(reparsed_line["pem"], "[REDACTED:pem-private-key]");
    }

    #[test]
    fn shannon_entropy_behaves_as_expected() {
        assert!(shannon_entropy("") < 0.001);
        assert!(shannon_entropy("aaaaaaaaaa") < 0.001);
        assert!(shannon_entropy("a1B2c3D4e5F6g7H8i9J0k1L2") > 4.0);
    }
}
