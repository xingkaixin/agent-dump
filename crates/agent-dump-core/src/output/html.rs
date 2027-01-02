use crate::output::dim_tools::{self, DiffLineKind, DimToolBody, MediaItem};
use crate::output::render;
use crate::session::timestamp::Timestamp;
use crate::session::{
    ImagePart, Message, Part, PlanPart, Session, SessionData, StepPart,
    ToolPart, UnknownPart,
};
use std::borrow::Cow;
use std::io::{self, Write};
use std::ops::Range;

pub struct ExcerptMeta<'a> {
    pub locator: &'a str,
    pub range: Range<usize>,
    pub incomplete: bool,
}

pub fn write_session(
    out: &mut impl Write,
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
) -> io::Result<()> {
    write_document(out, canonical_uri, provider_name, session, data, None)
}

pub fn write_excerpt(
    out: &mut impl Write,
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
    excerpt: &ExcerptMeta<'_>,
) -> io::Result<()> {
    write_document(
        out,
        canonical_uri,
        provider_name,
        session,
        data,
        Some(excerpt),
    )
}

pub fn render_session(
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
) -> String {
    let mut out = Vec::with_capacity(16 * 1024);
    write_session(&mut out, canonical_uri, provider_name, session, data)
        .expect("writing HTML to Vec<u8> cannot fail");
    String::from_utf8(out).expect("write_session emits valid UTF-8")
}

pub fn render_excerpt(
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
    excerpt: &ExcerptMeta<'_>,
) -> String {
    let mut out = Vec::with_capacity(16 * 1024);
    write_excerpt(
        &mut out,
        canonical_uri,
        provider_name,
        session,
        data,
        excerpt,
    )
    .expect("writing HTML to Vec<u8> cannot fail");
    String::from_utf8(out).expect("write_excerpt emits valid UTF-8")
}

fn write_document(
    out: &mut impl Write,
    canonical_uri: &str,
    provider_name: &str,
    session: &Session,
    data: &SessionData,
    excerpt: Option<&ExcerptMeta<'_>>,
) -> io::Result<()> {
    let title = resolve_title(session, data);
    let model = resolve_model(session, data);
    let location = session.display_location();
    let created = session.created_at.format_local("%Y-%m-%d %H:%M:%S %Z");
    let updated = session.updated_at.format_local("%Y-%m-%d %H:%M:%S %Z");
    let tz = jiff::tz::TimeZone::system();
    let slice_range = excerpt.map_or(0..data.messages.len(), |meta| {
        meta.range.start.min(data.messages.len())
            ..meta.range.end.min(data.messages.len())
    });

    out.write_all(b"<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n")?;
    out.write_all(b"<meta charset=\"utf-8\">\n")?;
    out.write_all(
        b"<meta name=\"viewport\" \
          content=\"width=device-width, initial-scale=1\">\n",
    )?;
    out.write_all(b"<title>")?;
    write_escaped(out, &render::safe_line(title))?;
    if excerpt.is_some() {
        out.write_all(b" (Excerpt)")?;
    }
    out.write_all(" — agent-dump</title>\n<style>\n".as_bytes())?;
    out.write_all(STYLESHEET.as_bytes())?;
    out.write_all(b"\n</style>\n</head>\n<body>\n")?;

    out.write_all(
        b"<nav class=\"toolbar\" aria-label=\"Transcript navigation\">\n",
    )?;
    out.write_all(b"<div class=\"toolbar-inner\">\n")?;
    out.write_all(b"<div class=\"toolbar-jump\">\n")?;
    out.write_all(
        b"<label class=\"sr-only\" for=\"turn-jump\">Jump to turn</label>\n",
    )?;
    out.write_all(b"<select id=\"turn-jump\" class=\"jump-select\">\n")?;
    out.write_all("<option value=\"\">Jump to turn…</option>\n".as_bytes())?;
    for idx in slice_range.clone() {
        let message = &data.messages[idx];
        let turn_num = idx + 1;
        let role = display_role(message);
        let preview = turn_preview(message);
        write!(out, "<option value=\"turn-{turn_num}\">#{turn_num} ")?;
        write_escaped(out, &role)?;
        if !preview.is_empty() {
            out.write_all(b": ")?;
            write_escaped(out, &preview)?;
        }
        out.write_all(b"</option>\n")?;
    }
    out.write_all(b"</select>\n</div>\n")?;
    out.write_all(b"<div class=\"toolbar-actions\">\n")?;
    out.write_all(
        b"<button type=\"button\" class=\"btn\" data-action=\"expand-all\">\
          Expand all</button>\n",
    )?;
    out.write_all(
        b"<button type=\"button\" class=\"btn\" data-action=\"collapse-all\">\
          Collapse all</button>\n",
    )?;
    out.write_all(
        b"<button type=\"button\" class=\"btn\" data-action=\"toggle-theme\" \
          aria-label=\"Toggle color theme\">Theme</button>\n",
    )?;
    out.write_all(b"</div>\n</div>\n</nav>\n")?;

    out.write_all(b"<main class=\"container\">\n")?;
    write_header(
        out,
        title,
        canonical_uri,
        provider_name,
        model.as_deref(),
        &location,
        &created,
        &updated,
        data,
        excerpt,
    )?;

    let base_dir = session.working_directory();
    let base_dir_opt = (!base_dir.is_empty()).then_some(base_dir.as_str());
    out.write_all(b"<section class=\"transcript\" aria-label=\"Messages\">\n")?;
    if slice_range.is_empty() {
        out.write_all(
            b"<p class=\"empty-state\">No messages in this session.</p>\n",
        )?;
    } else {
        for idx in slice_range {
            write_message(
                out,
                provider_name,
                base_dir_opt,
                idx + 1,
                &data.messages[idx],
                &tz,
            )?;
        }
    }
    out.write_all(b"</section>\n")?;
    out.write_all(
        b"<footer class=\"footer\">Generated offline by \
          <code>agent-dump</code></footer>\n",
    )?;
    out.write_all(b"</main>\n<script>\n")?;
    out.write_all(SCRIPT.as_bytes())?;
    out.write_all(b"\n</script>\n</body>\n</html>\n")?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_header(
    out: &mut impl Write,
    title: &str,
    canonical_uri: &str,
    provider_name: &str,
    model: Option<&str>,
    location: &str,
    created: &str,
    updated: &str,
    data: &SessionData,
    excerpt: Option<&ExcerptMeta<'_>>,
) -> io::Result<()> {
    out.write_all(b"<header class=\"session-header\">\n")?;
    out.write_all(b"<div class=\"header-top\">\n")?;
    out.write_all(b"<span class=\"provider-pill\">")?;
    write_escaped(out, &render::safe_line(provider_name))?;
    out.write_all(b"</span>\n")?;
    if let Some(meta) = excerpt {
        let status = if meta.incomplete { "partial" } else { "ok" };
        writeln!(
            out,
            "<span class=\"excerpt-pill\">Excerpt {}-{} of {} ({status})\
             </span>",
            meta.range.start + 1,
            meta.range.end,
            data.messages.len()
        )?;
    }
    out.write_all(b"</div>\n")?;

    out.write_all(b"<h1 class=\"session-title\">")?;
    write_escaped(out, &render::safe_line(title))?;
    out.write_all(b"</h1>\n")?;

    out.write_all(b"<div class=\"session-uri\"><code>")?;
    write_escaped(out, &render::safe_line(canonical_uri))?;
    out.write_all(b"</code></div>\n")?;

    out.write_all(b"<dl class=\"meta-grid\">\n")?;
    if let Some(model) = model
        && !model.trim().is_empty()
    {
        write_meta_item(out, "Model", model)?;
    }
    if !location.trim().is_empty() {
        write_meta_item(out, "Directory", location)?;
    }
    write_meta_item(out, "Created", created)?;
    write_meta_item(out, "Updated", updated)?;
    if let Some(meta) = excerpt {
        write_meta_item(out, "Locator", meta.locator)?;
    }
    out.write_all(b"</dl>\n")?;

    write_stats(out, data)?;
    out.write_all(b"</header>\n")
}

fn write_meta_item(
    out: &mut impl Write,
    label: &str,
    value: &str,
) -> io::Result<()> {
    out.write_all(b"<div class=\"meta-item\"><dt>")?;
    write_escaped(out, label)?;
    out.write_all(b"</dt><dd>")?;
    write_escaped(out, &render::safe_line(value))?;
    out.write_all(b"</dd></div>\n")
}

fn write_stats(out: &mut impl Write, data: &SessionData) -> io::Result<()> {
    let stats = &data.stats;
    let messages = if stats.message_count > 0 {
        stats.message_count
    } else {
        data.messages.len()
    };
    out.write_all(b"<div class=\"stats-bar\">\n")?;
    write_stat(out, "Messages", &messages.to_string())?;
    if !is_zero_number(&stats.total_input_tokens) {
        write_stat(out, "Input tokens", &stats.total_input_tokens.to_string())?;
    }
    if !is_zero_number(&stats.total_output_tokens) {
        write_stat(
            out,
            "Output tokens",
            &stats.total_output_tokens.to_string(),
        )?;
    }
    if let Some(total) = &stats.total_tokens
        && !is_zero_number(total)
    {
        write_stat(out, "Total tokens", &total.to_string())?;
    }
    if !is_zero_number(&stats.total_cost) {
        let cost = format_cost(&stats.total_cost);
        write_stat(out, "Cost", &cost)?;
    }
    out.write_all(b"</div>\n")
}

fn write_stat(
    out: &mut impl Write,
    label: &str,
    value: &str,
) -> io::Result<()> {
    out.write_all(b"<div class=\"stat\"><span class=\"stat-label\">")?;
    write_escaped(out, label)?;
    out.write_all(b"</span><span class=\"stat-value\">")?;
    write_escaped(out, value)?;
    out.write_all(b"</span></div>\n")
}

fn write_message(
    out: &mut impl Write,
    provider_name: &str,
    base_dir: Option<&str>,
    turn_num: usize,
    message: &Message,
    tz: &jiff::tz::TimeZone,
) -> io::Result<()> {
    let role_class = role_css_class(&message.role);
    let role_label = display_role(message);
    writeln!(
        out,
        "<article class=\"turn turn-{role_class}\" id=\"turn-{turn_num}\">"
    )?;
    out.write_all(b"<header class=\"turn-header\">\n")?;
    out.write_all(b"<div class=\"turn-identity\">\n")?;
    writeln!(
        out,
        "<a class=\"turn-anchor\" href=\"#turn-{turn_num}\">#{turn_num}</a>"
    )?;
    write!(out, "<span class=\"role-badge role-{role_class}\">")?;
    write_escaped(out, &role_label)?;
    out.write_all(b"</span>\n")?;
    if let Some(model) = message_model(message) {
        out.write_all(b"<span class=\"turn-model\">")?;
        write_escaped(out, &render::safe_line(model))?;
        out.write_all(b"</span>\n")?;
    }
    out.write_all(b"</div>\n")?;

    out.write_all(b"<div class=\"turn-meta\">\n")?;
    write_ms(out, message.time_created, tz)?;
    out.write_all(b"</div>\n</header>\n")?;

    out.write_all(b"<div class=\"turn-body\">\n")?;
    if message.parts.is_empty() {
        out.write_all(b"<p class=\"muted\">(empty message)</p>\n")?;
    } else {
        for part in &message.parts {
            write_part(out, provider_name, base_dir, part)?;
        }
    }
    out.write_all(b"</div>\n</article>\n")
}

fn has_visible_chars(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace())
}

