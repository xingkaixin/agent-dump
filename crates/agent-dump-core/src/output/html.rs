use crate::output::render;
use crate::session::timestamp::Timestamp;
use crate::session::{
    ImagePart, Message, Part, PlanPart, Session, SessionData, StepPart,
    ToolPart, UnknownPart,
};
use std::fmt::Write as _;
use std::ops::Range;

pub struct ExcerptMeta<'a> {
    pub locator: &'a str,
    pub range: Range<usize>,
    pub incomplete: bool,
}

pub fn render_session(
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
) -> String {
    render_document(canonical_uri, provider_name, session, data, None)
}

pub fn render_excerpt(
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
    excerpt: &ExcerptMeta<'_>,
) -> String {
    render_document(canonical_uri, provider_name, session, data, Some(excerpt))
}

fn render_document(
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
    excerpt: Option<&ExcerptMeta<'_>>,
) -> String {
    let title = resolve_title(session, data);
    let model = resolve_model(session, data);
    let location = session.display_location();
    let created = session.created_at.format_local("%Y-%m-%d %H:%M:%S %Z");
    let updated = session.updated_at.format_local("%Y-%m-%d %H:%M:%S %Z");
    let slice_range = excerpt.map_or(0..data.messages.len(), |meta| {
        meta.range.start.min(data.messages.len())
            ..meta.range.end.min(data.messages.len())
    });

    let mut out = String::with_capacity(16 * 1024);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n");
    out.push_str("<meta charset=\"utf-8\">\n");
    out.push_str(
        "<meta name=\"viewport\" \
         content=\"width=device-width, initial-scale=1\">\n",
    );
    out.push_str("<title>");
    push_escaped(&mut out, &render::safe_line(title));
    if excerpt.is_some() {
        out.push_str(" (Excerpt)");
    }
    out.push_str(" — agent-dump</title>\n<style>\n");
    out.push_str(STYLESHEET);
    out.push_str("\n</style>\n</head>\n<body>\n");

    // Sticky navigation toolbar
    out.push_str(
        "<nav class=\"toolbar\" aria-label=\"Transcript navigation\">\n",
    );
    out.push_str("<div class=\"toolbar-inner\">\n");
    out.push_str("<div class=\"toolbar-jump\">\n");
    out.push_str(
        "<label class=\"sr-only\" for=\"turn-jump\">Jump to turn</label>\n",
    );
    out.push_str("<select id=\"turn-jump\" class=\"jump-select\">\n");
    out.push_str("<option value=\"\">Jump to turn…</option>\n");
    for idx in slice_range.clone() {
        let message = &data.messages[idx];
        let turn_num = idx + 1;
        let role = display_role(message);
        let preview = turn_preview(message);
        let _ = write!(out, "<option value=\"turn-{turn_num}\">#{turn_num} ");
        push_escaped(&mut out, &role);
        if !preview.is_empty() {
            out.push_str(": ");
            push_escaped(&mut out, &preview);
        }
        out.push_str("</option>\n");
    }
    out.push_str("</select>\n</div>\n");
    out.push_str("<div class=\"toolbar-actions\">\n");
    out.push_str(
        "<button type=\"button\" class=\"btn\" data-action=\"expand-all\">\
         Expand all</button>\n",
    );
    out.push_str(
        "<button type=\"button\" class=\"btn\" data-action=\"collapse-all\">\
         Collapse all</button>\n",
    );
    out.push_str(
        "<button type=\"button\" class=\"btn\" data-action=\"toggle-theme\" \
         aria-label=\"Toggle color theme\">Theme</button>\n",
    );
    out.push_str("</div>\n</div>\n</nav>\n");

    out.push_str("<main class=\"container\">\n");
    render_header(
        &mut out,
        title,
        canonical_uri,
        provider_name,
        model.as_deref(),
        &location,
        &created,
        &updated,
        data,
        excerpt,
    );

    out.push_str("<section class=\"transcript\" aria-label=\"Messages\">\n");
    if slice_range.is_empty() {
        out.push_str(
            "<p class=\"empty-state\">No messages in this session.</p>\n",
        );
    } else {
        for idx in slice_range {
            render_message(&mut out, idx + 1, &data.messages[idx]);
        }
    }
    out.push_str("</section>\n");
    out.push_str(
        "<footer class=\"footer\">Generated offline by \
         <code>agent-dump</code></footer>\n",
    );
    out.push_str("</main>\n<script>\n");
    out.push_str(SCRIPT);
    out.push_str("\n</script>\n</body>\n</html>\n");
    out
}

