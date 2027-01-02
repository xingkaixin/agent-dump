use crate::session::{Part, Session, SessionData};
use std::fmt::Write;

pub(crate) const fn unsafe_char(c: char) -> bool {
    matches!(
        c,
        '\u{0}'..='\u{8}'
            | '\u{b}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
    )
}

pub(crate) fn unsafe_byte_len(bytes: &[u8], i: usize) -> usize {
    let b = bytes[i];
    if b < 0x80 {
        usize::from(!((b >= 0x20 && b != 0x7f) || b == b'\t' || b == b'\n'))
    } else if i + 1 < bytes.len()
        && ((b == 0xC2 && (0x80..=0x9F).contains(&bytes[i + 1]))
            || (b == 0xD8 && bytes[i + 1] == 0x9C))
    {
        2
    } else if b == 0xE2
        && i + 2 < bytes.len()
        && ((bytes[i + 1] == 0x80
            && (bytes[i + 2] == 0x8E
                || bytes[i + 2] == 0x8F
                || (0xAA..=0xAE).contains(&bytes[i + 2])))
            || (bytes[i + 1] == 0x81 && (0xA6..=0xA9).contains(&bytes[i + 2])))
    {
        3
    } else {
        0
    }
}

#[inline]
const fn zero_lanes(v: u64) -> u64 {
    const LO7: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    const HI: u64 = 0x8080_8080_8080_8080;
    !(((v & LO7) + LO7) | v) & HI
}

#[inline]
pub(crate) fn chunk_has_unsafe(bytes: &[u8], base: usize, word: u64) -> bool {
    const TOP3: u64 = 0xE0E0_E0E0_E0E0_E0E0;
    const LF: u64 = 0x0A0A_0A0A_0A0A_0A0A;
    const TAB: u64 = 0x0909_0909_0909_0909;
    const DEL: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    const C2: u64 = 0xC2C2_C2C2_C2C2_C2C2;
    const D8: u64 = 0xD8D8_D8D8_D8D8_D8D8;
    const E2: u64 = 0xE2E2_E2E2_E2E2_E2E2;

    // UTF-8 continuation bytes (0x80..=0xBF) never equal any unsafe trigger
    // byte, so lane-exact 8-byte scans stay valid across arbitrary UTF-8.
    let ctrl = zero_lanes(word & TOP3)
        & !zero_lanes(word ^ LF)
        & !zero_lanes(word ^ TAB);
    if (ctrl | zero_lanes(word ^ DEL)) != 0 {
        return true;
    }
    let mut multi =
        zero_lanes(word ^ C2) | zero_lanes(word ^ D8) | zero_lanes(word ^ E2);
    while multi != 0 {
        let lane = (multi.trailing_zeros() / 8) as usize;
        if unsafe_byte_len(bytes, base + lane) != 0 {
            return true;
        }
        multi &= multi - 1;
    }
    false
}

pub(crate) fn has_unsafe_body_char(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 8 <= bytes.len() {
        let word = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        if chunk_has_unsafe(bytes, i, word) {
            return true;
        }
        i += 8;
    }
    while i < bytes.len() {
        if unsafe_byte_len(bytes, i) != 0 {
            return true;
        }
        i += 1;
    }
    false
}
pub fn safe_body(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    push_safe_body(&mut safe, text);
    safe
}