fn write_part(
    out: &mut impl Write,
    provider_name: &str,
    base_dir: Option<&str>,
    part: &Part,
) -> io::Result<()> {
    match part {
        Part::Text(text) => {
            if has_visible_chars(&text.text) {
                out.write_all(b"<div class=\"part part-text\">\n")?;
                write_rich_text(out, &text.text)?;
                out.write_all(b"</div>\n")?;
            }
            Ok(())
        }
        Part::Reasoning(reasoning) => {
            if has_visible_chars(&reasoning.text) {
                let chars = reasoning.text.chars().count();
                out.write_all(
                    b"<details class=\"collapsible part-reasoning\">\n\
                      <summary><span class=\"summary-tag\">Reasoning</span>\
                      <span class=\"summary-meta\">",
                )?;
                write!(out, "{chars} chars")?;
                out.write_all(
                    b"</span></summary>\n<div class=\"details-body\">\n",
                )?;
                write_rich_text(out, &reasoning.text)?;
                out.write_all(b"</div>\n</details>\n")?;
            }
            Ok(())
        }
        Part::Plan(plan) => write_plan_part(out, plan),
        Part::Tool(tool) => {
            if provider_name == "dim" {
                write_dim_tool_part(out, tool, base_dir)
            } else {
                write_tool_part(out, tool)
            }
        }
        Part::Image(image) => write_image_part(out, image),
        Part::StepStart(step) => write_step_part(out, "Step start", step),
        Part::StepFinish(step) => write_step_part(out, "Step finish", step),
        Part::Unknown(unknown) => write_unknown_part(out, unknown),
    }
}

fn write_plan_part(out: &mut impl Write, plan: &PlanPart) -> io::Result<()> {
    out.write_all(b"<details class=\"collapsible part-plan\">\n<summary>")?;
    out.write_all(b"<span class=\"summary-tag\">Plan</span>")?;
    if has_visible_chars(&plan.approval_status) {
        out.write_all(b"<span class=\"summary-meta\">")?;
        write_escaped(out, &render::safe_line(&plan.approval_status))?;
        out.write_all(b"</span>")?;
    }
    out.write_all(b"</summary>\n<div class=\"details-body\">\n")?;
    if has_visible_chars(&plan.input) {
        write_rich_text(out, &plan.input)?;
    }
    if !plan.output.is_null() {
        out.write_all(b"<div class=\"kv-label\">Output</div>\n")?;
        write_json_value(out, &plan.output)?;
    }
    out.write_all(b"</div>\n</details>\n")
}

struct FilteredState<'a> {
    state: &'a serde_json::Map<String, serde_json::Value>,
    handled: &'a [&'static str],
}

impl serde::Serialize for FilteredState<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        for (k, v) in self.state {
            if !self.handled.contains(&k.as_str())
                && k.as_str() != "status"
                && !v.is_null()
            {
                map.serialize_entry(k, v)?;
            }
        }
        map.end()
    }
}

fn write_dim_media_items(
    out: &mut impl Write,
    images: &[MediaItem],
) -> io::Result<()> {
    for item in images {
        let image = ImagePart {
            mime_type: item.mime_type.clone(),
            data: item.data.as_ref().map_or(serde_json::Value::Null, |d| {
                serde_json::Value::String(d.clone())
            }),
            time_created: 0,
        };
        write_image_part(out, &image)?;
    }
    Ok(())
}