#[allow(clippy::too_many_arguments)]
fn render_header(
    out: &mut String,
    title: &str,
    canonical_uri: &str,
    provider_name: &str,
    model: Option<&str>,
    location: &str,
    created: &str,
    updated: &str,
    data: &SessionData,
    excerpt: Option<&ExcerptMeta<'_>>,
) {
    out.push_str("<header class=\"session-header\">\n");
    out.push_str("<div class=\"header-top\">\n");
    out.push_str("<span class=\"provider-pill\">");
    push_escaped(out, &render::safe_line(provider_name));
    out.push_str("</span>\n");
    if let Some(meta) = excerpt {
        let status = if meta.incomplete { "partial" } else { "ok" };
        let _ = writeln!(
            out,
            "<span class=\"excerpt-pill\">Excerpt {}-{} of {} ({status})\
             </span>",
            meta.range.start + 1,
            meta.range.end,
            data.messages.len()
        );
    }
    out.push_str("</div>\n");

    out.push_str("<h1 class=\"session-title\">");
    push_escaped(out, &render::safe_line(title));
    out.push_str("</h1>\n");

    out.push_str("<div class=\"session-uri\"><code>");
    push_escaped(out, &render::safe_line(canonical_uri));
    out.push_str("</code></div>\n");

    out.push_str("<dl class=\"meta-grid\">\n");
    if let Some(model) = model
        && !model.trim().is_empty()
    {
        push_meta_item(out, "Model", model);
    }
    if !location.trim().is_empty() {
        push_meta_item(out, "Directory", location);
    }
    push_meta_item(out, "Created", created);
    push_meta_item(out, "Updated", updated);
    if let Some(meta) = excerpt {
        push_meta_item(out, "Locator", meta.locator);
    }
    out.push_str("</dl>\n");

    render_stats(out, data);
    out.push_str("</header>\n");
}

fn push_meta_item(out: &mut String, label: &str, value: &str) {
    out.push_str("<div class=\"meta-item\"><dt>");
    push_escaped(out, label);
    out.push_str("</dt><dd>");
    push_escaped(out, &render::safe_line(value));
    out.push_str("</dd></div>\n");
}

fn render_stats(out: &mut String, data: &SessionData) {
    let stats = &data.stats;
    let messages = if stats.message_count > 0 {
        stats.message_count
    } else {
        data.messages.len()
    };
    out.push_str("<div class=\"stats-bar\">\n");
    push_stat(out, "Messages", &messages.to_string());
    if !is_zero_number(&stats.total_input_tokens) {
        push_stat(out, "Input tokens", &stats.total_input_tokens.to_string());
    }
    if !is_zero_number(&stats.total_output_tokens) {
        push_stat(out, "Output tokens", &stats.total_output_tokens.to_string());
    }
    if let Some(total) = &stats.total_tokens
        && !is_zero_number(total)
    {
        push_stat(out, "Total tokens", &total.to_string());
    }
    if !is_zero_number(&stats.total_cost) {
        let cost = format_cost(&stats.total_cost);
        push_stat(out, "Cost", &cost);
    }
    out.push_str("</div>\n");
}

fn push_stat(out: &mut String, label: &str, value: &str) {
    out.push_str("<div class=\"stat\"><span class=\"stat-label\">");
    push_escaped(out, label);
    out.push_str("</span><span class=\"stat-value\">");
    push_escaped(out, value);
    out.push_str("</span></div>\n");
}

fn render_message(out: &mut String, turn_num: usize, message: &Message) {
    let role_class = role_css_class(&message.role);
    let role_label = display_role(message);
    let _ = writeln!(
        out,
        "<article class=\"turn turn-{role_class}\" id=\"turn-{turn_num}\">"
    );
    out.push_str("<header class=\"turn-header\">\n");
    out.push_str("<div class=\"turn-identity\">\n");
    let _ = writeln!(
        out,
        "<a class=\"turn-anchor\" href=\"#turn-{turn_num}\">#{turn_num}</a>"
    );
    let _ = write!(out, "<span class=\"role-badge role-{role_class}\">");
    push_escaped(out, &role_label);
    out.push_str("</span>\n");
    if let Some(model) = message_model(message) {
        out.push_str("<span class=\"turn-model\">");
        push_escaped(out, &render::safe_line(model));
        out.push_str("</span>\n");
    }
    out.push_str("</div>\n");

    out.push_str("<div class=\"turn-meta\">\n");
    if let Some(ts) = format_ms(message.time_created) {
        out.push_str("<time class=\"turn-time\">");
        push_escaped(out, &ts);
        out.push_str("</time>\n");
    }
    out.push_str("</div>\n</header>\n");

    out.push_str("<div class=\"turn-body\">\n");
    if message.parts.is_empty() {
        out.push_str("<p class=\"muted\">(empty message)</p>\n");
    } else {
        for part in &message.parts {
            render_part(out, part);
        }
    }
    out.push_str("</div>\n</article>\n");
}

fn render_part(out: &mut String, part: &Part) {
    match part {
        Part::Text(text) => {
            if !text.text.trim().is_empty() {
                out.push_str("<div class=\"part part-text\">\n");
                render_rich_text(out, &text.text);
                out.push_str("</div>\n");
            }
        }
        Part::Reasoning(reasoning) => {
            if !reasoning.text.trim().is_empty() {
                let chars = reasoning.text.chars().count();
                out.push_str(
                    "<details class=\"collapsible part-reasoning\">\n\
                     <summary><span class=\"summary-tag\">Reasoning</span>\
                     <span class=\"summary-meta\">",
                );
                let _ = write!(out, "{chars} chars");
                out.push_str(
                    "</span></summary>\n<div class=\"details-body\">\n",
                );
                render_rich_text(out, &reasoning.text);
                out.push_str("</div>\n</details>\n");
            }
        }
        Part::Plan(plan) => render_plan_part(out, plan),
        Part::Tool(tool) => render_tool_part(out, tool),
        Part::Image(image) => render_image_part(out, image),
        Part::StepStart(step) => render_step_part(out, "Step start", step),
        Part::StepFinish(step) => render_step_part(out, "Step finish", step),
        Part::Unknown(unknown) => render_unknown_part(out, unknown),
    }
}

