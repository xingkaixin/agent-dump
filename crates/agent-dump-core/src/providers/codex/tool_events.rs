use crate::providers::text::clean;
use crate::session::{ImagePart, Message, Part, ToolPart};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;

type Position = (usize, usize);

#[derive(Clone, PartialEq, Eq, Hash)]
enum PendingKind {
    Bash,
    Patch,
    ViewImage,
    ImageGeneration,
    WebSearch,
    Mcp { server: String, tool: String },
}

#[derive(Clone)]
struct PendingTool {
    kind: PendingKind,
    position: Position,
}

#[derive(Clone)]
struct ExecScope {
    call_id: String,
    message: usize,
    placeholder: Option<usize>,
    decoded: Vec<Position>,
    view_images: Vec<Position>,
    structured_events: bool,
    yielded_session_ids: Vec<String>,
    yielded_mentions_session: bool,
}

pub struct ExecFinish {
    pub message: usize,
    pub had_structured_events: bool,
}

impl ExecScope {
    fn note_yield_output(&mut self, output: &Value) {
        for id in extract_session_ids(output) {
            if !self.yielded_session_ids.contains(&id) {
                self.yielded_session_ids.push(id);
            }
        }
        if !self.yielded_session_ids.is_empty()
            || output_mentions_session(output)
        {
            self.yielded_mentions_session = true;
        }
    }
}

#[derive(Clone)]
struct BackgroundBash {
    process_ids: Vec<String>,
    exact_pool: bool,
    cmd: Option<String>,
    position: Position,
}

#[derive(Default)]
struct PendingIndex {
    entries: Vec<Option<PendingTool>>,
    by_pos: HashMap<Position, usize>,
    by_kind: HashMap<PendingKind, VecDeque<usize>>,
    exact_bash: HashMap<String, VecDeque<usize>>,
    unresolved_bash: VecDeque<usize>,
    exact_view_image: HashMap<String, VecDeque<usize>>,
    unresolved_view_image: VecDeque<usize>,
    exact_mcp: HashMap<(PendingKind, u64), VecDeque<usize>>,
    mcp_loose: HashMap<PendingKind, VecDeque<usize>>,
}

impl PendingIndex {
    fn insert(
        &mut self,
        kind: PendingKind,
        position: Position,
        messages: &[Message],
    ) {
        let id = self.entries.len();
        let args = messages
            .get(position.0)
            .and_then(|m| m.parts.get(position.1))
            .and_then(|part| match part {
                Part::Tool(tool) => tool_args(tool),
                _ => None,
            });
        match &kind {
            PendingKind::Bash => {
                if let Some(cmd) = args
                    .and_then(|v| v["cmd"].as_str())
                    .filter(|cmd| !cmd.is_empty())
                {
                    self.exact_bash
                        .entry(cmd.to_owned())
                        .or_default()
                        .push_back(id);
                }
                let unresolved = match args {
                    None | Some(Value::Null) => true,
                    Some(Value::Object(map)) => map
                        .get("cmd")
                        .and_then(Value::as_str)
                        .is_none_or(|cmd| cmd.is_empty() || cmd.contains("${")),
                    _ => false,
                };
                if unresolved {
                    self.unresolved_bash.push_back(id);
                }
            }
            PendingKind::ViewImage => {
                if let Some(path) = args
                    .and_then(|v| v["path"].as_str())
                    .map(strip_file_uri)
                    .filter(|path| !path.is_empty())
                {
                    self.exact_view_image
                        .entry(path)
                        .or_default()
                        .push_back(id);
                }
                let unresolved = match args {
                    None | Some(Value::Null) => true,
                    Some(Value::Object(map)) => {
                        map.get("path").and_then(Value::as_str).is_none_or(
                            |path| path.is_empty() || path.contains("${"),
                        )
                    }
                    _ => false,
                };
                if unresolved {
                    self.unresolved_view_image.push_back(id);
                }
            }
            PendingKind::Mcp { .. } => {
                if let Some(args) = args {
                    self.exact_mcp
                        .entry((kind.clone(), value_hash(args)))
                        .or_default()
                        .push_back(id);
                }
                if matches!(args, None | Some(Value::Null | Value::Object(_))) {
                    self.mcp_loose
                        .entry(kind.clone())
                        .or_default()
                        .push_back(id);
                }
            }
            PendingKind::Patch
            | PendingKind::ImageGeneration
            | PendingKind::WebSearch => {
                self.by_kind.entry(kind.clone()).or_default().push_back(id);
            }
        }
        self.entries.push(Some(PendingTool { kind, position }));
        if let Some(old) = self.by_pos.insert(position, id) {
            self.entries[old] = None;
        }
    }