fn write_code_block(
    out: &mut impl Write,
    language: Option<&str>,
    code: &str,
) -> io::Result<()> {
    out.write_all(b"<div class=\"code-wrap\">")?;
    if let Some(lang) = language
        && !lang.is_empty()
    {
        out.write_all(b"<div class=\"code-lang\">")?;
        write_escaped(out, lang)?;
        out.write_all(b"</div>")?;
    }
    out.write_all(b"<pre class=\"code-block\"><code>")?;
    write_safe_escaped(out, code)?;
    out.write_all(b"</code></pre></div>\n")
}

fn write_dim_output_block(
    out: &mut impl Write,
    output: Option<&str>,
    is_error: bool,
) -> io::Result<()> {
    let Some(text) = output.filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    out.write_all(if is_error {
        b"<div class=\"kv-label\">Error</div>\n"
    } else {
        b"<div class=\"kv-label\">Output</div>\n"
    })?;
    write_code_block(out, None, text)
}

fn write_dim_diff_blocks(
    out: &mut impl Write,
    blocks: &[dim_tools::DiffBlock],
) -> io::Result<()> {
    for block in blocks {
        out.write_all(b"<div class=\"diff-block\">\n")?;
        if !block.label.is_empty() {
            out.write_all(b"<div class=\"diff-header\">")?;
            write_escaped(out, &render::safe_line(&block.label))?;
            out.write_all(b"</div>\n")?;
        }
        out.write_all(b"<pre class=\"diff-pre\">")?;
        for line in &block.lines {
            let (cls, prefix) = match line.kind {
                DiffLineKind::Add => ("diff-line diff-add", "+"),
                DiffLineKind::Remove => ("diff-line diff-del", "-"),
                DiffLineKind::Context => ("diff-line diff-ctx", " "),
            };
            write!(out, "<span class=\"{cls}\">{prefix}")?;
            write_safe_escaped(out, &line.text)?;
            out.write_all(b"</span>\n")?;
        }
        out.write_all(b"</pre>\n</div>\n")?;
    }
    Ok(())
}

fn write_dim_question_list(
    out: &mut impl Write,
    questions: &[dim_tools::QuestionItem],
) -> io::Result<()> {
    out.write_all(b"<div class=\"ask-list\">\n")?;
    for q in questions {
        out.write_all(b"<div class=\"ask-card\">\n")?;
        if let Some(header) = &q.header {
            out.write_all(b"<div class=\"ask-header\">")?;
            write_escaped(out, &render::safe_line(header))?;
            out.write_all(b"</div>\n")?;
        }
        out.write_all(b"<div class=\"ask-question\">")?;
        write_escaped(out, &render::safe_line(&q.question))?;
        out.write_all(b"</div>\n")?;
        if !q.options.is_empty() {
            out.write_all(b"<ul class=\"ask-options\">\n")?;
            for opt in &q.options {
                let chosen = q.answers.iter().any(|a| a == &opt.label);
                out.write_all(if chosen {
                    b"<li class=\"ask-opt ask-opt-chosen\">"
                } else {
                    b"<li class=\"ask-opt\">"
                })?;
                out.write_all(b"<span class=\"ask-opt-label\">")?;
                write_escaped(out, &render::safe_line(&opt.label))?;
                out.write_all(b"</span>")?;
                if opt.recommended {
                    out.write_all(
                        b" <span class=\"tool-badge\">Recommended</span>",
                    )?;
                }
                if let Some(desc) = &opt.description {
                    out.write_all(b"<div class=\"ask-opt-desc\">")?;
                    write_escaped(out, &render::safe_line(desc))?;
                    out.write_all(b"</div>")?;
                }
                out.write_all(b"</li>\n")?;
            }
            out.write_all(b"</ul>\n")?;
        }
        if !q.answers.is_empty() {
            out.write_all(
                b"<div class=\"ask-answer\"><strong>Answer:</strong> ",
            )?;
            write_escaped(out, &render::safe_line(&q.answers.join(", ")))?;
            out.write_all(b"</div>\n")?;
        } else if let Some(label) = q.unanswered_label {
            out.write_all(b"<div class=\"ask-answer muted\">")?;
            write_escaped(out, label)?;
            out.write_all(b"</div>\n")?;
        }
        out.write_all(b"</div>\n")?;
    }
    out.write_all(b"</div>\n")
}

fn write_dim_task_list(
    out: &mut impl Write,
    items: &[dim_tools::TaskItem],
) -> io::Result<()> {
    out.write_all(b"<ul class=\"todo-list\">\n")?;
    for item in items {
        write!(
            out,
            "<li class=\"todo-item todo-{}\"><span class=\"todo-icon\">{}</span>",
            item.status.as_str(),
            item.status.icon()
        )?;
        out.write_all(b"<span class=\"todo-label\">")?;
        write_escaped(out, &render::safe_line(&item.label))?;
        out.write_all(b"</span>")?;
        if let Some(detail) = &item.detail {
            out.write_all(b"<span class=\"tool-badge\">")?;
            write_escaped(out, &render::safe_line(detail))?;
            out.write_all(b"</span>")?;
        }
        out.write_all(b"</li>\n")?;
    }
    out.write_all(b"</ul>\n")
}

fn write_dim_tool_body(
    out: &mut impl Write,
    tool: &ToolPart,
    body: &DimToolBody,
) -> io::Result<()> {
    match body {
        DimToolBody::Exec {
            command,
            output,
            is_error,
        } => {
            if !command.is_empty() {
                out.write_all(b"<div class=\"kv-label\">Command</div>\n")?;
                write_code_block(out, Some("bash"), &format!("$ {command}"))?;
            }
            write_dim_output_block(out, output.as_deref(), *is_error)
        }
        DimToolBody::FileRead {
            language,
            content,
            images,
            is_error,
        } => {
            if !images.is_empty() {
                write_dim_media_items(out, images)?;
            }
            if let Some(text) = content.as_deref().filter(|t| !t.is_empty()) {
                if *is_error {
                    out.write_all(b"<div class=\"kv-label\">Error</div>\n")?;
                }
                write_code_block(
                    out,
                    if *is_error { None } else { *language },
                    text,
                )?;
            }
            Ok(())
        }
        DimToolBody::Diff {
            blocks,
            fallback,
            is_error,
        } => {
            if blocks.is_empty() {
                write_dim_output_block(out, fallback.as_deref(), *is_error)
            } else {
                write_dim_diff_blocks(out, blocks)
            }
        }
        DimToolBody::FileWrite {
            language,
            content,
            output,
            is_error,
        } => {
            if let Some(text) = content.as_deref().filter(|t| !t.is_empty()) {
                out.write_all(b"<div class=\"kv-label\">Content</div>\n")?;
                write_code_block(out, *language, text)?;
            }
            write_dim_output_block(out, output.as_deref(), *is_error)
        }
        DimToolBody::CodeExecution {
            language,
            code,
            output,
            is_error,
        } => {
            if !code.is_empty() {
                out.write_all(b"<div class=\"kv-label\">Code</div>\n")?;
                write_code_block(out, Some(language), code)?;
            }
            write_dim_output_block(out, output.as_deref(), *is_error)
        }
        DimToolBody::QuestionList { questions } => {
            write_dim_question_list(out, questions)
        }
        DimToolBody::TaskList { items } => write_dim_task_list(out, items),
        DimToolBody::Media {
            prompt,
            images,
            fallback,
            is_error,
        } => {
            if let Some(prompt) = prompt.as_deref().filter(|p| !p.is_empty()) {
                out.write_all(b"<div class=\"kv-label\">Prompt</div>\n")?;
                write_code_block(out, None, prompt)?;
            }
            if !images.is_empty() {
                write_dim_media_items(out, images)?;
            }
            write_dim_output_block(out, fallback.as_deref(), *is_error)
        }
        DimToolBody::Standard => {
            if has_visible_chars(&tool.call_id) {
                out.write_all(
                    b"<div class=\"tool-meta-line\">Call ID: <code>",
                )?;
                write_escaped(out, &render::safe_line(&tool.call_id))?;
                out.write_all(b"</code></div>\n")?;
            }
            write_tool_state_sections(out, &tool.state)
        }
    }
}