fn render_plan_part(out: &mut String, plan: &PlanPart) {
    out.push_str("<details class=\"collapsible part-plan\">\n<summary>");
    out.push_str("<span class=\"summary-tag\">Plan</span>");
    if !plan.approval_status.trim().is_empty() {
        out.push_str("<span class=\"summary-meta\">");
        push_escaped(out, &render::safe_line(&plan.approval_status));
        out.push_str("</span>");
    }
    out.push_str("</summary>\n<div class=\"details-body\">\n");
    if !plan.input.trim().is_empty() {
        render_rich_text(out, &plan.input);
    }
    if !plan.output.is_null() {
        out.push_str("<div class=\"kv-label\">Output</div>\n");
        render_json_value(out, &plan.output);
    }
    out.push_str("</div>\n</details>\n");
}

fn render_tool_part(out: &mut String, tool: &ToolPart) {
    let status = tool
        .state
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let is_error = tool
        .state
        .get("error")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
        || tool
            .state
            .get("isError")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        || status.eq_ignore_ascii_case("error");

    if is_error {
        out.push_str("<details class=\"collapsible part-tool tool-error\">\n");
    } else {
        out.push_str("<details class=\"collapsible part-tool\">\n");
    }
    out.push_str("<summary><span class=\"summary-tag\">Tool</span>");
    out.push_str("<code class=\"tool-name\">");
    push_escaped(out, &render::safe_line(&tool.tool));
    out.push_str("</code>");
    if !tool.title.trim().is_empty() && tool.title != tool.tool {
        out.push_str("<span class=\"summary-title\">");
        push_escaped(out, &render::safe_line(&tool.title));
        out.push_str("</span>");
    }
    if let Some(nickname) = &tool.nickname
        && !nickname.trim().is_empty()
    {
        out.push_str("<span class=\"summary-meta\">");
        push_escaped(out, &render::safe_line(nickname));
        out.push_str("</span>");
    }
    if is_error {
        out.push_str("<span class=\"status-pill status-error\">error</span>");
    } else if !status.is_empty() {
        out.push_str("<span class=\"status-pill\">");
        push_escaped(out, &render::safe_line(status));
        out.push_str("</span>");
    }
    out.push_str("</summary>\n<div class=\"details-body\">\n");

    if !tool.call_id.trim().is_empty() {
        out.push_str("<div class=\"tool-meta-line\">Call ID: <code>");
        push_escaped(out, &render::safe_line(&tool.call_id));
        out.push_str("</code></div>\n");
    }

    let mut handled_keys: Vec<&str> = Vec::new();
    for (label, key) in [
        ("Input", "input"),
        ("Arguments", "arguments"),
        ("Prompt", "prompt"),
        ("Output", "output"),
        ("Result", "result"),
        ("Error", "error"),
    ] {
        if let Some(val) = tool.state.get(key)
            && !val.is_null()
        {
            handled_keys.push(key);
            out.push_str("<div class=\"kv-label\">");
            out.push_str(label);
            out.push_str("</div>\n");
            render_json_value(out, val);
        }
    }

    let remaining: serde_json::Map<String, serde_json::Value> = tool
        .state
        .iter()
        .filter(|(k, v)| {
            !handled_keys.contains(&k.as_str())
                && k.as_str() != "status"
                && !v.is_null()
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !remaining.is_empty() {
        out.push_str("<div class=\"kv-label\">State</div>\n");
        render_json_value(out, &serde_json::Value::Object(remaining));
    }

    out.push_str("</div>\n</details>\n");
}

fn safe_base64_payload<'a>(mime_type: &str, raw: &'a str) -> Option<&'a str> {
    let trimmed = raw.trim();
    let payload = if let Some((header, body)) = trimmed.split_once(',') {
        let expected = format!("data:{mime_type};base64");
        if header.eq_ignore_ascii_case(&expected) {
            body.trim()
        } else {
            return None;
        }
    } else {
        trimmed
    };
    is_safe_base64(payload).then_some(payload)
}

fn render_image_part(out: &mut String, image: &ImagePart) {
    let mime = image
        .mime_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    out.push_str("<div class=\"part part-image\">\n");
    if let (Some(mime_type), Some(raw_data)) = (mime, image.data.as_str())
        && is_safe_raster_mime(mime_type)
        && let Some(payload) = safe_base64_payload(mime_type, raw_data)
    {
        out.push_str("<figure class=\"image-figure\"><img src=\"data:");
        out.push_str(mime_type);
        out.push_str(";base64,");
        out.push_str(payload);
        out.push_str("\" alt=\"Embedded session image\" loading=\"lazy\">");
        out.push_str("<figcaption>");
        push_escaped(out, mime_type);
        out.push_str("</figcaption></figure>\n");
    } else {
        out.push_str("<span class=\"attachment-pill\">Image");
        if let Some(mime_type) = mime {
            out.push_str(": ");
            push_escaped(out, &render::safe_line(mime_type));
        }
        out.push_str("</span>\n");
    }
    out.push_str("</div>\n");
}