    fn evict_position(&mut self, pos: Position) {
        if let Some(id) = self.by_pos.remove(&pos) {
            self.entries[id] = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn take_match(
        &mut self,
        pending_background_bash: &[BackgroundBash],
        incoming_pid: Option<&str>,
        kind: &PendingKind,
        part: &Part,
        messages: &[Message],
        active_decoded: Option<&[Position]>,
        exact_only: bool,
    ) -> Option<Position> {
        let Part::Tool(incoming) = part else {
            return None;
        };
        let incoming_args = tool_args(incoming);
        let bound_different_pid = |pos: Position| {
            incoming_pid.is_some_and(|pid| {
                pending_background_bash.iter().any(|bg| {
                    bg.position == pos
                        && bg.exact_pool
                        && !bg.process_ids.is_empty()
                        && !bg.process_ids.iter().any(|bound| bound == pid)
                })
            })
        };

        if let Some(decoded) = active_decoded.filter(|d| !d.is_empty()) {
            let mut best: Option<(usize, Position)> = None;
            let mut stale = Vec::new();
            for &pos in decoded {
                let Some(&id) = self.by_pos.get(&pos) else {
                    continue;
                };
                let Some(entry) = self.entries[id].as_ref() else {
                    continue;
                };
                if !is_running(messages, pos) {
                    stale.push((id, pos));
                    continue;
                }
                if entry.kind != *kind
                    || bound_different_pid(pos)
                    || best.is_some_and(|(best_id, _)| id >= best_id)
                {
                    continue;
                }
                let matched = if exact_only {
                    exact_input_match(
                        kind,
                        &messages[pos.0].parts[pos.1],
                        incoming_args,
                    )
                } else {
                    loose_input_match(
                        kind,
                        &messages[pos.0].parts[pos.1],
                        incoming_args,
                        true,
                    )
                };
                if matched {
                    best = Some((id, pos));
                }
            }
            for (id, pos) in stale {
                self.entries[id] = None;
                self.by_pos.remove(&pos);
            }
            if let Some((id, pos)) = best {
                self.entries[id] = None;
                self.by_pos.remove(&pos);
                return Some(pos);
            }
        }

        if exact_only {
            match kind {
                PendingKind::Bash => {
                    let cmd = incoming_args
                        .and_then(|v| v["cmd"].as_str())
                        .filter(|c| !c.is_empty())?;
                    let deque = self.exact_bash.get_mut(cmd)?;
                    let matched = take_from_deque(
                        deque,
                        &mut self.entries,
                        &mut self.by_pos,
                        messages,
                        |pos| {
                            !bound_different_pid(pos)
                                && exact_input_match(
                                    kind,
                                    &messages[pos.0].parts[pos.1],
                                    incoming_args,
                                )
                        },
                    );
                    if deque.is_empty() {
                        self.exact_bash.remove(cmd);
                    }
                    matched
                }
                PendingKind::ViewImage => {
                    let path = incoming_args
                        .and_then(|v| v["path"].as_str())
                        .filter(|p| !p.is_empty())?;
                    let deque = self.exact_view_image.get_mut(path)?;
                    let matched = take_from_deque(
                        deque,
                        &mut self.entries,
                        &mut self.by_pos,
                        messages,
                        |pos| {
                            !bound_different_pid(pos)
                                && exact_input_match(
                                    kind,
                                    &messages[pos.0].parts[pos.1],
                                    incoming_args,
                                )
                        },
                    );
                    if deque.is_empty() {
                        self.exact_view_image.remove(path);
                    }
                    matched
                }
                PendingKind::Mcp { .. } => {
                    let key = (kind.clone(), value_hash(incoming_args?));
                    let deque = self.exact_mcp.get_mut(&key)?;
                    let matched = take_from_deque(
                        deque,
                        &mut self.entries,
                        &mut self.by_pos,
                        messages,
                        |pos| {
                            !bound_different_pid(pos)
                                && exact_input_match(
                                    kind,
                                    &messages[pos.0].parts[pos.1],
                                    incoming_args,
                                )
                        },
                    );
                    if deque.is_empty() {
                        self.exact_mcp.remove(&key);
                    }
                    matched
                }
                PendingKind::Patch
                | PendingKind::ImageGeneration
                | PendingKind::WebSearch => None,
            }
        } else {
            match kind {
                PendingKind::Bash => take_from_deque(
                    &mut self.unresolved_bash,
                    &mut self.entries,
                    &mut self.by_pos,
                    messages,
                    |pos| {
                        !bound_different_pid(pos)
                            && loose_input_match(
                                kind,
                                &messages[pos.0].parts[pos.1],
                                incoming_args,
                                false,
                            )
                    },
                ),
                PendingKind::ViewImage => take_from_deque(
                    &mut self.unresolved_view_image,
                    &mut self.entries,
                    &mut self.by_pos,
                    messages,
                    |pos| {
                        !bound_different_pid(pos)
                            && loose_input_match(
                                kind,
                                &messages[pos.0].parts[pos.1],
                                incoming_args,
                                false,
                            )
                    },
                ),
                PendingKind::Mcp { .. } => {
                    let deque = self.mcp_loose.get_mut(kind)?;
                    let matched = take_from_deque(
                        deque,
                        &mut self.entries,
                        &mut self.by_pos,
                        messages,
                        |pos| {
                            !bound_different_pid(pos)
                                && loose_input_match(
                                    kind,
                                    &messages[pos.0].parts[pos.1],
                                    incoming_args,
                                    false,
                                )
                        },
                    );
                    if deque.is_empty() {
                        self.mcp_loose.remove(kind);
                    }
                    matched
                }
                PendingKind::Patch
                | PendingKind::ImageGeneration
                | PendingKind::WebSearch => {
                    let deque = self.by_kind.get_mut(kind)?;
                    let matched = take_from_deque(
                        deque,
                        &mut self.entries,
                        &mut self.by_pos,
                        messages,
                        |pos| !bound_different_pid(pos),
                    );
                    if deque.is_empty() {
                        self.by_kind.remove(kind);
                    }
                    matched
                }
            }
        }
    }
}

fn is_running(messages: &[Message], pos: Position) -> bool {
    matches!(
        messages.get(pos.0).and_then(|m| m.parts.get(pos.1)),
        Some(Part::Tool(tool)) if tool_status(tool) == "running"
    )
}

fn take_from_deque(
    deque: &mut VecDeque<usize>,
    entries: &mut [Option<PendingTool>],
    by_pos: &mut HashMap<Position, usize>,
    messages: &[Message],
    mut predicate: impl FnMut(Position) -> bool,
) -> Option<Position> {
    while let Some(&id) = deque.front() {
        let Some(entry) = entries.get(id).and_then(Option::as_ref) else {
            deque.pop_front();
            continue;
        };
        let pos = entry.position;
        if !is_running(messages, pos) {
            entries[id] = None;
            by_pos.remove(&pos);
            deque.pop_front();
            continue;
        }
        break;
    }
    let mut matched = None;
    let mut saw_dead = false;
    for (idx, &id) in deque.iter().enumerate() {
        let Some(entry) = entries.get(id).and_then(Option::as_ref) else {
            saw_dead = true;
            continue;
        };
        let pos = entry.position;
        if !is_running(messages, pos) {
            entries[id] = None;
            by_pos.remove(&pos);
            saw_dead = true;
            continue;
        }
        if predicate(pos) {
            matched = Some((idx, id, pos));
            break;
        }
    }
    if let Some((idx, id, pos)) = matched {
        entries[id] = None;
        by_pos.remove(&pos);
        if !saw_dead {
            if idx == 0 {
                deque.pop_front();
            } else {
                deque.remove(idx);
            }
        }
    }
    if saw_dead {
        deque.retain(|&id| entries.get(id).is_some_and(Option::is_some));
    }
    matched.map(|(_, _, pos)| pos)
}

fn value_hash(value: &Value) -> u64 {
    fn hash_into(value: &Value, state: &mut DefaultHasher) {
        std::mem::discriminant(value).hash(state);
        match value {
            Value::Null => {}
            Value::Bool(b) => b.hash(state),
            Value::Number(n) => n.hash(state),
            Value::String(s) => s.hash(state),
            Value::Array(items) => {
                items.len().hash(state);
                for item in items {
                    hash_into(item, state);
                }
            }
            Value::Object(map) => {
                map.len().hash(state);
                let mut acc = 0_u64;
                for (k, v) in map {
                    let mut entry_hasher = DefaultHasher::new();
                    k.hash(&mut entry_hasher);
                    hash_into(v, &mut entry_hasher);
                    acc = acc.wrapping_add(entry_hasher.finish());
                }
                acc.hash(state);
            }
        }
    }
    let mut hasher = DefaultHasher::new();
    hash_into(value, &mut hasher);
    hasher.finish()
}

#[derive(Default)]
pub struct ToolEvents {
    pending: PendingIndex,
    completed: HashSet<String>,
    active_exec: Option<ExecScope>,
    running_cells: HashMap<String, ExecScope>,
    wait_cells: HashMap<String, String>,
    pending_background_bash: Vec<BackgroundBash>,
    subagents: HashMap<String, String>,
}

impl ToolEvents {
    pub fn clear_turn(&mut self) {
        self.active_exec = None;
        self.pending_background_bash
            .retain(|entry| !entry.process_ids.is_empty());
    }

    pub fn subagent_id(&self, path: &str) -> Option<String> {
        self.subagents.get(path).cloned()
    }

    pub fn start_exec(
        &mut self,
        call_id: String,
        message: usize,
        placeholder: Option<usize>,
        decoded: Vec<Position>,
    ) {
        self.active_exec = Some(ExecScope {
            call_id,
            message,
            placeholder,
            decoded,
            view_images: Vec::new(),
            structured_events: false,
            yielded_session_ids: Vec::new(),
            yielded_mentions_session: false,
        });
    }

    pub fn register_wait(&mut self, call_id: &str, cell_id: String) {
        if !call_id.is_empty() && !cell_id.is_empty() {
            self.wait_cells.insert(call_id.to_owned(), cell_id);
        }
    }

    pub fn take_wait_cell(&mut self, call_id: &str) -> Option<String> {
        self.wait_cells.remove(call_id)
    }

    pub fn note_wait_yield(
        &mut self,
        cell_id: &str,
        output: &Value,
        messages: &mut [Message],
    ) {
        let Some(mut scope) = self.running_cells.remove(cell_id) else {
            return;
        };
        scope.note_yield_output(output);
        assign_view_images(&scope.view_images, "running", output, messages);
        assign_view_images(&scope.decoded, "running", output, messages);
        self.sync_background_bash(&scope, None, messages, false);
        self.running_cells.insert(cell_id.to_owned(), scope);
    }

    pub fn register(
        &mut self,
        namespace: &str,
        name: &str,
        position: Position,
        messages: &[Message],
    ) {
        let kind = if let Some(server) = namespace.strip_prefix("mcp__") {
            let server = server.trim_end_matches("__");
            if server.is_empty() {
                return;
            }
            PendingKind::Mcp {
                server: normalize_mcp_token(server),
                tool: normalize_mcp_token(name),
            }
        } else {
            match name {
                "exec_command" => PendingKind::Bash,
                "apply_patch" | "patch" => PendingKind::Patch,
                "view_image" => PendingKind::ViewImage,
                "image_gen__imagegen" | "image_generation" => {
                    PendingKind::ImageGeneration
                }
                "web__run" | "web_search" => PendingKind::WebSearch,
                _ => return,
            }
        };
        self.pending.insert(kind, position, messages);
    }

    pub fn evict_position(&mut self, position: Position) {
        self.pending.evict_position(position);
    }

    pub fn complete(
        &mut self,
        item: &Value,
        messages: &mut [Message],
        pending_calls: &mut HashMap<String, Position>,
        time: i64,
    ) -> Option<Part> {
        let id = item["id"].as_str().filter(|id| !id.is_empty())?;
        if !self.completed.insert(id.into()) {
            return None;
        }
        match item["type"].as_str().unwrap_or("") {
            "SubAgentActivity" => {
                self.complete_subagent(item, id, messages, pending_calls, time)
            }
            "CollabAgentToolCall" => {
                complete_collab(item, id, messages, pending_calls, time)
            }
            "CommandExecution" => {
                let part = build_command_execution(item, id, time);
                self.reconcile(
                    &PendingKind::Bash,
                    part,
                    id,
                    messages,
                    pending_calls,
                )
            }
            "FileChange" => {
                let part = build_file_change(item, id, time)?;
                self.reconcile(
                    &PendingKind::Patch,
                    part,
                    id,
                    messages,
                    pending_calls,
                )
            }
            "McpToolCall" => {
                let (kind, part) = build_mcp_tool_call(item, id, time)?;
                self.reconcile(&kind, part, id, messages, pending_calls)
            }
            "ImageView" => {
                let part = build_image_view(item, id, time)?;
                self.reconcile(
                    &PendingKind::ViewImage,
                    part,
                    id,
                    messages,
                    pending_calls,
                )
            }
            "Extension" => {
                let (kind, part) = build_extension(item, id, time)?;
                self.reconcile(&kind, part, id, messages, pending_calls)
            }
            _ => None,
        }
    }

    pub fn finish_exec(
        &mut self,
        call_id: &str,
        output: &Value,
        status: &str,
        cell_id: Option<String>,
        messages: &mut [Message],
    ) -> Option<ExecFinish> {
        let scope = if self
            .active_exec
            .as_ref()
            .is_some_and(|scope| scope.call_id == call_id)
        {
            self.active_exec.take()
        } else {
            None
        };
        let mut scope = scope?;
        if status == "running" {
            assign_view_images(&scope.view_images, status, output, messages);
            assign_view_images(&scope.decoded, status, output, messages);
            if let Some(cell_id) = cell_id {
                scope.note_yield_output(output);
                self.sync_background_bash(&scope, None, messages, false);
                self.running_cells.insert(cell_id, scope);
            }
            return None;
        }
        if status == "completed" {
            self.sync_background_bash(&scope, Some(output), messages, true);
        }
        assign_view_images(&scope.view_images, status, output, messages);
        assign_view_images(&scope.decoded, status, output, messages);
        for &pos in &scope.decoded {
            self.pending.evict_position(pos);
        }
        Some(ExecFinish {
            message: scope.message,
            had_structured_events: scope.structured_events,
        })
    }

    fn sync_background_bash(
        &mut self,
        scope: &ExecScope,
        extra_output: Option<&Value>,
        messages: &[Message],
        finalize: bool,
    ) {
        let mut completed_pids = HashSet::new();
        for &pos in &scope.decoded {
            if let Some(Part::Tool(tool)) =
                messages.get(pos.0).and_then(|m| m.parts.get(pos.1))
                && tool.tool == "bash"
                && tool_status(tool) != "running"
                && let Some(pid) = tool
                    .state
                    .get("metadata")
                    .and_then(|meta| meta["process_id"].as_str())
                    .filter(|pid| !pid.trim().is_empty())
            {
                completed_pids.insert(pid.to_owned());
            }
        }

        let mut session_ids = Vec::new();
        let mut mentions_session = scope.yielded_mentions_session
            || extra_output.is_some_and(output_mentions_session);
        let mut push_id = |id: String| {
            if !completed_pids.contains(&id) && !session_ids.contains(&id) {
                session_ids.push(id);
            }
        };
        for id in &scope.yielded_session_ids {
            push_id(id.clone());
        }
        if let Some(output) = extra_output {
            for id in extract_session_ids(output) {
                push_id(id);
            }
        }
        let running_bash: Vec<(Option<String>, Position)> = scope
            .decoded
            .iter()
            .filter_map(|&pos| {
                let Some(Part::Tool(tool)) =
                    messages.get(pos.0).and_then(|m| m.parts.get(pos.1))
                else {
                    return None;
                };
                if tool.tool != "bash" || tool_status(tool) != "running" {
                    return None;
                }
                if let Some(existing) = tool.state.get("output") {
                    for id in extract_session_ids(existing) {
                        push_id(id);
                    }
                    mentions_session |= output_mentions_session(existing);
                }
                let cmd = tool_cmd(tool);
                Some((cmd, pos))
            })
            .collect();
        if running_bash.is_empty() {
            return;
        }
        if !session_ids.is_empty() {
            mentions_session = true;
        }
        if (!finalize && session_ids.is_empty()) || !mentions_session {
            return;
        }
        self.pending_background_bash
            .retain(|entry| !scope.decoded.contains(&entry.position));
        let exact_pool = running_bash.len() == session_ids.len();
        for (cmd, pos) in running_bash {
            if !session_ids.is_empty() || (finalize && cmd.is_some()) {
                self.pending_background_bash.push(BackgroundBash {
                    process_ids: session_ids.clone(),
                    exact_pool,
                    cmd,
                    position: pos,
                });
            }
        }
    }

    pub fn settle_cell(
        &mut self,
        cell_id: &str,
        status: &str,
        output: &Value,
        messages: &mut [Message],
    ) {
        let Some(scope) = self.running_cells.remove(cell_id) else {
            return;
        };
        if status == "completed" {
            self.sync_background_bash(&scope, Some(output), messages, true);
        }
        for &pos in &scope.decoded {
            self.pending.evict_position(pos);
        }
        let has_output =
            output.as_array().is_some_and(|items| !items.is_empty());
        if let Some(part_idx) = scope.placeholder
            && let Some(Part::Tool(tool)) = messages
                .get_mut(scope.message)
                .and_then(|m| m.parts.get_mut(part_idx))
            && tool_status(tool) == "running"
        {
            settle_tool_part(tool, status, output, has_output);
        }
        assign_view_images(&scope.view_images, status, output, messages);
        assign_view_images(&scope.decoded, status, output, messages);
        for (msg_idx, part_idx) in scope.decoded {
            if let Some(Part::Tool(tool)) = messages
                .get_mut(msg_idx)
                .and_then(|m| m.parts.get_mut(part_idx))
                && tool_status(tool) == "running"
            {
                settle_tool_part(tool, status, output, has_output);
            }
        }
    }

    fn complete_subagent(
        &mut self,
        item: &Value,
        id: &str,
        messages: &mut [Message],
        pending_calls: &HashMap<String, Position>,
        time: i64,
    ) -> Option<Part> {
        let thread_id = item["agent_thread_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let (Some(path), Some(tid)) = (
            item["agent_path"].as_str().filter(|s| !s.is_empty()),
            thread_id.as_deref(),
        ) {
            self.subagents.insert(path.to_owned(), tid.to_owned());
        }
        let mut meta = Map::new();
        for key in [
            "kind",
            "agent_thread_id",
            "agent_path",
            "model",
            "reasoning_effort",
        ] {
            if !item[key].is_null() {
                meta.insert(key.into(), item[key].clone());
            }
        }
        if let Some(&(msg_idx, part_idx)) = pending_calls.get(id) {
            if let Some(Part::Tool(tool)) = messages
                .get_mut(msg_idx)
                .and_then(|m| m.parts.get_mut(part_idx))
            {
                merge_metadata(&mut tool.state, meta);
                if tool.subagent_id.is_none() {
                    tool.subagent_id = thread_id;
                }
            }
            return None;
        }
        if item["kind"].as_str() == Some("completed") {
            return None;
        }
        let mut state = Map::new();
        state.insert("status".into(), "completed".into());
        state.insert("arguments".into(), Value::Object(meta.clone()));
        if !meta.is_empty() {
            state.insert("metadata".into(), Value::Object(meta));
        }
        let part = Part::Tool(Box::new(ToolPart {
            subagent_type: None,
            tool: "subagent".into(),
            call_id: id.into(),
            title: "subagent".into(),
            state,
            time_created: time,
            nickname: None,
            subagent_id: thread_id,
        }));
        if id.starts_with("exec-")
            && let Some(exec) = self.active_exec.as_mut()
        {
            attach_to_exec(exec, messages, part);
            return None;
        }
        Some(part)
    }

    fn reconcile(
        &mut self,
        kind: &PendingKind,
        part: Part,
        id: &str,
        messages: &mut [Message],
        pending_calls: &mut HashMap<String, Position>,
    ) -> Option<Part> {
        // 1. Direct call_id match (including late structured completions after an early PTY output).
        if let Some(&(msg_idx, part_idx)) = pending_calls.get(id)
            && let Some(Part::Tool(prev)) = messages
                .get_mut(msg_idx)
                .and_then(|m| m.parts.get_mut(part_idx))
        {
            apply_completed_part(kind, prev, part);
            self.pending.evict_position((msg_idx, part_idx));
            if !self.pending_background_bash.is_empty() {
                self.pending_background_bash
                    .retain(|entry| entry.position != (msg_idx, part_idx));
            }
            return None;
        }

        // 2. Background PTY PID match must run before active-exec pending matching
        // so an unrelated bash call in a later exec cannot steal a finishing background PTY.
        let (incoming_pid, incoming_cmd) = if *kind == PendingKind::Bash
            && let Part::Tool(tool) = &part
        {
            (
                tool.state
                    .get("metadata")
                    .and_then(|meta| meta["process_id"].as_str())
                    .filter(|pid| !pid.trim().is_empty())
                    .map(str::to_owned),
                tool_cmd(tool),
            )
        } else {
            (None, None)
        };
        if let Some(pid) = incoming_pid.as_deref() {
            let owner_count = self
                .pending_background_bash
                .iter()
                .filter(|entry| entry.process_ids.iter().any(|p| p == pid))
                .count();
            let matched = incoming_cmd
                .as_deref()
                .and_then(|cmd| {
                    self.pending_background_bash.iter().position(|entry| {
                        entry.process_ids.iter().any(|p| p == pid)
                            && entry.cmd.as_deref() == Some(cmd)
                    })
                })
                .or_else(|| {
                    (owner_count == 1).then(|| {
                        self.pending_background_bash.iter().position(|entry| {
                            entry.process_ids.iter().any(|p| p == pid)
                        })
                    })?
                })
                .or_else(|| {
                    self.pending_background_bash.iter().position(|entry| {
                        entry.process_ids.iter().any(|p| p == pid)
                            && entry.cmd.is_none()
                    })
                });
            if let Some(index) = matched {
                let (msg_idx, part_idx) =
                    self.pending_background_bash.remove(index).position;
                for entry in &mut self.pending_background_bash {
                    entry.process_ids.retain(|p| p != pid);
                }
                self.pending.evict_position((msg_idx, part_idx));
                if let Some(Part::Tool(prev)) = messages
                    .get_mut(msg_idx)
                    .and_then(|m| m.parts.get_mut(part_idx))
                {
                    apply_completed_part(kind, prev, part);
                    return None;
                }
            }
        }

        // 3. Pass A: exact input match on pending decoded/direct tools (active exec first, then global).
        let active_decoded = self
            .active_exec
            .as_ref()
            .map(|scope| scope.decoded.as_slice());
        if let Some(pos) = self.pending.take_match(
            &self.pending_background_bash,
            incoming_pid.as_deref(),
            kind,
            &part,
            messages,
            active_decoded,
            true,
        ) {
            self.finish_pending_match(
                pos,
                incoming_pid.as_deref(),
                kind,
                part,
                messages,
            );
            return None;
        }

        // 4. Command-based fallback for background PTY without a matched PID
        // (before loose pending matching so a concurrent active exec cannot steal it).
        if *kind == PendingKind::Bash
            && let Some(cmd) = incoming_cmd.as_deref()
            && let Some(index) =
                self.pending_background_bash.iter().position(|entry| {
                    entry.cmd.as_deref() == Some(cmd)
                        && (!entry.exact_pool
                            || entry.process_ids.is_empty()
                            || incoming_pid.is_none())
                })
        {
            let pos = self.pending_background_bash.remove(index).position;
            self.pending.evict_position(pos);
            self.finish_pending_match(
                pos,
                incoming_pid.as_deref(),
                kind,
                part,
                messages,
            );
            return None;
        }

        // 5. Pass B: loose/FIFO match on pending decoded/direct tools (active exec first, then global).
        if let Some(pos) = self.pending.take_match(
            &self.pending_background_bash,
            incoming_pid.as_deref(),
            kind,
            &part,
            messages,
            active_decoded,
            false,
        ) {
            self.finish_pending_match(
                pos,
                incoming_pid.as_deref(),
                kind,
                part,
                messages,
            );
            return None;
        }

        // 6. Replace active_exec's opaque `exec` placeholder in-place, or append into its message.
        if let Some(exec) = self.active_exec.as_mut() {
            exec.structured_events = true;
            if let Some(placeholder) = exec.placeholder.take() {
                messages[exec.message].parts[placeholder] = part;
                if *kind == PendingKind::ViewImage {
                    exec.view_images.push((exec.message, placeholder));
                } else {
                    pending_calls.remove(&exec.call_id);
                }
                return None;
            }
            let pos = attach_to_exec(exec, messages, part);
            if *kind == PendingKind::ViewImage {
                exec.view_images.push(pos);
            }
            return None;
        }

        // 7. Single unambiguous async cell still holding an unreplaced `exec` placeholder
        // (or receiving an opaque ImageView after another structured event).
        if self.running_cells.len() == 1
            && let Some(cell) = self.running_cells.values_mut().next()
        {
            if let Some(placeholder) = cell.placeholder.take() {
                cell.structured_events = true;
                messages[cell.message].parts[placeholder] = part;
                if *kind == PendingKind::ViewImage {
                    cell.view_images.push((cell.message, placeholder));
                } else {
                    pending_calls.remove(&cell.call_id);
                }
                return None;
            }
            if *kind == PendingKind::ViewImage {
                cell.structured_events = true;
                let pos = attach_to_exec(cell, messages, part);
                cell.view_images.push(pos);
                return None;
            }
        }

        Some(part)
    }

    fn finish_pending_match(
        &mut self,
        pos: Position,
        incoming_pid: Option<&str>,
        kind: &PendingKind,
        part: Part,
        messages: &mut [Message],
    ) {
        if !self.pending_background_bash.is_empty() {
            self.pending_background_bash
                .retain(|entry| entry.position != pos);
            if let Some(pid) = incoming_pid {
                for entry in &mut self.pending_background_bash {
                    entry.process_ids.retain(|p| p != pid);
                }
            }
        }
        if let Some(exec) = self.active_exec.as_mut()
            && exec.decoded.contains(&pos)
        {
            exec.structured_events = true;
        }
        if let Some(Part::Tool(prev)) =
            messages.get_mut(pos.0).and_then(|m| m.parts.get_mut(pos.1))
        {
            apply_completed_part(kind, prev, part);
        }
    }
}

fn complete_collab(
    item: &Value,
    id: &str,
    messages: &mut [Message],
    pending_calls: &HashMap<String, Position>,
    time: i64,
) -> Option<Part> {
    let mut meta = Map::new();
    for key in [
        "tool",
        "status",
        "sender_thread_id",
        "receiver_thread_ids",
        "receiver_agents",
        "agents_states",
    ] {
        if !item[key].is_null() {
            meta.insert(key.into(), item[key].clone());
        }
    }
    if let Some(&(msg_idx, part_idx)) = pending_calls.get(id) {
        if let Some(Part::Tool(tool)) = messages
            .get_mut(msg_idx)
            .and_then(|m| m.parts.get_mut(part_idx))
        {
            merge_metadata(&mut tool.state, meta);
        }
        return None;
    }
    let raw_tool = item["tool"].as_str().unwrap_or("collab");
    let tool_name = match raw_tool {
        "wait" => "agents.wait_agent".to_owned(),
        other => format!("agents.{other}"),
    };
    let is_error =
        matches!(item["status"].as_str(), Some("failed" | "declined"));
    let mut state = Map::new();
    state.insert(
        "status".into(),
        if is_error { "error" } else { "completed" }.into(),
    );
    state.insert("arguments".into(), Value::Object(meta.clone()));
    if !item["agents_states"].is_null() {
        let output = item["agents_states"].clone();
        if is_error {
            state.insert("error".into(), output.clone());
        }
        state.insert("output".into(), output);
    } else if is_error {
        state.insert("error".into(), "Agent tool call failed".into());
    }
    if !meta.is_empty() {
        state.insert("metadata".into(), Value::Object(meta));
    }
    Some(Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        title: tool_name.clone(),
        tool: tool_name,
        call_id: id.into(),
        state,
        time_created: time,
        nickname: None,
        subagent_id: None,
    })))
}

