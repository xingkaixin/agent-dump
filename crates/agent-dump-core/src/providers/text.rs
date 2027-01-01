use crate::session::{Message, Part};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let mut patterns = Vec::new();
    for tag in [
        "command-message",
        "command-name",
        "local-command-caveat",
        "local-command-stdout",
        "system-reminder",
    ] {
        // ASCII word boundaries keep `<system-reminder中文>` a tag, as in
        // CodeSesh.
        for (pattern, replacement) in [
            (
                format!(
                    r"(?is)(^|\r?\n)[ \t]*<{tag}(?-u:\b)[^>]*>.*?</{tag}>[ \t]*(?:\r?\n|$)"
                ),
                "$1",
            ),
            (format!(r"(?is)<{tag}(?-u:\b)[^>]*>.*?</{tag}>"), ""),
            (format!(r"(?is)\n*<{tag}(?-u:\b)[^>]*>.*$"), ""),
        ] {
            patterns.push((Regex::new(&pattern).unwrap(), replacement));
        }
    }
    patterns.push((
        Regex::new(concat!(
            r"(?i)</?(?:command-message|command-name|local-command-caveat|",
            r"local-command-stdout|system-reminder|command-args)(?-u:\b)[^>]*>",
        ))
        .unwrap(),
        "",
    ));
    patterns
});

// Every pattern needs one of these openers, so most text skips all of them.
static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)</?(?:command-message|command-name|local-command-caveat|",
        r"local-command-stdout|system-reminder|command-args)",
    ))
    .unwrap()
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum T3TagKind {
    Instructions,
    RuntimeInfo,
    UserRequest,
}

static T3_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)<(/?)(t3_code_instructions|runtime_info|user_request)(?-u:\b)[^>]*>",
    )
    .unwrap()
});

static T3_TITLE_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^<(?:t3_code_instructions|runtime_info)(?-u:\b)[^>]*>")
        .unwrap()
});

fn code_spans(value: &str) -> Vec<(usize, usize)> {
    if !value.contains('`') && !value.contains('~') {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut offset = 0;

    for segment in value.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start_matches([' ', '\t']);
        let bytes = trimmed.as_bytes();
        let fence_marker = bytes
            .first()
            .copied()
            .filter(|&b| b == b'`' || b == b'~')
            .map(|ch| {
                let len = bytes.iter().take_while(|&&b| b == ch).count();
                (ch, len, &trimmed[len..])
            })
            .filter(|&(_, len, _)| len >= 3);

        if let Some((open_ch, open_len, start)) = fence {
            if let Some((ch, len, rest)) = fence_marker
                && ch == open_ch
                && len >= open_len
                && rest.trim().is_empty()
            {
                spans.push((start, offset + segment.len()));
                fence = None;
            }
            offset += segment.len();
            continue;
        }

        if let Some((ch, len, rest)) = fence_marker
            && (ch != b'`' || !rest.contains('`'))
        {
            fence = Some((ch, len, offset));
            offset += segment.len();
            continue;
        }

        let line_bytes = line.as_bytes();
        let mut i = 0;
        while i < line_bytes.len() {
            if line_bytes[i] != b'`' {
                i += 1;
                continue;
            }
            let tick_len =
                line_bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + tick_len;
            let mut closed = None;
            while j < line_bytes.len() {
                if line_bytes[j] == b'`' {
                    let close_len = line_bytes[j..]
                        .iter()
                        .take_while(|&&b| b == b'`')
                        .count();
                    if close_len == tick_len {
                        closed = Some(j + close_len);
                        break;
                    }
                    j += close_len;
                } else {
                    j += 1;
                }
            }
            if let Some(end) = closed {
                spans.push((offset + i, offset + end));
                i = end;
            } else {
                i += tick_len;
            }
        }
        offset += segment.len();
    }

    spans
}

fn in_code_span(spans: &[(usize, usize)], pos: usize) -> bool {
    spans.iter().any(|&(start, end)| pos >= start && pos < end)
}