fn render_step_part(out: &mut String, label: &str, step: &StepPart) {
    let has_reason = !step.reason.is_null()
        && step.reason.as_str().is_none_or(|s| !s.trim().is_empty());
    let has_tokens = !step.tokens.is_null();
    let has_cost = !step.cost.is_null();
    if !has_reason && !has_tokens && !has_cost {
        return;
    }
    out.push_str("<div class=\"part part-step\"><span class=\"step-label\">");
    out.push_str(label);
    out.push_str("</span>");
    if has_reason {
        out.push_str(" <span class=\"step-detail\">");
        if let Some(text) = step.reason.as_str() {
            push_escaped(out, &render::safe_line(text));
        } else {
            push_escaped(out, &render::safe_line(&step.reason.to_string()));
        }
        out.push_str("</span>");
    }
    if has_cost {
        out.push_str(" <span class=\"step-detail\">cost: ");
        push_escaped(out, &render::safe_line(&step.cost.to_string()));
        out.push_str("</span>");
    }
    out.push_str("</div>\n");
}

fn render_unknown_part(out: &mut String, unknown: &UnknownPart) {
    out.push_str("<details class=\"collapsible part-unknown\">\n<summary>");
    out.push_str("<span class=\"summary-tag\">Event</span><code>");
    push_escaped(out, &render::safe_line(&unknown.kind));
    out.push_str("</code></summary>\n<div class=\"details-body\">\n");
    if let Some(data) = &unknown.data {
        render_json_value(out, data);
    } else {
        out.push_str("<p class=\"muted\">(no payload)</p>\n");
    }
    out.push_str("</div>\n</details>\n");
}

fn render_json_value(out: &mut String, value: &serde_json::Value) {
    out.push_str("<pre class=\"code-block\"><code>");
    match value {
        serde_json::Value::String(text) => {
            push_escaped(out, &render::safe_body(text));
        }
        other => {
            let pretty = serde_json::to_string_pretty(other)
                .unwrap_or_else(|_| other.to_string());
            push_escaped(out, &render::safe_body(&pretty));
        }
    }
    out.push_str("</code></pre>\n");
}

/// Renders Markdown-lite text safely: fenced code blocks, inline code,
/// headings, bullet lists, and paragraphs. Every character of untrusted text
/// is strictly HTML-escaped.
fn render_rich_text(out: &mut String, raw: &str) {
    let safe = render::safe_body(raw);
    let lines: Vec<&str> = safe.split('\n').collect();
    let mut i = 0;
    let mut paragraph: Vec<&str> = Vec::new();

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();

        // Fenced code block (``` or ~~~)
        if let Some((fence_char, fence_len, lang)) = parse_fence_open(trimmed) {
            flush_paragraph(out, &mut paragraph);
            i += 1;
            let mut code_lines: Vec<&str> = Vec::new();
            while i < lines.len() {
                if is_fence_close(lines[i].trim_start(), fence_char, fence_len)
                {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            out.push_str("<div class=\"code-wrap\">");
            if !lang.is_empty() {
                out.push_str("<div class=\"code-lang\">");
                push_escaped(out, lang);
                out.push_str("</div>");
            }
            out.push_str("<pre class=\"code-block\"><code");
            if !lang.is_empty() {
                out.push_str(" class=\"language-");
                push_escaped(out, lang);
                out.push('"');
            }
            out.push('>');
            push_escaped(out, &code_lines.join("\n"));
            out.push_str("</code></pre></div>\n");
            continue;
        }

        if trimmed.is_empty() {
            flush_paragraph(out, &mut paragraph);
            i += 1;
            continue;
        }

        // Heading (# .. ###)
        if let Some((level, heading)) = parse_heading(trimmed) {
            flush_paragraph(out, &mut paragraph);
            let tag = match level {
                1 => "h2",
                2 => "h3",
                _ => "h4",
            };
            let _ = write!(out, "<{tag} class=\"md-heading\">");
            render_inline(out, heading);
            let _ = writeln!(out, "</{tag}>");
            i += 1;
            continue;
        }

        // Unordered list items
        if is_bullet_item(trimmed) {
            flush_paragraph(out, &mut paragraph);
            out.push_str("<ul class=\"md-list\">\n");
            while i < lines.len() {
                let item_trimmed = lines[i].trim_start();
                if let Some(rest) = strip_bullet(item_trimmed) {
                    out.push_str("<li>");
                    render_inline(out, rest);
                    out.push_str("</li>\n");
                    i += 1;
                } else {
                    break;
                }
            }
            out.push_str("</ul>\n");
            continue;
        }

        paragraph.push(line);
        i += 1;
    }

    flush_paragraph(out, &mut paragraph);
}

fn flush_paragraph(out: &mut String, paragraph: &mut Vec<&str>) {
    if paragraph.is_empty() {
        return;
    }
    out.push_str("<p>");
    for (idx, line) in paragraph.iter().enumerate() {
        if idx > 0 {
            out.push_str("<br>\n");
        }
        render_inline(out, line);
    }
    out.push_str("</p>\n");
    paragraph.clear();
}

/// Renders inline code spans (`...`) with strict HTML escaping on both code
/// and surrounding text.
fn render_inline(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        push_escaped(out, &rest[..start]);
        let after_tick = &rest[start + 1..];
        if let Some(end) = after_tick.find('`') {
            out.push_str("<code class=\"inline-code\">");
            push_escaped(out, &after_tick[..end]);
            out.push_str("</code>");
            rest = &after_tick[end + 1..];
        } else {
            out.push('`');
            rest = after_tick;
        }
    }
    push_escaped(out, rest);
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, &str)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if first == '`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().unwrap_or("");
    Some((first, count, lang))
}