fn attach_to_exec(
    exec: &mut ExecScope,
    messages: &mut [Message],
    part: Part,
) -> Position {
    if let Some(placeholder) = exec.placeholder.take() {
        messages[exec.message].parts[placeholder] = part;
        return (exec.message, placeholder);
    }
    let message = &mut messages[exec.message];
    message.parts.push(part);
    let idx = message.parts.len() - 1;
    if message.parts.iter().all(|p| matches!(p, Part::Tool(_))) {
        message.mode = Some("tool".into());
    }
    (exec.message, idx)
}

fn assign_view_images(
    positions: &[Position],
    status: &str,
    output: &Value,
    messages: &mut [Message],
) {
    let Some(items) = output.as_array().filter(|items| !items.is_empty())
    else {
        return;
    };
    let images: Vec<Value> = items
        .iter()
        .filter(|item| item["type"].as_str() == Some("image"))
        .cloned()
        .collect();
    if images.is_empty() && (status == "error" || status == "running") {
        return;
    }
    let eligible: Vec<Position> = positions
        .iter()
        .copied()
        .filter(|&(msg_idx, part_idx)| {
            messages
                .get(msg_idx)
                .and_then(|m| m.parts.get(part_idx))
                .is_some_and(|part| match part {
                    Part::Tool(tool) => {
                        tool.tool == "view_image"
                            && tool_status(tool) != "running"
                            && output_is_replaceable(tool.state.get("output"))
                    }
                    _ => false,
                })
        })
        .collect();
    if eligible.is_empty() {
        return;
    }
    for (idx, (msg_idx, part_idx)) in eligible.iter().copied().enumerate() {
        let Some(Part::Tool(tool)) = messages
            .get_mut(msg_idx)
            .and_then(|m| m.parts.get_mut(part_idx))
        else {
            continue;
        };
        let assigned = if images.is_empty() {
            output.clone()
        } else if eligible.len() == 1 {
            Value::Array(images.clone())
        } else if let Some(image) = images.get(idx) {
            Value::Array(vec![image.clone()])
        } else {
            continue;
        };
        tool.state.insert("output".into(), assigned);
    }
}

