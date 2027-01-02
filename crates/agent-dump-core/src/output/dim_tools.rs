use crate::output::render;
use crate::session::ToolPart;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Add,
    Remove,
    Context,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffBlock {
    pub label: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionItem {
    pub header: Option<String>,
    pub question: String,
    pub options: Vec<QuestionOption>,
    pub answers: Vec<String>,
    pub unanswered_label: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TaskStatus {
    Completed,
    InProgress,
    Error,
    Pending,
}

impl TaskStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::InProgress => "in_progress",
            Self::Error => "error",
            Self::Pending => "pending",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Completed => "✓",
            Self::InProgress => "◐",
            Self::Error => "✗",
            Self::Pending => "○",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskItem {
    pub label: String,
    pub status: TaskStatus,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaItem {
    pub mime_type: Option<String>,
    pub data: Option<String>,
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DimToolBody {
    Exec {
        command: String,
        output: Option<String>,
        is_error: bool,
    },
    FileRead {
        language: Option<&'static str>,
        content: Option<String>,
        images: Vec<MediaItem>,
        is_error: bool,
    },
    Diff {
        blocks: Vec<DiffBlock>,
        fallback: Option<String>,
        is_error: bool,
    },
    FileWrite {
        language: Option<&'static str>,
        content: Option<String>,
        output: Option<String>,
        is_error: bool,
    },
    CodeExecution {
        language: &'static str,
        code: String,
        output: Option<String>,
        is_error: bool,
    },
    QuestionList {
        questions: Vec<QuestionItem>,
    },
    TaskList {
        items: Vec<TaskItem>,
    },
    Media {
        prompt: Option<String>,
        images: Vec<MediaItem>,
        fallback: Option<String>,
        is_error: bool,
    },
    Standard,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DimToolView {
    pub title: String,
    pub secondary: Option<String>,
    pub summary_badges: Vec<String>,
    pub details: Vec<(&'static str, String)>,
    pub body: DimToolBody,
    pub is_error: bool,
}

impl DimToolView {
    pub fn terminal_header(&self) -> String {
        let mut out = render::safe_line(&self.title);
        if let Some(secondary) = &self.secondary {
            let clean = render::safe_line(secondary);
            if !clean.is_empty() {
                out.push(' ');
                out.push_str(&clean);
            }
        }
        if !self.summary_badges.is_empty() {
            out.push_str(" [");
            for (idx, badge) in self.summary_badges.iter().enumerate() {
                if idx > 0 {
                    out.push_str(" · ");
                }
                out.push_str(&render::safe_line(badge));
            }
            out.push(']');
        }
        out
    }

    pub fn render_terminal_body(&self) -> Option<String> {
        let mut out = String::new();
        for (idx, (label, value)) in self.details.iter().enumerate() {
            if idx > 0 {
                out.push_str("  ·  ");
            }
            let _ = write!(out, "{label}: {}", render::safe_line(value));
        }
        if !render_body_sections(&mut out, &self.body) {
            return None;
        }
        let trimmed = out.trim_end();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }
}

fn push_section(out: &mut String, sep: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push_str(sep);
    }
    out.push_str(text);
}

fn push_labeled_output(
    out: &mut String,
    output: Option<&str>,
    is_error: bool,
    ok_label: Option<&str>,
) {
    let Some(text) = output.filter(|t| !t.is_empty()) else {
        return;
    };
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    if is_error {
        out.push_str("[error]\n");
    } else if let Some(label) = ok_label {
        out.push_str(label);
    }
    out.push_str(text);
}

fn render_diff_blocks_terminal(out: &mut String, blocks: &[DiffBlock]) {
    for block in blocks {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if !block.label.is_empty() {
            let _ = writeln!(out, "--- {}", block.label);
        }
        for line in &block.lines {
            let prefix = match line.kind {
                DiffLineKind::Add => '+',
                DiffLineKind::Remove => '-',
                DiffLineKind::Context => ' ',
            };
            let _ = writeln!(out, "{prefix}{}", line.text);
        }
    }
}

fn render_questions_terminal(out: &mut String, questions: &[QuestionItem]) {
    for q in questions {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if let Some(header) = &q.header {
            let _ = write!(out, "[{header}] ");
        }
        out.push_str(&q.question);
        for opt in &q.options {
            let selected = q.answers.iter().any(|a| a == &opt.label);
            let mark = if selected { "●" } else { "○" };
            let _ = write!(out, "\n  {mark} {}", opt.label);
            if opt.recommended {
                out.push_str(" (Recommended)");
            }
            if let Some(desc) = &opt.description {
                let _ = write!(out, " — {desc}");
            }
        }
        if !q.answers.is_empty() {
            let _ = write!(out, "\n  Answer: {}", q.answers.join(", "));
        } else if let Some(label) = q.unanswered_label {
            let _ = write!(out, "\n  Status: {label}");
        }
    }
}

fn render_body_sections(out: &mut String, body: &DimToolBody) -> bool {
    match body {
        DimToolBody::Exec {
            command,
            output,
            is_error,
        } => {
            if !command.is_empty() {
                push_section(out, "\n", &format!("$ {command}"));
            }
            push_labeled_output(out, output.as_deref(), *is_error, None);
        }
        DimToolBody::FileRead {
            content,
            images,
            is_error,
            ..
        } => {
            for img in images {
                let mime = img.mime_type.as_deref().unwrap_or("image");
                push_section(out, "\n", &format!("[image: {mime}]"));
            }
            push_labeled_output(out, content.as_deref(), *is_error, None);
        }
        DimToolBody::Diff {
            blocks,
            fallback,
            is_error,
        } => {
            if blocks.is_empty() {
                push_labeled_output(out, fallback.as_deref(), *is_error, None);
            } else {
                render_diff_blocks_terminal(out, blocks);
            }
        }
        DimToolBody::FileWrite {
            content,
            output,
            is_error,
            ..
        } => {
            if let Some(text) = content {
                push_section(out, "\n\n", text);
            }
            push_labeled_output(out, output.as_deref(), *is_error, None);
        }
        DimToolBody::CodeExecution {
            code,
            output,
            is_error,
            ..
        } => {
            push_section(out, "\n\n", code);
            push_labeled_output(
                out,
                output.as_deref(),
                *is_error,
                Some("[output]\n"),
            );
        }
        DimToolBody::QuestionList { questions } => {
            render_questions_terminal(out, questions);
        }
        DimToolBody::TaskList { items } => {
            for item in items {
                let mut line = format!("{} {}", item.status.icon(), item.label);
                if let Some(detail) = &item.detail {
                    let _ = write!(line, " ({detail})");
                }
                push_section(out, "\n", &line);
            }
        }
        DimToolBody::Media {
            prompt,
            images,
            fallback,
            is_error,
        } => {
            if let Some(prompt) = prompt.as_deref().filter(|p| !p.is_empty()) {
                push_section(out, "\n\n", &format!("Prompt: {prompt}"));
            }
            for img in images {
                let mime = img.mime_type.as_deref().unwrap_or("image");
                push_section(out, "\n", &format!("[image: {mime}]"));
            }
            push_labeled_output(out, fallback.as_deref(), *is_error, None);
        }
        DimToolBody::Standard => return false,
    }
    true
}

struct BuildCtx<'a> {
    tool: &'a ToolPart,
    input: Option<&'a Map<String, Value>>,
    metadata: Option<&'a Map<String, Value>>,
    base_directory: Option<&'a str>,
    file_path: Option<String>,
    display_path: Option<String>,
    is_error: bool,
}

impl BuildCtx<'_> {
    const fn simple(
        &self,
        title: String,
        secondary: Option<String>,
        details: Vec<(&'static str, String)>,
    ) -> DimToolView {
        DimToolView {
            title,
            secondary,
            summary_badges: Vec::new(),
            details,
            body: DimToolBody::Standard,
            is_error: self.is_error,
        }
    }
}

fn build_exec_view(ctx: &BuildCtx<'_>) -> DimToolView {
    let is_bg = ctx
        .input
        .and_then(|m| m.get("runInBackground"))
        .and_then(Value::as_bool)
        == Some(true);
    let command = opt_str(ctx.input, "command")
        .or_else(|| opt_str(ctx.metadata, "command"))
        .unwrap_or_default();
    let secondary = opt_plain(ctx.input, "title")
        .or_else(|| opt_plain(ctx.input, "description"))
        .or_else(|| compact_line(&command, 96));

    let mut summary_badges = Vec::new();
    let mut details = Vec::new();
    if let Some(cwd) =
        opt_str(ctx.input, "cwd").or_else(|| opt_str(ctx.metadata, "cwd"))
        && ctx.base_directory.is_none_or(|base| {
            base.trim_end_matches(['/', '\\'])
                != cwd.trim_end_matches(['/', '\\'])
        })
    {
        details
            .push(("Workdir", relative_display_path(&cwd, ctx.base_directory)));
    }
    if let Some(code) = ctx
        .metadata
        .and_then(|m| m.get("exitCode"))
        .and_then(Value::as_i64)
    {
        details.push(("Exit code", code.to_string()));
        summary_badges.push(format!("exit {code}"));
    }
    if let Some(signal) = opt_plain(ctx.metadata, "signal") {
        details.push(("Signal", signal.clone()));
        summary_badges.push(signal);
    }
    if let Some(ms) = ctx
        .metadata
        .and_then(|m| m.get("wallTimeMs"))
        .and_then(Value::as_f64)
        && let Some(formatted) = format_wall_time(ms)
    {
        details.push(("Wall time", formatted.clone()));
        summary_badges.push(formatted);
    }
    if is_bg {
        let bg_id = ctx
            .metadata
            .and_then(|m| m.get("backgroundTask"))
            .and_then(Value::as_object)
            .and_then(|bg| opt_plain(Some(bg), "taskId"))
            .or_else(|| opt_plain(ctx.metadata, "taskId"));
        if let Some(task_id) = bg_id {
            details.push(("Task ID", task_id));
        }
    }
    let output = output_or_error_text(&ctx.tool.state, ctx.is_error);
    DimToolView {
        title: if is_bg {
            "exec · background".into()
        } else {
            "exec".into()
        },
        secondary,
        summary_badges,
        details,
        body: DimToolBody::Exec {
            command,
            output,
            is_error: ctx.is_error,
        },
        is_error: ctx.is_error,
    }
}

fn build_read_view(ctx: &BuildCtx<'_>) -> DimToolView {
    let mut details = Vec::new();
    if let Some(offset) =
        opt_i64(ctx.input, "offset").or_else(|| opt_i64(ctx.metadata, "offset"))
    {
        details.push(("Offset", offset.to_string()));
    }
    if let Some(limit) =
        opt_i64(ctx.input, "limit").or_else(|| opt_i64(ctx.metadata, "limit"))
    {
        details.push(("Lines", limit.to_string()));
    }
    if let Some(total) = opt_i64(ctx.metadata, "totalLines") {
        details.push(("Total", total.to_string()));
    }
    let images = extract_media_items(ctx.tool.state.get("output"));
    let raw_text = output_or_error_text(&ctx.tool.state, ctx.is_error);
    let content = if ctx.is_error {
        raw_text
    } else {
        raw_text.map(|t| strip_line_numbers(&t))
    };
    DimToolView {
        title: "read".into(),
        secondary: ctx.display_path.clone(),
        summary_badges: Vec::new(),
        details,
        body: DimToolBody::FileRead {
            language: ctx.file_path.as_deref().and_then(language_from_path),
            content,
            images,
            is_error: ctx.is_error,
        },
        is_error: ctx.is_error,
    }
}

fn build_write_view(ctx: &BuildCtx<'_>) -> DimToolView {
    let file_change = ctx
        .metadata
        .and_then(|m| m.get("fileChange"))
        .and_then(Value::as_object);
    let op = opt_str(ctx.metadata, "operation")
        .or_else(|| opt_str(file_change, "operation"));
    let hunks = opt_str(ctx.metadata, "hunks")
        .or_else(|| opt_str(file_change, "hunks"));
    let label = ctx
        .display_path
        .clone()
        .or_else(|| ctx.file_path.clone())
        .unwrap_or_default();
    if !ctx.is_error
        && op.as_deref() == Some("modify")
        && let Some(hunks_text) = hunks
    {
        let blocks = parse_unified_hunks(&hunks_text, &label);
        if !blocks.is_empty() {
            return DimToolView {
                title: "write".into(),
                secondary: ctx.display_path.clone(),
                summary_badges: Vec::new(),
                details: Vec::new(),
                body: DimToolBody::Diff {
                    blocks,
                    fallback: None,
                    is_error: false,
                },
                is_error: false,
            };
        }
    }
    DimToolView {
        title: "write".into(),
        secondary: ctx.display_path.clone(),
        summary_badges: Vec::new(),
        details: Vec::new(),
        body: DimToolBody::FileWrite {
            language: ctx.file_path.as_deref().and_then(language_from_path),
            content: opt_str(ctx.input, "content"),
            output: output_or_error_text(&ctx.tool.state, ctx.is_error),
            is_error: ctx.is_error,
        },
        is_error: ctx.is_error,
    }
}

fn build_edit_view(ctx: &BuildCtx<'_>) -> DimToolView {
    let label = ctx
        .display_path
        .clone()
        .or_else(|| ctx.file_path.clone())
        .unwrap_or_default();
    let (blocks, fallback) = if ctx.is_error {
        (Vec::new(), output_or_error_text(&ctx.tool.state, true))
    } else {
        let blocks = build_edit_diff_blocks(ctx.input, ctx.metadata, &label);
        let fallback = if blocks.is_empty() {
            output_or_error_text(&ctx.tool.state, false)
        } else {
            None
        };
        (blocks, fallback)
    };
    DimToolView {
        title: "edit".into(),
        secondary: ctx.display_path.clone(),
        summary_badges: Vec::new(),
        details: Vec::new(),
        body: DimToolBody::Diff {
            blocks,
            fallback,
            is_error: ctx.is_error,
        },
        is_error: ctx.is_error,
    }
}

fn build_search_view(key: String, ctx: &BuildCtx<'_>) -> DimToolView {
    let pattern =
        opt_str(ctx.input, "pattern").or_else(|| opt_str(ctx.input, "query"));
    let path = opt_str(ctx.input, "path")
        .map(|p| relative_display_path(&p, ctx.base_directory));
    let mut details = Vec::new();
    let mut summary_badges = Vec::new();
    if let Some(p) = &path {
        details.push(("Path", p.clone()));
    }
    if let Some(inc) =
        opt_plain(ctx.input, "include").or_else(|| opt_plain(ctx.input, "glob"))
    {
        details.push(("Include", inc));
    }
    if let Some(matches) = opt_i64(ctx.metadata, "totalMatches") {
        details.push(("Matches", matches.to_string()));
        summary_badges.push(format!("{matches} matches"));
    }
    if let Some(files) = opt_i64(ctx.metadata, "totalFiles")
        .or_else(|| opt_i64(ctx.metadata, "numFiles"))
    {
        details.push(("Files", files.to_string()));
        if summary_badges.is_empty() {
            summary_badges.push(format!("{files} files"));
        }
    }
    DimToolView {
        title: key,
        secondary: pattern.or(path),
        summary_badges,
        details,
        body: DimToolBody::Standard,
        is_error: ctx.is_error,
    }
}

fn build_ask_user_view(ctx: &BuildCtx<'_>) -> DimToolView {
    let questions = build_ask_user_questions(ctx.input, ctx.metadata);
    if questions.is_empty() {
        return ctx.simple(
            "ask_user".into(),
            default_secondary(ctx.tool),
            Vec::new(),
        );
    }
    let timed_out =
        opt_str(ctx.metadata, "code").as_deref() == Some("ask_user_timed_out");
    let declined = ctx
        .metadata
        .and_then(|m| m.get("declined"))
        .and_then(Value::as_bool)
        == Some(true);
    let answered: Vec<String> = questions
        .iter()
        .filter(|q| !q.answers.is_empty())
        .take(2)
        .map(|q| q.answers.join(", "))
        .collect();
    let secondary = if timed_out {
        Some("Timed out".into())
    } else if declined {
        Some("Declined".into())
    } else if !answered.is_empty() {
        Some(answered.join(" · "))
    } else {
        Some(format!(
            "{} {}",
            questions.len(),
            if questions.len() == 1 {
                "question"
            } else {
                "questions"
            }
        ))
    };
    DimToolView {
        title: "ask_user".into(),
        secondary,
        summary_badges: Vec::new(),
        details: Vec::new(),
        body: DimToolBody::QuestionList { questions },
        is_error: ctx.is_error,
    }
}

fn build_agent_view(ctx: &BuildCtx<'_>) -> DimToolView {
    let action = opt_plain(ctx.input, "action").map(|s| s.to_ascii_lowercase());
    let profile = ctx
        .input
        .and_then(|m| m.get("profile"))
        .and_then(Value::as_object);
    let agent_name = opt_plain(profile, "name")
        .or_else(|| opt_plain(ctx.input, "agentId"))
        .or_else(|| ctx.tool.nickname.clone());
    let task_title = opt_plain(ctx.input, "title")
        .or_else(|| compact_opt_str(ctx.input, "prompt", 96));
    let model = opt_plain(ctx.input, "modelId")
        .or_else(|| {
            profile
                .and_then(|p| p.get("model"))
                .and_then(Value::as_object)
                .and_then(|m| opt_plain(Some(m), "modelId"))
        })
        .or_else(|| opt_plain(ctx.metadata, "modelId"));
    let session_id = opt_plain(ctx.metadata, "sessionId")
        .or_else(|| opt_plain(ctx.metadata, "memberSessionId"))
        .or_else(|| ctx.tool.subagent_id.clone());
    let status = opt_plain(ctx.metadata, "status");
    let mut details = Vec::new();
    if let Some(name) = &agent_name {
        details.push(("Agent", name.clone()));
    }
    if let Some(m) = model {
        details.push(("Model", m));
    }
    if let Some(st) = status {
        details.push(("Status", st));
    }
    if let Some(sid) = session_id {
        details.push(("Session ID", sid));
    }
    let title = match action {
        Some(act) => format!("agent · {act}"),
        None => "agent".into(),
    };
    ctx.simple(title, join_nonempty([agent_name, task_title]), details)
}

fn build_misc_view(key: String, ctx: &BuildCtx<'_>) -> DimToolView {
    match key.as_str() {
        "exec_stop" => {
            let task_id = opt_plain(ctx.input, "taskId")
                .or_else(|| opt_plain(ctx.metadata, "task_id"));
            let status = opt_plain(ctx.metadata, "status");
            let mut details = Vec::new();
            if let Some(id) = &task_id {
                details.push(("Task ID", id.clone()));
            }
            if let Some(st) = &status {
                details.push(("Status", st.clone()));
            }
            ctx.simple(
                "exec_stop".into(),
                join_nonempty([task_id, status]),
                details,
            )
        }
        "member_approval_allow" | "member_approval_reject" => ctx.simple(
            key,
            opt_plain(ctx.input, "reason")
                .or_else(|| opt_plain(ctx.input, "approvalId")),
            Vec::new(),
        ),
        "skill" => {
            let name = opt_plain(ctx.input, "skill_name")
                .or_else(|| opt_plain(ctx.input, "name"))
                .map(|n| relative_display_path(&n, ctx.base_directory));
            ctx.simple("skill".into(), name, Vec::new())
        }
        "web_search" | "websearch" => ctx.simple(
            "web_search".into(),
            opt_plain(ctx.input, "query")
                .or_else(|| opt_plain(ctx.input, "search_query"))
                .or_else(|| default_secondary(ctx.tool)),
            Vec::new(),
        ),
        "web_fetch" | "webfetch" => ctx.simple(
            "web_fetch".into(),
            opt_plain(ctx.input, "url").or_else(|| default_secondary(ctx.tool)),
            Vec::new(),
        ),
        "branch" => {
            let title = match opt_plain(ctx.input, "action") {
                Some(act) => format!("branch · {act}"),
                None => "branch".into(),
            };
            let target = opt_plain(ctx.input, "title")
                .or_else(|| opt_plain(ctx.input, "branch"))
                .or_else(|| compact_opt_str(ctx.input, "prompt", 96));
            ctx.simple(title, target, Vec::new())
        }
        "goal_update" => ctx.simple(
            "goal_update".into(),
            opt_plain(ctx.input, "title")
                .or_else(|| opt_plain(ctx.input, "status"))
                .or_else(|| compact_opt_str(ctx.input, "goal", 96)),
            Vec::new(),
        ),
        "recall" => ctx.simple(
            "recall".into(),
            opt_plain(ctx.input, "about")
                .or_else(|| opt_plain(ctx.input, "id"))
                .or_else(|| opt_plain(ctx.input, "query"))
                .or_else(|| opt_plain(ctx.input, "turnId")),
            Vec::new(),
        ),
        "wait" => {
            let reason = opt_plain(ctx.metadata, "reason");
            let waited = ctx
                .metadata
                .and_then(|m| m.get("waitedMs"))
                .and_then(Value::as_f64)
                .and_then(format_wall_time);
            let secondary = match (reason.as_deref(), waited.as_deref()) {
                (Some("timeout"), Some(w)) => Some(format!("Timed out ({w})")),
                _ => reason.or_else(|| opt_plain(ctx.input, "taskId")),
            };
            let details =
                waited.map(|w| vec![("Duration", w)]).unwrap_or_default();
            ctx.simple("wait".into(), secondary, details)
        }
        "request_resource_access" => {
            let details = opt_plain(ctx.input, "reason")
                .map(|r| vec![("Reason", r)])
                .unwrap_or_default();
            ctx.simple(
                "request_resource_access".into(),
                join_nonempty([
                    opt_plain(ctx.input, "mode"),
                    ctx.display_path.clone(),
                ]),
                details,
            )
        }
        "browser" => ctx.simple(
            "browser".into(),
            join_nonempty([
                opt_plain(ctx.input, "action"),
                opt_plain(ctx.input, "url"),
            ])
            .or_else(|| default_secondary(ctx.tool)),
            Vec::new(),
        ),
        "plugin" | "schedule" | "events" | "settings" => {
            let title = match opt_plain(ctx.input, "action")
                .or_else(|| opt_plain(ctx.input, "op"))
            {
                Some(act) => format!("{key} · {act}"),
                None => key,
            };
            let target = opt_plain(ctx.input, "name")
                .or_else(|| opt_plain(ctx.input, "id"))
                .or_else(|| opt_plain(ctx.input, "key"));
            ctx.simple(title, target, Vec::new())
        }
        _ => ctx.simple(
            ctx.tool.tool.clone(),
            default_secondary(ctx.tool),
            Vec::new(),
        ),
    }
}

pub fn build_view(
    tool: &ToolPart,
    base_directory: Option<&str>,
) -> DimToolView {
    let key = tool.tool.trim().to_ascii_lowercase();
    let input = tool.state.get("input").and_then(Value::as_object);
    let metadata = tool.state.get("metadata").and_then(Value::as_object);
    let file_path = get_file_path(input, metadata);
    let display_path = file_path
        .as_deref()
        .map(|p| relative_display_path(p, base_directory));
    let ctx = BuildCtx {
        tool,
        input,
        metadata,
        base_directory,
        file_path,
        display_path,
        is_error: is_tool_error(tool),
    };

    match key.as_str() {
        "exec" | "exec_command" | "run_command" | "bash" => {
            build_exec_view(&ctx)
        }
        "read" | "read_file" | "cat" => build_read_view(&ctx),
        "write" | "write_file" => build_write_view(&ctx),
        "edit" | "edit_file" => build_edit_view(&ctx),
        "grep" | "rg" | "glob" | "list_files" => build_search_view(key, &ctx),
        "ask_user" | "ask_user_question" | "askuserquestion" => {
            build_ask_user_view(&ctx)
        }
        "run_js" => {
            let code = opt_str(ctx.input, "code")
                .or_else(|| opt_str(ctx.input, "script"))
                .unwrap_or_default();
            let secondary = opt_plain(ctx.input, "title")
                .or_else(|| compact_opt_str(ctx.input, "description", 96))
                .or_else(|| compact_line(&code, 96));
            DimToolView {
                title: "run_js".into(),
                secondary,
                summary_badges: Vec::new(),
                details: Vec::new(),
                body: DimToolBody::CodeExecution {
                    language: "javascript",
                    code,
                    output: output_or_error_text(&ctx.tool.state, ctx.is_error),
                    is_error: ctx.is_error,
                },
                is_error: ctx.is_error,
            }
        }
        "agent" => build_agent_view(&ctx),
        "todo_write" | "todowrite" => {
            let raw_todos = ctx
                .input
                .and_then(|m| m.get("todos").or_else(|| m.get("items")))
                .or_else(|| ctx.metadata.and_then(|m| m.get("todos")))
                .and_then(Value::as_array);
            if let Some(todos) = raw_todos {
                let (items, summary) = summarize_todos(todos);
                DimToolView {
                    title: key,
                    secondary: summary,
                    summary_badges: Vec::new(),
                    details: Vec::new(),
                    body: DimToolBody::TaskList { items },
                    is_error: ctx.is_error,
                }
            } else {
                ctx.simple(key, default_secondary(ctx.tool), Vec::new())
            }
        }
        "generate_image" => {
            let prompt = opt_str(ctx.input, "prompt");
            let images = extract_media_items(ctx.tool.state.get("output"));
            let fallback = if images.is_empty() || ctx.is_error {
                output_or_error_text(&ctx.tool.state, ctx.is_error)
            } else {
                None
            };
            DimToolView {
                title: "generate_image".into(),
                secondary: prompt
                    .as_deref()
                    .and_then(|p| compact_line(p, 96))
                    .or_else(|| default_secondary(ctx.tool)),
                summary_badges: Vec::new(),
                details: Vec::new(),
                body: DimToolBody::Media {
                    prompt,
                    images,
                    fallback,
                    is_error: ctx.is_error,
                },
                is_error: ctx.is_error,
            }
        }
        _ => build_misc_view(key, &ctx),
    }
}

fn is_tool_error(tool: &ToolPart) -> bool {
    let status = tool
        .state
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("");
    status.eq_ignore_ascii_case("error")
        || status.eq_ignore_ascii_case("failed")
        || tool.state.get("isError").and_then(Value::as_bool) == Some(true)
        || tool.state.get("is_error").and_then(Value::as_bool) == Some(true)
        || tool
            .state
            .get("error")
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
}

fn default_secondary(tool: &ToolPart) -> Option<String> {
    let title = render::safe_line(&tool.title);
    let name = render::safe_line(&tool.tool);
    (!title.is_empty() && title != name).then_some(title)
}

fn opt_str(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    map?.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn opt_plain(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    value_to_plain(map?.get(key)?)
}

fn value_to_plain(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn opt_i64(map: Option<&Map<String, Value>>, key: &str) -> Option<i64> {
    let v = map?.get(key)?;
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "Line offsets and counts fit well inside i64"
    )]
    v.as_f64()
        .filter(|n| n.is_finite() && n.fract() == 0.0)
        .map(|n| n as i64)
}

fn compact_line(raw: &str, max_chars: usize) -> Option<String> {
    let first = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let clean = render::safe_line_limit(first, max_chars);
    (!clean.is_empty()).then_some(clean)
}

fn compact_opt_str(
    map: Option<&Map<String, Value>>,
    key: &str,
    max_chars: usize,
) -> Option<String> {
    let raw = map?.get(key)?.as_str()?;
    compact_line(raw, max_chars)
}

fn join_nonempty<const N: usize>(parts: [Option<String>; N]) -> Option<String> {
    let items: Vec<String> = parts
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    (!items.is_empty()).then(|| items.join(" · "))
}

fn format_wall_time(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms < 0.0 {
        return None;
    }
    if ms < 1000.0 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "Bounded to [0, 1000)"
        )]
        return Some(format!("{} ms", ms.round() as u64));
    }
    let seconds = ms / 1000.0;
    if ms < 10_000.0 {
        Some(format!("{seconds:.1} s"))
    } else {
        Some(format!("{seconds:.0} s"))
    }
}

fn get_file_path(
    input: Option<&Map<String, Value>>,
    metadata: Option<&Map<String, Value>>,
) -> Option<String> {
    for key in ["path", "file_path", "filePath", "target_file", "filename"] {
        if let Some(p) = opt_str(input, key) {
            return Some(p);
        }
    }
    opt_str(metadata, "path")
}

fn relative_display_path(path: &str, base_directory: Option<&str>) -> String {
    let trimmed = path.trim();
    let Some(base) = base_directory
        .map(|b| b.trim().trim_end_matches(['/', '\\']))
        .filter(|b| !b.is_empty())
    else {
        return trimmed.to_owned();
    };
    let norm_path = trimmed.replace('\\', "/");
    let norm_base = base.replace('\\', "/");
    if norm_path == norm_base {
        return ".".into();
    }
    if let Some(rest) = norm_path.strip_prefix(&norm_base)
        && let Some(rel) = rest.strip_prefix('/')
        && !rel.is_empty()
    {
        return rel.to_owned();
    }
    trimmed.to_owned()
}

fn output_or_error_text(
    state: &Map<String, Value>,
    is_error: bool,
) -> Option<String> {
    let primary = if is_error {
        state.get("error").or_else(|| state.get("output"))
    } else {
        state.get("output").or_else(|| state.get("error"))
    }?;
    value_to_display_text(primary)
}

fn value_to_display_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => (!text.is_empty()).then(|| text.clone()),
        Value::Array(items) => {
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|item| {
                    if item["type"].as_str() == Some("text") {
                        item["text"].as_str()
                    } else {
                        item.as_str()
                    }
                })
                .filter(|s| !s.is_empty())
                .collect();
            if !texts.is_empty() {
                return Some(texts.join("\n"));
            }
            if items
                .iter()
                .all(|item| item["type"].as_str() == Some("image"))
            {
                return None;
            }
            serde_json::to_string_pretty(value).ok()
        }
        other => serde_json::to_string_pretty(other).ok(),
    }
}