fn is_fence_close(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn parse_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=3).contains(&hashes)
        && trimmed.as_bytes().get(hashes) == Some(&b' ')
    {
        Some((hashes, trimmed[hashes + 1..].trim()))
    } else {
        None
    }
}

fn is_bullet_item(trimmed: &str) -> bool {
    strip_bullet(trimmed).is_some()
}

fn strip_bullet(trimmed: &str) -> Option<&str> {
    trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
}

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_escaped(&mut out, text);
    out
}

fn push_escaped(out: &mut String, text: &str) {
    let mut last = 0;
    for (idx, ch) in text.char_indices() {
        let replacement = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' => "&#39;",
            _ => continue,
        };
        if last < idx {
            out.push_str(&text[last..idx]);
        }
        out.push_str(replacement);
        last = idx + ch.len_utf8();
    }
    if last < text.len() {
        out.push_str(&text[last..]);
    }
}

fn resolve_title<'a>(session: &'a Session, data: &'a SessionData) -> &'a str {
    if !session.title.trim().is_empty() {
        &session.title
    } else if !data.title.trim().is_empty() {
        &data.title
    } else if !session.id.trim().is_empty() {
        &session.id
    } else {
        "Untitled Session"
    }
}

fn resolve_model(session: &Session, data: &SessionData) -> Option<String> {
    if !session.model.trim().is_empty() {
        return Some(session.model.clone());
    }
    data.messages
        .iter()
        .find_map(message_model)
        .map(str::to_owned)
}

fn message_model(message: &Message) -> Option<&str> {
    message
        .model
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn display_role(message: &Message) -> String {
    let base = match message.role.as_str() {
        "user" => "User",
        "assistant" => "Assistant",
        "developer" => "Developer",
        "system" => "System",
        "tool" => "Tool",
        "branch_summary" => "Branch Summary",
        "compaction" => "Compaction",
        "custom" => "Custom",
        other => other,
    };
    if message.role == "assistant"
        && let Some(nickname) = &message.nickname
        && !nickname.trim().is_empty()
    {
        return format!("{base} ({})", render::safe_line(nickname));
    }
    base.to_owned()
}

fn role_css_class(role: &str) -> &'static str {
    match role {
        "user" => "user",
        "assistant" => "assistant",
        "system" => "system",
        "developer" => "developer",
        "tool" => "tool",
        "branch_summary" => "summary",
        "compaction" => "compaction",
        "custom" => "custom",
        _ => "unknown",
    }
}

fn turn_preview(message: &Message) -> String {
    let raw = message
        .parts
        .iter()
        .find_map(|part| match part {
            Part::Text(t) if !t.text.trim().is_empty() => Some(t.text.as_str()),
            Part::Tool(tool) => Some(tool.tool.as_str()),
            Part::Reasoning(r) if !r.text.trim().is_empty() => {
                Some(r.text.as_str())
            }
            Part::Plan(p) if !p.input.trim().is_empty() => {
                Some(p.input.as_str())
            }
            _ => None,
        })
        .unwrap_or("");
    let cleaned = render::safe_line(raw);
    if cleaned.chars().count() > 60 {
        format!("{}…", cleaned.chars().take(59).collect::<String>())
    } else {
        cleaned
    }
}

fn format_ms(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let micros = ms.checked_mul(1_000)?;
    Timestamp::from_microsecond(micros)
        .ok()
        .map(|ts| ts.format_local("%Y-%m-%d %H:%M:%S"))
}

fn is_zero_number(num: &serde_json::Number) -> bool {
    let s = num.to_string();
    s == "0" || s == "0.0" || s == "0.00" || num.as_f64() == Some(0.0)
}

fn format_cost(num: &serde_json::Number) -> String {
    num.as_f64()
        .map_or_else(|| format!("${num}"), |v| format!("${v:.4}"))
}

fn is_safe_raster_mime(mime: &str) -> bool {
    matches!(
        mime.to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
    )
}

fn is_safe_base64(data: &str) -> bool {
    let trimmed = data.trim();
    !trimmed.is_empty()
        && trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'+' | b'/' | b'=' | b'\r' | b'\n')
        })
}

const STYLESHEET: &str = r#":root {
  --bg: #f7f8fa;
  --surface: #ffffff;
  --surface-alt: #f1f4f9;
  --border: #dfe4ec;
  --text: #161b22;
  --muted: #57606a;
  --accent: #0969da;
  --code-bg: #f3f5f8;
  --user-bg: #eef5ff;
  --user-border: #b6d4fe;
  --assistant-bg: #ffffff;
  --assistant-border: #dfe4ec;
  --tool-bg: #f8f9fb;
  --error-bg: #fff1f0;
  --error-border: #f5b5b0;
  --error-text: #b42318;
  --radius: 10px;
  --shadow: 0 1px 2px rgba(16, 24, 40, 0.05);
}