fn tool_status(tool: &ToolPart) -> &str {
    tool.state
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn tool_args(tool: &ToolPart) -> Option<&Value> {
    tool.state
        .get("arguments")
        .or_else(|| tool.state.get("input"))
}

fn tool_cmd(tool: &ToolPart) -> Option<String> {
    tool_args(tool)
        .and_then(|input| input["cmd"].as_str())
        .filter(|cmd| !cmd.trim().is_empty())
        .map(str::to_owned)
}

fn settle_tool_part(
    tool: &mut ToolPart,
    status: &str,
    output: &Value,
    has_output: bool,
) {
    tool.state.insert("status".into(), status.into());
    if has_output && output_is_replaceable(tool.state.get("output")) {
        tool.state.insert("output".into(), output.clone());
    }
    if status == "error" && !tool.state.contains_key("error") {
        let error = if has_output {
            output.clone()
        } else {
            Value::String("Tool call failed".into())
        };
        tool.state.insert("error".into(), error);
    }
}

fn exact_input_match(
    kind: &PendingKind,
    existing: &Part,
    incoming: Option<&Value>,
) -> bool {
    let Part::Tool(tool) = existing else {
        return false;
    };
    let Some(incoming) = incoming else {
        return false;
    };
    match kind {
        PendingKind::Mcp { .. } => tool_args(tool) == Some(incoming),
        PendingKind::Bash => {
            let prev_cmd = tool_args(tool).and_then(|v| v["cmd"].as_str());
            let next_cmd = incoming["cmd"].as_str();
            prev_cmd.is_some_and(|cmd| !cmd.is_empty() && Some(cmd) == next_cmd)
        }
        PendingKind::ViewImage => {
            let prev_path = tool_args(tool)
                .and_then(|v| v["path"].as_str())
                .map(strip_file_uri);
            let next_path = incoming["path"].as_str().map(str::to_owned);
            prev_path
                .is_some_and(|path| !path.is_empty() && Some(path) == next_path)
        }
        PendingKind::Patch
        | PendingKind::ImageGeneration
        | PendingKind::WebSearch => false,
    }
}

fn loose_input_match(
    kind: &PendingKind,
    existing: &Part,
    incoming: Option<&Value>,
    in_active_exec: bool,
) -> bool {
    let Part::Tool(tool) = existing else {
        return false;
    };
    match kind {
        PendingKind::Mcp { .. } => {
            let Some(incoming) = incoming else {
                return false;
            };
            match tool_args(tool) {
                None | Some(Value::Null) => true,
                Some(Value::Object(input)) => {
                    input.iter().all(|(key, value)| {
                        value.is_null()
                            || value.as_str().is_some_and(|s| s.contains("${"))
                            || incoming.get(key) == Some(value)
                    })
                }
                _ => in_active_exec,
            }
        }
        PendingKind::Bash => {
            let unresolved = match tool_args(tool) {
                None | Some(Value::Null) => true,
                Some(Value::Object(map)) => map
                    .get("cmd")
                    .and_then(Value::as_str)
                    .is_none_or(|cmd| cmd.is_empty() || cmd.contains("${")),
                _ => false,
            };
            unresolved || in_active_exec
        }
        PendingKind::ViewImage => {
            let unresolved = match tool_args(tool) {
                None | Some(Value::Null) => true,
                Some(Value::Object(map)) => map
                    .get("path")
                    .and_then(Value::as_str)
                    .is_none_or(|path| path.is_empty() || path.contains("${")),
                _ => false,
            };
            unresolved || in_active_exec
        }
        PendingKind::Patch
        | PendingKind::ImageGeneration
        | PendingKind::WebSearch => true,
    }
}

fn apply_completed_part(
    kind: &PendingKind,
    prev: &mut ToolPart,
    incoming: Part,
) {
    let Part::Tool(next) = incoming else {
        return;
    };
    let mut next_state = next.state;
    match kind {
        PendingKind::Mcp { .. } => {
            if !prev.tool.contains('.') {
                prev.tool = next.tool;
                prev.title = next.title;
            }
            if let Some(prev_meta) = prev.state.get("metadata") {
                next_state.insert("metadata".into(), prev_meta.clone());
            }
        }
        PendingKind::ImageGeneration | PendingKind::WebSearch => {
            prev.tool = next.tool;
            prev.title = next.title;
        }
        PendingKind::Patch => {
            if let Some(raw) = prev
                .state
                .get("arguments")
                .and_then(|args| args.get("raw"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                && let Some(Value::Object(next_args)) =
                    next_state.get_mut("arguments")
            {
                next_args
                    .entry("raw".to_owned())
                    .or_insert_with(|| Value::String(raw.to_owned()));
            }
        }
        PendingKind::Bash | PendingKind::ViewImage => {}
    }
    if next_state.get("output").is_none_or(Value::is_null)
        && let Some(prev_output) = prev.state.get("output")
        && !prev_output.is_null()
        && !output_is_running_cell(prev_output)
        && prev_output.as_array().is_none_or(|a| !a.is_empty())
    {
        next_state.insert("output".into(), prev_output.clone());
    }
    prev.state = next_state;
}

fn build_command_execution(item: &Value, id: &str, time: i64) -> Part {
    let cmd = extract_command_text(&item["command"]);
    let workdir = item["cwd"]
        .as_str()
        .map(strip_file_uri)
        .filter(|dir| !dir.is_empty());
    let mut arguments = Map::new();
    arguments.insert("cmd".into(), Value::String(clean(&cmd)));
    if let Some(workdir) = workdir {
        arguments.insert("workdir".into(), Value::String(workdir));
    }

    let raw_output = item["aggregated_output"].as_str().unwrap_or("");
    let cleaned_output = clean(raw_output);
    let output = (!cleaned_output.trim().is_empty()).then(|| {
        json!([{"type": "text", "text": cleaned_output, "time_created": time}])
    });
    let exit_code = item["exit_code"].as_i64();
    let is_error =
        matches!(item["status"].as_str(), Some("failed" | "declined"))
            || exit_code.is_some_and(|code| code != 0);

    let mut metadata = Map::new();
    if let Some(code) = exit_code {
        metadata.insert("exit_code".into(), json!(code));
    }
    if !item["duration"].is_null() {
        metadata.insert("duration".into(), item["duration"].clone());
    }
    if let Some(pid) = item["process_id"].as_str().filter(|s| !s.is_empty()) {
        metadata.insert("process_id".into(), Value::String(pid.to_owned()));
    }

    let mut state = Map::new();
    state.insert(
        "status".into(),
        if is_error { "error" } else { "completed" }.into(),
    );
    state.insert("arguments".into(), Value::Object(arguments));
    if let Some(output) = &output {
        state.insert("output".into(), output.clone());
    }
    if is_error {
        let error = if let Some(output) = output {
            output
        } else if let Some(code) = exit_code {
            json!(format!("Process exited with code {code}"))
        } else {
            json!("Command execution failed")
        };
        state.insert("error".into(), error);
    }
    if !metadata.is_empty() {
        state.insert("metadata".into(), Value::Object(metadata));
    }

    Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: "bash".into(),
        call_id: id.into(),
        title: "bash".into(),
        state,
        time_created: time,
        nickname: None,
        subagent_id: None,
    }))
}