fn visit_safe_body<E>(
    text: &str,
    mut emit: impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    if !has_unsafe_body_char(text) {
        if !text.is_empty() {
            emit(text)?;
        }
        return Ok(());
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut start = 0;
    let mut i = 0;
    while i < len {
        let skip = unsafe_byte_len(bytes, i);
        if skip == 0 {
            i += 1;
            continue;
        }
        if start < i {
            emit(&text[start..i])?;
        }
        i += skip;
        start = i;
    }
    if start < len {
        emit(&text[start..])?;
    }
    Ok(())
}

pub fn push_safe_body(output: &mut String, text: &str) {
    let _ = visit_safe_body::<std::convert::Infallible>(text, |piece| {
        output.push_str(piece);
        Ok(())
    });
}

fn write_safe_body(
    output: &mut impl std::io::Write,
    text: &str,
) -> std::io::Result<()> {
    visit_safe_body(text, |piece| output.write_all(piece.as_bytes()))
}
pub fn safe_line_limit(text: &str, max_chars: usize) -> String {
    if max_chars == 0 || text.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len().min(max_chars.min(512) * 4));
    let mut count = 0usize;
    let mut pending_space = false;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let ch = if b < 0x80 {
            i += 1;
            if b <= 0x20 || b == 0x7f {
                if count > 0 {
                    pending_space = true;
                }
                continue;
            }
            char::from(b)
        } else {
            let Some(ch) = text[i..].chars().next() else {
                break;
            };
            i += ch.len_utf8();
            if unsafe_char(ch) || ch.is_whitespace() {
                if count > 0 {
                    pending_space = true;
                }
                continue;
            }
            ch
        };
        if pending_space {
            if count == max_chars {
                out.pop();
                out.push('…');
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count == max_chars {
            out.pop();
            out.push('…');
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

pub fn safe_line(text: &str) -> String {
    safe_line_limit(text, 500)
}

fn truncate(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().nth(limit).is_some() {
        format!(
            "{}...",
            text.chars().take(limit - 3).collect::<String>().trim_end()
        )
    } else {
        text.to_owned()
    }
}
pub fn head(
    uri: &str,
    session: &Session,
    display_name: &str,
    zh: bool,
) -> String {
    let unknown = if zh { "未知" } else { "unknown" };
    let fields = [
        ("URI", uri.to_owned()),
        ("Agent", display_name.into()),
        ("Title", session.title.clone()),
        (
            "Created",
            session.created_at.format_local("%Y-%m-%d %H:%M:%S %Z"),
        ),
        (
            "Updated",
            session.updated_at.format_local("%Y-%m-%d %H:%M:%S %Z"),
        ),
        ("CWD/Project", session.display_location()),
        ("Model", session.model.clone()),
        (
            "Message Count",
            session
                .message_count
                .map_or_else(|| unknown.into(), |n| n.to_string()),
        ),
        (
            "Subtargets",
            session
                .subtargets
                .iter()
                .filter(|text| !text.trim().is_empty())
                .take(5)
                .map(|text| truncate(text, 48))
                .collect::<Vec<_>>()
                .join(", "),
        ),
    ];
    let mut output = String::from("# Session Head\n\n");
    for (label, value) in fields {
        let value = if label == "Subtargets" {
            value
        } else {
            truncate(&value, 120)
        };
        let value = if value.is_empty() { "-" } else { &value };
        writeln!(output, "- {label}: {}", safe_line(value)).unwrap();
    }
    output
}

fn write_reader_message_raw(
    message: &crate::session::Message,
    expanded: bool,
    out: &mut Vec<u8>,
) {
    out.clear();
    let mut wrote_text = false;
    for part in &message.parts {
        if let Some(content) = part.content() {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                if wrote_text {
                    out.extend_from_slice(b"\n\n");
                }
                out.extend_from_slice(trimmed.as_bytes());
                wrote_text = true;
            }
        }
    }
    if message.extra.contains_key("content") {
        for text in crate::query::transcript::legacy_texts(message) {
            if wrote_text {
                out.extend_from_slice(b"\n\n");
            }
            out.extend_from_slice(text.as_bytes());
            wrote_text = true;
        }
    }
    for part in &message.parts {
        if let Part::Tool(tool) = part {
            out.extend_from_slice(b"\n\n[");
            out.extend_from_slice(tool.tool.as_bytes());
            if !expanded {
                out.extend_from_slice(" …".as_bytes());
            }
            out.push(b']');
            if expanded {
                out.push(b'\n');
                serde_json::to_writer_pretty(&mut *out, &tool.state).unwrap();
            }
        }
    }
}

pub fn reader_message_with_scratch<'a>(
    message: &crate::session::Message,
    expanded: bool,
    raw_buf: &'a mut Vec<u8>,
    safe_buf: &'a mut String,
) -> &'a str {
    write_reader_message_raw(message, expanded, raw_buf);
    let raw =
        std::str::from_utf8(raw_buf).expect("reader_message emits valid UTF-8");
    if !has_unsafe_body_char(raw) {
        return raw;
    }
    safe_buf.clear();
    push_safe_body(safe_buf, raw);
    safe_buf.as_str()
}

pub fn reader_message(
    message: &crate::session::Message,
    expanded: bool,
) -> String {
    let mut raw_buf = Vec::new();
    write_reader_message_raw(message, expanded, &mut raw_buf);
    let raw =
        String::from_utf8(raw_buf).expect("reader_message emits valid UTF-8");
    if !has_unsafe_body_char(&raw) {
        return raw;
    }
    safe_body(&raw)
}

pub fn context(
    uri: &str,
    data: &SessionData,
    range: std::ops::Range<usize>,
) -> String {
    let mut output =
        format!("# Session Context\n\n- URI: `{}`\n\n", safe_line(uri));
    context_messages(&mut output, data, range);
    output
}

pub fn context_entries(uri: &str, entries: &[(usize, &str, &str)]) -> String {
    let mut output =
        format!("# Session Context\n\n- URI: `{}`\n\n", safe_line(uri));
    for &(position, role, searchable) in entries {
        writeln!(output, "## {position}. {}\n", safe_line(role)).unwrap();
        writeln!(output, "{}\n", safe_body(searchable)).unwrap();
    }
    output
}

#[derive(serde::Serialize)]
struct ContextMessage<'a> {
    position: usize,
    message: &'a crate::session::Message,
}

struct ContextMessages<'a> {
    messages: &'a [crate::session::Message],
    start: usize,
}

impl serde::Serialize for ContextMessages<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.messages.len()))?;
        for (offset, message) in self.messages.iter().enumerate() {
            seq.serialize_element(&ContextMessage {
                position: self.start + offset + 1,
                message,
            })?;
        }
        seq.end()
    }
}