@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --bg: #0d1117;
    --surface: #161b22;
    --surface-alt: #1f2630;
    --border: #30363d;
    --text: #e6edf3;
    --muted: #8b949e;
    --accent: #58a6ff;
    --code-bg: #0b0f14;
    --user-bg: #132238;
    --user-border: #264873;
    --assistant-bg: #161b22;
    --assistant-border: #30363d;
    --tool-bg: #12171e;
    --error-bg: #2a1417;
    --error-border: #6e2a30;
    --error-text: #ff7b72;
    --shadow: 0 1px 2px rgba(0, 0, 0, 0.35);
  }
}

:root[data-theme="dark"] {
  --bg: #0d1117;
  --surface: #161b22;
  --surface-alt: #1f2630;
  --border: #30363d;
  --text: #e6edf3;
  --muted: #8b949e;
  --accent: #58a6ff;
  --code-bg: #0b0f14;
  --user-bg: #132238;
  --user-border: #264873;
  --assistant-bg: #161b22;
  --assistant-border: #30363d;
  --tool-bg: #12171e;
  --error-bg: #2a1417;
  --error-border: #6e2a30;
  --error-text: #ff7b72;
  --shadow: 0 1px 2px rgba(0, 0, 0, 0.35);
}

* { box-sizing: border-box; }

body {
  margin: 0;
  background: var(--bg);
  color: var(--text);
  font-family: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  font-size: 15px;
  line-height: 1.6;
  -webkit-font-smoothing: antialiased;
}

.sr-only {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip: rect(0, 0, 0, 0);
  white-space: nowrap;
}

.toolbar {
  position: sticky;
  top: 0;
  z-index: 20;
  background: var(--surface);
  border-bottom: 1px solid var(--border);
  backdrop-filter: blur(8px);
}

.toolbar-inner {
  max-width: 960px;
  margin: 0 auto;
  padding: 10px 16px;
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  align-items: center;
  justify-content: space-between;
}

.toolbar-jump {
  flex: 1 1 240px;
  min-width: 0;
}

.jump-select {
  width: 100%;
  max-width: 420px;
  padding: 6px 10px;
  border-radius: 6px;
  border: 1px solid var(--border);
  background: var(--surface-alt);
  color: var(--text);
  font: inherit;
  font-size: 13px;
}

.toolbar-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.btn {
  padding: 6px 10px;
  border-radius: 6px;
  border: 1px solid var(--border);
  background: var(--surface-alt);
  color: var(--text);
  font: inherit;
  font-size: 13px;
  cursor: pointer;
}

.btn:hover {
  border-color: var(--accent);
}

.container {
  max-width: 960px;
  margin: 0 auto;
  padding: 20px 16px 48px;
}

.session-header {
  background: var(--surface);
  border: 1px solid var(--border);
  border-radius: var(--radius);
  padding: 20px;
  box-shadow: var(--shadow);
  margin-bottom: 20px;
}

.header-top {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-bottom: 10px;
}

.provider-pill,
.excerpt-pill {
  display: inline-block;
  padding: 2px 10px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
  background: var(--surface-alt);
  border: 1px solid var(--border);
  color: var(--muted);
  text-transform: uppercase;
  letter-spacing: 0.03em;
}

.excerpt-pill {
  color: var(--accent);
}

.session-title {
  margin: 0 0 6px;
  font-size: 22px;
  line-height: 1.3;
  overflow-wrap: anywhere;
}

.session-uri {
  margin-bottom: 14px;
  color: var(--muted);
  font-size: 13px;
  overflow-wrap: anywhere;
}

.meta-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
  gap: 10px 16px;
  margin: 0 0 14px;
  padding: 12px 0;
  border-top: 1px solid var(--border);
  border-bottom: 1px solid var(--border);
}

.meta-item dt {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--muted);
}

.meta-item dd {
  margin: 2px 0 0;
  font-size: 13px;
  overflow-wrap: anywhere;
}

.stats-bar {
  display: flex;
  flex-wrap: wrap;
  gap: 12px 20px;
}

.stat {
  display: flex;
  flex-direction: column;
}

.stat-label {
  font-size: 11px;
  color: var(--muted);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.stat-value {
  font-size: 15px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}

.transcript {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.turn {
  background: var(--assistant-bg);
  border: 1px solid var(--assistant-border);
  border-radius: var(--radius);
  box-shadow: var(--shadow);
  scroll-margin-top: 64px;
  overflow: hidden;
}

.turn-user {
  background: var(--user-bg);
  border-color: var(--user-border);
}

.turn-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 10px 16px;
  border-bottom: 1px solid var(--border);
  background: rgba(127, 127, 127, 0.04);
}

.turn-identity,
.turn-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}

.turn-anchor {
  color: var(--muted);
  text-decoration: none;
  font-size: 12px;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
}

.turn-anchor:hover {
  color: var(--accent);
}

.role-badge {
  display: inline-block;
  padding: 2px 8px;
  border-radius: 6px;
  font-size: 12px;
  font-weight: 600;
  background: var(--surface-alt);
  border: 1px solid var(--border);
}

.role-user {
  color: var(--accent);
  border-color: var(--user-border);
}

.role-assistant {
  color: var(--text);
}

.turn-model,
.turn-time {
  font-size: 12px;
  color: var(--muted);
}

.turn-body {
  padding: 14px 16px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.part-text > :first-child { margin-top: 0; }
.part-text > :last-child { margin-bottom: 0; }

.part-text p {
  margin: 0 0 10px;
  overflow-wrap: anywhere;
}

.md-heading {
  margin: 12px 0 6px;
  line-height: 1.3;
}

.md-list {
  margin: 0 0 10px;
  padding-left: 22px;
}

code,
pre {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace;
}

.inline-code {
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--code-bg);
  border: 1px solid var(--border);
  font-size: 0.9em;
  overflow-wrap: anywhere;
}