fn is_t3_wrapper_start(
    value: &str,
    cursor: usize,
    start: usize,
    stripped_before: bool,
) -> bool {
    if stripped_before
        && value[cursor..start]
            .bytes()
            .all(|byte| byte.is_ascii_whitespace())
    {
        return true;
    }
    let before = &value[..start];
    let line_start = before.rfind('\n').map_or(0, |pos| pos + 1);
    before[line_start..]
        .bytes()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\r'))
}

fn strip_t3_wrappers_opt(value: &str) -> Option<String> {
    if !value.contains('<') {
        return None;
    }
    let ignored = code_spans(value);
    let tags: Vec<(usize, usize, bool, T3TagKind)> = T3_TAG
        .captures_iter(value)
        .filter_map(|caps| {
            let full = caps.get(0).unwrap();
            if in_code_span(&ignored, full.start()) {
                return None;
            }
            let is_close = !caps.get(1).unwrap().as_str().is_empty();
            let kind = match caps
                .get(2)
                .unwrap()
                .as_str()
                .to_ascii_lowercase()
                .as_str()
            {
                "t3_code_instructions" => T3TagKind::Instructions,
                "runtime_info" => T3TagKind::RuntimeInfo,
                _ => T3TagKind::UserRequest,
            };
            Some((full.start(), full.end(), is_close, kind))
        })
        .collect();
    if tags.is_empty() {
        return None;
    }

    let mut output = String::with_capacity(value.len());
    let mut cursor = 0;
    let mut changed = false;
    let mut index = 0;

    while index < tags.len() {
        let (start, end, is_close, kind) = tags[index];
        if is_close {
            index += 1;
            continue;
        }
        match kind {
            T3TagKind::Instructions | T3TagKind::RuntimeInfo => {
                // Prefer an inner same-kind open tag so an earlier literal
                // mention stays intact when followed by a real wrapper.
                let mut close_index = None;
                for (offset, &(_, _, close, k)) in
                    tags[index + 1..].iter().enumerate()
                {
                    if k != kind {
                        continue;
                    }
                    if close {
                        close_index = Some(index + 1 + offset);
                    }
                    break;
                }
                let Some(close_index) = close_index else {
                    index += 1;
                    continue;
                };
                let close_end = tags[close_index].1;
                let before = &value[cursor..start];
                let line_indent =
                    before.len() - before.trim_end_matches([' ', '\t']).len();
                let prefix_end = start - line_indent;
                let at_line_start = prefix_end == 0
                    || value.as_bytes()[prefix_end - 1] == b'\n';
                let after = &value[close_end..];
                let trailing_ws =
                    after.len() - after.trim_start_matches([' ', '\t']).len();
                let rest = &after[trailing_ws..];
                let (at_line_end, eol_len) = if rest.starts_with("\r\n") {
                    (true, 2)
                } else if rest.starts_with('\n') {
                    (true, 1)
                } else if rest.is_empty() {
                    (true, 0)
                } else {
                    (false, 0)
                };
                if at_line_start && at_line_end {
                    output.push_str(&before[..before.len() - line_indent]);
                    cursor = close_end + trailing_ws + eol_len;
                    if output.ends_with("\n\n") || output.ends_with("\r\n\r\n")
                    {
                        if value[cursor..].starts_with("\r\n") {
                            cursor += 2;
                        } else if value[cursor..].starts_with('\n') {
                            cursor += 1;
                        }
                    }
                } else {
                    output.push_str(before);
                    cursor = close_end;
                }
                changed = true;
                index = close_index + 1;
            }
            T3TagKind::UserRequest => {
                if !is_t3_wrapper_start(value, cursor, start, changed) {
                    index += 1;
                    continue;
                }
                // Track nesting so literal <user_request> mentions inside a
                // wrapped prompt stay intact.
                let mut depth = 1usize;
                let mut matched = None;
                let mut fallback = None;
                let mut saw_inner_wrapper_open = false;
                for (offset, &(inner_start, _, close, k)) in
                    tags[index + 1..].iter().enumerate()
                {
                    if k != T3TagKind::UserRequest {
                        continue;
                    }
                    if close {
                        depth -= 1;
                        if depth == 0 {
                            matched = Some(index + 1 + offset);
                            break;
                        }
                        fallback = Some(index + 1 + offset);
                    } else {
                        if is_t3_wrapper_start(
                            value,
                            cursor,
                            inner_start,
                            false,
                        ) {
                            saw_inner_wrapper_open = true;
                        }
                        depth += 1;
                    }
                }
                let close_index = matched.or_else(|| {
                    (!saw_inner_wrapper_open).then_some(fallback).flatten()
                });
                let Some(close_index) = close_index else {
                    index += 1;
                    continue;
                };
                let (close_start, close_end, _, _) = tags[close_index];
                output.push_str(&value[cursor..start]);
                output.push_str(
                    value[end..close_start].trim_matches(['\r', '\n']),
                );
                cursor = close_end;
                changed = true;
                index = close_index + 1;
            }
        }
    }

    if !changed {
        return None;
    }
    output.push_str(&value[cursor..]);
    Some(output.trim().to_owned())
}