fn build_file_change(item: &Value, id: &str, time: i64) -> Option<Part> {
    let changes = item["changes"].as_object()?;
    let mut blocks = Vec::with_capacity(changes.len());
    for (raw_path, change) in changes {
        let path = strip_file_uri(raw_path);
        if path.is_empty() {
            continue;
        }
        let kind = change["type"].as_str().unwrap_or("update");
        let diff = change["unified_diff"]
            .as_str()
            .or_else(|| change["content"].as_str())
            .unwrap_or("");
        let move_path = change["move_path"]
            .as_str()
            .map(strip_file_uri)
            .filter(|s| !s.is_empty());
        let block = match kind {
            "add" | "create" => {
                let content = change["content"]
                    .as_str()
                    .or_else(|| change["unified_diff"].as_str())
                    .unwrap_or("");
                json!({
                    "type": "write_file",
                    "path": path,
                    "old_path": Value::Null,
                    "input": {"content": clean(content)}
                })
            }
            "delete" | "remove" => json!({
                "type": "delete_file",
                "path": path,
                "old_path": Value::Null,
                "input": {"content": ""}
            }),
            "move" | "rename" => {
                let cleaned_diff = clean(diff);
                if let Some(target) = move_path {
                    json!({
                        "type": if cleaned_diff.is_empty() { "move_file" } else { "edit_file" },
                        "path": target,
                        "old_path": path,
                        "input": {"content": cleaned_diff}
                    })
                } else {
                    json!({
                        "type": "move_file",
                        "path": path,
                        "old_path": Value::Null,
                        "input": {"content": cleaned_diff}
                    })
                }
            }
            _ => {
                let cleaned_diff = clean(diff);
                if let Some(target) = move_path {
                    json!({
                        "type": if cleaned_diff.is_empty() { "move_file" } else { "edit_file" },
                        "path": target,
                        "old_path": path,
                        "input": {"content": cleaned_diff}
                    })
                } else {
                    json!({
                        "type": "edit_file",
                        "path": path,
                        "old_path": Value::Null,
                        "input": {"content": cleaned_diff}
                    })
                }
            }
        };
        blocks.push(block);
    }

    let stdout = item["stdout"].as_str().unwrap_or("").trim();
    let stderr = item["stderr"].as_str().unwrap_or("").trim();
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => String::new(),
        (false, true) => clean(stdout),
        (true, false) => clean(stderr),
        (false, false) => clean(&format!("{stdout}\n{stderr}")),
    };
    let output = (!combined.trim().is_empty()).then(
        || json!([{"type": "text", "text": combined, "time_created": time}]),
    );
    let is_error =
        matches!(item["status"].as_str(), Some("failed" | "declined"));

    let mut state = Map::new();
    state.insert(
        "status".into(),
        if is_error { "error" } else { "completed" }.into(),
    );
    state.insert(
        "arguments".into(),
        json!({"kind": "apply_patch", "content": blocks}),
    );
    if let Some(output) = &output {
        state.insert("output".into(), output.clone());
    }
    if is_error {
        let error = if !stderr.is_empty() {
            json!([{"type": "text", "text": clean(stderr), "time_created": time}])
        } else if let Some(output) = output {
            output
        } else {
            json!("File change failed")
        };
        state.insert("error".into(), error);
    }

    Some(Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: "patch".into(),
        call_id: id.into(),
        title: "patch".into(),
        state,
        time_created: time,
        nickname: None,
        subagent_id: None,
    })))
}