.code-wrap {
  margin: 8px 0;
}

.code-lang {
  display: inline-block;
  padding: 2px 8px;
  font-size: 11px;
  color: var(--muted);
  background: var(--surface-alt);
  border: 1px solid var(--border);
  border-bottom: none;
  border-radius: 6px 6px 0 0;
}

.code-block {
  margin: 0;
  padding: 12px;
  background: var(--code-bg);
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow-x: auto;
  font-size: 13px;
  line-height: 1.5;
  tab-size: 4;
}

.code-lang + .code-block {
  border-top-left-radius: 0;
}

.collapsible {
  border: 1px solid var(--border);
  border-radius: 8px;
  background: var(--tool-bg);
  overflow: hidden;
}

.collapsible.tool-error {
  border-color: var(--error-border);
  background: var(--error-bg);
}

.collapsible > summary {
  padding: 8px 12px;
  cursor: pointer;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  list-style: none;
}

.collapsible > summary::-webkit-details-marker {
  display: none;
}

.collapsible > summary::before {
  content: "▸";
  color: var(--muted);
  display: inline-block;
  width: 12px;
  transition: transform 0.15s ease;
}

.collapsible[open] > summary::before {
  transform: rotate(90deg);
}

.summary-tag {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--surface-alt);
  border: 1px solid var(--border);
  color: var(--muted);
}

.tool-name {
  font-weight: 600;
  font-size: 13px;
}

.summary-title,
.summary-meta {
  color: var(--muted);
  font-size: 12px;
  overflow-wrap: anywhere;
}

.status-pill {
  margin-left: auto;
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 999px;
  border: 1px solid var(--border);
  color: var(--muted);
}

.status-error {
  color: var(--error-text);
  border-color: var(--error-border);
}

.details-body {
  padding: 10px 12px 12px;
  border-top: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.tool-meta-line {
  font-size: 12px;
  color: var(--muted);
}

.kv-label {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--muted);
}

.image-figure {
  margin: 0;
}

.image-figure img {
  max-width: 100%;
  height: auto;
  border-radius: 6px;
  border: 1px solid var(--border);
}

.image-figure figcaption {
  font-size: 12px;
  color: var(--muted);
  margin-top: 4px;
}

.attachment-pill,
.part-step {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--muted);
  background: var(--surface-alt);
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 3px 8px;
}

.step-label {
  font-weight: 600;
}

.muted,
.empty-state,
.footer {
  color: var(--muted);
  font-size: 13px;
}

.footer {
  margin-top: 28px;
  text-align: center;
}

@media (max-width: 640px) {
  .container {
    padding: 12px 10px 36px;
  }
  .session-header,
  .turn-body,
  .turn-header {
    padding-left: 12px;
    padding-right: 12px;
  }
  .session-title {
    font-size: 18px;
  }
  .toolbar-inner {
    padding: 8px 10px;
  }
}