pub fn strip_t3_wrappers(value: &str) -> String {
    strip_t3_wrappers_opt(value).unwrap_or_else(|| value.to_owned())
}

pub fn strip_t3_title(value: &str) -> Option<String> {
    let cleaned = strip_t3_wrappers(value);
    let trimmed = cleaned.trim();
    (!trimmed.is_empty() && !T3_TITLE_PREFIX.is_match(trimmed))
        .then_some(cleaned)
}

pub fn clean_user(value: &str) -> String {
    if let Some(stripped) = strip_t3_wrappers_opt(value) {
        clean(&stripped)
    } else {
        clean(value)
    }
}

pub fn clean_user_in_place(value: &mut String) {
    if let Some(stripped) = strip_t3_wrappers_opt(value) {
        *value = stripped;
    }
    clean_in_place(value);
}

fn has_trailing_line_space(value: &str) -> bool {
    let bytes = value.as_bytes();
    let len = bytes.len();
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(b, b' ' | b'\t')
            && (i + 1 == len || matches!(bytes[i + 1], b'\n' | b'\r'))
        {
            return true;
        }
    }
    false
}

fn trim_lines_into(source: &str, output: &mut String) {
    for (index, line) in source.split('\n').enumerate() {
        if index > 0 {
            output.push('\n');
        }
        match line.strip_suffix('\r') {
            Some(line) => {
                output.push_str(line.trim_end_matches([' ', '\t']));
                output.push('\r');
            }
            None => output.push_str(line.trim_end_matches([' ', '\t'])),
        }
    }
}

fn strip_tags(value: &str) -> Option<String> {
    if !value.contains('<') || !TAG.is_match(value) {
        return None;
    }
    let mut stripped = value.to_owned();
    for (pattern, replacement) in PATTERNS.iter() {
        if let std::borrow::Cow::Owned(updated) =
            pattern.replace_all(&stripped, *replacement)
        {
            stripped = updated;
        }
    }
    Some(stripped)
}

pub fn clean(value: &str) -> String {
    let stripped = strip_tags(value);
    let source = stripped.as_deref().unwrap_or(value);
    if !has_trailing_line_space(source) {
        if source.trim().is_empty() {
            return String::new();
        }
        let len = source.trim_end_matches(['\r', '\n']).len();
        return if let Some(mut owned) = stripped {
            owned.truncate(len);
            owned
        } else {
            source[..len].to_owned()
        };
    }
    let mut output = String::with_capacity(source.len());
    trim_lines_into(source, &mut output);
    if output.trim().is_empty() {
        return String::new();
    }
    output.truncate(output.trim_end_matches(['\r', '\n']).len());
    output
}