fn extract_media_items(value: Option<&Value>) -> Vec<MediaItem> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut media = Vec::new();
    for item in items {
        if item["type"].as_str() != Some("image") {
            continue;
        }
        let mime_type = item["mimeType"]
            .as_str()
            .or_else(|| item["mime_type"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let data = item["data"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let url = item["url"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        media.push(MediaItem {
            mime_type,
            data,
            url,
        });
    }
    media
}

fn strip_line_number_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = &trimmed[digits..];
    if let Some(after) = rest.strip_prefix('|') {
        return Some(after);
    }
    if let Some(after) = rest.strip_prefix('→') {
        return Some(after);
    }
    if let Some(after) = rest.strip_prefix('\t') {
        return Some(after);
    }
    None
}

fn strip_line_numbers(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let non_empty: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if non_empty.is_empty()
        || !non_empty
            .iter()
            .all(|line| strip_line_number_prefix(line).is_some())
    {
        return text.to_owned();
    }
    lines
        .into_iter()
        .map(|line| strip_line_number_prefix(line).unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_unified_hunks(hunks: &str, label: &str) -> Vec<DiffBlock> {
    if hunks.trim().is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for line in hunks.lines() {
        let item = if let Some(rest) = line.strip_prefix('+')
            && !line.starts_with("+++ ")
        {
            DiffLine {
                kind: DiffLineKind::Add,
                text: rest.to_owned(),
            }
        } else if let Some(rest) = line.strip_prefix('-')
            && !line.starts_with("--- ")
        {
            DiffLine {
                kind: DiffLineKind::Remove,
                text: rest.to_owned(),
            }
        } else if let Some(rest) = line.strip_prefix(' ') {
            DiffLine {
                kind: DiffLineKind::Context,
                text: rest.to_owned(),
            }
        } else {
            DiffLine {
                kind: DiffLineKind::Context,
                text: line.to_owned(),
            }
        };
        lines.push(item);
    }
    if lines.is_empty() {
        Vec::new()
    } else {
        vec![DiffBlock {
            label: label.to_owned(),
            lines,
        }]
    }
}

fn diff_from_old_new(label: &str, old: &str, new: &str) -> Option<DiffBlock> {
    if old.is_empty() && new.is_empty() {
        return None;
    }
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let prefix = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(a, b)| a == b)
        .count();
    let max_suffix = (old_lines.len() - prefix).min(new_lines.len() - prefix);
    let suffix = old_lines
        .iter()
        .rev()
        .zip(new_lines.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a == b)
        .count();

    let mut lines = Vec::new();
    let ctx_start = prefix.saturating_sub(2);
    for line in &old_lines[ctx_start..prefix] {
        lines.push(DiffLine {
            kind: DiffLineKind::Context,
            text: (*line).to_owned(),
        });
    }
    for line in &old_lines[prefix..old_lines.len() - suffix] {
        lines.push(DiffLine {
            kind: DiffLineKind::Remove,
            text: (*line).to_owned(),
        });
    }
    for line in &new_lines[prefix..new_lines.len() - suffix] {
        lines.push(DiffLine {
            kind: DiffLineKind::Add,
            text: (*line).to_owned(),
        });
    }
    let tail_start = new_lines.len() - suffix;
    let tail_end = (tail_start + 2).min(new_lines.len());
    for line in &new_lines[tail_start..tail_end] {
        lines.push(DiffLine {
            kind: DiffLineKind::Context,
            text: (*line).to_owned(),
        });
    }
    (!lines.is_empty()).then(|| DiffBlock {
        label: label.to_owned(),
        lines,
    })
}

fn build_edit_diff_blocks(
    input: Option<&Map<String, Value>>,
    metadata: Option<&Map<String, Value>>,
    label: &str,
) -> Vec<DiffBlock> {
    let file_change = metadata
        .and_then(|m| m.get("fileChange"))
        .and_then(Value::as_object);
    if let Some(hunks) = opt_str(metadata, "hunks")
        .or_else(|| opt_str(file_change, "hunks"))
        .or_else(|| opt_str(metadata, "diff"))
    {
        let parsed = parse_unified_hunks(&hunks, label);
        if !parsed.is_empty() {
            return parsed;
        }
    }

    if let Some(edits) =
        input.and_then(|m| m.get("edits")).and_then(Value::as_array)
    {
        let mut blocks = Vec::new();
        for entry in edits {
            let edit = entry.as_object();
            let old = opt_str(edit, "oldText")
                .or_else(|| opt_str(edit, "old_string"))
                .unwrap_or_default();
            let new = opt_str(edit, "newText")
                .or_else(|| opt_str(edit, "new_string"))
                .unwrap_or_default();
            if let Some(block) = diff_from_old_new(label, &old, &new) {
                blocks.push(block);
            }
        }
        if !blocks.is_empty() {
            return blocks;
        }
    }

    let old = opt_str(input, "oldText")
        .or_else(|| opt_str(input, "old_string"))
        .unwrap_or_default();
    let new = opt_str(input, "newText")
        .or_else(|| opt_str(input, "new_string"))
        .unwrap_or_default();
    diff_from_old_new(label, &old, &new).into_iter().collect()
}

fn read_ask_user_answers(
    metadata: Option<&Map<String, Value>>,
) -> HashMap<String, Vec<String>> {
    let mut answers = HashMap::new();
    let Some(raw) = metadata.and_then(|m| m.get("answers")) else {
        return answers;
    };
    if let Some(items) = raw.as_array() {
        for entry in items {
            let item = entry.as_object();
            let Some(id) = opt_plain(item, "questionId")
                .or_else(|| opt_plain(item, "question_id"))
            else {
                continue;
            };
            let mut combined: Vec<String> = item
                .and_then(|m| m.get("selected"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(value_to_plain)
                .collect();
            if let Some(custom) = opt_plain(item, "custom") {
                combined.push(custom);
            }
            if !combined.is_empty() {
                answers.insert(id, combined);
            }
        }
        return answers;
    }
    if let Some(map) = raw.as_object() {
        for (key, value) in map {
            if let Some(arr) = value.as_array() {
                let vals: Vec<String> =
                    arr.iter().filter_map(value_to_plain).collect();
                if !vals.is_empty() {
                    answers.insert(key.clone(), vals);
                }
            } else if let Some(text) = value_to_plain(value) {
                answers.insert(key.clone(), vec![text]);
            }
        }
    }
    answers
}

fn build_ask_user_questions(
    input: Option<&Map<String, Value>>,
    metadata: Option<&Map<String, Value>>,
) -> Vec<QuestionItem> {
    let Some(raw_questions) = input
        .and_then(|m| m.get("questions").or_else(|| m.get("items")))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let answers = read_ask_user_answers(metadata);
    let declined = metadata
        .and_then(|m| m.get("declined"))
        .and_then(Value::as_bool)
        == Some(true);
    let timed_out =
        opt_str(metadata, "code").as_deref() == Some("ask_user_timed_out");

    let mut out = Vec::new();
    for (index, entry) in raw_questions.iter().enumerate() {
        let item = entry.as_object();
        let Some(question) = opt_str(item, "question") else {
            continue;
        };
        let header = opt_str(item, "header");
        let id = opt_plain(item, "id")
            .or_else(|| opt_plain(item, "questionId"))
            .or_else(|| opt_plain(item, "question_id"))
            .unwrap_or_else(|| (index + 1).to_string());
        let mut options = Vec::new();
        for opt in item
            .and_then(|m| m.get("options"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let opt_map = opt.as_object();
            let Some(raw_label) = opt_str(opt_map, "label") else {
                continue;
            };
            let (label, had_suffix) = strip_recommended_suffix(&raw_label);
            let recommended = had_suffix
                || opt_map
                    .and_then(|m| m.get("recommended"))
                    .and_then(Value::as_bool)
                    == Some(true);
            options.push(QuestionOption {
                label,
                description: opt_str(opt_map, "description"),
                recommended,
            });
        }
        let matched = answers
            .get(&id)
            .or_else(|| header.as_ref().and_then(|h| answers.get(h)))
            .cloned()
            .unwrap_or_default();
        let unanswered_label = if matched.is_empty() {
            if timed_out {
                Some("Timed out")
            } else if declined {
                Some("Declined")
            } else {
                None
            }
        } else {
            None
        };
        out.push(QuestionItem {
            header,
            question,
            options,
            answers: matched,
            unanswered_label,
        });
    }
    out
}

fn strip_recommended_suffix(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    if trimmed.len() >= 13 {
        let suffix_start = trimmed.len() - 13;
        if trimmed.is_char_boundary(suffix_start)
            && trimmed[suffix_start..].eq_ignore_ascii_case("(recommended)")
        {
            return (trimmed[..suffix_start].trim_end().to_owned(), true);
        }
    }
    (trimmed.to_owned(), false)
}

fn summarize_todos(raw: &[Value]) -> (Vec<TaskItem>, Option<String>) {
    let mut order: Vec<TaskStatus> = Vec::new();
    let mut counts: HashMap<TaskStatus, usize> = HashMap::new();
    let mut items = Vec::with_capacity(raw.len());

    for entry in raw {
        let item = entry.as_object();
        let raw_status = opt_str(item, "status")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let status = match raw_status.as_str() {
            "completed" | "done" => TaskStatus::Completed,
            "in_progress" => TaskStatus::InProgress,
            "error" | "failed" => TaskStatus::Error,
            _ => TaskStatus::Pending,
        };
        if !counts.contains_key(&status) {
            order.push(status);
        }
        *counts.entry(status).or_insert(0) += 1;
        let label = opt_str(item, "content")
            .or_else(|| opt_str(item, "title"))
            .unwrap_or_else(|| "Untitled task".into());
        let detail = if raw_status == "cancelled" {
            Some(raw_status)
        } else {
            opt_str(item, "priority").or_else(|| opt_str(item, "activeForm"))
        };
        items.push(TaskItem {
            label,
            status,
            detail,
        });
    }

    let summary = order
        .into_iter()
        .map(|status| format!("{} {}", counts[&status], status.as_str()))
        .collect::<Vec<_>>()
        .join(" · ");
    (items, (!summary.is_empty()).then_some(summary))
}

fn language_from_path(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "mts" | "cts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "jsx" => Some("jsx"),
        "py" => Some("python"),
        "go" => Some("go"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "md" => Some("markdown"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "sql" => Some("sql"),
        "html" | "htm" => Some("html"),
        "css" => Some("css"),
        "swift" => Some("swift"),
        "java" => Some("java"),
        "c" | "h" => Some("c"),
        "cc" | "cpp" | "cxx" | "hpp" => Some("cpp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_tool(name: &str, state: &Value) -> ToolPart {
        ToolPart {
            subagent_type: None,
            tool: name.into(),
            call_id: "call-1".into(),
            title: name.into(),
            state: state.as_object().unwrap().clone(),
            time_created: 0,
            nickname: None,
            subagent_id: None,
        }
    }

    #[test]
    fn builds_exec_and_read_and_edit_diff_views() {
        let exec = make_tool(
            "exec",
            &json!({
                "status": "completed",
                "input": {
                    "command": "cargo test",
                    "title": "Run tests",
                    "cwd": "/repo/sub",
                    "runInBackground": true
                },
                "output": "ok",
                "metadata": {
                    "exitCode": 0,
                    "wallTimeMs": 1250,
                    "backgroundTask": { "taskId": "bg-42" }
                }
            }),
        );
        let view = build_view(&exec, Some("/repo"));
        assert_eq!(view.title, "exec · background");
        assert_eq!(view.secondary.as_deref(), Some("Run tests"));
        assert_eq!(view.summary_badges, vec!["exit 0", "1.2 s"]);
        assert!(view.details.contains(&("Workdir", "sub".into())));
        assert!(view.details.contains(&("Task ID", "bg-42".into())));

        let read = make_tool(
            "read",
            &json!({
                "status": "completed",
                "input": { "path": "/repo/src/lib.rs", "offset": 10, "limit": 20 },
                "output": "10|pub fn hi() {}\n11|pub fn bye() {}",
                "metadata": { "totalLines": 100 }
            }),
        );
        let read_view = build_view(&read, Some("/repo"));
        assert_eq!(read_view.secondary.as_deref(), Some("src/lib.rs"));
        assert!(matches!(
            read_view.body,
            DimToolBody::FileRead {
                language: Some("rust"),
                content: Some(ref c),
                ..
            } if c == "pub fn hi() {}\npub fn bye() {}"
        ));

        let edit = make_tool(
            "edit",
            &json!({
                "status": "completed",
                "input": { "path": "/repo/src/lib.rs" },
                "metadata": {
                    "fileChange": {
                        "hunks": "@@ -1,1 +1,1 @@\n-old\n+new"
                    }
                }
            }),
        );
        let edit_view = build_view(&edit, Some("/repo"));
        assert!(matches!(
            edit_view.body,
            DimToolBody::Diff { ref blocks, .. }
                if blocks.len() == 1
                    && blocks[0].lines.iter().any(|l| l.kind == DiffLineKind::Remove && l.text == "old")
                    && blocks[0].lines.iter().any(|l| l.kind == DiffLineKind::Add && l.text == "new")
        ));
    }

    #[test]
    fn builds_ask_user_todo_and_agent_views() {
        let ask = make_tool(
            "ask_user",
            &json!({
                "status": "completed",
                "input": {
                    "questions": [{
                        "id": "q1",
                        "header": "Mode",
                        "question": "Pick mode",
                        "options": [
                            { "label": "Fast (Recommended)", "description": "Quick run" },
                            { "label": "Full" }
                        ]
                    }]
                },
                "metadata": {
                    "answers": [{ "questionId": "q1", "selected": ["Fast"], "custom": "with flags" }]
                }
            }),
        );
        let ask_view = build_view(&ask, None);
        assert_eq!(ask_view.secondary.as_deref(), Some("Fast, with flags"));
        assert!(matches!(
            ask_view.body,
            DimToolBody::QuestionList { ref questions }
                if questions[0].options[0].recommended && questions[0].answers == vec!["Fast", "with flags"]
        ));

        let todo = make_tool(
            "todo_write",
            &json!({
                "status": "completed",
                "input": {
                    "todos": [
                        { "content": "Parse DB", "status": "completed" },
                        { "content": "Render UI", "status": "in_progress", "priority": "high" }
                    ]
                }
            }),
        );
        let todo_view = build_view(&todo, None);
        assert_eq!(
            todo_view.secondary.as_deref(),
            Some("1 completed · 1 in_progress")
        );

        let agent = make_tool(
            "agent",
            &json!({
                "status": "completed",
                "input": { "action": "spawn", "title": "Check tests", "profile": { "name": "QA" } },
                "metadata": { "sessionId": "child-1", "status": "completed" }
            }),
        );
        let agent_view = build_view(&agent, None);
        assert_eq!(agent_view.title, "agent · spawn");
        assert_eq!(agent_view.secondary.as_deref(), Some("QA · Check tests"));
        assert!(
            agent_view
                .details
                .contains(&("Session ID", "child-1".into()))
        );
    }
}