fn write_dim_tool_part(
    out: &mut impl Write,
    tool: &ToolPart,
    base_dir: Option<&str>,
) -> io::Result<()> {
    let view = dim_tools::build_view(tool, base_dir);
    let status = tool
        .state
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    out.write_all(if view.is_error {
        b"<details class=\"collapsible part-tool tool-error\">\n"
    } else {
        b"<details class=\"collapsible part-tool\">\n"
    })?;
    out.write_all(b"<summary><span class=\"summary-tag\">Tool</span>")?;
    out.write_all(b"<code class=\"tool-name\">")?;
    write_escaped(out, &render::safe_line(&view.title))?;
    out.write_all(b"</code>")?;
    if let Some(secondary) = &view.secondary
        && has_visible_chars(secondary)
    {
        out.write_all(b"<span class=\"summary-title\">")?;
        write_escaped(out, &render::safe_line(secondary))?;
        out.write_all(b"</span>")?;
    }
    for badge in &view.summary_badges {
        if has_visible_chars(badge) {
            out.write_all(b"<span class=\"tool-badge\">")?;
            write_escaped(out, &render::safe_line(badge))?;
            out.write_all(b"</span>")?;
        }
    }
    if view.is_error {
        out.write_all(
            b"<span class=\"status-pill status-error\">error</span>",
        )?;
    } else if !status.is_empty() {
        out.write_all(b"<span class=\"status-pill\">")?;
        write_escaped(out, &render::safe_line(status))?;
        out.write_all(b"</span>")?;
    }
    out.write_all(b"</summary>\n<div class=\"details-body\">\n")?;

    if !view.details.is_empty() {
        out.write_all(b"<div class=\"tool-chips\">\n")?;
        for (label, value) in &view.details {
            out.write_all(
                b"<span class=\"tool-chip\"><span class=\"chip-k\">",
            )?;
            write_escaped(out, label)?;
            out.write_all(b"</span> <span class=\"chip-v\">")?;
            write_escaped(out, &render::safe_line(value))?;
            out.write_all(b"</span></span>\n")?;
        }
        out.write_all(b"</div>\n")?;
    }

    write_dim_tool_body(out, tool, &view.body)?;
    out.write_all(b"</div>\n</details>\n")
}

fn write_tool_state_sections(
    out: &mut impl Write,
    state: &serde_json::Map<String, serde_json::Value>,
) -> io::Result<()> {
    let mut handled_keys: Vec<&'static str> = Vec::with_capacity(6);
    for (label, key) in [
        ("Input", "input"),
        ("Arguments", "arguments"),
        ("Prompt", "prompt"),
        ("Output", "output"),
        ("Result", "result"),
        ("Error", "error"),
    ] {
        if let Some(val) = state.get(key)
            && !val.is_null()
        {
            handled_keys.push(key);
            out.write_all(b"<div class=\"kv-label\">")?;
            out.write_all(label.as_bytes())?;
            out.write_all(b"</div>\n")?;
            write_json_value(out, val)?;
        }
    }

    let has_remaining = state.iter().any(|(k, v)| {
        !handled_keys.contains(&k.as_str())
            && k.as_str() != "status"
            && !v.is_null()
    });
    if has_remaining {
        out.write_all(b"<div class=\"kv-label\">State</div>\n")?;
        write_json_serializable(
            out,
            &FilteredState {
                state,
                handled: &handled_keys,
            },
        )?;
    }
    Ok(())
}

fn write_tool_part(out: &mut impl Write, tool: &ToolPart) -> io::Result<()> {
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
        out.write_all(
            b"<details class=\"collapsible part-tool tool-error\">\n",
        )?;
    } else {
        out.write_all(b"<details class=\"collapsible part-tool\">\n")?;
    }
    out.write_all(b"<summary><span class=\"summary-tag\">Tool</span>")?;
    out.write_all(b"<code class=\"tool-name\">")?;
    write_escaped(out, &render::safe_line(&tool.tool))?;
    out.write_all(b"</code>")?;
    if has_visible_chars(&tool.title) && tool.title != tool.tool {
        out.write_all(b"<span class=\"summary-title\">")?;
        write_escaped(out, &render::safe_line(&tool.title))?;
        out.write_all(b"</span>")?;
    }
    if let Some(nickname) = &tool.nickname
        && has_visible_chars(nickname)
    {
        out.write_all(b"<span class=\"summary-meta\">")?;
        write_escaped(out, &render::safe_line(nickname))?;
        out.write_all(b"</span>")?;
    }
    if is_error {
        out.write_all(
            b"<span class=\"status-pill status-error\">error</span>",
        )?;
    } else if !status.is_empty() {
        out.write_all(b"<span class=\"status-pill\">")?;
        write_escaped(out, &render::safe_line(status))?;
        out.write_all(b"</span>")?;
    }
    out.write_all(b"</summary>\n<div class=\"details-body\">\n")?;

    if has_visible_chars(&tool.call_id) {
        out.write_all(b"<div class=\"tool-meta-line\">Call ID: <code>")?;
        write_escaped(out, &render::safe_line(&tool.call_id))?;
        out.write_all(b"</code></div>\n")?;
    }

    write_tool_state_sections(out, &tool.state)?;

    out.write_all(b"</div>\n</details>\n")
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

fn write_image_part(out: &mut impl Write, image: &ImagePart) -> io::Result<()> {
    let mime = image
        .mime_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    out.write_all(b"<div class=\"part part-image\">\n")?;
    if let (Some(mime_type), Some(raw_data)) = (mime, image.data.as_str())
        && is_safe_raster_mime(mime_type)
        && let Some(payload) = safe_base64_payload(mime_type, raw_data)
    {
        out.write_all(b"<figure class=\"image-figure\"><img src=\"data:")?;
        out.write_all(mime_type.as_bytes())?;
        out.write_all(b";base64,")?;
        out.write_all(payload.as_bytes())?;
        out.write_all(b"\" alt=\"Embedded session image\" loading=\"lazy\">")?;
        out.write_all(b"<figcaption>")?;
        write_escaped(out, mime_type)?;
        out.write_all(b"</figcaption></figure>\n")?;
    } else {
        out.write_all(b"<span class=\"attachment-pill\">Image")?;
        if let Some(mime_type) = mime {
            out.write_all(b": ")?;
            write_escaped(out, &render::safe_line(mime_type))?;
        }
        out.write_all(b"</span>\n")?;
    }
    out.write_all(b"</div>\n")
}

fn write_step_part(
    out: &mut impl Write,
    label: &str,
    step: &StepPart,
) -> io::Result<()> {
    let has_reason = !step.reason.is_null()
        && step.reason.as_str().is_none_or(has_visible_chars);
    let has_tokens = !step.tokens.is_null();
    let has_cost = !step.cost.is_null();
    if !has_reason && !has_tokens && !has_cost {
        return Ok(());
    }
    out.write_all(
        b"<div class=\"part part-step\"><span class=\"step-label\">",
    )?;
    out.write_all(label.as_bytes())?;
    out.write_all(b"</span>")?;
    if has_reason {
        out.write_all(b" <span class=\"step-detail\">")?;
        if let Some(text) = step.reason.as_str() {
            write_escaped(out, &render::safe_line(text))?;
        } else {
            write_escaped(out, &render::safe_line(&step.reason.to_string()))?;
        }
        out.write_all(b"</span>")?;
    }
    if has_cost {
        out.write_all(b" <span class=\"step-detail\">cost: ")?;
        write_escaped(out, &render::safe_line(&step.cost.to_string()))?;
        out.write_all(b"</span>")?;
    }
    out.write_all(b"</div>\n")
}