fn build_mcp_tool_call(
    item: &Value,
    id: &str,
    time: i64,
) -> Option<(PendingKind, Part)> {
    let server = item["server"].as_str().filter(|s| !s.is_empty())?;
    let name = item["tool"].as_str().filter(|s| !s.is_empty())?;
    let arguments = item["arguments"].clone();
    let result = &item["result"];
    let err_field = &item["error"];
    let has_err_field = !err_field.is_null() && err_field.as_str() != Some("");
    let is_error =
        matches!(item["status"].as_str(), Some("failed" | "declined"))
            || result["isError"] == true
            || has_err_field;

    let mut metadata = Map::new();
    metadata.insert("name".into(), Value::String(name.to_owned()));
    metadata.insert(
        "namespace".into(),
        Value::String(format!("mcp__{server}__")),
    );
    if !item["duration"].is_null() {
        metadata.insert("duration".into(), item["duration"].clone());
    }

    let mut state = Map::new();
    state.insert(
        "status".into(),
        if is_error { "error" } else { "completed" }.into(),
    );
    state.insert("arguments".into(), arguments);
    if !result.is_null() {
        state.insert("output".into(), result.clone());
    } else if has_err_field {
        state.insert("output".into(), err_field.clone());
    }
    if is_error {
        let error = if has_err_field {
            err_field.clone()
        } else if !result.is_null() {
            result.clone()
        } else {
            json!("MCP tool call failed")
        };
        state.insert("error".into(), error);
    }
    state.insert("metadata".into(), Value::Object(metadata));

    let tool = format!("{server}.{name}");
    let kind = PendingKind::Mcp {
        server: normalize_mcp_token(server),
        tool: normalize_mcp_token(name),
    };
    Some((
        kind,
        Part::Tool(Box::new(ToolPart {
            subagent_type: None,
            title: tool.clone(),
            tool,
            call_id: id.into(),
            state,
            time_created: time,
            nickname: None,
            subagent_id: None,
        })),
    ))
}