#[derive(serde::Serialize)]
struct ContextData<'a> {
    uri: &'a str,
    locator: &'a str,
    total_messages: usize,
    start: usize,
    end: usize,
    messages: ContextMessages<'a>,
}

#[derive(serde::Serialize)]
struct ContextDocument<'a> {
    schema_version: u8,
    kind: &'static str,
    status: &'static str,
    data: ContextData<'a>,
}

pub fn context_json_document<'a>(
    uri: &'a str,
    locator: &'a str,
    data: &'a SessionData,
    range: std::ops::Range<usize>,
    incomplete: bool,
) -> impl serde::Serialize + 'a {
    let start = range.start;
    let end = range.end;
    ContextDocument {
        schema_version: 1,
        kind: "context",
        status: if incomplete { "partial" } else { "ok" },
        data: ContextData {
            uri,
            locator,
            total_messages: data.messages.len(),
            start: start + 1,
            end,
            messages: ContextMessages {
                messages: &data.messages[range],
                start,
            },
        },
    }
}

pub fn context_json(
    uri: &str,
    locator: &str,
    data: &SessionData,
    range: std::ops::Range<usize>,
    incomplete: bool,
) -> serde_json::Value {
    let messages: Vec<_> = range
        .clone()
        .map(|index| {
            serde_json::json!({
                "position": index + 1, "message": data.messages[index]
            })
        })
        .collect();
    serde_json::json!({
        "schema_version": 1,
        "kind": "context",
        "status": if incomplete { "partial" } else { "ok" },
        "data": {
            "uri": uri,
            "locator": locator,
            "total_messages": data.messages.len(),
            "start": range.start + 1,
            "end": range.end,
            "messages": messages
        }
    })
}

pub fn excerpt(
    uri: &str,
    locator: &str,
    data: &SessionData,
    range: std::ops::Range<usize>,
    incomplete: bool,
) -> String {
    let mut output = format!(
        "# Session Context\n\n- URI: `{}`\n- Locator: `{}`\n- Messages: {}–{} \
         of {}\n- Status: {}\n\n",
        safe_line(uri),
        safe_line(locator),
        range.start + 1,
        range.end,
        data.messages.len(),
        if incomplete { "partial" } else { "ok" }
    );
    context_messages(&mut output, data, range);
    output
}

fn context_messages(
    output: &mut String,
    data: &SessionData,
    range: std::ops::Range<usize>,
) {
    for index in range {
        let message = &data.messages[index];
        writeln!(output, "## {}. {}\n", index + 1, safe_line(&message.role))
            .unwrap();
        writeln!(
            output,
            "{}\n",
            safe_body(&crate::query::transcript::searchable_message(message))
        )
        .unwrap();
    }
}

pub fn read_page(page: &crate::query::read::Page) -> String {
    let mut output = format!(
        "# Session Read\n\n- URI: `{}`\n- Revision: {}\n\n",
        safe_line(&page.uri),
        page.revision
    );
    for message in &page.messages {
        writeln!(
            output,
            "## {}. {} [{}..{}/{}]\n",
            message.position,
            safe_line(&message.role),
            message.start,
            message.end,
            message.total_chars
        )
        .unwrap();
        writeln!(output, "{}\n", message.text).unwrap();
    }
    output
}

fn write_section(
    output: &mut impl std::io::Write,
    index: &mut usize,
    role: &str,
    texts: &[&str],
) -> std::io::Result<()> {
    if texts.is_empty() {
        return Ok(());
    }
    writeln!(output, "\n## {index}. {}", safe_line(role))?;
    for text in texts {
        if !text.is_empty() {
            output.write_all(b"\n")?;
            write_safe_body(output, text)?;
            output.write_all(b"\n")?;
        }
    }
    *index += 1;
    Ok(())
}

pub fn write_transcript(
    output: &mut impl std::io::Write,
    uri: &str,
    data: &SessionData,
) -> std::io::Result<()> {
    writeln!(output, "# Session Dump\n\n- URI: `{}`", safe_line(uri))?;
    let mut index = 1;
    for message in &data.messages {
        if message.role == "developer" {
            continue;
        }
        if message.role != "tool" {
            let texts: Vec<_> = message
                .parts
                .iter()
                .filter_map(Part::content)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect();
            if !texts.is_empty() {
                let mut role = message.role.clone();
                if let Some(first) = role.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                if message.role == "assistant"
                    && let Some(nickname) = &message.nickname
                {
                    role = format!("Assistant ({nickname})");
                }
                write_section(output, &mut index, &role, &texts)?;
            }
        }
        if !matches!(message.role.as_str(), "assistant" | "tool") {
            continue;
        }
        for part in &message.parts {
            let Part::Tool(tool) = part else {
                continue;
            };
            if tool.tool != "subagent" {
                continue;
            }
            let mut prompt = tool
                .state
                .get("prompt")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            if prompt.is_empty() {
                match tool
                    .state
                    .get("arguments")
                    .or_else(|| tool.state.get("input"))
                {
                    Some(arguments @ serde_json::Value::Object(_)) => {
                        prompt =
                            crate::compat::value::field(arguments, "message")
                                .trim()
                                .into();
                        if prompt.is_empty() {
                            prompt =
                                crate::compat::value::pretty_json(arguments);
                        }
                    }
                    Some(serde_json::Value::String(text)) => {
                        prompt = text.trim().into();
                    }
                    _ => (),
                }
            }
            if !prompt.is_empty() {
                let role = tool.nickname.as_ref().map_or_else(
                    || "Assistant".into(),
                    |name| format!("Assistant ({name})"),
                );
                write_section(output, &mut index, &role, &[&prompt])?;
            }
        }
    }
    Ok(())
}