fn write_unknown_part(
    out: &mut impl Write,
    unknown: &UnknownPart,
) -> io::Result<()> {
    out.write_all(b"<details class=\"collapsible part-unknown\">\n<summary>")?;
    out.write_all(b"<span class=\"summary-tag\">Event</span><code>")?;
    write_escaped(out, &render::safe_line(&unknown.kind))?;
    out.write_all(b"</code></summary>\n<div class=\"details-body\">\n")?;
    if let Some(data) = &unknown.data {
        write_json_value(out, data)?;
    } else {
        out.write_all(b"<p class=\"muted\">(no payload)</p>\n")?;
    }
    out.write_all(b"</div>\n</details>\n")
}

fn write_json_value(
    out: &mut impl Write,
    value: &serde_json::Value,
) -> io::Result<()> {
    if let serde_json::Value::String(text) = value {
        out.write_all(b"<pre class=\"code-block\"><code>")?;
        write_safe_escaped(out, text)?;
        return out.write_all(b"</code></pre>\n");
    }
    write_json_serializable(out, value)
}

fn write_json_serializable(
    out: &mut impl Write,
    value: &impl serde::Serialize,
) -> io::Result<()> {
    out.write_all(b"<pre class=\"code-block\"><code>")?;
    let mut writer = SafeHtmlWriter::new(out);
    serde_json::to_writer_pretty(&mut writer, value)
        .map_err(io::Error::from)?;
    writer.finish()?;
    out.write_all(b"</code></pre>\n")
}

/// Streams Markdown-lite text safely without intermediate copies: fenced code
/// blocks, inline code, headings, bullet lists, and paragraphs.
fn write_rich_text(out: &mut impl Write, raw: &str) -> io::Result<()> {
    let mut lines = raw.split('\n').peekable();
    let mut in_paragraph = false;

    while let Some(line) = lines.next() {
        let first_visible = skip_ws_and_unsafe(line);

        if first_visible.is_empty() {
            if in_paragraph {
                out.write_all(b"</p>\n")?;
                in_paragraph = false;
            }
            continue;
        }

        let lead = first_visible.as_bytes()[0];
        if matches!(lead, b'`' | b'~')
            && let Some((fence_char, fence_len, lang)) =
                parse_fence_open_safe(first_visible)
        {
            if in_paragraph {
                out.write_all(b"</p>\n")?;
                in_paragraph = false;
            }
            out.write_all(b"<div class=\"code-wrap\">")?;
            if !lang.is_empty() {
                out.write_all(b"<div class=\"code-lang\">")?;
                write_escaped(out, &lang)?;
                out.write_all(b"</div>")?;
            }
            out.write_all(b"<pre class=\"code-block\"><code")?;
            if !lang.is_empty() {
                out.write_all(b" class=\"language-")?;
                write_escaped(out, &lang)?;
                out.write_all(b"\"")?;
            }
            out.write_all(b">")?;
            let mut emitted_line = false;
            for code_line in lines.by_ref() {
                if is_fence_close_safe(code_line, fence_char, fence_len) {
                    break;
                }
                if emitted_line {
                    out.write_all(b"\n")?;
                }
                write_safe_escaped(out, code_line)?;
                emitted_line = true;
            }
            out.write_all(b"</code></pre></div>\n")?;
            continue;
        }

        if lead == b'#'
            && let Some((level, heading)) = parse_heading_safe(first_visible)
        {
            if in_paragraph {
                out.write_all(b"</p>\n")?;
                in_paragraph = false;
            }
            let (open_tag, close_tag): (&[u8], &[u8]) = match level {
                1 => (b"<h2 class=\"md-heading\">", b"</h2>\n"),
                2 => (b"<h3 class=\"md-heading\">", b"</h3>\n"),
                _ => (b"<h4 class=\"md-heading\">", b"</h4>\n"),
            };
            out.write_all(open_tag)?;
            write_inline_safe(out, heading)?;
            out.write_all(close_tag)?;
            continue;
        }

        if matches!(lead, b'-' | b'*')
            && let Some(rest) = strip_bullet_safe(first_visible)
        {
            if in_paragraph {
                out.write_all(b"</p>\n")?;
                in_paragraph = false;
            }
            out.write_all(b"<ul class=\"md-list\">\n<li>")?;
            write_inline_safe(out, rest)?;
            out.write_all(b"</li>\n")?;
            while let Some(&next_line) = lines.peek() {
                let next_visible = skip_ws_and_unsafe(next_line);
                if let Some(next_rest) = strip_bullet_safe(next_visible) {
                    let _ = lines.next();
                    out.write_all(b"<li>")?;
                    write_inline_safe(out, next_rest)?;
                    out.write_all(b"</li>\n")?;
                } else {
                    break;
                }
            }
            out.write_all(b"</ul>\n")?;
            continue;
        }

        if in_paragraph {
            out.write_all(b"<br>\n")?;
        } else {
            out.write_all(b"<p>")?;
            in_paragraph = true;
        }
        write_inline_safe(out, line)?;
    }

    if in_paragraph {
        out.write_all(b"</p>\n")?;
    }
    Ok(())
}

/// Renders inline code spans (`...`) with strict HTML escaping on both code
/// and surrounding text.
fn write_inline_safe(out: &mut impl Write, text: &str) -> io::Result<()> {
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        write_safe_escaped(out, &rest[..start])?;
        let after_tick = &rest[start + 1..];
        if let Some(end) = after_tick.find('`') {
            out.write_all(b"<code class=\"inline-code\">")?;
            write_safe_escaped(out, &after_tick[..end])?;
            out.write_all(b"</code>")?;
            rest = &after_tick[end + 1..];
        } else {
            out.write_all(b"`")?;
            rest = after_tick;
        }
    }
    write_safe_escaped(out, rest)
}

fn skip_ws_and_unsafe(mut s: &str) -> &str {
    loop {
        let Some(ch) = s.chars().next() else {
            return s;
        };
        if ch.is_whitespace() || render::unsafe_char(ch) {
            s = &s[ch.len_utf8()..];
        } else {
            return s;
        }
    }
}

fn trim_end_ws_and_unsafe(mut s: &str) -> &str {
    loop {
        let Some(ch) = s.chars().next_back() else {
            return s;
        };
        if ch.is_whitespace() || render::unsafe_char(ch) {
            s = &s[..s.len() - ch.len_utf8()];
        } else {
            return s;
        }
    }
}

fn skip_unsafe_only(mut s: &str) -> &str {
    loop {
        let Some(ch) = s.chars().next() else {
            return s;
        };
        if render::unsafe_char(ch) {
            s = &s[ch.len_utf8()..];
        } else {
            return s;
        }
    }
}