pub fn clean_in_place(value: &mut String) {
    if let Some(stripped) = strip_tags(value) {
        *value = stripped;
    }
    if !has_trailing_line_space(value) {
        if value.trim().is_empty() {
            value.clear();
        } else {
            let len = value.trim_end_matches(['\r', '\n']).len();
            value.truncate(len);
        }
        return;
    }
    let mut output = String::with_capacity(value.len());
    trim_lines_into(value, &mut output);
    if output.trim().is_empty() {
        value.clear();
        return;
    }
    output.truncate(output.trim_end_matches(['\r', '\n']).len());
    *value = output;
}

pub fn clean_messages(messages: &mut Vec<Message>) {
    let _ = clean_messages_retained(messages);
}

pub fn clean_messages_retained(messages: &mut Vec<Message>) -> Vec<bool> {
    let mut retained = Vec::with_capacity(messages.len());
    messages.retain_mut(|message| {
        let had_parts = !message.parts.is_empty();
        let strip_t3 = message.role == "user";
        message.parts.retain_mut(|part| clean_part(part, strip_t3));
        let keep =
            !had_parts || !message.parts.is_empty() || has_usage(message);
        retained.push(keep);
        keep
    });
    retained
}

fn clean_part(part: &mut Part, strip_t3: bool) -> bool {
    match part {
        Part::Text(text) => {
            if strip_t3 {
                clean_user_in_place(&mut text.text);
            } else {
                clean_in_place(&mut text.text);
            }
            !text.text.is_empty()
        }
        Part::Reasoning(text) => {
            clean_in_place(&mut text.text);
            !text.text.is_empty()
        }
        Part::Plan(plan) => {
            clean_in_place(&mut plan.input);
            !plan.input.is_empty()
        }
        Part::Tool(tool) => {
            clean_in_place(&mut tool.title);
            for key in ["input", "output", "error", "metadata"] {
                if let Some(value) = tool.state.get_mut(key) {
                    clean_value(value);
                }
            }
            true
        }
        _ => true,
    }
}

fn clean_value(value: &mut Value) {
    match value {
        Value::String(text) => clean_in_place(text),
        Value::Array(values) => values.iter_mut().for_each(clean_value),
        Value::Object(values) => values.values_mut().for_each(clean_value),
        _ => {}
    }
}