@media print {
  .toolbar { display: none; }
  body { background: #fff; color: #000; }
  .turn, .session-header { box-shadow: none; break-inside: avoid; }
}"#;

const SCRIPT: &str = r#"(function () {
  var jump = document.getElementById("turn-jump");
  if (jump) {
    jump.addEventListener("change", function () {
      if (!jump.value) return;
      var el = document.getElementById(jump.value);
      if (el) el.scrollIntoView({ behavior: "smooth", block: "start" });
    });
  }
  function setAll(open) {
    var nodes = document.querySelectorAll("details.collapsible");
    for (var i = 0; i < nodes.length; i++) {
      nodes[i].open = open;
    }
  }
  var expandBtn = document.querySelector('[data-action="expand-all"]');
  if (expandBtn) expandBtn.addEventListener("click", function () { setAll(true); });
  var collapseBtn = document.querySelector('[data-action="collapse-all"]');
  if (collapseBtn) collapseBtn.addEventListener("click", function () { setAll(false); });
  var themeBtn = document.querySelector('[data-action="toggle-theme"]');
  if (themeBtn) {
    themeBtn.addEventListener("click", function () {
      var root = document.documentElement;
      var cur = root.getAttribute("data-theme");
      var isDark =
        cur === "dark" ||
        (!cur &&
          window.matchMedia &&
          window.matchMedia("(prefers-color-scheme: dark)").matches);
      root.setAttribute("data-theme", isDark ? "light" : "dark");
    });
  }
})();"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Session, Stats, TextPart};
    use std::path::PathBuf;

    fn sample_session(title: &str) -> Session {
        let ts = "2026-01-15T12:00:00Z".parse::<Timestamp>().unwrap();
        let mut session = Session::new(
            "sess-html-1".into(),
            title.into(),
            PathBuf::new(),
            ts,
            ts,
        );
        session.model = "gpt-5".into();
        session.directory = "/work/demo".into();
        session
    }

    fn sample_data(session: &Session, messages: Vec<Message>) -> SessionData {
        let stats = Stats {
            total_cost: serde_json::Number::from_f64(0.1234).unwrap(),
            total_input_tokens: 1500.into(),
            total_output_tokens: 450.into(),
            message_count: messages.len(),
            total_tokens: Some(1950.into()),
            ..Stats::default()
        };
        session.payload(messages, stats)
    }

    #[test]
    fn escapes_xss_payloads_in_title_uri_text_and_tool_outputs() {
        let xss = r#"<script>alert("xss" & '1')</script>"#;
        let session = sample_session(xss);
        let tool_state = serde_json::json!({
            "input": { "cmd": xss },
            "output": "<img src=x onerror=alert(1)>",
            "status": "error"
        });
        let msg = Message::new(
            "m1".into(),
            "assistant",
            1_768_478_400_000,
            vec![
                Part::text(format!("Hello {xss}\n```html\n{xss}\n```"), 0),
                Part::tool(xss, "call-<1>", tool_state, 0),
            ],
        );
        let data = sample_data(&session, vec![msg]);
        let html =
            render_session(&format!("codex://{xss}"), "codex", &session, &data);

        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(!html.contains("<script>alert("));
        assert!(!html.contains("<img src=x onerror="));
        assert!(html.contains(
            "&lt;script&gt;alert(&quot;xss&quot; &amp; &#39;1&#39;)&lt;/script&gt;"
        ));
        assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
    }

    #[test]
    fn renders_all_part_variants_and_zero_external_requests() {
        let session = sample_session("All Parts Demo");
        let msg = Message::new(
            "m1".into(),
            "assistant",
            1_768_478_400_000,
            vec![
                Part::Text(TextPart {
                    text:
                        "# Heading\n\nUse `cargo test`.\n\n- item 1\n- item 2"
                            .into(),
                    time_created: 0,
                }),
                Part::Reasoning(TextPart {
                    text: "Thinking step by step".into(),
                    time_created: 0,
                }),
                Part::Plan(PlanPart {
                    input: "Step 1: build".into(),
                    output: serde_json::json!({"ok": true}),
                    approval_status: "approved".into(),
                    time_created: 0,
                }),
                Part::tool(
                    "shell",
                    "call-1",
                    serde_json::json!({"input": "ls", "output": "Cargo.toml"}),
                    0,
                ),
                Part::Image(ImagePart {
                    mime_type: Some("image/svg+xml".into()),
                    data: serde_json::Value::String("PHN2Zz4=".into()),
                    time_created: 0,
                }),
                Part::Image(ImagePart {
                    mime_type: Some("image/png".into()),
                    data: serde_json::Value::String(
                        "data:image/png;base64,AA==".into(),
                    ),
                    time_created: 0,
                }),
                Part::StepStart(StepPart {
                    time_created: 0,
                    reason: serde_json::Value::String("start".into()),
                    tokens: serde_json::Value::Null,
                    cost: serde_json::Value::Null,
                }),
                Part::StepFinish(StepPart {
                    time_created: 0,
                    reason: serde_json::Value::String("stop".into()),
                    tokens: serde_json::Value::Null,
                    cost: serde_json::json!(0.01),
                }),
                Part::Unknown(UnknownPart {
                    kind: "custom_event".into(),
                    data: Some(serde_json::json!({"k": "v"})),
                    time_created: 0,
                }),
            ],
        );
        let data = sample_data(&session, vec![msg]);
        let html =
            render_session("codex://sess-html-1", "codex", &session, &data);

        // Metadata & stats
        assert!(html.contains("All Parts Demo"));
        assert!(html.contains("codex://sess-html-1"));
        assert!(html.contains("gpt-5"));
        assert!(html.contains("1500"));
        assert!(html.contains("450"));
        assert!(html.contains("$0.1234"));

        // Parts rendered
        assert!(html.contains("<code class=\"inline-code\">cargo test</code>"));
        assert!(html.contains("part-reasoning"));
        assert!(html.contains("part-plan"));
        assert!(html.contains("part-tool"));
        assert!(html.contains("part-unknown"));
        // SVG must NOT be rendered as an inline data:image/svg+xml <img>
        assert!(!html.contains("data:image/svg+xml"));
        assert!(html.contains("attachment-pill"));
        // Pre-prefixed safe raster data URI is normalized without double prefix
        assert!(html.contains("src=\"data:image/png;base64,AA==\""));

        // Zero external network requests
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
    }

    #[test]
    fn renders_excerpt_with_locator_and_range() {
        let session = sample_session("Excerpt Session");
        let messages = vec![
            Message::new(
                "m1".into(),
                "user",
                0,
                vec![Part::text("First".into(), 0)],
            ),
            Message::new(
                "m2".into(),
                "assistant",
                0,
                vec![Part::text("Second".into(), 0)],
            ),
            Message::new(
                "m3".into(),
                "user",
                0,
                vec![Part::text("Third".into(), 0)],
            ),
        ];
        let data = sample_data(&session, messages);
        let html = render_excerpt(
            "codex://sess-html-1",
            "codex",
            &session,
            &data,
            &ExcerptMeta {
                locator: "rev1:2",
                range: 1..2,
                incomplete: true,
            },
        );

        assert!(html.contains("Excerpt 2-2 of 3 (partial)"));
        assert!(html.contains("rev1:2"));
        assert!(html.contains("Second"));
        assert!(!html.contains("id=\"turn-1\""));
        assert!(html.contains("id=\"turn-2\""));
        assert!(!html.contains("id=\"turn-3\""));
    }
}