fn parse_fence_open_safe(trimmed: &str) -> Option<(char, usize, Cow<'_, str>)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let mut count = 0usize;
    let mut rest = trimmed;
    while let Some(ch) = rest.chars().next() {
        if ch == first {
            count += 1;
            rest = &rest[ch.len_utf8()..];
        } else if render::unsafe_char(ch) {
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    if count < 3 {
        return None;
    }
    let info = trim_end_ws_and_unsafe(skip_ws_and_unsafe(rest));
    if first == '`' && info.contains('`') {
        return None;
    }
    let mut token_end = info.len();
    let mut has_unsafe = false;
    for (idx, ch) in info.char_indices() {
        if ch.is_whitespace() {
            token_end = idx;
            break;
        }
        if render::unsafe_char(ch) {
            has_unsafe = true;
        }
    }
    let token = &info[..token_end];
    let lang = if has_unsafe {
        Cow::Owned(render::safe_body(token))
    } else {
        Cow::Borrowed(token)
    };
    Some((first, count, lang))
}

fn is_fence_close_safe(line: &str, fence_char: char, min_len: usize) -> bool {
    let mut rest = skip_ws_and_unsafe(line);
    if !rest.starts_with(fence_char) {
        return false;
    }
    let mut count = 0usize;
    while let Some(ch) = rest.chars().next() {
        if ch == fence_char {
            count += 1;
            rest = &rest[ch.len_utf8()..];
        } else if render::unsafe_char(ch) {
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    count >= min_len && skip_ws_and_unsafe(rest).is_empty()
}

fn parse_heading_safe(trimmed: &str) -> Option<(usize, &str)> {
    let mut hashes = 0usize;
    let mut rest = trimmed;
    while let Some(ch) = rest.chars().next() {
        if ch == '#' {
            hashes += 1;
            rest = &rest[1..];
            if hashes > 3 {
                return None;
            }
        } else if render::unsafe_char(ch) {
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    if !(1..=3).contains(&hashes) {
        return None;
    }
    let after_space = rest.strip_prefix(' ')?;
    Some((
        hashes,
        trim_end_ws_and_unsafe(skip_ws_and_unsafe(after_space)),
    ))
}

fn strip_bullet_safe(trimmed: &str) -> Option<&str> {
    let after_marker = trimmed
        .strip_prefix('-')
        .or_else(|| trimmed.strip_prefix('*'))?;
    skip_unsafe_only(after_marker).strip_prefix(' ')
}

const SAFE_HTML_TABLE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        if b < 0x80 {
            let safe_ascii = (b >= 0x20 && b != 0x7f)
                || b == b'\t' as usize
                || b == b'\n' as usize;
            if !safe_ascii
                || b == b'&' as usize
                || b == b'<' as usize
                || b == b'>' as usize
                || b == b'"' as usize
                || b == b'\'' as usize
            {
                table[b] = 1;
            }
        } else if b == 0xC2 || b == 0xD8 || b == 0xE2 {
            table[b] = 2;
        }
        b += 1;
    }
    table
};

pub fn escape_html(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    write_escaped(&mut out, text).expect("writing to Vec<u8> cannot fail");
    String::from_utf8(out).expect("escape_html emits valid UTF-8")
}

fn write_escaped(out: &mut impl Write, text: &str) -> io::Result<()> {
    let bytes = text.as_bytes();
    let mut last = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        let replacement: &[u8] = match b {
            b'&' => b"&amp;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            b'"' => b"&quot;",
            b'\'' => b"&#39;",
            _ => continue,
        };
        if last < idx {
            out.write_all(&bytes[last..idx])?;
        }
        out.write_all(replacement)?;
        last = idx + 1;
    }
    if last < bytes.len() {
        out.write_all(&bytes[last..])?;
    }
    Ok(())
}

fn write_safe_escaped(out: &mut impl Write, text: &str) -> io::Result<()> {
    write_safe_escaped_bytes(out, text.as_bytes())
}

fn write_safe_escaped_bytes(
    out: &mut impl Write,
    bytes: &[u8],
) -> io::Result<()> {
    let len = bytes.len();
    let mut start = 0;
    let mut i = 0;
    while i < len {
        let class = SAFE_HTML_TABLE[usize::from(bytes[i])];
        if class == 0 {
            i += 1;
            continue;
        }
        if class == 2 {
            let skip = render::unsafe_byte_len(bytes, i);
            if skip == 0 {
                i += 1;
                continue;
            }
            if start < i {
                out.write_all(&bytes[start..i])?;
            }
            i += skip;
            start = i;
            continue;
        }
        if start < i {
            out.write_all(&bytes[start..i])?;
        }
        match bytes[i] {
            b'&' => out.write_all(b"&amp;")?,
            b'<' => out.write_all(b"&lt;")?,
            b'>' => out.write_all(b"&gt;")?,
            b'"' => out.write_all(b"&quot;")?,
            b'\'' => out.write_all(b"&#39;")?,
            _ => {}
        }
        i += 1;
        start = i;
    }
    if start < len {
        out.write_all(&bytes[start..])?;
    }
    Ok(())
}

const fn needs_more_unsafe_utf8(slice: &[u8]) -> bool {
    matches!(slice, [0xC2 | 0xD8 | 0xE2] | [0xE2, 0x80 | 0x81])
}

fn trailing_incomplete_unsafe(buf: &[u8]) -> usize {
    let len = buf.len();
    if len >= 2 && buf[len - 2] == 0xE2 && matches!(buf[len - 1], 0x80 | 0x81) {
        2
    } else {
        usize::from(len >= 1 && matches!(buf[len - 1], 0xC2 | 0xD8 | 0xE2))
    }
}

struct SafeHtmlWriter<'a, W: Write> {
    inner: &'a mut W,
    pending: [u8; 3],
    pending_len: usize,
}

impl<'a, W: Write> SafeHtmlWriter<'a, W> {
    const fn new(inner: &'a mut W) -> Self {
        Self {
            inner,
            pending: [0; 3],
            pending_len: 0,
        }
    }

    fn finish(mut self) -> io::Result<()> {
        if self.pending_len > 0 {
            write_safe_escaped_bytes(
                self.inner,
                &self.pending[..self.pending_len],
            )?;
            self.pending_len = 0;
        }
        Ok(())
    }
}

impl<W: Write> Write for SafeHtmlWriter<'_, W> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        let total = buf.len();
        if total == 0 {
            return Ok(0);
        }
        if self.pending_len > 0 {
            let expected = if self.pending[0] == 0xE2 { 3 } else { 2 };
            let take = (expected - self.pending_len).min(buf.len());
            let mut combined = [0u8; 3];
            combined[..self.pending_len]
                .copy_from_slice(&self.pending[..self.pending_len]);
            combined[self.pending_len..self.pending_len + take]
                .copy_from_slice(&buf[..take]);
            let combined_len = self.pending_len + take;
            if combined_len < expected
                && needs_more_unsafe_utf8(&combined[..combined_len])
            {
                self.pending[..combined_len]
                    .copy_from_slice(&combined[..combined_len]);
                self.pending_len = combined_len;
                return Ok(total);
            }
            self.pending_len = 0;
            let skip = render::unsafe_byte_len(&combined[..combined_len], 0);
            if skip == 0 {
                write_safe_escaped_bytes(
                    self.inner,
                    &combined[..combined_len],
                )?;
            } else if skip < combined_len {
                write_safe_escaped_bytes(
                    self.inner,
                    &combined[skip..combined_len],
                )?;
            }
            buf = &buf[take..];
        }
        let tail = trailing_incomplete_unsafe(buf);
        let body_end = buf.len() - tail;
        if body_end > 0 {
            write_safe_escaped_bytes(self.inner, &buf[..body_end])?;
        }
        if tail > 0 {
            self.pending[..tail].copy_from_slice(&buf[body_end..]);
            self.pending_len = tail;
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn resolve_title<'a>(session: &'a Session, data: &'a SessionData) -> &'a str {
    if has_visible_chars(&session.title) {
        &session.title
    } else if has_visible_chars(&data.title) {
        &data.title
    } else if has_visible_chars(&session.id) {
        &session.id
    } else {
        "Untitled Session"
    }
}

fn resolve_model(session: &Session, data: &SessionData) -> Option<String> {
    if has_visible_chars(&session.model) {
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

fn display_role(message: &Message) -> Cow<'_, str> {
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
        && has_visible_chars(nickname)
    {
        return Cow::Owned(format!("{base} ({})", render::safe_line(nickname)));
    }
    Cow::Borrowed(base)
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
            Part::Text(t) if has_visible_chars(&t.text) => {
                Some(t.text.as_str())
            }
            Part::Tool(tool) => Some(tool.tool.as_str()),
            Part::Reasoning(r) if has_visible_chars(&r.text) => {
                Some(r.text.as_str())
            }
            Part::Plan(p) if has_visible_chars(&p.input) => {
                Some(p.input.as_str())
            }
            _ => None,
        })
        .unwrap_or("");
    render::safe_line_limit(raw, 60)
}

fn write_ms(
    out: &mut impl Write,
    ms: i64,
    tz: &jiff::tz::TimeZone,
) -> io::Result<()> {
    if ms <= 0 {
        return Ok(());
    }
    let Some(micros) = ms.checked_mul(1_000) else {
        return Ok(());
    };
    if let Ok(ts) = jiff::Timestamp::from_microsecond(micros) {
        let local = ts.to_zoned_datetime(tz.clone());
        out.write_all(b"<time class=\"turn-time\">")?;
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            write!(
                out,
                "{}-{:02}-{:02} {:02}:{:02}:{:02}",
                local.year(),
                local.month(),
                local.day(),
                local.hour(),
                local.minute(),
                local.second(),
            )?;
        } else {
            write!(
                out,
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                local.year(),
                local.month(),
                local.day(),
                local.hour(),
                local.minute(),
                local.second(),
            )?;
        }
        return out.write_all(b"</time>\n");
    }
    if let Some(formatted) = Timestamp::from_microsecond(micros)
        .ok()
        .map(|ts| ts.format_local("%Y-%m-%d %H:%M:%S"))
    {
        out.write_all(b"<time class=\"turn-time\">")?;
        write_escaped(out, &formatted)?;
        out.write_all(b"</time>\n")?;
    }
    Ok(())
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
  --diff-add-bg: #dafbe1;
  --diff-add-text: #116329;
  --diff-del-bg: #ffebe9;
  --diff-del-text: #82071e;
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
    --diff-add-bg: #12261e;
    --diff-add-text: #7ee787;
    --diff-del-bg: #2d1418;
    --diff-del-text: #ffa198;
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
  --diff-add-bg: #12261e;
  --diff-add-text: #7ee787;
  --diff-del-bg: #2d1418;
  --diff-del-text: #ffa198;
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
  max-width: 920px;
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
  max-width: 920px;
  margin: 0 auto;
  padding: 28px 20px 56px;
}

.session-header {
  padding: 4px 2px 24px;
  margin-bottom: 12px;
}

.header-top {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  margin-bottom: 10px;
}

.provider-pill,
.excerpt-pill {
  display: inline-block;
  font-size: 11px;
  font-weight: 600;
  color: var(--muted);
  text-transform: uppercase;
  letter-spacing: 0.07em;
}

.excerpt-pill {
  padding: 2px 8px;
  border-radius: 999px;
  background: var(--surface-alt);
  color: var(--accent);
}

.session-title {
  margin: 0 0 6px;
  font-size: 24px;
  font-weight: 600;
  line-height: 1.22;
  letter-spacing: -0.02em;
  text-wrap: balance;
  overflow-wrap: break-word;
}

.session-uri {
  margin-bottom: 18px;
  color: var(--muted);
  font-size: 12px;
  overflow-wrap: anywhere;
}

.meta-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
  gap: 12px 20px;
  margin: 0 0 18px;
}