pub fn transcript(uri: &str, data: &SessionData) -> String {
    let estimate: usize = data
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(Part::content)
        .map(str::len)
        .sum();
    let mut output = Vec::with_capacity(estimate + 256);
    write_transcript(&mut output, uri, data)
        .expect("writing to Vec<u8> cannot fail");
    String::from_utf8(output).expect("write_transcript emits valid UTF-8")
}
pub fn list(
    groups: &[crate::providers::contract::SessionGroup],
    query: Option<&str>,
    scope: crate::query::scanner::WindowScope,
    summary: bool,
    time_field: crate::query::TimeField,
    zh: bool,
) -> String {
    use crate::query::scanner::WindowScope;
    let mut output = list_banner();
    let header = match (scope, zh, query) {
        (WindowScope::Days(days), true, Some(names)) => {
            format!("📋 列出最近 {days} 天且匹配「{names}」的会话:")
        }
        (WindowScope::Days(days), false, Some(names)) => {
            format!(
                "📋 Listing sessions from last {days} days matching '{names}':"
            )
        }
        (WindowScope::Days(days), true, None) => {
            format!("📋 列出最近 {days} 天的会话:")
        }
        (WindowScope::Days(days), false, None) => {
            format!("📋 Listing sessions from last {days} days:")
        }
        (WindowScope::Range(since, until), true, Some(names)) => {
            format!("📋 列出 {since} ~ {until} 期间且匹配「{names}」的会话:")
        }
        (WindowScope::Range(since, until), false, Some(names)) => {
            format!(
                "📋 Listing sessions from {since} ~ {until} matching '{names}':"
            )
        }
        (WindowScope::Range(since, until), true, None) => {
            format!("📋 列出 {since} ~ {until} 期间的会话:")
        }
        (WindowScope::Range(since, until), false, None) => {
            format!("📋 Listing sessions from {since} ~ {until}:")
        }
    };
    writeln!(output, "{header}\n\n{}", "-".repeat(60)).unwrap();
    for group in groups {
        append_list_group(
            &mut output,
            &group.sessions,
            group.provider,
            scope,
            summary,
            time_field,
            zh,
        );
    }
    writeln!(output, "\n{}", "=".repeat(60)).unwrap();
    writeln!(
        output,
        "{}\n",
        if zh {
            "提示: 使用 --interactive 进入交互式导出模式"
        } else {
            "Hint: Use --interactive for interactive export mode"
        }
    )
    .unwrap();
    output
}
pub fn list_banner() -> String {
    format!("🚀 Agent Session Exporter\n\n{}\n\n", "=".repeat(60))
}

fn append_list_group(
    output: &mut String,
    sessions: &[Session],
    provider: &crate::providers::contract::ProviderInfo,
    scope: crate::query::scanner::WindowScope,
    summary: bool,
    time_field: crate::query::TimeField,
    zh: bool,
) {
    use crate::query::scanner::WindowScope;
    let display_name = provider.display_name;
    let scheme = provider.scheme;
    writeln!(
        output,
        "\n📁 {display_name} ({} {})",
        sessions.len(),
        if zh { "个会话" } else { "sessions" }
    )
    .unwrap();
    for session in sessions {
        let title = formatted_title(session, time_field);
        if !summary {
            writeln!(
                output,
                "   • {title} {}",
                safe_line(&format!("{scheme}://{}", session.id))
            )
            .unwrap();
            continue;
        }
        writeln!(output, "   • {title}").unwrap();
        writeln!(output, "     {}", metadata_summary(session, scheme, zh))
            .unwrap();
    }
    if sessions.is_empty() {
        writeln!(
            output,
            "{}",
            match (scope, zh) {
                (WindowScope::Days(days), true) => {
                    format!("   (最近 {days} 天内无会话)")
                }
                (WindowScope::Days(days), false) => {
                    format!("   (No sessions in last {days} days)")
                }
                (WindowScope::Range(since, until), true) => {
                    format!("   ({since} ~ {until} 期间无会话)")
                }
                (WindowScope::Range(since, until), false) => {
                    format!("   (No sessions in {since} ~ {until})")
                }
            }
        )
        .unwrap();
    }
}
pub fn formatted_title(
    session: &Session,
    time_field: crate::query::TimeField,
) -> String {
    let title = if session.title.chars().nth(60).is_some() {
        format!("{}...", session.title.chars().take(60).collect::<String>())
    } else {
        session.title.clone()
    };
    safe_line(&format!(
        "{title} ({})",
        time_field.timestamp(session).format_local("%Y-%m-%d %H:%M")
    ))
}
pub fn metadata_summary(session: &Session, scheme: &str, zh: bool) -> String {
    let mut fields = Vec::new();
    let location = session.display_location();
    if !location.trim().is_empty() {
        let parts: Vec<_> = std::path::Path::new(location.trim())
            .components()
            .filter(|part| {
                matches!(
                    part,
                    std::path::Component::Normal(_)
                        | std::path::Component::ParentDir
                )
            })
            .map(|part| part.as_os_str().to_string_lossy())
            .collect();
        let compact = if parts.is_empty() {
            location.clone()
        } else {
            parts[parts.len().saturating_sub(2)..].join("/")
        };
        fields.push(format!("cwd={}", truncate(&compact, 32)));
    }
    if !session.model.trim().is_empty() {
        fields.push(format!("model={}", truncate(&session.model, 24)));
    }
    fields.push(format!(
        "msgs={}",
        session.message_count.map_or_else(
            || if zh { "未知" } else { "unknown" }.into(),
            |n| n.to_string()
        )
    ));
    fields.push(format!(
        "updated={}",
        session.updated_at.format_local("%Y-%m-%d %H:%M")
    ));
    fields.push(format!("uri={scheme}://{}", session.id));
    safe_line(&fields.join(" | "))
}