fn has_usage(message: &Message) -> bool {
    fn positive(value: &Value) -> bool {
        match value {
            Value::Number(number) => number.as_f64().is_some_and(|n| n > 0.0),
            Value::Object(values) => values.values().any(positive),
            Value::Array(values) => values.iter().any(positive),
            _ => false,
        }
    }
    message.cost.as_f64().is_some_and(|cost| cost > 0.0)
        || message.tokens.values().any(positive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::TextPart;
    use serde_json::json;

    #[test]
    fn strip_t3_wrappers_removes_paired_wrappers_and_unwraps_user_request() {
        let wrapped = "<t3_code_instructions>\n## Mode\nDefault\n</t3_code_instructions>\n\n<user_request>\nInvestigate parser\n</user_request><runtime_info>Running in T3 Code</runtime_info>";
        assert_eq!(strip_t3_wrappers(wrapped), "Investigate parser");

        let upper = "<T3_CODE_INSTRUCTIONS>inst</T3_CODE_INSTRUCTIONS>\n<USER_REQUEST>\nHello\n</USER_REQUEST>\n<RUNTIME_INFO>meta</RUNTIME_INFO>";
        assert_eq!(strip_t3_wrappers(upper), "Hello");

        let middle = "Before\n\n<runtime_info>\nmeta\n</runtime_info>\n\nAfter";
        assert_eq!(strip_t3_wrappers(middle), "Before\n\nAfter");
    }

    #[test]
    fn strip_t3_wrappers_preserves_unclosed_tags_and_plain_prose() {
        let plain = "  keep leading spaces  \n";
        assert_eq!(strip_t3_wrappers(plain), plain);

        let unclosed = "Check <t3_code_instructions> and <runtime_info> and <user_request> parsing";
        assert_eq!(strip_t3_wrappers(unclosed), unclosed);

        let literal_before_wrapper =
            "Explain <runtime_info> syntax\n<runtime_info>meta</runtime_info>";
        assert_eq!(
            strip_t3_wrappers(literal_before_wrapper),
            "Explain <runtime_info> syntax"
        );

        let literal_instructions_before_wrapper = "Check <t3_code_instructions> tag\n<t3_code_instructions>inst</t3_code_instructions>";
        assert_eq!(
            strip_t3_wrappers(literal_instructions_before_wrapper),
            "Check <t3_code_instructions> tag"
        );

        let literal_user_request_before_wrapper =
            "Explain <user_request> syntax\n<user_request>Go</user_request>";
        assert_eq!(
            strip_t3_wrappers(literal_user_request_before_wrapper),
            "Explain <user_request> syntax\nGo"
        );

        let line_start_literal_user_request_before_wrapper =
            "<user_request> syntax\n<user_request>Go</user_request>";
        assert_eq!(
            strip_t3_wrappers(line_start_literal_user_request_before_wrapper),
            "<user_request> syntax\nGo"
        );

        let fenced_literal_inside_wrapper = "<user_request>\nExplain:\n```\n<user_request>\n```\n</user_request>";
        assert_eq!(
            strip_t3_wrappers(fenced_literal_inside_wrapper),
            "Explain:\n```\n<user_request>\n```"
        );

        let nested = "<t3_code_instructions>inst</t3_code_instructions>\n\n<user_request>\nStrip `<t3_code_instructions>a</t3_code_instructions>` and `<user_request>b</user_request>`\n</user_request><runtime_info>meta</runtime_info>";
        assert_eq!(
            strip_t3_wrappers(nested),
            "Strip `<t3_code_instructions>a</t3_code_instructions>` and `<user_request>b</user_request>`"
        );
    }

    #[test]
    fn strip_t3_title_rejects_truncated_wrapper_prefix_but_keeps_mentions() {
        assert_eq!(
            strip_t3_title(
                "<t3_code_instructions> ## T3 Code interaction mode: Default"
            ),
            None
        );
        assert_eq!(strip_t3_title("<runtime_info>In case you're asked"), None);
        assert_eq!(
            strip_t3_title("Fix <t3_code_instructions> tag stripping")
                .as_deref(),
            Some("Fix <t3_code_instructions> tag stripping")
        );
    }

    #[test]
    fn clean_messages_strips_t3_wrappers_only_from_user_text_parts() {
        let t3_sample = "<t3_code_instructions>inst</t3_code_instructions>\n<user_request>\nPrompt\n</user_request><runtime_info>meta</runtime_info>";
        let mut messages = vec![
            Message::new(
                "u1".into(),
                "user",
                1,
                vec![Part::text(t3_sample.into(), 1)],
            ),
            Message::new(
                "u-empty".into(),
                "user",
                2,
                vec![Part::text(
                    "<t3_code_instructions>only inst</t3_code_instructions>"
                        .into(),
                    2,
                )],
            ),
            Message::new(
                "a1".into(),
                "assistant",
                3,
                vec![
                    Part::Reasoning(TextPart {
                        text: t3_sample.into(),
                        time_created: 3,
                    }),
                    Part::text(t3_sample.into(), 3),
                    Part::tool(
                        "read",
                        "c1",
                        json!({
                            "status": "completed",
                            "input": {"text": t3_sample},
                            "output": t3_sample,
                        }),
                        3,
                    ),
                ],
            ),
        ];

        clean_messages(&mut messages);

        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].id, "u1");
        assert_eq!(messages[0].parts.len(), 1);
        assert_eq!(messages[0].parts[0].content(), Some("Prompt"));
        assert_eq!(messages[1].id, "a1");
        assert_eq!(messages[1].parts[0].content(), Some(t3_sample));
        assert_eq!(messages[1].parts[1].content(), Some(t3_sample));
        let Part::Tool(tool) = &messages[1].parts[2] else {
            panic!("expected tool part");
        };
        assert_eq!(tool.state["input"]["text"], t3_sample);
        assert_eq!(tool.state["output"], t3_sample);
    }
}