.meta-item dt {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.07em;
  color: var(--muted);
}

.meta-item dd {
  margin: 3px 0 0;
  font-size: 13px;
  overflow-wrap: anywhere;
}

.stats-bar {
  display: flex;
  flex-wrap: wrap;
  gap: 12px 24px;
}

.stat {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.stat-label {
  font-size: 11px;
  color: var(--muted);
  text-transform: uppercase;
  letter-spacing: 0.07em;
}

.stat-value {
  font-size: 15px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}

.transcript {
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.turn {
  background: var(--assistant-bg);
  border: 1px solid var(--assistant-border);
  border-radius: var(--radius);
  box-shadow: var(--shadow);
  scroll-margin-top: 64px;
  overflow: hidden;
  content-visibility: auto;
  contain-intrinsic-size: auto 180px;
}

.turn-user {
  background: var(--user-bg);
  border-color: var(--user-border);
}

.turn-header {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  padding: 16px 24px 0;
}

.turn-identity,
.turn-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 8px;
}

.turn-anchor {
  color: var(--muted);
  text-decoration: none;
  font-size: 12px;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-variant-numeric: tabular-nums;
}

.turn-anchor:hover {
  color: var(--accent);
}

.role-badge {
  display: inline-block;
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
}

.role-user {
  color: var(--accent);
}

.role-assistant {
  color: var(--text);
}

.turn-model,
.turn-time {
  font-size: 12px;
  color: var(--muted);
  font-variant-numeric: tabular-nums;
}

.turn-body {
  padding: 12px 24px 20px;
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.part-text > :first-child { margin-top: 0; }
.part-text > :last-child { margin-bottom: 0; }

.part-text > p,
.part-text > .md-heading,
.part-text > .md-list {
  max-width: 65ch;
}

.part-text p {
  margin: 0 0 12px;
  overflow-wrap: break-word;
}

.md-heading {
  margin: 22px 0 6px;
  font-size: 16px;
  font-weight: 600;
  line-height: 1.35;
  text-wrap: balance;
}

h2.md-heading {
  margin-top: 26px;
  margin-bottom: 8px;
  font-size: 18px;
  line-height: 1.3;
  letter-spacing: -0.01em;
}

h4.md-heading {
  margin-top: 18px;
  margin-bottom: 4px;
  font-size: 15px;
}

.md-list {
  margin: 0 0 12px;
  padding-left: 22px;
}

.md-list li {
  margin-bottom: 4px;
  overflow-wrap: break-word;
}

code,
pre {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace;
}

.inline-code {
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--code-bg);
  font-size: 0.85em;
  overflow-wrap: anywhere;
}

.code-wrap {
  margin: 12px 0;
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
  padding: 12px 14px;
  background: var(--code-bg);
  border: 1px solid var(--border);
  border-radius: 8px;
  overflow-x: auto;
  font-size: 12.5px;
  line-height: 1.55;
  tab-size: 4;
}

.code-lang + .code-block {
  border-top-left-radius: 0;
}

.collapsible {
  border-radius: 8px;
  background: var(--tool-bg);
  overflow: hidden;
}

.collapsible.tool-error {
  border: 1px solid var(--error-border);
  background: var(--error-bg);
}

.collapsible > summary {
  padding: 7px 12px;
  cursor: pointer;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  line-height: 18px;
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
  letter-spacing: 0.07em;
  color: var(--muted);
}

.tool-name {
  font-weight: 600;
  font-size: 12.5px;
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
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  color: var(--muted);
}

.status-error {
  color: var(--error-text);
  font-weight: 600;
}

.details-body {
  padding: 6px 12px 12px 32px;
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
  letter-spacing: 0.07em;
  color: var(--muted);
}

.tool-badge {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 999px;
  background: var(--surface-alt);
  border: 1px solid var(--border);
  color: var(--muted);
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
}

.tool-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.tool-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  border-radius: 6px;
  background: var(--surface-alt);
  border: 1px solid var(--border);
  font-size: 12px;
}