pub struct ExcerptFrontmatter<'a> {
    pub locator: &'a str,
    pub range: std::ops::Range<usize>,
    pub incomplete: bool,
}

pub(crate) fn yaml_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        let code = u32::from(ch);
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control()
                || matches!(
                    c,
                    '\u{61c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{feff}'
                        | '\u{fffe}'
                        | '\u{ffff}'
                ) =>
            {
                let _ = write!(out, "\\u{code:04x}");
            }
            _ if (code & 0xFFFE) == 0xFFFE => {
                let _ = write!(out, "\\U{code:08x}");
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn frontmatter(
    uri: &str,
    provider: &str,
    session: &Session,
    excerpt: Option<&ExcerptFrontmatter<'_>>,
) -> String {
    let mut out = String::from("---\n");
    writeln!(out, "uri: {}", yaml_quote(uri)).unwrap();
    writeln!(out, "provider: {}", yaml_quote(provider)).unwrap();
    writeln!(out, "id: {}", yaml_quote(&session.id)).unwrap();
    if !session.title.trim().is_empty() {
        writeln!(out, "title: {}", yaml_quote(&session.title)).unwrap();
    }
    writeln!(
        out,
        "created_at: {}",
        yaml_quote(&session.created_at.iso_utc())
    )
    .unwrap();
    writeln!(
        out,
        "updated_at: {}",
        yaml_quote(&session.updated_at.iso_utc())
    )
    .unwrap();
    if let Some(project) = session.project.as_deref()
        && !project.trim().is_empty()
    {
        writeln!(out, "project: {}", yaml_quote(project)).unwrap();
    }
    let cwd = session.working_directory();
    if !cwd.trim().is_empty() {
        writeln!(out, "working_directory: {}", yaml_quote(&cwd)).unwrap();
    }
    if !session.model.trim().is_empty() {
        writeln!(out, "model: {}", yaml_quote(&session.model)).unwrap();
    }
    if let Some(count) = session.message_count {
        writeln!(out, "message_count: {count}").unwrap();
    }
    if let Some(excerpt) = excerpt {
        writeln!(out, "locator: {}", yaml_quote(excerpt.locator)).unwrap();
        let range =
            format!("{}-{}", excerpt.range.start + 1, excerpt.range.end);
        writeln!(out, "range: {}", yaml_quote(&range)).unwrap();
        let status = if excerpt.incomplete { "partial" } else { "ok" };
        writeln!(out, "status: {}", yaml_quote(status)).unwrap();
    }
    out.push_str("---\n\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::timestamp::Timestamp;
    use std::path::PathBuf;

    fn sample_session() -> Session {
        let mut session = Session::new(
            "sess-123".into(),
            "Fix: \"auth\"\n---\ninjected: true\x1b[31m\\path".into(),
            PathBuf::from("/tmp/sess.jsonl"),
            "2026-01-15T10:00:00Z".parse::<Timestamp>().unwrap(),
            "2026-01-15T12:30:00Z".parse::<Timestamp>().unwrap(),
        );
        session.directory = "/workspace/my:app".into();
        session.project = Some("proj-alpha".into());
        session.model = "gpt-5.2".into();
        session.message_count = Some(7);
        session
    }

    #[test]
    fn safe_body_drops_terminal_controls_and_keeps_layout() {
        assert_eq!(
            super::safe_body("\x1b[2J测试\u{202e}\n\tmore\rtext\u{7f}\u{85}"),
            "[2J测试\n\tmoretext"
        );
    }

    #[test]
    fn safe_line_limit_matches_legacy_semantics_across_edge_cases() {
        fn legacy(text: &str, max_chars: usize) -> String {
            if max_chars == 0 {
                return String::new();
            }
            let replaced: String = text
                .chars()
                .map(|c| if unsafe_char(c) { ' ' } else { c })
                .collect();
            let collapsed =
                replaced.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed.chars().count() > max_chars {
                format!(
                    "{}…",
                    collapsed.chars().take(max_chars - 1).collect::<String>()
                )
            } else {
                collapsed
            }
        }

        let long_ascii = "word ".repeat(300);
        let long_cjk = "中文测试 ".repeat(200);
        let trailing_spaces = format!("{}{}", "a".repeat(500), "   \t\x1b  ");
        let exact_plus_one = format!("{}b", "a".repeat(500));
        let cases = [
            "",
            "   \t\r\n\x1b\u{202e}\u{61c}\u{85}\u{3000}\u{00a0}  ",
            "a",
            "ab",
            "abcde",
            "abcde   ",
            "abcde f",
            "abcd  e",
            "abc de",
            "abc\x1b[31m\u{200e}def\u{2066}ghi",
            "e\u{0301}a\u{0308}  \u{3000}中文\u{202e}测试",
            long_ascii.as_str(),
            long_cjk.as_str(),
            trailing_spaces.as_str(),
            exact_plus_one.as_str(),
        ];
        for limit in [0, 1, 5, 59, 60, 500] {
            for case in cases {
                assert_eq!(
                    safe_line_limit(case, limit),
                    legacy(case, limit),
                    "limit={limit}, input={case:?}"
                );
            }
        }
        for case in cases {
            assert_eq!(safe_line(case), legacy(case, 500));
        }

        let huge = "hello world ".repeat(200_000);
        let preview = safe_line_limit(&huge, 60);
        assert_eq!(preview.chars().count(), 60);
        assert!(preview.ends_with('…'));
    }

    #[test]
    fn frontmatter_quotes_and_escapes_strings_safely() {
        let mut session = sample_session();
        session.directory = "/work/My  Project".into();
        let long_id = "id-".to_owned() + &"x".repeat(520);
        session.id.clone_from(&long_id);
        let uri = format!("codex://{long_id}");
        let fm = frontmatter(&uri, "codex", &session, None);
        assert!(fm.starts_with("---\n"));
        assert!(fm.ends_with("---\n\n"));
        assert!(fm.contains(&format!("uri: \"{uri}\"\n")));
        assert!(fm.contains("provider: \"codex\"\n"));
        assert!(fm.contains(&format!("id: \"{long_id}\"\n")));
        assert!(fm.contains(
            "title: \"Fix: \\\"auth\\\"\\n---\\ninjected: true\\u001b[31m\\\\path\"\n"
        ));
        assert!(
            fm.contains("created_at: \"2026-01-15T10:00:00.000000+00:00\"\n")
        );
        assert!(
            fm.contains("updated_at: \"2026-01-15T12:30:00.000000+00:00\"\n")
        );
        assert!(fm.contains("project: \"proj-alpha\"\n"));
        let expected_cwd = session.working_directory();
        assert!(expected_cwd.contains("My  Project"));
        assert!(fm.contains(&format!(
            "working_directory: {}\n",
            yaml_quote(&expected_cwd)
        )));
        assert!(fm.contains("model: \"gpt-5.2\"\n"));
        assert!(fm.contains("message_count: 7\n"));
        assert!(!fm.contains("locator:"));
        assert!(!fm.contains("range:"));
        assert!(!fm.contains("status:"));
    }

    #[test]
    fn frontmatter_omits_unknown_optional_fields() {
        let session = Session::new(
            "sess-empty".into(),
            "   \n\t  ".into(),
            PathBuf::new(),
            "2026-01-15T10:00:00Z".parse::<Timestamp>().unwrap(),
            "2026-01-15T10:00:00Z".parse::<Timestamp>().unwrap(),
        );
        let fm = frontmatter("claude://sess-empty", "claude", &session, None);
        assert!(!fm.contains("title:"));
        assert!(!fm.contains("project:"));
        assert!(!fm.contains("working_directory:"));
        assert!(!fm.contains("model:"));
        assert!(!fm.contains("message_count:"));
    }

    #[test]
    fn frontmatter_includes_excerpt_metadata_and_escapes_nonprintable_yaml() {
        let mut session = sample_session();
        session.title =
            "line1\u{2028}line2\u{2029}nonchar\u{fffe}\u{ffff}\u{1fffe}end"
                .into();
        let excerpt = ExcerptFrontmatter {
            locator: "rev123:4",
            range: 1..6,
            incomplete: true,
        };
        let fm =
            frontmatter("codex://sess-123", "codex", &session, Some(&excerpt));
        assert!(fm.contains(
            "title: \"line1\\u2028line2\\u2029nonchar\\ufffe\\uffff\\U0001fffeend\"\n"
        ));
        assert!(!fm.contains('\u{fffe}'));
        assert!(!fm.contains('\u{ffff}'));
        assert!(fm.contains("locator: \"rev123:4\"\n"));
        assert!(fm.contains("range: \"2-6\"\n"));
        assert!(fm.contains("status: \"partial\"\n"));

        let ok_excerpt = ExcerptFrontmatter {
            locator: "rev123:4",
            range: 0..1,
            incomplete: false,
        };
        let fm_ok = frontmatter(
            "codex://sess-123",
            "codex",
            &session,
            Some(&ok_excerpt),
        );
        assert!(fm_ok.contains("range: \"1-1\"\n"));
        assert!(fm_ok.contains("status: \"ok\"\n"));
    }

    fn sample_session_data(
        messages: Vec<crate::session::Message>,
    ) -> SessionData {
        SessionData {
            extra: serde_json::Map::new(),
            id: "sess-123".into(),
            title: "Sample".into(),
            slug: serde_json::Value::Null,
            directory: serde_json::Value::String("/workspace".into()),
            version: serde_json::Value::Null,
            time_created: 1_700_000_000,
            time_updated: 1_700_000_100,
            summary_files: serde_json::Value::Null,
            metadata: None,
            stats: crate::session::Stats::default(),
            messages,
        }
    }

    fn assert_transcript_parity(uri: &str, data: &SessionData) -> String {
        let mut streamed = Vec::new();
        write_transcript(&mut streamed, uri, data).unwrap();
        let buffered = transcript(uri, data);
        assert_eq!(buffered.as_bytes(), streamed.as_slice());
        buffered
    }

    #[test]
    fn transcript_matches_write_transcript_for_empty_session() {
        let data = sample_session_data(Vec::new());
        let output = assert_transcript_parity("codex://empty-1", &data);
        assert_eq!(output, "# Session Dump\n\n- URI: `codex://empty-1`\n");
    }

    #[test]
    fn transcript_matches_write_transcript_across_roles_subagents_and_controls()
    {
        use crate::session::{Message, TextPart, ToolPart};

        let dev_msg = Message::new(
            "m-dev".into(),
            "developer",
            1,
            vec![Part::text("hidden developer prompt".into(), 1)],
        );

        let user_msg = Message::new(
            "m-user".into(),
            "user",
            2,
            vec![
                Part::text("   \n\t  ".into(), 2),
                Part::text("  hello\x1b[31m\u{202e}world  ".into(), 3),
                Part::Reasoning(TextPart {
                    text: "second part\r\n\tline".into(),
                    time_created: 4,
                }),
            ],
        );

        let subagent_prompt_tool = ToolPart {
            subagent_type: None,
            tool: "subagent".into(),
            call_id: "c1".into(),
            title: "subagent".into(),
            state: serde_json::json!({
                "prompt": "  direct prompt\x07  "
            })
            .as_object()
            .unwrap()
            .clone(),
            time_created: 5,
            nickname: Some("planner\x1b[0m".into()),
            subagent_id: None,
        };
        let mut assistant_msg = Message::new(
            "m-asst".into(),
            "assistant",
            5,
            vec![
                Part::text("assistant reply".into(), 5),
                Part::Tool(Box::new(subagent_prompt_tool)),
                Part::tool(
                    "shell",
                    "c2",
                    serde_json::json!({"prompt": "ignored non-subagent"}),
                    6,
                ),
            ],
        );
        assistant_msg.nickname = Some("coder".into());

        // Tool message: text parts are skipped, but subagent tool calls are rendered
        // using fallback order: arguments.message -> input pretty JSON -> string input.
        let tool_subagent_msg = Message::new(
            "m-tool".into(),
            "tool",
            7,
            vec![
                Part::text("tool text should be skipped".into(), 7),
                Part::tool(
                    "subagent",
                    "c3",
                    serde_json::json!({
                        "prompt": "   ",
                        "arguments": {"message": "  from arguments message  "}
                    }),
                    7,
                ),
                Part::tool(
                    "subagent",
                    "c4",
                    serde_json::json!({
                        "input": {"task": "inspect", "depth": 2}
                    }),
                    8,
                ),
                Part::tool(
                    "subagent",
                    "c5",
                    serde_json::json!({
                        "input": "  string fallback\u{2066}prompt  "
                    }),
                    9,
                ),
            ],
        );

        let data = sample_session_data(vec![
            dev_msg,
            user_msg,
            assistant_msg,
            tool_subagent_msg,
        ]);

        let output =
            assert_transcript_parity("codex://sess-\x1b[31m123\u{202e}", &data);

        assert!(!output.contains("hidden developer prompt"));
        assert!(!output.contains("tool text should be skipped"));
        assert!(!output.contains("ignored non-subagent"));
        assert!(output.starts_with(
            "# Session Dump\n\n- URI: `codex://sess- [31m123`\n\n"
        ));
        assert!(
            output.contains(
                "## 1. User\n\nhello[31mworld\n\nsecond part\n\tline\n"
            )
        );
        assert!(
            output.contains("## 2. Assistant (coder)\n\nassistant reply\n")
        );
        assert!(
            output.contains("## 3. Assistant (planner [0m)\n\ndirect prompt\n")
        );
        assert!(output.contains("## 4. Assistant\n\nfrom arguments message\n"));
        assert!(output.contains("## 5. Assistant\n\n{\n  \"task\": \"inspect\",\n  \"depth\": 2\n}\n"));
        assert!(output.ends_with("## 6. Assistant\n\nstring fallbackprompt\n"));
    }

    #[test]
    fn swar_has_unsafe_matches_unsafe_char_across_all_unicode_and_offsets() {
        let mut buf = [0u8; 4];
        for cp in 0u32..=0x10_FFFF {
            let Some(ch) = char::from_u32(cp) else {
                continue;
            };
            let encoded = ch.encode_utf8(&mut buf);
            assert_eq!(
                has_unsafe_body_char(encoded),
                unsafe_char(ch),
                "mismatch at U+{cp:04X}"
            );
        }
        for pad in 0..16 {
            let prefix_ascii = "a".repeat(pad);
            let prefix_cjk = "中".repeat(pad);
            for (sample, expected) in [
                ("\n\x0b", true),
                ("\t\x08", true),
                ("\n\x00", true),
                ("\x7e\x7f", true),
                ("\u{00a0}\u{009f}", true),
                ("\u{00a0}中文😺—…\n\t", false),
                ("\u{2028}\u{2029}\u{feff}", false),
                ("\u{202e}", true),
                ("\u{061c}", true),
                ("\u{2066}", true),
            ] {
                let s1 = format!("{prefix_ascii}{sample}tail");
                let s2 = format!("{prefix_cjk}{sample}尾");
                assert_eq!(
                    has_unsafe_body_char(&s1),
                    expected,
                    "ascii pad={pad} sample={sample:?}"
                );
                assert_eq!(
                    has_unsafe_body_char(&s2),
                    expected,
                    "cjk pad={pad} sample={sample:?}"
                );
            }
        }
    }

    #[test]
    fn reader_message_and_scratch_preserve_exact_output_with_tools_and_legacy()
    {
        use crate::session::{Message, PlanPart, TextPart};

        let mut msg = Message::new(
            "m1".into(),
            "assistant",
            1,
            vec![
                Part::text("  hello\x00world  ".into(), 1),
                Part::Reasoning(TextPart {
                    text: "  think\u{202e}ing  ".into(),
                    time_created: 2,
                }),
                Part::Plan(PlanPart {
                    input: "  step 1  ".into(),
                    output: serde_json::Value::Null,
                    approval_status: "approved".into(),
                    time_created: 3,
                }),
                Part::tool(
                    "bash",
                    "c1",
                    serde_json::json!({"cmd": "ls", "out": "ok\x07"}),
                    4,
                ),
            ],
        );
        msg.extra
            .insert("content".into(), serde_json::json!("legacy\tline"));

        let mut raw_buf = Vec::new();
        let mut safe_buf = String::new();
        for expanded in [false, true] {
            let owned = reader_message(&msg, expanded);
            let borrowed = reader_message_with_scratch(
                &msg,
                expanded,
                &mut raw_buf,
                &mut safe_buf,
            );
            assert_eq!(owned, borrowed);
            assert!(owned.contains("helloworld\n\nthinking\n\nstep 1"));
            assert!(owned.contains("legacy\tline"));
            assert!(!has_unsafe_body_char(&owned));
        }

        let tool_only = Message::new(
            "m2".into(),
            "assistant",
            1,
            vec![Part::tool("read", "c2", serde_json::json!({"p": "a"}), 1)],
        );
        assert!(reader_message(&tool_only, true).starts_with("\n\n[read]\n{"));
    }

    #[test]
    fn context_json_document_matches_value_dom_byte_for_byte() {
        fn to_pretty_bytes(value: &impl serde::Serialize) -> Vec<u8> {
            let mut buf = Vec::new();
            value
                .serialize(&mut serde_json::Serializer::with_formatter(
                    &mut buf,
                    crate::compat::json::Formatter::default(),
                ))
                .unwrap();
            buf
        }

        let mut msg1 = crate::session::Message::new(
            "m1".into(),
            "user",
            10,
            vec![Part::text("hello".into(), 10)],
        );
        msg1.cost = crate::compat::json::float(f64::NAN);
        let mut msg2 = crate::session::Message::new(
            "m2".into(),
            "assistant",
            20,
            vec![Part::tool(
                "Bash",
                "c1",
                serde_json::json!({
                    "input": {"cmd": "echo hi"},
                    "output": "hi",
                    "score": crate::compat::json::float(f64::INFINITY)
                }),
                20,
            )],
        );
        msg2.extra
            .insert("custom".into(), serde_json::json!({"nested": [1, 2]}));
        let data = sample_session_data(vec![msg1, msg2]);

        for (range, incomplete) in [(0..2, false), (1..2, true), (0..0, false)]
        {
            let dom = context_json(
                "codex://s1",
                "rev:1",
                &data,
                range.clone(),
                incomplete,
            );
            let stream = context_json_document(
                "codex://s1",
                "rev:1",
                &data,
                range,
                incomplete,
            );
            assert_eq!(to_pretty_bytes(&stream), to_pretty_bytes(&dom));
        }
    }
}