fn build_image_view(item: &Value, id: &str, time: i64) -> Option<Part> {
    let path = strip_file_uri(item["path"].as_str()?);
    if path.is_empty() {
        return None;
    }
    let state = Map::from_iter([
        ("status".into(), "completed".into()),
        ("arguments".into(), json!({"path": path})),
    ]);
    Some(Part::Tool(Box::new(ToolPart {
        subagent_type: None,
        tool: "view_image".into(),
        call_id: id.into(),
        title: "view_image".into(),
        state,
        time_created: time,
        nickname: None,
        subagent_id: None,
    })))
}

fn build_extension(
    item: &Value,
    id: &str,
    time: i64,
) -> Option<(PendingKind, Part)> {
    match item["kind"].as_str().unwrap_or("") {
        "image_gen.generation" => {
            let saved_path = item["savedPath"]
                .as_str()
                .map(strip_file_uri)
                .filter(|s| !s.is_empty());
            let revised_prompt = item["revisedPrompt"]
                .as_str()
                .map(clean)
                .filter(|s| !s.trim().is_empty());
            let mut arguments = Map::new();
            if let Some(prompt) = revised_prompt {
                arguments
                    .insert("revised_prompt".into(), Value::String(prompt));
            }
            if let Some(path) = &saved_path {
                arguments
                    .insert("saved_path".into(), Value::String(path.clone()));
            }

            let mut parts = Vec::new();
            if let Some(raw_result) =
                item["result"].as_str().filter(|s| !s.is_empty())
            {
                let (mime, data) = raw_result
                    .strip_prefix("data:")
                    .and_then(|rest| rest.split_once(";base64,"))
                    .map_or_else(
                        || {
                            (
                                infer_image_mime(
                                    saved_path.as_deref(),
                                    raw_result,
                                ),
                                raw_result,
                            )
                        },
                        |(mime, data)| (mime, data),
                    );
                parts.push(Part::Image(ImagePart {
                    mime_type: Some(mime.into()),
                    data: data.into(),
                    time_created: time,
                }));
            }
            if let Some(path) = saved_path {
                parts.push(Part::text(path, time));
            }

            let failure = &item["failure"];
            let is_error =
                matches!(item["status"].as_str(), Some("failed" | "declined"))
                    || !failure.is_null();
            let output = (!parts.is_empty())
                .then(|| serde_json::to_value(&parts).unwrap_or(Value::Null))
                .filter(|v| !v.is_null());

            let mut state = Map::new();
            state.insert(
                "status".into(),
                if is_error { "error" } else { "completed" }.into(),
            );
            state.insert("arguments".into(), Value::Object(arguments));
            if let Some(output) = &output {
                state.insert("output".into(), output.clone());
            }
            if is_error {
                let error = if !failure.is_null() {
                    failure.clone()
                } else if let Some(output) = output {
                    output
                } else {
                    json!("Image generation failed")
                };
                state.insert("error".into(), error);
            }

            Some((
                PendingKind::ImageGeneration,
                Part::Tool(Box::new(ToolPart {
                    subagent_type: None,
                    tool: "image_generation".into(),
                    call_id: id.into(),
                    title: "image_generation".into(),
                    state,
                    time_created: time,
                    nickname: None,
                    subagent_id: None,
                })),
            ))
        }
        "web.search" => {
            let mut arguments = match &item["action"] {
                Value::Object(action) => {
                    let mut normalized = Value::Object(action.clone());
                    if let Some(kind) =
                        normalized.get("type").and_then(Value::as_str)
                    {
                        let mapped = match kind {
                            "openPage" => Some("open_page"),
                            "findInPage" => Some("find_in_page"),
                            _ => None,
                        };
                        if let Some(mapped) = mapped {
                            normalized["type"] = Value::String(mapped.into());
                        }
                    }
                    normalized
                }
                _ => json!({"type": "search"}),
            };
            if arguments.get("query").is_none_or(Value::is_null)
                && let Some(query) =
                    item["query"].as_str().filter(|q| !q.trim().is_empty())
            {
                arguments["query"] = Value::String(clean(query));
            }
            let output = item["results"]
                .as_array()
                .filter(|results| !results.is_empty())
                .map(|_| item["results"].clone());
            let is_error =
                matches!(item["status"].as_str(), Some("failed" | "declined"));

            let mut state = Map::new();
            state.insert(
                "status".into(),
                if is_error { "error" } else { "completed" }.into(),
            );
            state.insert("arguments".into(), arguments);
            if let Some(output) = &output {
                state.insert("output".into(), output.clone());
            }
            if is_error {
                let error =
                    output.unwrap_or_else(|| json!("Web search failed"));
                state.insert("error".into(), error);
            }

            Some((
                PendingKind::WebSearch,
                Part::Tool(Box::new(ToolPart {
                    subagent_type: None,
                    tool: "web_search".into(),
                    call_id: id.into(),
                    title: "web_search".into(),
                    state,
                    time_created: time,
                    nickname: None,
                    subagent_id: None,
                })),
            ))
        }
        _ => None,
    }
}