.chip-k {
  color: var(--muted);
  font-weight: 600;
}

.chip-v {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
}

.diff-block {
  border: 1px solid var(--border);
  border-radius: 8px;
  overflow: hidden;
  background: var(--code-bg);
}

.diff-header {
  padding: 4px 10px;
  font-size: 11.5px;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  color: var(--muted);
  background: var(--surface-alt);
  border-bottom: 1px solid var(--border);
}

.diff-pre {
  margin: 0;
  padding: 6px 0;
  overflow-x: auto;
  font-size: 12.5px;
  line-height: 1.5;
}

.diff-line {
  display: block;
  padding: 0 12px;
  white-space: pre;
}

.diff-add {
  background: var(--diff-add-bg);
  color: var(--diff-add-text);
}

.diff-del {
  background: var(--diff-del-bg);
  color: var(--diff-del-text);
}

.diff-ctx {
  color: var(--text);
}

.ask-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.ask-card {
  padding: 10px 12px;
  border-radius: 8px;
  border: 1px solid var(--border);
  background: var(--surface);
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.ask-header {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--muted);
}

.ask-question {
  font-size: 13.5px;
  font-weight: 600;
}

.ask-options {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.ask-opt {
  padding: 5px 8px;
  border-radius: 6px;
  border: 1px solid var(--border);
  font-size: 12.5px;
}

.ask-opt-chosen {
  border-color: var(--accent);
  background: var(--user-bg);
}

.ask-opt-desc {
  font-size: 12px;
  color: var(--muted);
}

.ask-answer {
  font-size: 12.5px;
}

.todo-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.todo-item {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  font-size: 13px;
}

.todo-icon {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  color: var(--muted);
}

.todo-completed .todo-icon {
  color: var(--diff-add-text);
}

.todo-error .todo-icon {
  color: var(--error-text);
}

.todo-in_progress .todo-icon {
  color: var(--accent);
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
  border-radius: 6px;
  padding: 4px 8px;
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
  margin-top: 32px;
  text-align: center;
}

@media (max-width: 640px) {
  .container {
    padding: 16px 12px 40px;
  }
  .turn-body,
  .turn-header {
    padding-left: 14px;
    padding-right: 14px;
  }
  .details-body {
    padding-left: 14px;
  }
  .session-title {
    font-size: 20px;
  }
  .toolbar-inner {
    padding: 8px 12px;
  }
}

@media print {
  .toolbar { display: none; }
  body { background: #fff; color: #000; }
  .turn { box-shadow: none; break-inside: avoid; content-visibility: visible; }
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

    #[test]
    fn streaming_write_matches_render_and_handles_split_utf8_and_css() {
        let session = sample_session("Streaming Demo");
        let huge_text = format!(
            "\x1b# Title <1>\r\n\r\nPara with `a & b` and \u{202e}bidi\r\nnext line\r\n\r\n\
             \x1b- bullet 1\r\n* bullet 2\r\n\r\n```rust\r\nlet x = 1 < 2;\r\n```\r\n{}",
            "word ".repeat(30_000)
        );
        let msg = Message::new(
            "m1".into(),
            "assistant",
            1_768_478_400_000,
            vec![
                Part::text(huge_text, 0),
                Part::tool(
                    "Bash",
                    "c1",
                    serde_json::json!({
                        "status": "completed",
                        "input": "echo <ok>",
                        "extra_meta": {"nested": "a\u{202e}&b\u{85}中文🎉"}
                    }),
                    0,
                ),
            ],
        );
        let data = sample_data(&session, vec![msg]);
        let rendered =
            render_session("codex://sess-html-1", "codex", &session, &data);
        let mut streamed = Vec::new();
        write_session(
            &mut streamed,
            "codex://sess-html-1",
            "codex",
            &session,
            &data,
        )
        .unwrap();
        assert_eq!(rendered.as_bytes(), streamed.as_slice());
        assert!(
            rendered.contains("<h2 class=\"md-heading\">Title &lt;1&gt;</h2>")
        );
        assert!(rendered.contains("<li>bullet 1</li>\n<li>bullet 2</li>"));
        assert!(rendered.contains("let x = 1 &lt; 2;"));
        assert!(rendered.contains("<div class=\"kv-label\">State</div>"));
        assert!(rendered.contains("a&amp;b中文🎉"));
        assert!(!rendered.contains('\u{202e}'));
        assert!(!rendered.contains('\u{85}'));
        assert!(rendered.contains("content-visibility: auto;"));
        assert!(rendered.contains("contain-intrinsic-size: auto 180px;"));
        assert!(rendered.contains("text-wrap: balance;"));
        assert!(!rendered.contains("text-wrap: pretty;"));

        let sample = "hi<>&\"'\x1b\u{85}\u{61c}\u{200e}\u{202e}\u{2066}\u{00a0}中文🎉end";
        let mut one_shot = Vec::new();
        write_safe_escaped(&mut one_shot, sample).unwrap();
        let mut byte_by_byte = Vec::new();
        {
            let mut writer = SafeHtmlWriter::new(&mut byte_by_byte);
            for b in sample.as_bytes() {
                writer.write_all(&[*b]).unwrap();
            }
            writer.finish().unwrap();
        }
        assert_eq!(byte_by_byte, one_shot);
    }

    #[test]
    fn renders_dim_tools_with_diff_questions_todos_and_xss_safety() {
        let session = sample_session("Dim Tool Visualization");
        let msg = Message::new(
            "m1".into(),
            "assistant",
            1_768_478_400_000,
            vec![
                Part::tool(
                    "exec",
                    "c-exec",
                    serde_json::json!({
                        "status": "completed",
                        "input": { "command": "git status", "title": "Git status" },
                        "output": "clean",
                        "metadata": { "exitCode": 0, "wallTimeMs": 42 }
                    }),
                    0,
                ),
                Part::tool(
                    "edit",
                    "c-edit",
                    serde_json::json!({
                        "status": "completed",
                        "input": { "path": "/work/demo/src/main.rs" },
                        "metadata": {
                            "fileChange": {
                                "hunks": "@@ -1,1 +1,1 @@\n-<script>old</script>\n+new_ok"
                            }
                        }
                    }),
                    0,
                ),
                Part::tool(
                    "ask_user",
                    "c-ask",
                    serde_json::json!({
                        "status": "completed",
                        "input": {
                            "questions": [{
                                "id": "q1",
                                "header": "Deploy",
                                "question": "Proceed?",
                                "options": [{ "label": "Yes (Recommended)" }, { "label": "No" }]
                            }]
                        },
                        "metadata": { "answers": { "q1": "Yes" } }
                    }),
                    0,
                ),
                Part::tool(
                    "todo_write",
                    "c-todo",
                    serde_json::json!({
                        "status": "completed",
                        "input": {
                            "todos": [
                                { "content": "Build provider", "status": "completed" },
                                { "content": "Run checks", "status": "in_progress" }
                            ]
                        }
                    }),
                    0,
                ),
            ],
        );
        let data = sample_data(&session, vec![msg]);
        let html = render_session("dim://sess-1", "dim", &session, &data);
        assert!(html.contains("exit 0"));
        assert!(html.contains("42 ms"));
        assert!(html.contains("diff-add"));
        assert!(html.contains("diff-del"));
        assert!(html.contains("&lt;script&gt;old&lt;/script&gt;"));
        assert!(!html.contains("<script>old</script>"));
        assert!(html.contains("ask-card"));
        assert!(html.contains("ask-opt-chosen"));
        assert!(html.contains("todo-list"));
        assert!(html.contains("1 completed · 1 in_progress"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
    }
}