fn normalize_mcp_token(value: &str) -> String {
    value.trim().to_lowercase().replace(['-', '.'], "_")
}

pub fn strip_file_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("file://") else {
        return trimmed.to_owned();
    };
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    percent_decode(rest)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) =
                (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn extract_command_text(command: &Value) -> String {
    if let Some(text) = command.as_str() {
        return text.to_owned();
    }
    let Some(items) = command.as_array() else {
        return String::new();
    };
    let argv: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
    if argv.len() == 3 {
        let shell = argv[0].rsplit('/').next().unwrap_or(argv[0]);
        if matches!(shell, "sh" | "zsh" | "bash" | "dash" | "fish")
            && matches!(argv[1], "-c" | "-lc" | "-ic" | "-cl")
        {
            return argv[2].to_owned();
        }
    }
    argv.join(" ")
}

fn infer_image_mime(saved_path: Option<&str>, base64: &str) -> &'static str {
    if let Some(ext) = saved_path
        .and_then(|path| std::path::Path::new(path).extension())
        .and_then(|ext| ext.to_str())
    {
        if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            return "image/jpeg";
        }
        if ext.eq_ignore_ascii_case("webp") {
            return "image/webp";
        }
        if ext.eq_ignore_ascii_case("gif") {
            return "image/gif";
        }
        if ext.eq_ignore_ascii_case("png") {
            return "image/png";
        }
    }
    if base64.starts_with("/9j/") {
        "image/jpeg"
    } else if base64.starts_with("UklGR") {
        "image/webp"
    } else if base64.starts_with("R0lGOD") {
        "image/gif"
    } else {
        "image/png"
    }
}

fn merge_metadata(state: &mut Map<String, Value>, extra: Map<String, Value>) {
    if extra.is_empty() {
        return;
    }
    let target = state
        .entry("metadata".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let map = match target {
        Value::Object(map) => map,
        other => {
            *other = Value::Object(Map::new());
            let Value::Object(map) = other else {
                unreachable!()
            };
            map
        }
    };
    for (key, value) in extra {
        map.entry(key).or_insert(value);
    }
}

fn output_mentions_session(output: &Value) -> bool {
    let text = output.to_string();
    text.contains("session_id") || text.contains("session ID")
}

fn extract_session_ids(output: &Value) -> Vec<String> {
    static SESSION_ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)(?:"session_id"\s*:\s*"?|session\s+id\s*:?\s*#?)(\d+)"#,
        )
        .unwrap()
    });
    fn collect(value: &Value, ids: &mut Vec<String>) {
        match value {
            Value::String(text) => {
                for captures in SESSION_ID.captures_iter(text) {
                    let id = captures[1].to_owned();
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, ids);
                }
            }
            Value::Object(map) => {
                if let Some(direct) = map.get("session_id") {
                    let direct_id = direct
                        .as_u64()
                        .map(|n| n.to_string())
                        .or_else(|| {
                            direct.as_str().map(str::trim).map(str::to_owned)
                        })
                        .filter(|s| !s.is_empty());
                    if let Some(id) = direct_id
                        && !ids.contains(&id)
                    {
                        ids.push(id);
                    }
                }
                for child in map.values() {
                    collect(child, ids);
                }
            }
            _ => {}
        }
    }
    let mut ids = Vec::new();
    collect(output, &mut ids);
    ids
}

fn text_is_running_cell_placeholder(text: &str) -> bool {
    let Some(rest) = text.trim().strip_prefix("Script running with cell ID ")
    else {
        return false;
    };
    let mut lines = rest.lines();
    let _ = lines.next();
    lines.all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty()
            || trimmed.starts_with("Wall time ")
            || trimmed == "Output:"
    })
}

pub fn output_is_running_cell(output: &Value) -> bool {
    match output {
        Value::String(text) => text_is_running_cell_placeholder(text),
        Value::Array(items) => {
            !items.is_empty()
                && items.iter().all(|item| {
                    item["type"].as_str().is_none_or(|kind| kind == "text")
                        && item["text"]
                            .as_str()
                            .is_some_and(text_is_running_cell_placeholder)
                })
        }
        _ => false,
    }
}

pub fn output_is_replaceable(existing: Option<&Value>) -> bool {
    existing.is_none_or(|v| {
        v.is_null()
            || output_is_running_cell(v)
            || v.as_array().is_some_and(Vec::is_empty)
    })
}
