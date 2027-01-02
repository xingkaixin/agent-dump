use super::{
    theme::{UI, badge, bold, dim},
    tui,
};
use agent_dump_core::{
    output::{i18n::t, render},
    query::{
        Query, context,
        scanner::WindowScope,
        text::{Mode, TextQuery},
        transcript::{message_texts, tool_has_error},
    },
    session::{Message, Part, SessionData, ToolPart},
};
use crossterm::{
    clipboard::CopyToClipboard,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MAX_COLLAPSED_TOOLS: usize = 6;
// Long enough to swallow key repeat while scrolling the list, short enough
// that a single keypress still feels immediate.
const SETTLE: Duration = Duration::from_millis(120);
const LAZY_TEXT_THRESHOLD: usize = 16 * 1024;
const BLOCK_TARGET_BYTES: usize = 16 * 1024;
const BLOCK_MAX_ROWS: usize = 200;
const MAX_CACHED_BLOCKS: usize = 8;
const MAX_CACHED_TOOL_JSON_BYTES: usize = 4 * 1024 * 1024;
const JSON_STRING_FAST_THRESHOLD: usize = 32 * 1024;
const MAX_PATCH_SCAN_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct Entry {
    pub title: String,
    pub provider: String,
    pub model: String,
    pub day: String,
    pub time: String,
    pub count: String,
    pub place: String,
    pub snippet: String,
    pub meta: String,
    pub uri: String,
}

pub enum Action {
    Select,
    Export {
        locator: Option<String>,
        context: usize,
    },
    ExportMarked(Vec<usize>),
    Search(String),
    Refresh,
    CycleProvider,
    CycleDays,
    ToggleHere,
    ToggleError,
    Quit,
}

#[derive(Clone, Copy)]
enum InputScope {
    Sessions,
    Messages,
}

#[derive(Default)]
enum Overlay {
    #[default]
    None,
    Help(u16),
    Editing(InputScope, String),
}

struct Slot {
    header: bool,
    top: usize,
    start: usize,
    end: usize,
}

#[derive(Clone, Copy)]
struct Chunk {
    first: usize,
    last: usize,
    folded: bool,
    detailed: bool,
}

impl Chunk {
    const fn contains(self, message: usize) -> bool {
        self.first <= message && message <= self.last
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    User,
    Assistant,
    Role,
    Text,
    Tool,
    ToolOk,
    ToolError,
    Blank,
}

#[derive(Clone)]
struct Row {
    gutter: String,
    kind: Kind,
    text: String,
}

impl Row {
    const fn new(gutter: String, kind: Kind, text: String) -> Self {
        Self { gutter, kind, text }
    }
    const fn text(text: String) -> Self {
        Self::new(String::new(), Kind::Text, text)
    }
}

struct ViewRow {
    marker: &'static str,
    row: Row,
    active: bool,
    focused: bool,
}

#[derive(Default)]
struct View {
    rows: Vec<ViewRow>,
    first: usize,
    last: usize,
}

#[derive(Default)]
struct Body {
    chunks: Vec<Chunk>,
    rows: Vec<Option<ChunkRows>>,
    viewed_chunks: Vec<usize>,
    notice: String,
    provider: String,
    source_ptr: usize,
    source_id: String,
    source_error: Option<String>,
    width: usize,
    top: (usize, usize),
    active: Option<(usize, usize)>,
    focused: Option<usize>,
    total: usize,
    built: bool,
    zh: bool,
}

enum ChunkRows {
    Eager(Vec<Row>),
    Lazy(Box<LazyChunk>),
}

struct TextBlock {
    byte_start: usize,
    byte_end: usize,
    row_start: usize,
    row_count: usize,
    ascii_single_line: bool,
}

struct CachedBlock {
    block_index: usize,
    rows: Vec<String>,
}

struct LazyText {
    effective_end: usize,
    indexed_byte: usize,
    indexed_rows: usize,
    done: bool,
    blocks: Vec<TextBlock>,
    cache: Vec<CachedBlock>,
}

enum LazySegment {
    Fixed(Vec<Row>),
    MessagePart {
        msg_index: usize,
        part_index: usize,
        text: LazyText,
    },
    OwnedText {
        source: String,
        text: LazyText,
    },
    ToolJson {
        msg_index: usize,
        part_index: usize,
        formatted: Option<String>,
        text: Option<LazyText>,
        known_rows: Option<usize>,
    },
    FoldedMessage {
        msg_index: usize,
        built: Option<Vec<Self>>,
        known_rows: Option<usize>,
    },
}

type ToolJsonKey = (usize, Option<usize>);

struct LazyChunk {
    segments: Vec<LazySegment>,
    tool_json_lru: Vec<ToolJsonKey>,
    tool_json_bytes: usize,
    frame_active: bool,
    current_frame_keys: Vec<ToolJsonKey>,
    pinned_frame_keys: Vec<ToolJsonKey>,
    last_locate: Option<(Vec<String>, Option<usize>)>,
}

#[derive(Default)]
struct State {
    selected: usize,
    body_focus: bool,
    expanded: bool,
    query: Query,
    finder: Option<TextQuery>,
    overlay: Overlay,
    context: Option<usize>,
    hits: Vec<usize>,
    hit: usize,
    marked: BTreeSet<usize>,
    body: Body,
}

pub struct Reader {
    terminal: ratatui::DefaultTerminal,
    _restore: tui::Restore,
    entries: Vec<Arc<Entry>>,
    slots: Vec<Slot>,
    provider_width: usize,
    list_offset: usize,
    query: Query,
    finder: Option<TextQuery>,
    window: WindowScope,
    scope: String,
    state: State,
    pending: Option<Event>,
    page: usize,
    zh: bool,
    pub status: String,
    pub partial: bool,
}

impl Reader {
    pub fn new(
        entries: Vec<Arc<Entry>>,
        query: &Query,
        window: WindowScope,
        scope: String,
        zh: bool,
    ) -> crate::Result<Self> {
        let restore = tui::Restore;
        let slots = slots(&entries);
        let provider_width = max_provider_width(&entries);
        Ok(Self {
            terminal: tui::init()?,
            _restore: restore,
            slots,
            provider_width,
            entries,
            list_offset: 0,
            state: State::with_query(query, 0),
            finder: finder(query),
            query: query.clone(),
            window,
            scope,
            pending: None,
            page: 1,
            zh,
            status: String::new(),
            partial: false,
        })
    }

    pub fn set_results(&mut self, entries: Vec<Arc<Entry>>, query: &Query) {
        self.set_results_preserving(entries, query, None);
    }

    pub fn set_results_preserving(
        &mut self,
        entries: Vec<Arc<Entry>>,
        query: &Query,
        preserve_uri: Option<&str>,
    ) {
        let preserved = preserve_uri
            .and_then(|uri| entries.iter().position(|entry| entry.uri == uri));
        let (selected, body_focus, expanded) = match preserved {
            Some(index) => (index, self.state.body_focus, self.state.expanded),
            None => (0, false, false),
        };
        let marked_uris: BTreeSet<_> = self
            .state
            .marked
            .iter()
            .filter_map(|&row| self.entries.get(row))
            .map(|entry| entry.uri.as_str())
            .collect();
        let marked = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                preserve_uri.is_some()
                    && marked_uris.contains(entry.uri.as_str())
            })
            .map(|(row, _)| row)
            .collect();
        self.slots = slots(&entries);
        self.provider_width = max_provider_width(&entries);
        self.entries = entries;
        self.list_offset = 0;
        self.finder = finder(query);
        self.query = query.clone();
        self.state = State::with_query(query, selected);
        self.state.marked = marked;
        self.state.body_focus = body_focus;
        self.state.expanded = expanded;
    }

    pub fn set_scope(&mut self, scope: String) {
        self.scope = scope;
    }

    pub const fn set_window(&mut self, window: WindowScope) {
        self.window = window;
    }

    pub fn selected_uri(&self) -> Option<&str> {
        self.entries
            .get(self.state.selected)
            .map(|entry| entry.uri.as_str())
    }

    pub const fn selected(&self) -> usize {
        self.state.selected
    }

    fn geometry(&self) -> crate::Result<Geometry> {
        let size = self.terminal.size()?;
        Ok(Geometry::new(
            Rect::new(0, 0, size.width, size.height),
            self.state.body_focus,
        ))
    }

    fn measure(&mut self) -> crate::Result<()> {
        if let Some(body) = self.geometry()?.body {
            let content = split_body(body).1;
            self.page = usize::from(content.height).max(1);
            self.state.body.set_width(
                usize::from(content.width)
                    .saturating_sub(gutter_width(self.state.body.total) + 2)
                    .max(1),
            );
        }
        Ok(())
    }

    fn render(&mut self, data: Option<&SessionData>) -> crate::Result<()> {
        let geometry = self.geometry()?;
        if let (Some(list), Some(slot)) =
            (geometry.list, self.slots.get(self.state.selected))
        {
            self.list_offset = follow(
                self.list_offset,
                slot.top,
                slot.end,
                usize::from(split_list(list).1.height),
            );
        }
        let view = if geometry.body.is_some() && self.state.body.built {
            self.measure()?;
            self.state.body.view(
                data,
                self.page,
                &self.state.hits,
                self.state.hit,
            )
        } else {
            View::default()
        };
        let Self {
            terminal,
            entries,
            slots,
            provider_width,
            list_offset,
            query,
            finder,
            window,
            scope,
            state,
            status,
            partial,
            zh,
            ..
        } = self;
        let screen = Screen {
            entries,
            slots,
            provider_width: *provider_width,
            list_offset: *list_offset,
            query,
            finder: finder.as_ref(),
            window: *window,
            scope,
            state,
            status,
            partial: *partial,
            view: &view,
            zh: *zh,
        };
        terminal.draw(|frame| draw(frame, &geometry, &screen))?;
        Ok(())
    }

    fn reload(
        &mut self,
        data: Option<&SessionData>,
        error: Option<&str>,
        jump: bool,
    ) -> crate::Result<()> {
        self.state.body.provider = self
            .selected_uri()
            .and_then(|uri| uri.split_once("://"))
            .map_or_else(String::new, |(scheme, _)| scheme.to_owned());
        self.state.rebuild(data, error, self.zh);
        self.measure()?;
        if jump {
            self.state.jump(data, self.page);
        }
        Ok(())
    }

    fn toggle_excerpt(&mut self) {
        if self.state.context.is_some() {
            self.state.context = None;
            self.status.clear();
        } else if !self.state.hits.is_empty() {
            self.state.context = Some(3);
            self.state.body_focus = true;
            self.status.clear();
        } else {
            self.status = t("READER_NEED_HIT", self.zh, &[]);
        }
    }

    fn submit(
        &mut self,
        scope: InputScope,
        input: String,
        data: Option<&SessionData>,
    ) -> crate::Result<Option<Action>> {
        if matches!(scope, InputScope::Sessions) {
            self.status = t("READER_SEARCHING", self.zh, &[]);
            self.render(data)?;
            return Ok(Some(Action::Search(input)));
        }
        self.state.query = Query {
            keyword: Some(input),
            ..Query::default()
        };
        self.state.context = None;
        self.state.search(data);
        self.state.body_focus = true;
        self.status = t(
            "READER_MATCHES",
            self.zh,
            &[("count", self.state.hits.len().to_string())],
        );
        Ok(None)
    }

    fn preview(&mut self, selected: usize) {
        let marked = std::mem::take(&mut self.state.marked);
        self.state = State::with_query(&self.query, selected);
        self.state.marked = marked;
        self.status.clear();
    }

    fn navigate(
        &mut self,
        key: KeyCode,
        data: Option<&SessionData>,
    ) -> crate::Result<bool> {
        let count = self.entries.len();
        let mut selected = step(self.state.selected, key, count);
        if selected == self.state.selected {
            return Ok(false);
        }
        loop {
            if selected != self.state.selected {
                self.preview(selected);
            }
            self.render(data)?;
            if !event::poll(SETTLE)? {
                return Ok(true);
            }
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Release => {}
                Event::Key(key) if moves(key.code) => {
                    selected = step(selected, key.code, count);
                }
                event => {
                    self.pending = Some(event);
                    return Ok(true);
                }
            }
        }
    }

    pub fn next(
        &mut self,
        data: Option<&SessionData>,
        error: Option<&str>,
    ) -> crate::Result<Action> {
        let provider = self
            .selected_uri()
            .and_then(|uri| uri.split_once("://"))
            .map_or("", |(scheme, _)| scheme);
        if self.state.body.built
            && self
                .state
                .body
                .matches_source(data, error, provider, self.zh)
        {
            self.measure()?;
        } else {
            let previous_hit = self.state.hit;
            self.state.search(data);
            self.state.hit =
                previous_hit.min(self.state.hits.len().saturating_sub(1));
            let fresh = !self.state.body.built;
            self.reload(data, error, fresh && !self.state.hits.is_empty())?;
        }
        loop {
            self.render(data)?;
            let size = self.terminal.size()?;
            match self.pending.take().map_or_else(event::read, Ok)? {
                Event::Paste(text) => {
                    if let Overlay::Editing(_, input) = &mut self.state.overlay
                    {
                        input.push_str(&render::safe_body(&text));
                    }
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        return Ok(Action::Quit);
                    }
                    match &mut self.state.overlay {
                        Overlay::Help(offset) => {
                            if scroll_help(offset, key.code, size.height) {
                                self.state.overlay = Overlay::None;
                            }
                            continue;
                        }
                        Overlay::Editing(scope, input) => {
                            match key.code {
                                KeyCode::Esc => {
                                    self.state.overlay = Overlay::None;
                                }
                                KeyCode::Backspace => {
                                    input.pop();
                                }
                                KeyCode::Char(c) if !c.is_control() => {
                                    input.push(c);
                                }
                                KeyCode::Enter => {
                                    let scope = *scope;
                                    let input = std::mem::take(input);
                                    self.state.overlay = Overlay::None;
                                    if let Some(action) =
                                        self.submit(scope, input, data)?
                                    {
                                        return Ok(action);
                                    }
                                    let jump = !self.state.hits.is_empty();
                                    self.reload(data, error, jump)?;
                                }
                                _ => {}
                            }
                            continue;
                        }
                        Overlay::None => {}
                    }
                    if let Some(action) = self.handle(key.code, data, error)? {
                        return Ok(action);
                    }
                }
                _ => {}
            }
        }
    }

    fn handle(
        &mut self,
        key: KeyCode,
        data: Option<&SessionData>,
        error: Option<&str>,
    ) -> crate::Result<Option<Action>> {
        let page = self.page;
        match key {
            KeyCode::Esc if self.state.context.is_some() => {
                self.state.context = None;
                self.status.clear();
                self.reload(data, error, true)?;
            }
            KeyCode::Esc | KeyCode::Char('q' | 'Q') => {
                return Ok(Some(Action::Quit));
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.state.body_focus = !self.state.body_focus;
            }
            KeyCode::Right => self.state.body_focus = true,
            KeyCode::Enter => {
                if self.state.body_focus {
                    if let Some(data) = data {
                        self.state.body.toggle_focused(data);
                    }
                } else {
                    self.state.body_focus = true;
                }
            }
            KeyCode::Left => self.state.body_focus = false,
            KeyCode::Char('/') => {
                self.state.overlay =
                    Overlay::Editing(InputScope::Messages, String::new());
            }
            KeyCode::Char('s') => {
                self.state.overlay =
                    Overlay::Editing(InputScope::Sessions, String::new());
            }
            KeyCode::Char('c') => {
                return Ok(Some(Action::Search(String::new())));
            }
            KeyCode::Char('C') => {
                let uri = self
                    .entries
                    .get(self.state.selected)
                    .map(|entry| entry.uri.as_str());
                self.status = match uri
                    .zip(data)
                    .and_then(|(uri, data)| self.state.copy_cited(uri, data))
                {
                    Some(target) => match execute!(
                        self.terminal.backend_mut(),
                        CopyToClipboard::to_clipboard_from(target.text())
                    ) {
                        Ok(()) => target.status(self.zh),
                        Err(error) => render::safe_line(&error.to_string()),
                    },
                    None => t("READER_COPY_EMPTY", self.zh, &[]),
                };
            }
            KeyCode::Char('?') => self.state.overlay = Overlay::Help(0),
            KeyCode::Char('x') => {
                self.toggle_excerpt();
                self.reload(data, error, true)?;
            }
            KeyCode::Char('+' | '=' | '-') if self.state.context.is_some() => {
                let radius = self.state.context.unwrap_or(0);
                self.state.context = Some(if key == KeyCode::Char('-') {
                    radius.saturating_sub(1)
                } else {
                    radius
                        .saturating_add(1)
                        .min(data.map_or(0, |data| data.messages.len()))
                });
                self.reload(data, error, true)?;
            }
            KeyCode::Char('t') => {
                self.state.expanded = !self.state.expanded;
                self.reload(data, error, false)?;
            }
            KeyCode::Char(' ') if !self.entries.is_empty() => {
                if !self.state.marked.remove(&self.state.selected) {
                    self.state.marked.insert(self.state.selected);
                }
                self.status.clear();
            }
            KeyCode::Char('e')
                if !self.state.marked.is_empty()
                    && self.state.context.is_none() =>
            {
                return Ok(Some(Action::ExportMarked(
                    self.state.marked.iter().copied().collect(),
                )));
            }
            KeyCode::Char('e') if data.is_some() => {
                match self.state.export(data.unwrap(), self.zh) {
                    Ok(action) => return Ok(Some(action)),
                    Err(error) => {
                        self.status = render::safe_line(&error.to_string());
                    }
                }
            }
            KeyCode::Char('y') if !self.entries.is_empty() => {
                self.status = match execute!(
                    self.terminal.backend_mut(),
                    CopyToClipboard::to_clipboard_from(
                        &self.entries[self.state.selected].uri
                    )
                ) {
                    Ok(()) => t("READER_COPY_REQUEST", self.zh, &[]),
                    Err(error) => render::safe_line(&error.to_string()),
                };
            }
            KeyCode::Char('Y') => {
                self.status =
                    match data.and_then(|data| self.state.copy_target(data)) {
                        Some(target) => match execute!(
                            self.terminal.backend_mut(),
                            CopyToClipboard::to_clipboard_from(target.text())
                        ) {
                            Ok(()) => target.status(self.zh),
                            Err(error) => render::safe_line(&error.to_string()),
                        },
                        None => t("READER_COPY_EMPTY", self.zh, &[]),
                    };
            }
            KeyCode::Char('r') => {
                self.status = t("READER_REFRESHING", self.zh, &[]);
                self.render(data)?;
                return Ok(Some(Action::Refresh));
            }
            KeyCode::Char('p') => {
                return Ok(Some(Action::CycleProvider));
            }
            KeyCode::Char('d') => {
                self.status = t("READER_REFRESHING", self.zh, &[]);
                self.render(data)?;
                return Ok(Some(Action::CycleDays));
            }
            KeyCode::Char('.') => {
                return Ok(Some(Action::ToggleHere));
            }
            KeyCode::Char('f') => {
                return Ok(Some(Action::ToggleError));
            }
            KeyCode::Char('n' | 'N') if !self.state.hits.is_empty() => {
                let count = self.state.hits.len();
                self.state.hit = if key == KeyCode::Char('N') {
                    (self.state.hit + count - 1) % count
                } else {
                    (self.state.hit + 1) % count
                };
                self.state.body_focus = true;
                if self.state.context.is_some() {
                    self.reload(data, error, true)?;
                } else {
                    self.measure()?;
                    self.state.jump(data, self.page);
                }
            }
            KeyCode::Up | KeyCode::Char('k') if self.state.body_focus => {
                self.state.body.up(data, 1);
            }
            KeyCode::Down | KeyCode::Char('j') if self.state.body_focus => {
                self.state.body.down(data, 1);
            }
            KeyCode::PageUp => {
                self.state.body_focus = true;
                self.state.body.up(data, page);
            }
            KeyCode::PageDown => {
                self.state.body_focus = true;
                self.state.body.down(data, page);
            }
            KeyCode::Home if self.state.body_focus => self.state.body.home(),
            KeyCode::End if self.state.body_focus => {
                self.state.body.end(data, page);
            }
            code if moves(code) => {
                if self.navigate(code, data)? {
                    return Ok(Some(Action::Select));
                }
            }
            _ => {}
        }
        Ok(None)
    }
}

const fn moves(key: KeyCode) -> bool {
    matches!(
        key,
        KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Char('k' | 'j')
    )
}

const fn scroll_help(offset: &mut u16, key: KeyCode, height: u16) -> bool {
    match key {
        KeyCode::Esc | KeyCode::Char('?' | 'q') => return true,
        KeyCode::Up | KeyCode::Char('k') => *offset = offset.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => {
            *offset = offset.saturating_add(1);
        }
        KeyCode::PageUp => {
            *offset = offset.saturating_sub(height.saturating_sub(2));
        }
        KeyCode::PageDown => {
            *offset = offset.saturating_add(height.saturating_sub(2));
        }
        KeyCode::Home => *offset = 0,
        _ => {}
    }
    false
}

fn step(selected: usize, key: KeyCode, rows: usize) -> usize {
    match key {
        KeyCode::Up | KeyCode::Char('k') => selected.saturating_sub(1),
        KeyCode::Home => 0,
        KeyCode::End => rows.saturating_sub(1),
        _ => (selected + 1).min(rows.saturating_sub(1)),
    }
}

const fn follow(offset: usize, top: usize, end: usize, height: usize) -> usize {
    if top < offset {
        top
    } else if end > offset + height {
        end.saturating_sub(height)
    } else {
        offset
    }
}

fn finder(query: &Query) -> Option<TextQuery> {
    query
        .keyword
        .as_deref()
        .map(|keyword| TextQuery::new(keyword, Mode::Terms))
        .filter(|finder| !finder.literals.is_empty())
}

fn max_provider_width(entries: &[Arc<Entry>]) -> usize {
    entries
        .iter()
        .map(|entry| entry.provider.width())
        .max()
        .unwrap_or(0)
        .min(16)
}

fn slots(entries: &[Arc<Entry>]) -> Vec<Slot> {
    let mut line = 0;
    let mut previous: Option<&str> = None;
    entries
        .iter()
        .map(|entry| {
            let header =
                !entry.day.is_empty() && previous != Some(entry.day.as_str());
            previous = Some(entry.day.as_str());
            if line > 0 {
                line += 1;
            }
            let top = line;
            line += usize::from(header);
            let start = line;
            line += if entry.snippet.is_empty() { 2 } else { 3 };
            Slot {
                header,
                top,
                start,
                end: line,
            }
        })
        .collect()
}

impl State {
    fn with_query(query: &Query, selected: usize) -> Self {
        Self {
            selected,
            query: query.clone(),
            ..Self::default()
        }
    }

    fn export(&self, data: &SessionData, zh: bool) -> crate::Result<Action> {
        let locator = if self.context.is_some() {
            let target = self
                .hits
                .get(self.hit)
                .ok_or_else(|| t("READER_NEED_HIT", zh, &[]))?;
            Some(format!("{}:{}", context::revision(data)?, target + 1))
        } else {
            None
        };
        Ok(Action::Export {
            locator,
            context: self.context.unwrap_or(0),
        })
    }

    fn context_range(&self, total: usize) -> Option<std::ops::Range<usize>> {
        let radius = self.context?;
        let &target = self.hits.get(self.hit)?;
        Some(
            target.saturating_sub(radius)
                ..target.saturating_add(radius).saturating_add(1).min(total),
        )
    }

    fn search(&mut self, data: Option<&SessionData>) {
        self.hits = data
            .map(|data| context::hits(data, &self.query))
            .unwrap_or_default();
        self.hit = 0;
        self.finder = finder(&self.query);
    }

    fn rebuild(
        &mut self,
        data: Option<&SessionData>,
        error: Option<&str>,
        zh: bool,
    ) {
        let range =
            data.and_then(|data| self.context_range(data.messages.len()));
        let body = &mut self.body;
        let same_source =
            body.built && body.matches_source(data, error, &body.provider, zh);
        let anchor = body
            .chunks
            .get(body.top.0)
            .map(|chunk| (chunk.first, body.top.1));
        let focused_message = body
            .focused
            .and_then(|i| body.chunks.get(i))
            .map(|c| c.first);
        let previous_active = body.active.and_then(|(chunk_idx, row)| {
            body.chunks.get(chunk_idx).map(|c| (c.first, row))
        });
        let old_chunks = if same_source {
            std::mem::take(&mut body.chunks)
        } else {
            body.chunks.clear();
            Vec::new()
        };
        let mut old_rows = if same_source {
            std::mem::take(&mut body.rows)
        } else {
            Vec::new()
        };
        body.notice.clear();
        body.active = None;
        body.built = true;
        body.zh = zh;
        body.total = data.map_or(0, |data| data.messages.len());
        body.record_source(data, error);
        if let Some(error) = error {
            error.clone_into(&mut body.notice);
        } else if let Some(data) = data {
            for index in range.unwrap_or(0..data.messages.len()) {
                let detailed =
                    self.expanded || self.hits.binary_search(&index).is_ok();
                let folded =
                    !detailed && !has_message_text(&data.messages[index]);
                match body.chunks.last_mut() {
                    Some(last)
                        if folded && last.folded && last.last + 1 == index =>
                    {
                        last.last = index;
                    }
                    _ => body.chunks.push(Chunk {
                        first: index,
                        last: index,
                        folded,
                        detailed,
                    }),
                }
            }
            if body.chunks.is_empty() {
                body.notice = t("READER_EMPTY_BODY", zh, &[]);
            }
        } else {
            body.notice = t("READER_NO_MATCHES", zh, &[]);
        }
        body.focused =
            focused_message.and_then(|message| body.chunk_of(message));
        body.viewed_chunks.clear();
        body.rows = Vec::with_capacity(body.chunks.len());
        if same_source && let Some(data) = data {
            let mut old_i = 0usize;
            for &chunk in &body.chunks {
                while old_i < old_chunks.len()
                    && old_chunks[old_i].first < chunk.first
                {
                    old_i += 1;
                }
                let reusable = old_chunks.get(old_i).is_some_and(|old| {
                    old.first == chunk.first
                        && old.last == chunk.last
                        && old.folded == chunk.folded
                        && (old.detailed == chunk.detailed
                            || (!chunk.folded
                                && !message_has_tools(
                                    &data.messages[chunk.first],
                                )))
                });
                if reusable {
                    body.rows.push(old_rows[old_i].take());
                } else {
                    body.rows.push(None);
                }
            }
            if let Some((active_first, active_row)) = previous_active
                && let Some(new_idx) = body.chunk_of(active_first)
                && body.chunks[new_idx].first == active_first
                && body.rows[new_idx].is_some()
            {
                body.active = Some((new_idx, active_row));
            }
        } else {
            body.rows.resize_with(body.chunks.len(), || None);
        }
        body.top = anchor
            .and_then(|(first, row)| {
                let chunk = body.chunk_of(first)?;
                Some((
                    chunk,
                    if body.chunks[chunk].first == first {
                        row
                    } else {
                        0
                    },
                ))
            })
            .unwrap_or_default();
    }

    fn jump(&mut self, data: Option<&SessionData>, page: usize) {
        if let (Some(data), Some(&message)) = (data, self.hits.get(self.hit)) {
            let before = if self.context.is_some() {
                page / 2
            } else {
                2.min(page.saturating_sub(1))
            };
            self.body
                .locate(data, message, self.finder.as_ref(), before);
        }
    }

    fn copy_target(&mut self, data: &SessionData) -> Option<CopyTarget> {
        if let Some(range) = self.context_range(data.messages.len()) {
            let mut blocks = Vec::new();
            for index in range.clone() {
                let message = &data.messages[index];
                let body = message_copy_text(message);
                if !body.is_empty() {
                    blocks.push(format!(
                        "#{} [{}]\n{body}",
                        index + 1,
                        message.role
                    ));
                }
            }
            let text = blocks.join("\n\n");
            if text.is_empty() {
                return None;
            }
            return Some(CopyTarget::Range {
                start: range.start + 1,
                end: range.end,
                text,
            });
        }
        let chunk = self.body.focused_chunk(data)?;
        let messages = &data.messages[chunk.first..=chunk.last];
        if chunk.folded {
            let text = tools(messages);
            if text.is_empty() {
                return None;
            }
            return Some(if chunk.first == chunk.last {
                CopyTarget::Message {
                    position: chunk.first + 1,
                    text,
                }
            } else {
                CopyTarget::Range {
                    start: chunk.first + 1,
                    end: chunk.last + 1,
                    text,
                }
            });
        }
        let text = message_copy_text(&messages[0]);
        if text.is_empty() {
            return None;
        }
        Some(CopyTarget::Message {
            position: chunk.first + 1,
            text,
        })
    }

    fn copy_cited(
        &mut self,
        uri: &str,
        data: &SessionData,
    ) -> Option<CopyTarget> {
        let range = if self.context.is_some() {
            self.context_range(data.messages.len())?
        } else {
            let chunk = self.body.focused_chunk(data)?;
            let start = chunk.first.saturating_sub(1);
            let end = chunk.last.saturating_add(2).min(data.messages.len());
            start..end
        };
        if range.is_empty() {
            return None;
        }
        let mut blocks = Vec::new();
        for index in range.clone() {
            let message = &data.messages[index];
            if !matches!(message.role.as_str(), "user" | "assistant") {
                continue;
            }
            let body = cited_message_text(message);
            if !body.is_empty() {
                blocks.push(format!(
                    "### #{} {}\n{}",
                    index + 1,
                    message.role,
                    render::safe_body(&body)
                ));
            }
        }
        if blocks.is_empty() {
            return None;
        }
        let start = range.start + 1;
        let end = range.end;
        let text = format!(
            "source: {}#msg-{start}-{end}\n\n{}",
            render::safe_line(uri),
            blocks.join("\n\n")
        );
        Some(CopyTarget::Cited { start, end, text })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CopyTarget {
    Message {
        position: usize,
        text: String,
    },
    Range {
        start: usize,
        end: usize,
        text: String,
    },
    Cited {
        start: usize,
        end: usize,
        text: String,
    },
}

impl CopyTarget {
    fn text(&self) -> &str {
        match self {
            Self::Message { text, .. }
            | Self::Range { text, .. }
            | Self::Cited { text, .. } => text,
        }
    }

    fn status(&self, zh: bool) -> String {
        match self {
            Self::Message { position, .. } => t(
                "READER_COPY_MESSAGE",
                zh,
                &[("position", position.to_string())],
            ),
            Self::Range { start, end, .. } => t(
                "READER_COPY_EXCERPT",
                zh,
                &[("start", start.to_string()), ("end", end.to_string())],
            ),
            Self::Cited { start, end, .. } => t(
                "READER_COPY_CITED",
                zh,
                &[("start", start.to_string()), ("end", end.to_string())],
            ),
        }
    }
}

fn cited_message_text(message: &Message) -> String {
    let mut parts = Vec::new();
    for part in &message.parts {
        match part {
            Part::Text(text) if !text.text.is_empty() => {
                parts.push(text.text.as_str());
            }
            Part::Plan(plan) if !plan.input.trim().is_empty() => {
                parts.push(plan.input.trim());
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

fn message_copy_text(message: &Message) -> String {
    let text = message_texts(message).join("\n\n");
    if !text.is_empty() {
        return text;
    }
    tools(std::slice::from_ref(message))
}

fn message_has_tools(message: &Message) -> bool {
    message
        .parts
        .iter()
        .any(|part| matches!(part, Part::Tool(_)))
}

fn has_message_text(message: &Message) -> bool {
    if message
        .parts
        .iter()
        .filter_map(Part::content)
        .any(|s| s.chars().any(|c| !c.is_whitespace()))
    {
        return true;
    }
    let Some(content) = message.extra.get("content") else {
        return false;
    };
    match content {
        Value::String(text) => text.chars().any(|c| !c.is_whitespace()),
        Value::Array(items) => items.iter().any(|item| {
            if let Some(text) = item.as_str() {
                text.chars().any(|c| !c.is_whitespace())
            } else {
                let value = &item["text"];
                agent_dump_core::compat::value::truthy(value)
                    && agent_dump_core::compat::value::string(value)
                        .chars()
                        .any(|c| !c.is_whitespace())
            }
        }),
        _ => false,
    }
}

impl Body {
    fn record_source(
        &mut self,
        data: Option<&SessionData>,
        error: Option<&str>,
    ) {
        self.source_ptr = data.map_or(0, |d| std::ptr::from_ref(d) as usize);
        self.source_id = data.map_or_else(String::new, |d| d.id.clone());
        self.source_error = error.map(str::to_owned);
    }

    fn matches_source(
        &self,
        data: Option<&SessionData>,
        error: Option<&str>,
        provider: &str,
        zh: bool,
    ) -> bool {
        let ptr = data.map_or(0, |d| std::ptr::from_ref(d) as usize);
        let id = data.map_or("", |d| d.id.as_str());
        let total = data.map_or(0, |d| d.messages.len());
        self.source_ptr == ptr
            && self.source_id == id
            && self.total == total
            && self.source_error.as_deref() == error
            && self.provider == provider
            && self.zh == zh
    }

    fn set_width(&mut self, width: usize) {
        if width != self.width {
            self.width = width;
            self.viewed_chunks.clear();
            self.rows.iter_mut().for_each(|rows| *rows = None);
        }
    }

    fn chunk_of(&self, message: usize) -> Option<usize> {
        let index = self.chunks.partition_point(|chunk| chunk.last < message);
        self.chunks
            .get(index)
            .is_some_and(|chunk| chunk.contains(message))
            .then_some(index)
    }

    fn ensure_chunk(&mut self, data: &SessionData, chunk: usize) {
        if self.rows[chunk].is_none() {
            let (span, width, zh) = (self.chunks[chunk], self.width, self.zh);
            let provider = self.provider.as_str();
            self.rows[chunk] =
                Some(build_chunk_rows(provider, data, span, width, zh));
        }
    }

    #[cfg(test)]
    fn rows_of(&mut self, data: &SessionData, chunk: usize) -> &[Row] {
        self.ensure_chunk(data, chunk);
        if matches!(self.rows[chunk], Some(ChunkRows::Lazy(_))) {
            let width = self.width;
            let zh = self.zh;
            let provider = self.provider.as_str();
            let materialized = match self.rows[chunk].as_mut().unwrap() {
                ChunkRows::Lazy(lazy) => {
                    lazy.materialize_all(provider, data, width, zh)
                }
                ChunkRows::Eager(_) => unreachable!(),
            };
            self.rows[chunk] = Some(ChunkRows::Eager(materialized));
        }
        match self.rows[chunk].as_ref().unwrap() {
            ChunkRows::Eager(rows) => rows.as_slice(),
            ChunkRows::Lazy(_) => unreachable!(),
        }
    }

    fn row_at(
        &mut self,
        data: &SessionData,
        chunk: usize,
        row: usize,
    ) -> Option<Row> {
        self.ensure_chunk(data, chunk);
        let width = self.width;
        let zh = self.zh;
        let provider = self.provider.as_str();
        match self.rows[chunk].as_mut().unwrap() {
            ChunkRows::Eager(rows) => rows.get(row).cloned(),
            ChunkRows::Lazy(lazy) => {
                lazy.row_at(provider, data, width, zh, row)
            }
        }
    }

    fn has_row(
        &mut self,
        data: &SessionData,
        chunk: usize,
        row: usize,
    ) -> bool {
        self.ensure_chunk(data, chunk);
        let width = self.width;
        let zh = self.zh;
        let provider = self.provider.as_str();
        match self.rows[chunk].as_mut().unwrap() {
            ChunkRows::Eager(rows) => row < rows.len(),
            ChunkRows::Lazy(lazy) => {
                lazy.has_row(provider, data, width, zh, row)
            }
        }
    }

    fn chunk_len(&mut self, data: &SessionData, chunk: usize) -> usize {
        self.ensure_chunk(data, chunk);
        let width = self.width;
        let zh = self.zh;
        let provider = self.provider.as_str();
        match self.rows[chunk].as_mut().unwrap() {
            ChunkRows::Eager(rows) => rows.len(),
            ChunkRows::Lazy(lazy) => lazy.total_rows(provider, data, width, zh),
        }
    }

    fn locate_in_chunk(
        &mut self,
        data: &SessionData,
        chunk: usize,
        finder: &TextQuery,
    ) -> Option<usize> {
        self.ensure_chunk(data, chunk);
        let width = self.width;
        let zh = self.zh;
        let provider = self.provider.as_str();
        match self.rows[chunk].as_mut().unwrap() {
            ChunkRows::Eager(rows) => rows.iter().position(|row| {
                row.kind == Kind::Text
                    && finder.first_literal_span(&row.text).is_some()
            }),
            ChunkRows::Lazy(lazy) => {
                lazy.find_first_match(provider, data, width, zh, finder)
            }
        }
    }

    fn focused_chunk_index(&mut self, data: &SessionData) -> Option<usize> {
        if let Some(chunk) = self.focused
            && chunk < self.chunks.len()
        {
            return Some(chunk);
        }
        let (chunk, row) = self.top;
        if chunk >= self.chunks.len() {
            return None;
        }
        if row > 0
            && self.width > 0
            && chunk + 1 < self.chunks.len()
            && self
                .row_at(data, chunk, row)
                .is_some_and(|item| item.kind == Kind::Blank)
        {
            return Some(chunk + 1);
        }
        Some(chunk)
    }

    fn focused_chunk(&mut self, data: &SessionData) -> Option<Chunk> {
        let index = self.focused_chunk_index(data)?;
        self.chunks.get(index).copied()
    }

    fn toggle_focused(&mut self, data: &SessionData) -> bool {
        let Some(index) = self.focused_chunk_index(data) else {
            return false;
        };
        let span = self.chunks[index];
        let has_tools = data.messages[span.first..=span.last]
            .iter()
            .any(message_has_tools);
        if !has_tools {
            return false;
        }
        let next = !span.detailed;
        self.chunks[index].detailed = next;
        self.rows[index] = None;
        if self.top.0 == index {
            self.top.1 = 0;
        }
        true
    }

    fn down(&mut self, data: Option<&SessionData>, lines: usize) {
        let Some(data) = data else { return };
        self.focused = None;
        let (mut chunk, mut row) = self.top;
        for _ in 0..lines {
            if chunk >= self.chunks.len() {
                break;
            }
            if self.has_row(data, chunk, row + 1) {
                row += 1;
            } else if chunk + 1 < self.chunks.len() {
                chunk += 1;
                row = 0;
            } else {
                break;
            }
        }
        self.top = (chunk, row);
    }

    fn up(&mut self, data: Option<&SessionData>, lines: usize) {
        let Some(data) = data else { return };
        self.focused = None;
        let (mut chunk, mut row) = self.top;
        for _ in 0..lines {
            if row > 0 {
                row -= 1;
            } else if chunk > 0 {
                chunk -= 1;
                row = self.chunk_len(data, chunk).saturating_sub(1);
            } else {
                break;
            }
        }
        self.top = (chunk, row);
    }

    const fn home(&mut self) {
        self.focused = None;
        self.top = (0, 0);
    }

    fn end(&mut self, data: Option<&SessionData>, page: usize) {
        let Some(found) = data else { return };
        self.focused = None;
        let Some(last) = self.chunks.len().checked_sub(1) else {
            return;
        };
        let row = self.chunk_len(found, last).saturating_sub(1);
        self.top = (last, row);
        self.up(data, page.saturating_sub(1));
    }

    fn locate(
        &mut self,
        data: &SessionData,
        message: usize,
        finder: Option<&TextQuery>,
        before: usize,
    ) {
        let Some(chunk) = self.chunk_of(message) else {
            return;
        };
        let row = finder
            .and_then(|finder| self.locate_in_chunk(data, chunk, finder))
            .unwrap_or(0);
        self.top = (chunk, row);
        self.active = Some((chunk, row));
        self.up(Some(data), before);
        self.focused = Some(chunk);
    }

    fn view(
        &mut self,
        data: Option<&SessionData>,
        height: usize,
        hits: &[usize],
        hit: usize,
    ) -> View {
        let mut view = View::default();
        let Some(data) = data.filter(|_| self.notice.is_empty()) else {
            for prev in self.viewed_chunks.drain(..) {
                if let Some(Some(ChunkRows::Lazy(lazy))) =
                    self.rows.get_mut(prev)
                {
                    lazy.clear_frame_pins();
                }
            }
            view.rows = wrap(&render::safe_body(&self.notice), self.width)
                .into_iter()
                .take(height)
                .map(|text| ViewRow {
                    marker: "",
                    row: Row::text(text),
                    active: false,
                    focused: false,
                })
                .collect();
            return view;
        };
        let (mut chunk, mut row) = self.top;
        if chunk < self.chunks.len()
            && row > 0
            && !self.has_row(data, chunk, row)
        {
            row = self.chunk_len(data, chunk).saturating_sub(1);
            self.top = (chunk, row);
        }
        view.first = self.chunks.get(chunk).map_or(0, |chunk| chunk.first);
        let focused = self.focused_chunk_index(data);
        let active = self.active;
        let target = hits.get(hit).copied();
        let mut current_viewed = Vec::new();
        while view.rows.len() < height && chunk < self.chunks.len() {
            let span = self.chunks[chunk];
            let marker = if target.is_some_and(|m| span.contains(m)) {
                "▶"
            } else if hits
                .get(hits.partition_point(|&m| m < span.first))
                .is_some_and(|&m| m <= span.last)
            {
                "◆"
            } else {
                ""
            };
            self.ensure_chunk(data, chunk);
            if let Some(ChunkRows::Lazy(lazy)) = self.rows[chunk].as_mut() {
                lazy.begin_frame();
                current_viewed.push(chunk);
            }
            let mut index = row;
            while view.rows.len() < height {
                let Some(item) = self.row_at(data, chunk, index) else {
                    break;
                };
                view.rows.push(ViewRow {
                    marker: if index == 0 { marker } else { "" },
                    active: active == Some((chunk, index)),
                    focused: focused == Some(chunk) && item.kind != Kind::Blank,
                    row: item,
                });
                index += 1;
            }
            if let Some(ChunkRows::Lazy(lazy)) = self.rows[chunk].as_mut() {
                lazy.end_frame();
            }
            view.last = span.last;
            chunk += 1;
            row = 0;
        }
        for prev in self.viewed_chunks.drain(..) {
            if !current_viewed.contains(&prev)
                && let Some(Some(ChunkRows::Lazy(lazy))) =
                    self.rows.get_mut(prev)
            {
                lazy.clear_frame_pins();
            }
        }
        self.viewed_chunks = current_viewed;
        view
    }
}

fn role_header(message: &Message, zh: bool) -> (Kind, String) {
    match message.role.as_str() {
        "user" => (Kind::User, t("READER_ROLE_USER", zh, &[])),
        "assistant" => {
            let base = t("READER_ROLE_ASSISTANT", zh, &[]);
            let label = match message.nickname.as_deref() {
                Some(nick) => {
                    let nick = render::safe_line(nick);
                    if nick.is_empty() {
                        base
                    } else {
                        format!("{base} ({nick})")
                    }
                }
                None => base,
            };
            (Kind::Assistant, label)
        }
        role => (Kind::Role, render::safe_line(role)),
    }
}

const fn unsafe_body_char(c: char) -> bool {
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

const fn is_printable_ascii(b: u8) -> bool {
    b >= 0x20 && b <= 0x7e
}

#[inline]
const fn all_printable_ascii_u64(w: u64) -> bool {
    const HI: u64 = 0x8080_8080_8080_8080;
    const LO_SPACE: u64 = 0x2020_2020_2020_2020;
    const ONE: u64 = 0x0101_0101_0101_0101;
    // All 8 bytes lie in 0x20..=0x7e iff none has bit 7 set, none borrows on -0x20,
    // and none overflows into bit 7 on +1 (rejecting 0x7f).
    ((w | w.wrapping_sub(LO_SPACE) | w.wrapping_add(ONE)) & HI) == 0
}

#[inline]
const fn zero_byte_mask_u64(x: u64) -> u64 {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    x.wrapping_sub(LO) & !x & HI
}

#[inline]
const fn all_definitely_safe_u64(w: u64) -> bool {
    const HI: u64 = 0x8080_8080_8080_8080;
    const LO_SPACE: u64 = 0x2020_2020_2020_2020;
    // Rejects any byte < 0x20 (without cross-byte borrow since w|HI >= 0x80),
    // 0x7f, or UTF-8 lead bytes 0xC2/0xD8/0xE2 that can start unsafe_body_char.
    let low_ctrl = !(w | HI).wrapping_sub(LO_SPACE) & !w & HI;
    (low_ctrl
        | zero_byte_mask_u64(w ^ 0x7F7F_7F7F_7F7F_7F7F)
        | zero_byte_mask_u64(w ^ 0xC2C2_C2C2_C2C2_C2C2)
        | zero_byte_mask_u64(w ^ 0xD8D8_D8D8_D8D8_D8D8)
        | zero_byte_mask_u64(w ^ 0xE2E2_E2E2_E2E2_E2E2))
        == 0
}

#[inline]
fn scan_printable_ascii(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start;
    while i + 8 <= limit {
        let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
        if !all_printable_ascii_u64(w) {
            break;
        }
        i += 8;
    }
    while i < limit && is_printable_ascii(bytes[i]) {
        i += 1;
    }
    i
}

#[inline]
fn char_display_width(c: char) -> usize {
    if c <= '\x7f' {
        usize::from(c >= ' ' && c != '\x7f')
    } else if ('\u{4E00}'..='\u{9FFF}').contains(&c)
        || ('\u{FF01}'..='\u{FF60}').contains(&c)
    {
        2
    } else {
        c.width().unwrap_or(0)
    }
}

#[inline]
fn unsafe_byte_len(bytes: &[u8], i: usize) -> usize {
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

fn extract_split_window(
    raw: &str,
    limit: usize,
    u_start: usize,
    u_end: usize,
    need: usize,
    window_buf: &mut String,
) -> (usize, usize) {
    let mut left_start = u_start;
    let mut left_count = 0usize;
    for (rel_idx, ch) in raw[..u_start].char_indices().rev() {
        if ch == '\n' || unsafe_body_char(ch) {
            break;
        }
        left_start = rel_idx;
        left_count += 1;
        if left_count == need {
            break;
        }
    }
    window_buf.clear();
    window_buf.push_str(&raw[left_start..u_start]);
    let mut right_end = u_end;
    let mut right_count = 0usize;
    for (rel_idx, ch) in raw[u_end..limit].char_indices() {
        if ch == '\n' {
            break;
        }
        right_end = u_end + rel_idx + ch.len_utf8();
        if unsafe_body_char(ch) {
            continue;
        }
        window_buf.push(ch);
        right_count += 1;
        if right_count == need {
            break;
        }
    }
    (left_start, right_end)
}

const fn ascii_fold_byte(c: char) -> Option<u8> {
    if c.is_ascii() {
        Some((c as u8).to_ascii_lowercase())
    } else {
        match c {
            'İ' | 'ı' => Some(b'i'),
            'K' => Some(b'k'),
            'ſ' => Some(b's'),
            _ => None,
        }
    }
}

// Necessary condition for stripping interior unsafe chars to synthesize a literal:
// the safe bytes immediately flanking an interior unsafe run must match an
// adjacent pair in some literal under TextQuery's Unicode simple case folding.
struct SplitPairFilter {
    left_mask: u128,
    right_mask: u128,
    left_allows_non_ascii: bool,
    right_allows_non_ascii: bool,
    ascii_pairs: Vec<(u8, u8)>,
    max_lit_chars: usize,
}

impl SplitPairFilter {
    fn from_finder(finder: &TextQuery) -> Self {
        let mut left_mask = 0u128;
        let mut right_mask = 0u128;
        let mut left_allows_non_ascii = false;
        let mut right_allows_non_ascii = false;
        let mut ascii_pairs = Vec::new();
        let mut max_lit_chars = 0usize;

        for literal in &finder.literals {
            let mut prev: Option<char> = None;
            let mut count = 0usize;
            for ch in literal.chars() {
                count += 1;
                if let Some(p) = prev {
                    let lf = ascii_fold_byte(p);
                    let rf = ascii_fold_byte(ch);
                    if let Some(b) = lf {
                        left_mask |= 1u128 << b;
                    }
                    if let Some(b) = rf {
                        right_mask |= 1u128 << b;
                    }
                    if !p.is_ascii() || matches!(lf, Some(b'i' | b'k' | b's')) {
                        left_allows_non_ascii = true;
                    }
                    if !ch.is_ascii() || matches!(rf, Some(b'i' | b'k' | b's'))
                    {
                        right_allows_non_ascii = true;
                    }
                    if let (Some(lb), Some(rb)) = (lf, rf)
                        && !ascii_pairs.contains(&(lb, rb))
                    {
                        ascii_pairs.push((lb, rb));
                    }
                }
                prev = Some(ch);
            }
            max_lit_chars = max_lit_chars.max(count);
        }

        Self {
            left_mask,
            right_mask,
            left_allows_non_ascii,
            right_allows_non_ascii,
            ascii_pairs,
            max_lit_chars,
        }
    }

    #[inline]
    fn may_join(&self, left_byte: u8, right_byte: u8) -> bool {
        if left_byte < 0x80 {
            let lb = left_byte.to_ascii_lowercase();
            if (self.left_mask & (1u128 << lb)) == 0 {
                return false;
            }
            if right_byte < 0x80 {
                let rb = right_byte.to_ascii_lowercase();
                if (self.right_mask & (1u128 << rb)) == 0 {
                    return false;
                }
                return self.ascii_pairs.contains(&(lb, rb));
            }
            return self.right_allows_non_ascii;
        }
        if !self.left_allows_non_ascii {
            return false;
        }
        if right_byte < 0x80 {
            let rb = right_byte.to_ascii_lowercase();
            return (self.right_mask & (1u128 << rb)) != 0;
        }
        self.right_allows_non_ascii
    }
}

const fn floor_char_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn wrap_block_slice(slice: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for line in slice.split('\n') {
        let mut current = String::new();
        let mut used = 0;
        for c in line.chars() {
            if unsafe_body_char(c) {
                continue;
            }
            let size = c.width().unwrap_or(0);
            if used + size > width && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(c);
            used += size;
        }
        lines.push(current);
    }
    lines
}

impl LazyText {
    fn new(raw: &str) -> Self {
        let mut trimmed_end = raw.len();
        while let Some(ch) = raw[..trimmed_end].chars().next_back() {
            if unsafe_body_char(ch) {
                trimmed_end -= ch.len_utf8();
            } else {
                break;
            }
        }
        Self {
            effective_end: trimmed_end,
            indexed_byte: 0,
            indexed_rows: 0,
            done: trimmed_end == 0,
            blocks: Vec::new(),
            cache: Vec::new(),
        }
    }

    fn try_index_ascii_single_line(
        &mut self,
        bytes: &[u8],
        width: usize,
        block_start: usize,
    ) -> Result<(), Option<usize>> {
        let max_ascii_span = (BLOCK_MAX_ROWS * width).max(BLOCK_TARGET_BYTES);
        let ascii_limit = block_start
            .saturating_add(max_ascii_span)
            .min(self.effective_end);
        let non_ascii = scan_printable_ascii(bytes, block_start, ascii_limit);
        if non_ascii > block_start {
            let mut cr_end = non_ascii;
            while cr_end < self.effective_end && bytes[cr_end] == b'\r' {
                cr_end += 1;
            }
            let at_line_end =
                cr_end == self.effective_end || bytes[cr_end] == b'\n';
            if at_line_end && non_ascii - block_start > width {
                let rows = (non_ascii - block_start).div_ceil(width);
                self.blocks.push(TextBlock {
                    byte_start: block_start,
                    byte_end: non_ascii,
                    row_start: self.indexed_rows,
                    row_count: rows,
                    ascii_single_line: true,
                });
                self.indexed_rows += rows;
                self.indexed_byte = if cr_end < self.effective_end {
                    cr_end + 1
                } else {
                    self.effective_end
                };
                if self.indexed_byte >= self.effective_end {
                    self.done = true;
                }
                return Ok(());
            }
            if !at_line_end && non_ascii - block_start >= width {
                let mut rows = (non_ascii - block_start) / width;
                let mut end = block_start + rows * width;
                // Keep split boundary strictly before a width-1 printable ASCII
                // byte so zero-width combining marks or control bytes stay attached
                // to the preceding wrapped row.
                if end == non_ascii
                    && end < self.effective_end
                    && !is_printable_ascii(bytes[end])
                {
                    rows = rows.saturating_sub(1);
                    end = block_start + rows * width;
                }
                if rows > 0 {
                    self.blocks.push(TextBlock {
                        byte_start: block_start,
                        byte_end: end,
                        row_start: self.indexed_rows,
                        row_count: rows,
                        ascii_single_line: true,
                    });
                    self.indexed_rows += rows;
                    self.indexed_byte = end;
                    return Ok(());
                }
            }
        }
        Err((non_ascii < ascii_limit || non_ascii == self.effective_end)
            .then_some(non_ascii))
    }

    fn index_next_block(&mut self, raw: &str, width: usize) -> bool {
        if self.done {
            return false;
        }
        let width = width.max(1);
        let bytes = raw.as_bytes();
        let block_start = self.indexed_byte;
        let mut first_ascii_end =
            match self.try_index_ascii_single_line(bytes, width, block_start) {
                Ok(()) => return true,
                Err(end) => end,
            };
        let max_inline_visible = BLOCK_MAX_ROWS * width;
        let mut pos = block_start;
        let mut block_end = block_start;
        let mut block_rows = 0usize;
        'lines: while pos < self.effective_end {
            let line_start = pos;
            let mut i = first_ascii_end.take().unwrap_or_else(|| {
                let limit = line_start
                    .saturating_add(max_inline_visible + 1)
                    .min(self.effective_end);
                scan_printable_ascii(bytes, line_start, limit)
            });
            let mut visible_ascii = i - line_start;
            if visible_ascii > max_inline_visible {
                if block_rows > 0 {
                    break 'lines;
                }
                let split_at = line_start + max_inline_visible;
                self.blocks.push(TextBlock {
                    byte_start: line_start,
                    byte_end: split_at,
                    row_start: self.indexed_rows,
                    row_count: BLOCK_MAX_ROWS,
                    ascii_single_line: true,
                });
                self.indexed_rows += BLOCK_MAX_ROWS;
                self.indexed_byte = split_at;
                return true;
            }
            let mut all_simple_ascii = true;
            while i < self.effective_end {
                let b = bytes[i];
                if b == b'\n' {
                    break;
                }
                if b < 0x80 && b != b'\t' {
                    // Non-tab, non-LF ASCII control bytes (including \r and \x1b)
                    // are stripped by safe_body and have zero display width.
                    i += 1;
                    if i < self.effective_end && is_printable_ascii(bytes[i]) {
                        let run_limit = i
                            .saturating_add(
                                max_inline_visible - visible_ascii + 1,
                            )
                            .min(self.effective_end);
                        let next = scan_printable_ascii(bytes, i, run_limit);
                        let run = next - i;
                        if visible_ascii + run > max_inline_visible {
                            if block_rows > 0 {
                                break 'lines;
                            }
                            let split_at =
                                i + (max_inline_visible - visible_ascii);
                            self.blocks.push(TextBlock {
                                byte_start: line_start,
                                byte_end: split_at,
                                row_start: self.indexed_rows,
                                row_count: BLOCK_MAX_ROWS,
                                ascii_single_line: false,
                            });
                            self.indexed_rows += BLOCK_MAX_ROWS;
                            self.indexed_byte = split_at;
                            return true;
                        }
                        visible_ascii += run;
                        i = next;
                    }
                } else {
                    all_simple_ascii = false;
                    break;
                }
            }
            if all_simple_ascii {
                let (line_end, next_pos) = if i < self.effective_end {
                    (i, i + 1)
                } else {
                    (self.effective_end, self.effective_end)
                };
                let line_rows = if visible_ascii == 0 {
                    1
                } else {
                    visible_ascii.div_ceil(width)
                };
                if block_rows > 0 && block_rows + line_rows > BLOCK_MAX_ROWS {
                    break;
                }
                block_rows += line_rows;
                block_end = line_end;
                pos = next_pos;
                if block_rows >= BLOCK_MAX_ROWS
                    || pos - block_start >= BLOCK_TARGET_BYTES
                {
                    break;
                }
                continue;
            }
            let nl = bytes[i..self.effective_end]
                .iter()
                .position(|&b| b == b'\n');
            let (line_end, next_pos) = match nl {
                Some(rel) => (i + rel, i + rel + 1),
                None => (self.effective_end, self.effective_end),
            };
            if block_rows > 0 && line_end - line_start > BLOCK_TARGET_BYTES {
                break;
            }
            let (mut rows_in_line, mut used, mut has_chars) =
                if visible_ascii == 0 {
                    (0, 0, false)
                } else {
                    let wraps = (visible_ascii - 1) / width;
                    (wraps, visible_ascii - wraps * width, true)
                };
            for (idx, c) in raw[i..line_end].char_indices() {
                if unsafe_body_char(c) {
                    continue;
                }
                let size = char_display_width(c);
                if used + size > width && has_chars {
                    rows_in_line += 1;
                    used = 0;
                    if block_rows == 0 && rows_in_line == BLOCK_MAX_ROWS {
                        let split_at = i + idx;
                        self.blocks.push(TextBlock {
                            byte_start: line_start,
                            byte_end: split_at,
                            row_start: self.indexed_rows,
                            row_count: rows_in_line,
                            ascii_single_line: false,
                        });
                        self.indexed_rows += rows_in_line;
                        self.indexed_byte = split_at;
                        return true;
                    }
                }
                used += size;
                has_chars = true;
            }
            rows_in_line += 1;
            block_rows += rows_in_line;
            block_end = line_end;
            pos = next_pos;
            if block_rows >= BLOCK_MAX_ROWS
                || pos - block_start >= BLOCK_TARGET_BYTES
            {
                break;
            }
        }
        self.blocks.push(TextBlock {
            byte_start: block_start,
            byte_end: block_end,
            row_start: self.indexed_rows,
            row_count: block_rows,
            ascii_single_line: false,
        });
        self.indexed_rows += block_rows;
        self.indexed_byte = pos;
        if self.indexed_byte >= self.effective_end {
            self.done = true;
        }
        true
    }

    fn ensure_row(&mut self, raw: &str, width: usize, row_idx: usize) -> bool {
        while !self.done && self.indexed_rows <= row_idx {
            self.index_next_block(raw, width);
        }
        row_idx < self.indexed_rows
    }

    fn total_rows(&mut self, raw: &str, width: usize) -> usize {
        while !self.done {
            self.index_next_block(raw, width);
        }
        self.indexed_rows
    }

    fn block_rows<'a>(
        &'a mut self,
        raw: &str,
        width: usize,
        bi: usize,
    ) -> &'a [String] {
        if let Some(pos) =
            self.cache.iter().position(|entry| entry.block_index == bi)
        {
            return &self.cache[pos].rows;
        }
        let block = &self.blocks[bi];
        let rows =
            wrap_block_slice(&raw[block.byte_start..block.byte_end], width);
        if self.cache.len() >= MAX_CACHED_BLOCKS {
            self.cache.remove(0);
        }
        self.cache.push(CachedBlock {
            block_index: bi,
            rows,
        });
        &self.cache.last().unwrap().rows
    }

    fn row_text(
        &mut self,
        raw: &str,
        width: usize,
        row_idx: usize,
    ) -> Option<String> {
        if !self.ensure_row(raw, width, row_idx) {
            return None;
        }
        let width = width.max(1);
        let bi = self
            .blocks
            .partition_point(|b| b.row_start + b.row_count <= row_idx);
        let block = &self.blocks[bi];
        let local = row_idx - block.row_start;
        if block.ascii_single_line {
            let start = block.byte_start + local * width;
            let end = (start + width).min(block.byte_end);
            return Some(raw[start..end].to_owned());
        }
        Some(self.block_rows(raw, width, bi)[local].clone())
    }

    fn find_first_match(
        &mut self,
        raw: &str,
        width: usize,
        finder: &TextQuery,
    ) -> Option<usize> {
        if self.effective_end == 0 {
            return None;
        }
        let width = width.max(1);
        let mut search_from = 0usize;
        while search_from < self.effective_end {
            let Some(span) = finder
                .first_literal_span(&raw[search_from..self.effective_end])
            else {
                break;
            };
            let match_byte = search_from + span.start;
            let match_end = search_from + span.end;
            while !self.done && self.indexed_byte <= match_byte {
                self.index_next_block(raw, width);
            }
            let bi = self
                .blocks
                .partition_point(|b| b.byte_end <= match_byte)
                .min(self.blocks.len().saturating_sub(1));
            if bi < self.blocks.len() {
                let (row_start, row_count, byte_start, byte_end, ascii) = {
                    let b = &self.blocks[bi];
                    (
                        b.row_start,
                        b.row_count,
                        b.byte_start,
                        b.byte_end,
                        b.ascii_single_line,
                    )
                };
                if ascii {
                    let start_local =
                        match_byte.saturating_sub(byte_start) / width;
                    let end_local =
                        match_end.saturating_sub(1).saturating_sub(byte_start)
                            / width;
                    for local in start_local..=end_local.min(row_count - 1) {
                        let s = byte_start + local * width;
                        let e = (s + width).min(byte_end);
                        if finder.first_literal_span(&raw[s..e]).is_some() {
                            return Some(row_start + local);
                        }
                    }
                } else {
                    let rows = self.block_rows(raw, width, bi);
                    if let Some(local) = rows.iter().position(|line| {
                        finder.first_literal_span(line).is_some()
                    }) {
                        return Some(row_start + local);
                    }
                }
            }
            let next = match_byte
                + raw[match_byte..].chars().next().map_or(1, char::len_utf8);
            search_from = next.max(match_end);
        }
        self.find_first_split_match(raw, width, finder)
    }

    // Fallback only when interior unsafe bytes join safe chars into a literal.
    fn find_first_split_match(
        &mut self,
        raw: &str,
        width: usize,
        finder: &TextQuery,
    ) -> Option<usize> {
        let filter = SplitPairFilter::from_finder(finder);
        if filter.max_lit_chars <= 1 {
            return None;
        }
        let bytes = raw.as_bytes();
        let limit = self.effective_end;
        let mut i = 0usize;
        let mut window_buf = String::new();
        let mut checked_up_to_block = 0usize;
        while i < limit {
            while i + 8 <= limit {
                let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
                if !all_definitely_safe_u64(w) {
                    break;
                }
                i += 8;
            }
            if i >= limit {
                break;
            }
            let b = bytes[i];
            if is_printable_ascii(b)
                || b == b'\n'
                || b == b'\t'
                || (b >= 0x80 && b != 0xC2 && b != 0xD8 && b != 0xE2)
            {
                i += 1;
                continue;
            }
            let skip = unsafe_byte_len(bytes, i);
            if skip == 0 {
                i += 1;
                continue;
            }
            let u_start = i;
            i += skip;
            while i < limit {
                let next_skip = unsafe_byte_len(bytes, i);
                if next_skip == 0 {
                    break;
                }
                i += next_skip;
            }
            let u_end = i;
            if u_start == 0
                || u_end >= limit
                || bytes[u_start - 1] == b'\n'
                || bytes[u_end] == b'\n'
                || !filter.may_join(bytes[u_start - 1], bytes[u_end])
            {
                continue;
            }
            let (left_start, right_end) = extract_split_window(
                raw,
                limit,
                u_start,
                u_end,
                filter.max_lit_chars - 1,
                &mut window_buf,
            );
            if finder.first_literal_span(&window_buf).is_none() {
                continue;
            }
            while !self.done && self.indexed_byte < right_end {
                self.index_next_block(raw, width);
            }
            let mut bi = self
                .blocks
                .partition_point(|b| b.byte_end <= left_start)
                .max(checked_up_to_block);
            while bi < self.blocks.len()
                && self.blocks[bi].byte_start < right_end
            {
                if !self.blocks[bi].ascii_single_line {
                    let row_start = self.blocks[bi].row_start;
                    let rows = self.block_rows(raw, width, bi);
                    if let Some(local) = rows.iter().position(|line| {
                        finder.first_literal_span(line).is_some()
                    }) {
                        return Some(row_start + local);
                    }
                }
                bi += 1;
            }
            checked_up_to_block = bi;
        }
        None
    }
}

fn part_trimmed_str(
    data: &SessionData,
    msg_index: usize,
    part_index: usize,
) -> &str {
    data.messages[msg_index].parts[part_index]
        .content()
        .map_or("", str::trim)
}

fn format_tool_body(
    provider: &str,
    data: &SessionData,
    tool: &ToolPart,
) -> String {
    if provider == "dim" {
        let base_dir = data.directory.as_str().filter(|s| !s.trim().is_empty());
        let view =
            agent_dump_core::output::dim_tools::build_view(tool, base_dir);
        if let Some(rendered) = view.render_terminal_body() {
            return rendered;
        }
    }
    serde_json::to_string_pretty(&tool.state).unwrap_or_default()
}

fn format_tool_heading_text(
    provider: &str,
    base_dir: Option<&str>,
    tool: &ToolPart,
) -> String {
    if provider == "dim" {
        let view =
            agent_dump_core::output::dim_tools::build_view(tool, base_dir);
        return view.terminal_header();
    }
    let name = render::safe_line(&tool.tool);
    let target = tool_target(tool);
    if target.is_empty() {
        name
    } else {
        format!("{name} {target}")
    }
}

fn make_detailed_tool_segments(
    provider: &str,
    base_dir: Option<&str>,
    msg_index: usize,
    message: &Message,
    width: usize,
) -> Vec<LazySegment> {
    let mut segments = Vec::new();
    for (part_index, part) in message.parts.iter().enumerate() {
        if let Part::Tool(tool) = part {
            let status = tool_status(provider, tool);
            let label = format_tool_heading_text(provider, base_dir, tool);
            let header = format!("▾ {} {label}", status.icon());
            let header = if width > 0 {
                fit(&header, width)
            } else {
                header
            };
            segments.push(LazySegment::Fixed(vec![Row::new(
                String::new(),
                if status == ToolStatus::Error {
                    Kind::ToolError
                } else {
                    Kind::Tool
                },
                header,
            )]));
            segments.push(LazySegment::ToolJson {
                msg_index,
                part_index,
                formatted: None,
                text: None,
                known_rows: None,
            });
        }
    }
    segments
}

impl LazyChunk {
    const fn new(segments: Vec<LazySegment>) -> Self {
        Self {
            segments,
            tool_json_lru: Vec::new(),
            tool_json_bytes: 0,
            frame_active: false,
            current_frame_keys: Vec::new(),
            pinned_frame_keys: Vec::new(),
            last_locate: None,
        }
    }

    fn begin_frame(&mut self) {
        self.frame_active = true;
        self.current_frame_keys.clear();
    }

    fn end_frame(&mut self) {
        self.frame_active = false;
        std::mem::swap(
            &mut self.pinned_frame_keys,
            &mut self.current_frame_keys,
        );
        self.current_frame_keys.clear();
        self.evict_tool_json_keeping(None);
    }

    fn clear_frame_pins(&mut self) {
        self.frame_active = false;
        self.pinned_frame_keys.clear();
        self.current_frame_keys.clear();
        self.evict_tool_json_keeping(None);
    }

    fn is_tool_json_pinned(
        &self,
        key: ToolJsonKey,
        keep: Option<ToolJsonKey>,
    ) -> bool {
        keep == Some(key)
            || self.pinned_frame_keys.contains(&key)
            || (self.frame_active && self.current_frame_keys.contains(&key))
    }

    fn record_or_evict_tool_json_hit(&mut self, key: ToolJsonKey) {
        if self.frame_active {
            if !self.current_frame_keys.contains(&key) {
                self.current_frame_keys.push(key);
            }
        } else {
            self.evict_tool_json_keeping(Some(key));
        }
    }

    fn ensure_tool_json_in(
        provider: &str,
        data: &SessionData,
        lru: &mut Vec<ToolJsonKey>,
        bytes_used: &mut usize,
        key: ToolJsonKey,
        seg: &mut LazySegment,
    ) {
        let LazySegment::ToolJson {
            msg_index,
            part_index,
            formatted,
            text,
            ..
        } = seg
        else {
            return;
        };
        if formatted.is_some() {
            if lru.last() != Some(&key) {
                if let Some(pos) = lru.iter().position(|&k| k == key) {
                    lru.remove(pos);
                }
                lru.push(key);
            }
            return;
        }
        let rendered = match &data.messages[*msg_index].parts[*part_index] {
            Part::Tool(tool) => format_tool_body(provider, data, tool),
            _ => String::new(),
        };
        *bytes_used += rendered.len();
        *text = Some(LazyText::new(&rendered));
        *formatted = Some(rendered);
        lru.push(key);
    }

    // Keep the viewport's visible ToolJson working set resident across frames
    // so scrolling across adjacent large tools does not evict and re-pretty-print
    // both segments on every redraw, while still evicting skipped or off-screen ones.
    fn evict_tool_json_keeping(&mut self, keep: Option<ToolJsonKey>) {
        while self.tool_json_bytes > MAX_CACHED_TOOL_JSON_BYTES
            && self.tool_json_lru.len() > 1
        {
            let Some(pos) = self
                .tool_json_lru
                .iter()
                .position(|&k| !self.is_tool_json_pinned(k, keep))
            else {
                break;
            };
            let victim = self.tool_json_lru.remove(pos);
            let seg_opt = match victim {
                (si, None) => self.segments.get_mut(si),
                (si, Some(sub)) => match self.segments.get_mut(si) {
                    Some(LazySegment::FoldedMessage {
                        built: Some(inner),
                        ..
                    }) => inner.get_mut(sub),
                    _ => None,
                },
            };
            if let Some(LazySegment::ToolJson {
                formatted,
                text,
                known_rows,
                ..
            }) = seg_opt
            {
                if let Some(raw) = formatted.take() {
                    self.tool_json_bytes =
                        self.tool_json_bytes.saturating_sub(raw.len());
                }
                if let Some(lazy) = text.take()
                    && lazy.done
                {
                    *known_rows = Some(lazy.indexed_rows);
                }
            }
        }
    }

    fn ensure_folded_built(
        provider: &str,
        data: &SessionData,
        width: usize,
        zh: bool,
        seg: &mut LazySegment,
    ) {
        if let LazySegment::FoldedMessage {
            msg_index, built, ..
        } = seg
            && built.is_none()
        {
            let message = &data.messages[*msg_index];
            let (kind, label) = role_header(message, zh);
            let mut inner = vec![LazySegment::Fixed(vec![Row::new(
                format!("#{}", *msg_index + 1),
                kind,
                label,
            )])];
            let base_dir =
                data.directory.as_str().filter(|s| !s.trim().is_empty());
            inner.extend(make_detailed_tool_segments(
                provider, base_dir, *msg_index, message, width,
            ));
            *built = Some(inner);
        }
    }

    fn row_at(
        &mut self,
        provider: &str,
        data: &SessionData,
        width: usize,
        zh: bool,
        target: usize,
    ) -> Option<Row> {
        let mut remaining = target;
        let seg_count = self.segments.len();
        for si in 0..seg_count {
            match &mut self.segments[si] {
                LazySegment::Fixed(rows) => {
                    if remaining < rows.len() {
                        return Some(rows[remaining].clone());
                    }
                    remaining -= rows.len();
                }
                LazySegment::MessagePart {
                    msg_index,
                    part_index,
                    text,
                } => {
                    let raw = part_trimmed_str(data, *msg_index, *part_index);
                    if let Some(line) = text.row_text(raw, width, remaining) {
                        return Some(Row::text(line));
                    }
                    remaining -= text.total_rows(raw, width);
                }
                LazySegment::OwnedText { source, text } => {
                    if let Some(line) = text.row_text(source, width, remaining)
                    {
                        return Some(Row::text(line));
                    }
                    remaining -= text.total_rows(source, width);
                }
                LazySegment::ToolJson { known_rows, .. } => {
                    if let Some(known) = *known_rows
                        && remaining >= known
                    {
                        remaining -= known;
                        continue;
                    }
                    let key = (si, None);
                    Self::ensure_tool_json_in(
                        provider,
                        data,
                        &mut self.tool_json_lru,
                        &mut self.tool_json_bytes,
                        key,
                        &mut self.segments[si],
                    );
                    let result = if let LazySegment::ToolJson {
                        formatted: Some(raw),
                        text: Some(lazy),
                        known_rows,
                        ..
                    } = &mut self.segments[si]
                    {
                        if let Some(line) = lazy.row_text(raw, width, remaining)
                        {
                            Some(Row::text(line))
                        } else {
                            let total = lazy.total_rows(raw, width);
                            *known_rows = Some(total);
                            remaining -= total;
                            None
                        }
                    } else {
                        None
                    };
                    if result.is_some() {
                        self.record_or_evict_tool_json_hit(key);
                        return result;
                    }
                    self.evict_tool_json_keeping(None);
                }
                LazySegment::FoldedMessage { known_rows, .. } => {
                    if let Some(known) = *known_rows
                        && remaining >= known
                    {
                        remaining -= known;
                        continue;
                    }
                    Self::ensure_folded_built(
                        provider,
                        data,
                        width,
                        zh,
                        &mut self.segments[si],
                    );
                    let inner_len = match &self.segments[si] {
                        LazySegment::FoldedMessage {
                            built: Some(inner),
                            ..
                        } => inner.len(),
                        _ => 0,
                    };
                    let mut sub_total = 0usize;
                    let mut all_counted = true;
                    for sub in 0..inner_len {
                        let key = (si, Some(sub));
                        let mut touched_tool_json = false;
                        let step = match &mut self.segments[si] {
                            LazySegment::FoldedMessage {
                                built: Some(inner),
                                ..
                            } => match &mut inner[sub] {
                                LazySegment::Fixed(rows) => {
                                    if remaining < rows.len() {
                                        return Some(rows[remaining].clone());
                                    }
                                    remaining -= rows.len();
                                    sub_total += rows.len();
                                    None
                                }
                                LazySegment::ToolJson {
                                    known_rows, ..
                                } => {
                                    if let Some(known) = *known_rows
                                        && remaining >= known
                                    {
                                        remaining -= known;
                                        sub_total += known;
                                        None
                                    } else {
                                        touched_tool_json = true;
                                        Self::ensure_tool_json_in(
                                            provider,
                                            data,
                                            &mut self.tool_json_lru,
                                            &mut self.tool_json_bytes,
                                            key,
                                            &mut inner[sub],
                                        );
                                        if let LazySegment::ToolJson {
                                            formatted: Some(raw),
                                            text: Some(lazy),
                                            known_rows,
                                            ..
                                        } = &mut inner[sub]
                                        {
                                            if let Some(line) = lazy
                                                .row_text(raw, width, remaining)
                                            {
                                                all_counted = false;
                                                Some(Row::text(line))
                                            } else {
                                                let total =
                                                    lazy.total_rows(raw, width);
                                                *known_rows = Some(total);
                                                remaining -= total;
                                                sub_total += total;
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    }
                                }
                                _ => None,
                            },
                            _ => None,
                        };
                        if touched_tool_json {
                            if step.is_some() {
                                self.record_or_evict_tool_json_hit(key);
                            } else {
                                self.evict_tool_json_keeping(None);
                            }
                        }
                        if step.is_some() {
                            return step;
                        }
                    }
                    if all_counted
                        && let LazySegment::FoldedMessage { known_rows, .. } =
                            &mut self.segments[si]
                    {
                        *known_rows = Some(sub_total);
                    }
                }
            }
        }
        None
    }

    fn has_row(
        &mut self,
        provider: &str,
        data: &SessionData,
        width: usize,
        zh: bool,
        target: usize,
    ) -> bool {
        let mut remaining = target;
        let seg_count = self.segments.len();
        for si in 0..seg_count {
            match &mut self.segments[si] {
                LazySegment::Fixed(rows) => {
                    if remaining < rows.len() {
                        return true;
                    }
                    remaining -= rows.len();
                }
                LazySegment::MessagePart {
                    msg_index,
                    part_index,
                    text,
                } => {
                    let raw = part_trimmed_str(data, *msg_index, *part_index);
                    if text.ensure_row(raw, width, remaining) {
                        return true;
                    }
                    remaining -= text.total_rows(raw, width);
                }
                LazySegment::OwnedText { source, text } => {
                    if text.ensure_row(source, width, remaining) {
                        return true;
                    }
                    remaining -= text.total_rows(source, width);
                }
                LazySegment::ToolJson { known_rows, .. } => {
                    if let Some(known) = *known_rows {
                        if remaining < known {
                            return true;
                        }
                        remaining -= known;
                        continue;
                    }
                    let key = (si, None);
                    Self::ensure_tool_json_in(
                        provider,
                        data,
                        &mut self.tool_json_lru,
                        &mut self.tool_json_bytes,
                        key,
                        &mut self.segments[si],
                    );
                    let found = if let LazySegment::ToolJson {
                        formatted: Some(raw),
                        text: Some(lazy),
                        known_rows,
                        ..
                    } = &mut self.segments[si]
                    {
                        if lazy.ensure_row(raw, width, remaining) {
                            true
                        } else {
                            let total = lazy.total_rows(raw, width);
                            *known_rows = Some(total);
                            remaining -= total;
                            false
                        }
                    } else {
                        false
                    };
                    self.evict_tool_json_keeping(found.then_some(key));
                    if found {
                        return true;
                    }
                }
                LazySegment::FoldedMessage { known_rows, .. } => {
                    if let Some(known) = *known_rows {
                        if remaining < known {
                            return true;
                        }
                        remaining -= known;
                        continue;
                    }
                    Self::ensure_folded_built(
                        provider,
                        data,
                        width,
                        zh,
                        &mut self.segments[si],
                    );
                    let inner_len = match &self.segments[si] {
                        LazySegment::FoldedMessage {
                            built: Some(inner),
                            ..
                        } => inner.len(),
                        _ => 0,
                    };
                    let mut sub_total = 0usize;
                    let mut found = false;
                    for sub in 0..inner_len {
                        let key = (si, Some(sub));
                        let mut touched_tool_json = false;
                        if let LazySegment::FoldedMessage {
                            built: Some(inner),
                            ..
                        } = &mut self.segments[si]
                        {
                            match &mut inner[sub] {
                                LazySegment::Fixed(rows) => {
                                    if remaining < rows.len() {
                                        found = true;
                                    } else {
                                        remaining -= rows.len();
                                        sub_total += rows.len();
                                    }
                                }
                                LazySegment::ToolJson {
                                    known_rows, ..
                                } => {
                                    if let Some(known) = *known_rows {
                                        if remaining < known {
                                            found = true;
                                        } else {
                                            remaining -= known;
                                            sub_total += known;
                                        }
                                    } else {
                                        touched_tool_json = true;
                                        Self::ensure_tool_json_in(
                                            provider,
                                            data,
                                            &mut self.tool_json_lru,
                                            &mut self.tool_json_bytes,
                                            key,
                                            &mut inner[sub],
                                        );
                                        if let LazySegment::ToolJson {
                                            formatted: Some(raw),
                                            text: Some(lazy),
                                            known_rows,
                                            ..
                                        } = &mut inner[sub]
                                        {
                                            if lazy.ensure_row(
                                                raw, width, remaining,
                                            ) {
                                                found = true;
                                            } else {
                                                let total =
                                                    lazy.total_rows(raw, width);
                                                *known_rows = Some(total);
                                                remaining -= total;
                                                sub_total += total;
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if touched_tool_json {
                            self.evict_tool_json_keeping(found.then_some(key));
                        }
                        if found {
                            return true;
                        }
                    }
                    if let LazySegment::FoldedMessage { known_rows, .. } =
                        &mut self.segments[si]
                    {
                        *known_rows = Some(sub_total);
                    }
                }
            }
        }
        false
    }

    fn total_rows(
        &mut self,
        provider: &str,
        data: &SessionData,
        width: usize,
        zh: bool,
    ) -> usize {
        let mut total = 0usize;
        let seg_count = self.segments.len();
        for si in 0..seg_count {
            match &mut self.segments[si] {
                LazySegment::Fixed(rows) => total += rows.len(),
                LazySegment::MessagePart {
                    msg_index,
                    part_index,
                    text,
                } => {
                    let raw = part_trimmed_str(data, *msg_index, *part_index);
                    total += text.total_rows(raw, width);
                }
                LazySegment::OwnedText { source, text } => {
                    total += text.total_rows(source, width);
                }
                LazySegment::ToolJson { known_rows, .. } => {
                    if let Some(known) = *known_rows {
                        total += known;
                        continue;
                    }
                    let key = (si, None);
                    Self::ensure_tool_json_in(
                        provider,
                        data,
                        &mut self.tool_json_lru,
                        &mut self.tool_json_bytes,
                        key,
                        &mut self.segments[si],
                    );
                    if let LazySegment::ToolJson {
                        formatted: Some(raw),
                        text: Some(lazy),
                        known_rows,
                        ..
                    } = &mut self.segments[si]
                    {
                        let count = lazy.total_rows(raw, width);
                        *known_rows = Some(count);
                        total += count;
                    }
                    self.pinned_frame_keys.clear();
                    self.evict_tool_json_keeping(Some(key));
                }
                LazySegment::FoldedMessage { known_rows, .. } => {
                    if let Some(known) = *known_rows {
                        total += known;
                        continue;
                    }
                    Self::ensure_folded_built(
                        provider,
                        data,
                        width,
                        zh,
                        &mut self.segments[si],
                    );
                    let inner_len = match &self.segments[si] {
                        LazySegment::FoldedMessage {
                            built: Some(inner),
                            ..
                        } => inner.len(),
                        _ => 0,
                    };
                    let mut sub_total = 0usize;
                    for sub in 0..inner_len {
                        let key = (si, Some(sub));
                        let mut touched_tool_json = false;
                        if let LazySegment::FoldedMessage {
                            built: Some(inner),
                            ..
                        } = &mut self.segments[si]
                        {
                            match &mut inner[sub] {
                                LazySegment::Fixed(rows) => {
                                    sub_total += rows.len();
                                }
                                LazySegment::ToolJson {
                                    known_rows, ..
                                } => {
                                    if let Some(known) = *known_rows {
                                        sub_total += known;
                                    } else {
                                        touched_tool_json = true;
                                        Self::ensure_tool_json_in(
                                            provider,
                                            data,
                                            &mut self.tool_json_lru,
                                            &mut self.tool_json_bytes,
                                            key,
                                            &mut inner[sub],
                                        );
                                        if let LazySegment::ToolJson {
                                            formatted: Some(raw),
                                            text: Some(lazy),
                                            known_rows,
                                            ..
                                        } = &mut inner[sub]
                                        {
                                            let count =
                                                lazy.total_rows(raw, width);
                                            *known_rows = Some(count);
                                            sub_total += count;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        if touched_tool_json {
                            self.pinned_frame_keys.clear();
                            self.evict_tool_json_keeping(Some(key));
                        }
                    }
                    if let LazySegment::FoldedMessage { known_rows, .. } =
                        &mut self.segments[si]
                    {
                        *known_rows = Some(sub_total);
                    }
                    total += sub_total;
                }
            }
        }
        total
    }

    fn find_first_match(
        &mut self,
        provider: &str,
        data: &SessionData,
        width: usize,
        zh: bool,
        finder: &TextQuery,
    ) -> Option<usize> {
        if let Some((cached_literals, cached_row)) = &self.last_locate
            && cached_literals == &finder.literals
        {
            return *cached_row;
        }
        let mut offset = 0usize;
        let seg_count = self.segments.len();
        let mut found = None;
        'outer: for si in 0..seg_count {
            match &mut self.segments[si] {
                LazySegment::Fixed(rows) => {
                    if let Some(local) = rows.iter().position(|row| {
                        row.kind == Kind::Text
                            && finder.first_literal_span(&row.text).is_some()
                    }) {
                        found = Some(offset + local);
                        break;
                    }
                    offset += rows.len();
                }
                LazySegment::MessagePart {
                    msg_index,
                    part_index,
                    text,
                } => {
                    let raw = part_trimmed_str(data, *msg_index, *part_index);
                    if let Some(local) =
                        text.find_first_match(raw, width, finder)
                    {
                        found = Some(offset + local);
                        break;
                    }
                    offset += text.total_rows(raw, width);
                }
                LazySegment::OwnedText { source, text } => {
                    if let Some(local) =
                        text.find_first_match(source, width, finder)
                    {
                        found = Some(offset + local);
                        break;
                    }
                    offset += text.total_rows(source, width);
                }
                LazySegment::ToolJson { .. } => {
                    let key = (si, None);
                    Self::ensure_tool_json_in(
                        provider,
                        data,
                        &mut self.tool_json_lru,
                        &mut self.tool_json_bytes,
                        key,
                        &mut self.segments[si],
                    );
                    if let LazySegment::ToolJson {
                        formatted: Some(raw),
                        text: Some(lazy),
                        known_rows,
                        ..
                    } = &mut self.segments[si]
                    {
                        if let Some(local) =
                            lazy.find_first_match(raw, width, finder)
                        {
                            found = Some(offset + local);
                            self.pinned_frame_keys.clear();
                            self.evict_tool_json_keeping(Some(key));
                            break;
                        }
                        let total = lazy.total_rows(raw, width);
                        *known_rows = Some(total);
                        offset += total;
                    }
                    self.pinned_frame_keys.clear();
                    self.evict_tool_json_keeping(None);
                }
                LazySegment::FoldedMessage { .. } => {
                    Self::ensure_folded_built(
                        provider,
                        data,
                        width,
                        zh,
                        &mut self.segments[si],
                    );
                    let inner_len = match &self.segments[si] {
                        LazySegment::FoldedMessage {
                            built: Some(inner),
                            ..
                        } => inner.len(),
                        _ => 0,
                    };
                    for sub in 0..inner_len {
                        let key = (si, Some(sub));
                        let mut touched_tool_json = false;
                        if let LazySegment::FoldedMessage {
                            built: Some(inner),
                            ..
                        } = &mut self.segments[si]
                        {
                            match &mut inner[sub] {
                                LazySegment::Fixed(rows) => {
                                    if let Some(local) =
                                        rows.iter().position(|row| {
                                            row.kind == Kind::Text
                                                && finder
                                                    .first_literal_span(
                                                        &row.text,
                                                    )
                                                    .is_some()
                                        })
                                    {
                                        found = Some(offset + local);
                                        break 'outer;
                                    }
                                    offset += rows.len();
                                }
                                LazySegment::ToolJson { .. } => {
                                    touched_tool_json = true;
                                    Self::ensure_tool_json_in(
                                        provider,
                                        data,
                                        &mut self.tool_json_lru,
                                        &mut self.tool_json_bytes,
                                        key,
                                        &mut inner[sub],
                                    );
                                    if let LazySegment::ToolJson {
                                        formatted: Some(raw),
                                        text: Some(lazy),
                                        known_rows,
                                        ..
                                    } = &mut inner[sub]
                                    {
                                        if let Some(local) = lazy
                                            .find_first_match(
                                                raw, width, finder,
                                            )
                                        {
                                            found = Some(offset + local);
                                            self.pinned_frame_keys.clear();
                                            self.evict_tool_json_keeping(Some(
                                                key,
                                            ));
                                            break 'outer;
                                        }
                                        let total = lazy.total_rows(raw, width);
                                        *known_rows = Some(total);
                                        offset += total;
                                    }
                                }
                                _ => {}
                            }
                        }
                        if touched_tool_json {
                            self.pinned_frame_keys.clear();
                            self.evict_tool_json_keeping(None);
                        }
                    }
                }
            }
        }
        self.last_locate = Some((finder.literals.clone(), found));
        found
    }

    #[cfg(test)]
    fn materialize_all(
        &mut self,
        provider: &str,
        data: &SessionData,
        width: usize,
        zh: bool,
    ) -> Vec<Row> {
        let total = self.total_rows(provider, data, width, zh);
        (0..total)
            .filter_map(|i| self.row_at(provider, data, width, zh, i))
            .collect()
    }
}

fn build_chunk_rows(
    provider: &str,
    data: &SessionData,
    chunk: Chunk,
    width: usize,
    zh: bool,
) -> ChunkRows {
    if chunk.folded && chunk.detailed {
        let mut segments: Vec<LazySegment> = (chunk.first..=chunk.last)
            .map(|msg_index| LazySegment::FoldedMessage {
                msg_index,
                built: None,
                known_rows: None,
            })
            .collect();
        segments.push(LazySegment::Fixed(vec![Row::new(
            String::new(),
            Kind::Blank,
            String::new(),
        )]));
        return ChunkRows::Lazy(Box::new(LazyChunk::new(segments)));
    }
    if chunk.folded {
        return ChunkRows::Eager(chunk_rows(provider, data, chunk, width, zh));
    }
    let message = &data.messages[chunk.first];
    let text_bytes: usize = message
        .parts
        .iter()
        .filter_map(Part::content)
        .map(str::len)
        .sum();
    let has_tools = message_has_tools(message);
    if text_bytes <= LAZY_TEXT_THRESHOLD && !(chunk.detailed && has_tools) {
        return ChunkRows::Eager(chunk_rows(provider, data, chunk, width, zh));
    }
    let gutter = format!("#{}", chunk.first + 1);
    let (kind, label) = role_header(message, zh);
    let mut segments =
        vec![LazySegment::Fixed(vec![Row::new(gutter, kind, label)])];
    let non_empty_parts: Vec<usize> = message
        .parts
        .iter()
        .enumerate()
        .filter_map(|(idx, part)| {
            part.content()
                .filter(|s| s.chars().any(|c| !c.is_whitespace()))
                .map(|_| idx)
        })
        .collect();
    let has_legacy = message.extra.contains_key("content");
    if non_empty_parts.len() == 1 && !has_legacy {
        let part_index = non_empty_parts[0];
        let raw = part_trimmed_str(data, chunk.first, part_index);
        segments.push(LazySegment::MessagePart {
            msg_index: chunk.first,
            part_index,
            text: LazyText::new(raw),
        });
    } else if !non_empty_parts.is_empty() || has_legacy {
        let joined = message_texts(message).join("\n\n");
        if !joined.is_empty() {
            let text = LazyText::new(&joined);
            segments.push(LazySegment::OwnedText {
                source: joined,
                text,
            });
        }
    }
    let base_dir = data.directory.as_str().filter(|s| !s.trim().is_empty());
    if chunk.detailed {
        segments.extend(make_detailed_tool_segments(
            provider,
            base_dir,
            chunk.first,
            message,
            width,
        ));
    } else {
        let collapsed = collapsed_tool_rows(
            provider,
            base_dir,
            "",
            &data.messages[chunk.first..=chunk.last],
            width,
            zh,
        );
        if !collapsed.is_empty() {
            segments.push(LazySegment::Fixed(collapsed));
        }
    }
    segments.push(LazySegment::Fixed(vec![Row::new(
        String::new(),
        Kind::Blank,
        String::new(),
    )]));
    ChunkRows::Lazy(Box::new(LazyChunk::new(segments)))
}

fn chunk_rows(
    provider: &str,
    data: &SessionData,
    chunk: Chunk,
    width: usize,
    zh: bool,
) -> Vec<Row> {
    let base_dir = data.directory.as_str().filter(|s| !s.trim().is_empty());
    let gutter = format!("#{}", chunk.first + 1);
    let messages = &data.messages[chunk.first..=chunk.last];
    let mut rows = Vec::new();
    if chunk.folded && !chunk.detailed {
        let tool_rows = collapsed_tool_rows(
            provider, base_dir, &gutter, messages, width, zh,
        );
        if tool_rows.is_empty() {
            rows.push(Row::new(
                gutter,
                Kind::Tool,
                t("READER_NO_TEXT", zh, &[]),
            ));
        } else {
            rows.extend(tool_rows);
        }
    } else if chunk.folded {
        for (offset, message) in messages.iter().enumerate() {
            let (kind, label) = role_header(message, zh);
            rows.push(Row::new(
                format!("#{}", chunk.first + offset + 1),
                kind,
                label,
            ));
            append_detailed_tools(provider, data, &mut rows, message, width);
        }
    } else {
        let message = &messages[0];
        let (kind, label) = role_header(message, zh);
        rows.push(Row::new(gutter, kind, label));
        let text = message_texts(message).join("\n\n");
        if !text.is_empty() {
            rows.extend(
                wrap(&render::safe_body(&text), width)
                    .into_iter()
                    .map(Row::text),
            );
        }
        if chunk.detailed {
            append_detailed_tools(provider, data, &mut rows, message, width);
        } else {
            rows.extend(collapsed_tool_rows(
                provider, base_dir, "", messages, width, zh,
            ));
        }
    }
    rows.push(Row::new(String::new(), Kind::Blank, String::new()));
    rows
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolStatus {
    Ok,
    Error,
    Neutral,
}

impl ToolStatus {
    const fn icon(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Error => "✗",
            Self::Neutral => "·",
        }
    }

    const fn kind(self) -> Kind {
        match self {
            Self::Ok => Kind::ToolOk,
            Self::Error => Kind::ToolError,
            Self::Neutral => Kind::Tool,
        }
    }
}

fn tool_status(provider: &str, tool: &ToolPart) -> ToolStatus {
    if tool_has_error(provider, tool) {
        return ToolStatus::Error;
    }
    let raw_status = tool
        .state
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim);
    if raw_status.is_some_and(|s| {
        s.eq_ignore_ascii_case("completed")
            || s.eq_ignore_ascii_case("ok")
            || s.eq_ignore_ascii_case("success")
            || s.eq_ignore_ascii_case("succeeded")
            || s.eq_ignore_ascii_case("done")
    }) {
        return ToolStatus::Ok;
    }
    let pending = raw_status.is_some_and(|s| {
        s.eq_ignore_ascii_case("running")
            || s.eq_ignore_ascii_case("pending")
            || s.eq_ignore_ascii_case("unknown")
    });
    if !pending
        && tool
            .state
            .get("output")
            .is_some_and(|value| !value.is_null())
    {
        return ToolStatus::Ok;
    }
    ToolStatus::Neutral
}

fn first_patch_path(text: &str) -> Option<String> {
    let scan = &text[..floor_char_boundary(text, MAX_PATCH_SCAN_BYTES)];
    for line in scan.lines() {
        if let Some(rest) = line
            .strip_prefix("*** Update File: ")
            .or_else(|| line.strip_prefix("*** Add File: "))
            .or_else(|| line.strip_prefix("*** Delete File: "))
            .or_else(|| line.strip_prefix("*** Move to: "))
        {
            let clean = render::safe_line(rest);
            if !clean.is_empty() {
                return Some(clean);
            }
        } else if let Some(rest) = line.strip_prefix("diff --git a/")
            && let Some((old, _)) = rest.split_once(" b/")
        {
            let clean = render::safe_line(old);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

const TARGET_KEYS: &[&str] = &[
    "command",
    "cmd",
    "script",
    "file_path",
    "filePath",
    "target_file",
    "target_path",
    "file",
    "filename",
    "notebook_path",
    "old_path",
    "new_path",
    "pattern",
    "query",
    "url",
    "uri",
    "glob",
    "path",
    "dir",
    "directory",
    "description",
    "prompt",
    "message",
    "task",
    "name",
];

const PATCH_KEYS: &[&str] = &["patch", "raw", "diff"];

fn extract_target_from_map(
    map: &serde_json::Map<String, Value>,
) -> Option<String> {
    for key in TARGET_KEYS {
        if let Some(Value::String(text)) = map.get(*key) {
            let clean = render::safe_line(text);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    for key in PATCH_KEYS {
        if let Some(Value::String(text)) = map.get(*key)
            && let Some(path) = first_patch_path(text)
        {
            return Some(path);
        }
    }
    None
}

fn skip_json_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len()
        && matches!(bytes[*pos], b' ' | b'\t' | b'\r' | b'\n')
    {
        *pos += 1;
    }
}

fn skip_json_string(bytes: &[u8], pos: &mut usize) -> bool {
    if bytes.get(*pos) != Some(&b'"') {
        return false;
    }
    let mut i = *pos + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            *pos = i + 1;
            return true;
        }
        if b == b'\\' {
            i += 2;
        } else {
            i += 1;
        }
    }
    false
}

fn decode_json_string_prefix(
    text: &str,
    pos: &mut usize,
    max_decoded_bytes: usize,
) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.get(*pos) != Some(&b'"') {
        return None;
    }
    let start = *pos;
    let mut i = start + 1;
    let mut out = String::with_capacity(max_decoded_bytes.min(512));
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            *pos = i + 1;
            return Some(out);
        }
        if out.len() >= max_decoded_bytes {
            *pos = start;
            return skip_json_string(bytes, pos).then_some(out);
        }
        if b == b'\\' {
            let esc = *bytes.get(i + 1)?;
            match esc {
                b'"' => {
                    out.push('"');
                    i += 2;
                }
                b'\\' => {
                    out.push('\\');
                    i += 2;
                }
                b'/' => {
                    out.push('/');
                    i += 2;
                }
                b'b' => {
                    out.push('\u{0008}');
                    i += 2;
                }
                b'f' => {
                    out.push('\u{000c}');
                    i += 2;
                }
                b'n' => {
                    out.push('\n');
                    i += 2;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                }
                b'u' => {
                    let hex = text.get(i + 2..i + 6)?;
                    let code = u16::from_str_radix(hex, 16).ok()?;
                    i += 6;
                    if (0xD800..=0xDBFF).contains(&code)
                        && bytes.get(i) == Some(&b'\\')
                        && bytes.get(i + 1) == Some(&b'u')
                        && let Some(low_hex) = text.get(i + 2..i + 6)
                        && let Ok(low) = u16::from_str_radix(low_hex, 16)
                        && (0xDC00..=0xDFFF).contains(&low)
                    {
                        let combined = 0x10000
                            + ((u32::from(code) - 0xD800) << 10)
                            + (u32::from(low) - 0xDC00);
                        if let Some(ch) = char::from_u32(combined) {
                            out.push(ch);
                        }
                        i += 6;
                    } else if let Some(ch) = char::from_u32(u32::from(code)) {
                        out.push(ch);
                    }
                }
                _ => return None,
            }
            continue;
        }
        let chunk_start = i;
        while i < bytes.len()
            && bytes[i] != b'"'
            && bytes[i] != b'\\'
            && out.len() + (i - chunk_start) < max_decoded_bytes
        {
            i += 1;
        }
        while i > chunk_start && !text.is_char_boundary(i) {
            i -= 1;
        }
        if i == chunk_start {
            let ch = text[chunk_start..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        } else {
            out.push_str(&text[chunk_start..i]);
        }
    }
    None
}

fn skip_json_value(bytes: &[u8], pos: &mut usize) -> bool {
    skip_json_ws(bytes, pos);
    let Some(&first) = bytes.get(*pos) else {
        return false;
    };
    match first {
        b'"' => skip_json_string(bytes, pos),
        b'{' | b'[' => {
            let mut depth = 0usize;
            while *pos < bytes.len() {
                match bytes[*pos] {
                    b'"' => {
                        if !skip_json_string(bytes, pos) {
                            return false;
                        }
                    }
                    b'{' | b'[' => {
                        depth += 1;
                        *pos += 1;
                    }
                    b'}' | b']' => {
                        depth -= 1;
                        *pos += 1;
                        if depth == 0 {
                            return true;
                        }
                    }
                    _ => *pos += 1,
                }
            }
            false
        }
        _ => {
            let start = *pos;
            while *pos < bytes.len()
                && !matches!(
                    bytes[*pos],
                    b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'
                )
            {
                *pos += 1;
            }
            *pos > start
        }
    }
}

fn extract_target_from_large_json(trimmed: &str) -> Option<String> {
    let bytes = trimmed.as_bytes();
    if bytes.first() != Some(&b'{') || bytes.last() != Some(&b'}') {
        return None;
    }
    let mut pos = 1;
    skip_json_ws(bytes, &mut pos);
    if bytes.get(pos) == Some(&b'}') {
        return None;
    }
    let mut best_target: Option<(usize, String)> = None;
    let mut best_patch: Option<(usize, String)> = None;
    while pos < bytes.len() {
        skip_json_ws(bytes, &mut pos);
        if bytes.get(pos) != Some(&b'"') {
            return None;
        }
        let key_start = pos;
        let key = decode_json_string_prefix(trimmed, &mut pos, 64)?;
        let exact_key = pos - key_start <= 66;
        skip_json_ws(bytes, &mut pos);
        if bytes.get(pos) != Some(&b':') {
            return None;
        }
        pos += 1;
        skip_json_ws(bytes, &mut pos);

        let target_prio = exact_key
            .then(|| TARGET_KEYS.iter().position(|&k| k == key))
            .flatten();
        let patch_prio = exact_key
            .then(|| PATCH_KEYS.iter().position(|&k| k == key))
            .flatten();

        if bytes.get(pos) == Some(&b'"')
            && let Some(prio) = target_prio
            && best_target.as_ref().is_none_or(|&(best, _)| prio < best)
        {
            if prio == 0 {
                // Highest-priority key ("command"): decode only enough for the
                // 500-char preview without scanning multi-MB remainder bytes.
                let mut probe_pos = pos;
                if let Some(decoded) =
                    decode_json_string_prefix(trimmed, &mut probe_pos, 4096)
                {
                    let clean = render::safe_line(&decoded);
                    if !clean.is_empty() {
                        return Some(clean);
                    }
                    pos = probe_pos;
                } else {
                    return None;
                }
            } else {
                let decoded =
                    decode_json_string_prefix(trimmed, &mut pos, 4096)?;
                let clean = render::safe_line(&decoded);
                if !clean.is_empty() {
                    best_target = Some((prio, clean));
                }
            }
        } else if bytes.get(pos) == Some(&b'"')
            && best_target.is_none()
            && let Some(prio) = patch_prio
            && best_patch.as_ref().is_none_or(|&(best, _)| prio < best)
        {
            let decoded = decode_json_string_prefix(
                trimmed,
                &mut pos,
                MAX_PATCH_SCAN_BYTES,
            )?;
            if let Some(path) = first_patch_path(&decoded) {
                best_patch = Some((prio, path));
            }
        } else if !skip_json_value(bytes, &mut pos) {
            return None;
        }

        skip_json_ws(bytes, &mut pos);
        match bytes.get(pos) {
            Some(&b',') => pos += 1,
            Some(&b'}') => {
                pos += 1;
                break;
            }
            _ => return None,
        }
    }
    skip_json_ws(bytes, &mut pos);
    if pos != bytes.len() {
        return None;
    }
    best_target
        .map(|(_, value)| value)
        .or_else(|| best_patch.map(|(_, value)| value))
}

fn tool_target(tool: &ToolPart) -> String {
    for key in ["input", "arguments"] {
        let Some(value) = tool.state.get(key) else {
            continue;
        };
        match value {
            Value::Object(map) => {
                if let Some(target) = extract_target_from_map(map) {
                    return target;
                }
            }
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.starts_with('{') {
                    let parsed_target =
                        if trimmed.len() <= JSON_STRING_FAST_THRESHOLD {
                            serde_json::from_str::<Value>(trimmed)
                                .ok()
                                .and_then(|value| match value {
                                    Value::Object(map) => {
                                        extract_target_from_map(&map)
                                    }
                                    _ => None,
                                })
                        } else {
                            extract_target_from_large_json(trimmed)
                        };
                    if let Some(target) = parsed_target {
                        return target;
                    }
                }
                if let Some(path) = first_patch_path(trimmed) {
                    return path;
                }
                let clean = render::safe_line(trimmed);
                if !clean.is_empty() {
                    return clean;
                }
            }
            _ => {}
        }
    }
    if let Some(target) = extract_target_from_map(&tool.state) {
        return target;
    }
    let title = render::safe_line(&tool.title);
    let name = render::safe_line(&tool.tool);
    if !title.is_empty() && title != name {
        return title;
    }
    String::new()
}

fn format_tool_summary(
    provider: &str,
    base_dir: Option<&str>,
    tool: &ToolPart,
    width: usize,
) -> (Kind, String) {
    let status = tool_status(provider, tool);
    let label = format_tool_heading_text(provider, base_dir, tool);
    let raw = format!("{} {label}", status.icon());
    let text = if width > 0 { fit(&raw, width) } else { raw };
    (status.kind(), text)
}

fn collapsed_tool_rows(
    provider: &str,
    base_dir: Option<&str>,
    gutter: &str,
    messages: &[Message],
    width: usize,
    zh: bool,
) -> Vec<Row> {
    let parts: Vec<&ToolPart> = messages
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| match part {
            Part::Tool(tool) => Some(tool.as_ref()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let shown = parts.len().min(MAX_COLLAPSED_TOOLS);
    for (index, tool) in parts.iter().take(shown).enumerate() {
        let (kind, text) = format_tool_summary(provider, base_dir, tool, width);
        rows.push(Row::new(
            if index == 0 {
                gutter.to_owned()
            } else {
                String::new()
            },
            kind,
            text,
        ));
    }
    let remaining = parts.len().saturating_sub(shown);
    if remaining > 0 {
        let errors = parts[shown..]
            .iter()
            .filter(|tool| tool_status(provider, tool) == ToolStatus::Error)
            .count();
        let summary = if errors > 0 {
            t(
                "READER_TOOLS_MORE_ERRORS",
                zh,
                &[
                    ("count", remaining.to_string()),
                    ("errors", errors.to_string()),
                ],
            )
        } else {
            t("READER_TOOLS_MORE", zh, &[("count", remaining.to_string())])
        };
        let text = if width > 0 {
            fit(&summary, width)
        } else {
            summary
        };
        rows.push(Row::new(
            String::new(),
            if errors > 0 {
                Kind::ToolError
            } else {
                Kind::Tool
            },
            text,
        ));
    }
    rows
}

fn append_detailed_tools(
    provider: &str,
    data: &SessionData,
    rows: &mut Vec<Row>,
    message: &Message,
    width: usize,
) {
    let base_dir = data.directory.as_str().filter(|s| !s.trim().is_empty());
    for part in &message.parts {
        if let Part::Tool(tool) = part {
            let status = tool_status(provider, tool);
            let label = format_tool_heading_text(provider, base_dir, tool);
            let header = format!("▾ {} {label}", status.icon());
            let header = if width > 0 {
                fit(&header, width)
            } else {
                header
            };
            rows.push(Row::new(
                String::new(),
                if status == ToolStatus::Error {
                    Kind::ToolError
                } else {
                    Kind::Tool
                },
                header,
            ));
            let body = format_tool_body(provider, data, tool);
            rows.extend(
                wrap(&render::safe_body(&body), width)
                    .into_iter()
                    .map(Row::text),
            );
        }
    }
}

fn tools(messages: &[Message]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for part in messages.iter().flat_map(|message| &message.parts) {
        if let Part::Tool(tool) = part {
            match counts.iter_mut().find(|(name, _)| *name == tool.tool) {
                Some((_, count)) => *count += 1,
                None => counts.push((&tool.tool, 1)),
            }
        }
    }
    if counts.is_empty() {
        return String::new();
    }
    let names = counts
        .iter()
        .map(|&(name, count)| {
            let name = render::safe_line(name);
            if count > 1 {
                format!("{name} ×{count}")
            } else {
                name
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    format!("▸ {names}")
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let mut current = String::new();
        let mut used = 0;
        for c in line.chars() {
            let size = c.width().unwrap_or(0);
            if used + size > width && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(c);
            used += size;
        }
        lines.push(current);
    }
    lines
}

fn fit(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let size = c.width().unwrap_or(0);
        if used + size + 1 > max {
            break;
        }
        out.push(c);
        used += size;
    }
    if max > 0 {
        out.push('…');
    }
    out
}

fn pad(text: &str, size: usize) -> String {
    let mut out = fit(text, size);
    let used = out.width();
    out.extend(std::iter::repeat_n(' ', size.saturating_sub(used)));
    out
}

fn marks(text: &str, finder: &TextQuery) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut at = 0;
    while let Some(span) = finder.first_literal_span(&text[at..]) {
        if span.is_empty() {
            break;
        }
        ranges.push(at + span.start..at + span.end);
        at += span.end;
    }
    ranges
}

fn highlight(
    text: &str,
    finder: Option<&TextQuery>,
    base: Style,
    mark: Style,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut at = 0;
    for range in finder.map(|finder| marks(text, finder)).unwrap_or_default() {
        if range.start > at {
            spans.push(Span::styled(text[at..range.start].to_owned(), base));
        }
        spans.push(Span::styled(text[range.clone()].to_owned(), mark));
        at = range.end;
    }
    if at < text.len() {
        spans.push(Span::styled(text[at..].to_owned(), base));
    }
    spans
}

const fn gutter_width(total: usize) -> usize {
    let mut digits = 1;
    let mut rest = total / 10;
    while rest > 0 {
        digits += 1;
        rest /= 10;
    }
    digits + 4
}

struct Geometry {
    top: Rect,
    filters: Option<Rect>,
    upper_rule: Rect,
    lower_rule: Rect,
    status: Rect,
    list: Option<Rect>,
    divider: Option<Rect>,
    body: Option<Rect>,
}

impl Geometry {
    fn new(area: Rect, body_focus: bool) -> Self {
        let inner = Rect {
            x: area.x.saturating_add(1),
            width: area.width.saturating_sub(2),
            ..area
        };
        let (top, filters, upper_rule, main, lower_rule, status) =
            if area.height >= 9 {
                let rows = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .split(inner);
                (rows[0], Some(rows[1]), rows[2], rows[3], rows[4], rows[5])
            } else {
                let rows = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .split(inner);
                (rows[0], None, rows[1], rows[2], rows[3], rows[4])
            };
        let (list, divider, body) = if area.width >= 90 {
            let width = u16::try_from(u32::from(main.width) * 35 / 100)
                .unwrap_or(u16::MAX)
                .clamp(32, 64);
            (
                Some(Rect { width, ..main }),
                Some(Rect {
                    x: main.x + width + 1,
                    width: 1,
                    ..main
                }),
                Some(Rect {
                    x: main.x + width + 3,
                    width: main.width.saturating_sub(width + 3),
                    ..main
                }),
            )
        } else if body_focus {
            (None, None, Some(main))
        } else {
            (Some(main), None, None)
        };
        Self {
            top,
            filters,
            upper_rule,
            lower_rule,
            status,
            list,
            divider,
            body,
        }
    }
}

const fn split_body(area: Rect) -> (Option<Rect>, Rect) {
    if area.height < 8 {
        return (None, area);
    }
    (
        Some(Rect { height: 3, ..area }),
        Rect {
            y: area.y + 3,
            height: area.height - 3,
            ..area
        },
    )
}

struct Screen<'a> {
    entries: &'a [Arc<Entry>],
    slots: &'a [Slot],
    provider_width: usize,
    list_offset: usize,
    query: &'a Query,
    finder: Option<&'a TextQuery>,
    window: WindowScope,
    scope: &'a str,
    state: &'a State,
    status: &'a str,
    partial: bool,
    view: &'a View,
    zh: bool,
}

fn spread(
    mut left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let used: usize = left.iter().chain(&right).map(Span::width).sum();
    left.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    left.extend(right);
    Line::from(left)
}

fn draw(frame: &mut Frame<'_>, geometry: &Geometry, screen: &Screen<'_>) {
    let area = frame.area();
    frame.buffer_mut().set_style(area, UI.base);
    let zh = screen.zh;
    if area.height < 7 || area.width < 20 {
        frame.render_widget(Paragraph::new(t("READER_SMALL", zh, &[])), area);
        return;
    }
    if let Overlay::Help(offset) = screen.state.overlay {
        draw_help(frame, area, screen, offset);
        return;
    }
    frame.buffer_mut().set_style(
        Rect {
            height: geometry.upper_rule.y + 1,
            ..area
        },
        Style::new().bg(UI.side),
    );
    frame.buffer_mut().set_style(
        Rect {
            y: geometry.status.y,
            height: 1,
            ..area
        },
        Style::new().bg(UI.bar),
    );
    draw_top(frame, geometry, screen);
    for rule in [geometry.upper_rule, geometry.lower_rule] {
        frame.render_widget(
            Paragraph::new("─".repeat(usize::from(rule.width)))
                .style(Style::new().fg(UI.line)),
            rule,
        );
    }
    if !screen.status.is_empty() {
        frame.render_widget(
            Line::styled(
                pad(
                    &render::safe_line(screen.status),
                    usize::from(geometry.lower_rule.width),
                ),
                UI.hit,
            ),
            geometry.lower_rule,
        );
    }
    if screen.entries.is_empty() {
        let empty = Rect {
            y: geometry.upper_rule.y + 1,
            height: geometry
                .lower_rule
                .y
                .saturating_sub(geometry.upper_rule.y + 1),
            ..geometry.top
        };
        frame.render_widget(
            Paragraph::new(t("READER_NO_MATCHES", zh, &[]))
                .wrap(Wrap { trim: false }),
            empty,
        );
        draw_status(frame, geometry.status, screen);
        return;
    }
    if let Some(list) = geometry.list {
        frame.buffer_mut().set_style(
            Rect {
                x: 0,
                width: list.right() + 1,
                ..list
            },
            Style::new().bg(UI.side),
        );
        draw_list(frame, list, screen);
    }
    if let Some(divider) = geometry.divider {
        frame.render_widget(
            Paragraph::new(vec![Line::raw("│"); usize::from(divider.height)])
                .style(Style::new().fg(UI.line)),
            divider,
        );
    }
    if let Some(body) = geometry.body {
        draw_body(frame, body, screen);
    }
    draw_status(frame, geometry.status, screen);
}

fn draw_help(frame: &mut Frame<'_>, area: Rect, screen: &Screen, offset: u16) {
    let zh = screen.zh;
    let mut lines = vec![
        Line::styled(t("READER_HELP_TITLE", zh, &[]), bold().fg(UI.accent)),
        Line::default(),
    ];
    let scope = render::safe_body(screen.scope);
    lines.extend(
        scope
            .lines()
            .map(|line| Line::styled(line.to_owned(), dim())),
    );
    if screen.partial {
        lines.push(Line::styled(t("READER_PARTIAL", zh, &[]), UI.hit));
    }
    let sections = [
        "READER_HELP_MOVE",
        "READER_HELP_FIND",
        "READER_HELP_FILTER",
        "READER_HELP_EXPORT",
    ]
    .map(|key| {
        let text = t(key, zh, &[]);
        let mut rows = text.lines();
        let mut group = vec![Line::styled(
            rows.next().unwrap_or_default().to_owned(),
            bold().fg(UI.accent),
        )];
        for row in rows {
            let (keys, description) = row.split_once(' ').unwrap_or((row, ""));
            group.push(Line::from(vec![
                Span::styled(pad(keys, 14), bold()),
                Span::styled(description.to_owned(), dim()),
            ]));
        }
        group
    });
    let col = usize::from(area.width) / 2;
    let wide = sections
        .iter()
        .flatten()
        .all(|line| line.width() + 3 <= col);
    for pair in sections.chunks(if wide { 2 } else { 1 }) {
        lines.push(Line::default());
        for i in 0..pair.iter().map(Vec::len).max().unwrap_or(0) {
            let mut line = pair[0].get(i).cloned().unwrap_or_default();
            if let Some(right) = pair.get(1).and_then(|rows| rows.get(i)) {
                line.push_span(" ".repeat(col - line.width()));
                line.spans.extend(right.spans.iter().cloned());
            }
            lines.push(line);
        }
    }
    lines.push(Line::default());
    lines.push(Line::styled(render::safe_line(screen.status), UI.hit));
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((offset, 0)),
        area.inner(ratatui::layout::Margin::new(1, 1)),
    );
}

fn draw_top(frame: &mut Frame<'_>, geometry: &Geometry, screen: &Screen) {
    let zh = screen.zh;
    let top = geometry.top;
    let keyword = screen
        .query
        .keyword
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let mut brand = vec![
        Span::styled(">_ ", bold().fg(UI.accent)),
        Span::styled("agent-dump", bold()),
    ];
    let mut filters = geometry.filters;
    if let Some(row) = &mut filters
        && row.width >= 78
        && !screen.partial
        && keyword.is_none()
        && extra_filter_tags(screen.query).is_empty()
    {
        brand.push(Span::styled("  │  ", dim()));
        let label = Line::from(brand);
        let used = u16::try_from(label.width()).unwrap();
        frame.render_widget(label, *row);
        row.x += used;
        row.width -= used;
    } else {
        let mut parts = Vec::new();
        if screen.partial {
            parts.push(t("READER_PARTIAL_TAG", zh, &[]));
        }
        if let Some(word) = keyword {
            if filters.is_none()
                || screen.state.query.keyword != screen.query.keyword
            {
                parts.push(format!(
                    "s {}",
                    fit(&render::safe_line(word), usize::from(top.width) / 3)
                ));
            }
            parts.push(t(
                if screen.query.mode == Mode::Terms {
                    "READER_TERMS"
                } else {
                    "READER_PHRASE"
                },
                zh,
                &[],
            ));
        }
        parts.push(t(
            "READER_COUNT_SESSIONS",
            zh,
            &[("count", screen.entries.len().to_string())],
        ));
        let width = usize::from(top.width);
        let right = Span::styled(
            fit(&parts.join(" · "), width),
            if screen.partial {
                bold().fg(UI.hit)
            } else {
                dim()
            },
        );
        if right.width() + 14 > width {
            brand.clear();
        }
        frame.render_widget(spread(brand, vec![right], width), top);
    }
    if let Some(row) = filters {
        draw_filters(frame, row, screen);
    }
}

struct FilterChip {
    key: &'static str,
    label: String,
    active: bool,
    color: Color,
    max_width: usize,
}

fn filter_chips(screen: &Screen) -> Vec<FilterChip> {
    let zh = screen.zh;
    let query = screen.query;
    let (here_label, here_active) = query.path.as_ref().map_or_else(
        || (t("READER_CHIP_HERE_OFF", zh, &[]), false),
        |path| {
            let name = path
                .file_name()
                .map(|part| part.to_string_lossy().into_owned())
                .filter(|part| !part.trim().is_empty())
                .unwrap_or_else(|| path.display().to_string());
            (render::safe_line(&name), true)
        },
    );
    let (provider_label, provider_active) =
        query.providers.as_ref().map_or_else(
            || (t("READER_CHIP_PROVIDERS", zh, &[]), false),
            |names| {
                let text = names.iter().cloned().collect::<Vec<_>>().join(",");
                (render::safe_line(&text), true)
            },
        );
    let (window_label, window_active) = match screen.window {
        WindowScope::Days(days) => (
            t("READER_CHIP_DAYS", zh, &[("days", days.to_string())]),
            days != 7,
        ),
        WindowScope::Range(since, until) => (format!("{since}..{until}"), true),
    };
    let error_active = query.requires_error();
    let error_label = t(
        if error_active {
            "READER_CHIP_ERRORS"
        } else {
            "READER_CHIP_ANY"
        },
        zh,
        &[],
    );
    let local =
        screen.state.query.keyword.as_ref().filter(|key| {
            Some(*key) != query.keyword.as_ref() && !key.is_empty()
        });
    let (search_label, search_active) = query
        .keyword
        .as_deref()
        .filter(|keyword| !keyword.trim().is_empty())
        .map_or_else(
            || (t("READER_CHIP_SEARCH", zh, &[]), false),
            |keyword| (render::safe_line(keyword), true),
        );
    vec![
        FilterChip {
            key: "p",
            label: provider_label,
            active: provider_active,
            color: UI.accent,
            max_width: 18,
        },
        FilterChip {
            key: "d",
            label: window_label,
            active: window_active,
            color: UI.accent,
            max_width: 22,
        },
        FilterChip {
            key: ".",
            label: here_label,
            active: here_active,
            color: UI.accent,
            max_width: 18,
        },
        FilterChip {
            key: "f",
            label: error_label,
            active: error_active,
            color: UI.error,
            max_width: 12,
        },
        FilterChip {
            key: if local.is_some() { "/" } else { "s" },
            label: local.map_or(search_label, |word| render::safe_line(word)),
            active: local.is_some() || search_active,
            color: UI.hit,
            max_width: 24,
        },
    ]
}

fn draw_filters(frame: &mut Frame<'_>, area: Rect, screen: &Screen) {
    let width = usize::from(area.width);
    if width == 0 {
        return;
    }
    let chips = filter_chips(screen);
    let gap = if width >= 60 { 2 } else { 1 };
    let full_width: usize = chips
        .iter()
        .enumerate()
        .map(|(i, chip)| {
            let label = fit(&chip.label, chip.max_width);
            usize::from(i > 0) * gap + chip.key.width() + 1 + label.width()
        })
        .sum();
    let order: Vec<usize> = if full_width <= width {
        (0..chips.len()).collect()
    } else {
        let mut active = Vec::new();
        let mut inactive = Vec::new();
        for (index, chip) in chips.iter().enumerate() {
            if chip.active {
                active.push(index);
            } else {
                inactive.push(index);
            }
        }
        active.extend(inactive);
        active
    };
    let extras = extra_filter_tags(screen.query);
    let mut spans = Vec::new();
    let mut used = 0usize;
    for index in order {
        let chip = &chips[index];
        let sep = if used > 0 { gap } else { 0 };
        let avail = width.saturating_sub(used + sep);
        if avail < chip.key.width() + 2 {
            continue;
        }
        let label_room = avail
            .saturating_sub(chip.key.width() + 1)
            .min(chip.max_width);
        let label = fit(&chip.label, label_room);
        if sep > 0 {
            spans.push(Span::raw(" ".repeat(sep)));
            used += sep;
        }
        let style = if chip.active {
            bold().fg(chip.color)
        } else {
            dim()
        };
        used += chip.key.width() + 1 + label.width();
        if matches!(chip.key, "s" | "/")
            && full_width <= width
            && extras.is_empty()
        {
            spans.push(Span::raw(" ".repeat(width - used)));
            used = width;
        }
        spans.push(Span::styled(
            chip.key,
            bold().fg(if chip.active { chip.color } else { UI.accent }),
        ));
        spans.push(Span::styled(format!(" {label}"), style));
    }
    if !extras.is_empty() {
        let sep = if used > 0 { gap } else { 0 };
        let avail = width.saturating_sub(used + sep);
        if avail >= 6 {
            if sep > 0 {
                spans.push(Span::raw(" ".repeat(sep)));
            }
            spans.push(Span::styled(fit(&extras, avail), dim()));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn extra_filter_tags(query: &Query) -> String {
    let mut tags = Vec::new();
    if let Some(files) = &query.files {
        tags.push(format!(
            "file:{}",
            render::safe_line(
                &files.iter().cloned().collect::<Vec<_>>().join(",")
            )
        ));
    }
    if let Some(models) = &query.models {
        tags.push(format!(
            "model:{}",
            render::safe_line(
                &models.iter().cloned().collect::<Vec<_>>().join(",")
            )
        ));
    }
    if let Some(roles) = &query.roles {
        tags.push(format!(
            "role:{}",
            render::safe_line(
                &roles.iter().cloned().collect::<Vec<_>>().join(",")
            )
        ));
    }
    if query.requires_subagent() {
        tags.push("has:subagent".to_owned());
    }
    tags.join(" · ")
}

const fn split_list(area: Rect) -> (Option<Rect>, Rect) {
    if area.height < 8 {
        return (None, area);
    }
    (
        Some(Rect { height: 1, ..area }),
        Rect {
            y: area.y + 2,
            height: area.height - 2,
            ..area
        },
    )
}

fn draw_list(frame: &mut Frame<'_>, area: Rect, screen: &Screen) {
    let (header, area) = split_list(area);
    if let Some(header) = header {
        let state = screen.state;
        let title = Span::styled(
            t("READER_LIST", screen.zh, &[]),
            if state.body_focus {
                bold()
            } else {
                bold().fg(UI.accent)
            },
        );
        let count = if state.marked.is_empty() {
            Span::styled(
                format!("{} / {}", state.selected + 1, screen.entries.len()),
                dim(),
            )
        } else {
            Span::styled(
                format!(
                    "✓ {}",
                    t(
                        "READER_SELECTED",
                        screen.zh,
                        &[("count", state.marked.len().to_string())]
                    )
                ),
                bold().fg(UI.accent),
            )
        };
        frame.render_widget(
            spread(vec![title], vec![count], usize::from(header.width)),
            header,
        );
    }
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    let offset = screen.list_offset;
    let provider = screen.provider_width;
    let mut lines: Vec<Line> = Vec::with_capacity(height);
    for (index, (entry, slot)) in
        screen.entries.iter().zip(screen.slots).enumerate()
    {
        if slot.end <= offset {
            continue;
        }
        if slot.top >= offset + height {
            break;
        }
        let mut item = Vec::new();
        if slot.header {
            item.push((
                slot.top,
                Line::from(vec![
                    Span::styled(format!("{} ", entry.day), dim()),
                    Span::styled(
                        "─".repeat(width.saturating_sub(entry.day.width() + 1)),
                        UI.line,
                    ),
                ]),
            ));
        }
        item.extend(
            entry_lines(entry, index, (width, provider), screen)
                .into_iter()
                .enumerate()
                .map(|(line, content)| (slot.start + line, content)),
        );
        for (line, content) in item {
            if line < offset || line >= offset + height {
                continue;
            }
            lines.resize(line - offset, Line::default());
            lines.push(content);
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn compact_time(time: &str, tight: bool) -> &str {
    // Search rows format time as `YYYY-MM-DD HH:MM` or `MM-DD HH:MM`.
    // Strip the leading year first, and drop the clock when very tight.
    let without_year = if time.len() >= 11
        && time.as_bytes()[4] == b'-'
        && time.as_bytes()[7] == b'-'
    {
        &time[5..]
    } else {
        time
    };
    if tight {
        without_year
            .split_once(' ')
            .map_or(without_year, |(date, _)| date)
    } else {
        without_year
    }
}

fn take_prefix(chars: &[char], max: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for &ch in chars {
        let w = ch.width().unwrap_or(0);
        if used + w > max {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

fn take_suffix(chars: &[char], max: usize) -> String {
    let mut kept = Vec::new();
    let mut used = 0;
    for &ch in chars.iter().rev() {
        let w = ch.width().unwrap_or(0);
        if used + w > max {
            break;
        }
        kept.push(ch);
        used += w;
    }
    kept.reverse();
    kept.into_iter().collect()
}

fn fit_model(model: &str, max: usize) -> String {
    if model.width() <= max {
        return model.to_owned();
    }
    if max <= 1 {
        return "…".repeat(max);
    }
    let chars: Vec<char> = model.chars().collect();
    let Some(first_digit) = chars.iter().position(char::is_ascii_digit) else {
        return fit(model, max);
    };
    let last_digit = chars
        .iter()
        .rposition(char::is_ascii_digit)
        .unwrap_or(first_digit);
    let tail_len = chars.len() - last_digit - 1;
    let through_width: usize = chars[..=last_digit]
        .iter()
        .map(|ch| ch.width().unwrap_or(0))
        .sum();
    // If right truncation keeps every digit plus at least two variant chars
    // (when a post-digit variant exists), prefer the natural prefix.
    if tail_len > 0 && through_width + tail_len.min(2) < max {
        return fit(model, max);
    }
    if first_digit == 0 {
        return fit(model, max);
    }
    let head = &chars[..first_digit];
    let suffix = &chars[first_digit..];
    let suffix_width: usize =
        suffix.iter().map(|ch| ch.width().unwrap_or(0)).sum();
    let keep = max - 1;
    if suffix_width <= keep {
        let mut out = take_prefix(head, keep - suffix_width);
        out.push('…');
        out.extend(suffix);
        return out;
    }
    if tail_len == 0 {
        return format!("…{}", take_suffix(&chars, keep));
    }
    // Both family prefix and post-digit variant overflow: anchor on the
    // version span and variant prefix so siblings stay distinct. When a
    // trailing ellipsis would steal the first variant char (e.g. `2.5-f`),
    // drop it in favor of keeping that char.
    let ver_width: usize = chars[first_digit..=last_digit]
        .iter()
        .map(|ch| ch.width().unwrap_or(0))
        .sum();
    if max < ver_width + 4 {
        return format!("…{}", take_prefix(suffix, keep));
    }
    let inner = max - 2;
    let head_budget = inner.saturating_sub(ver_width + 2).min(2);
    let suffix_budget = inner.saturating_sub(head_budget);
    let mut out = take_prefix(head, head_budget);
    out.push('…');
    out.push_str(&take_prefix(suffix, suffix_budget));
    out.push('…');
    out
}

fn append_place(base: String, place: &str, avail: usize) -> String {
    if place.is_empty() {
        return base;
    }
    let sep = " · ";
    let used = base.width() + sep.width();
    if used >= avail {
        return base;
    }
    let room = avail - used;
    if place.width() <= room {
        return format!("{base}{sep}{place}");
    }
    if room < 3 {
        return base;
    }
    format!("{base}{sep}{}", fit(place, room))
}

fn format_entry_meta(entry: &Entry, provider: usize, avail: usize) -> String {
    let provider = pad(&entry.provider, provider.min(12));
    let model = fit_model(&entry.model, 18);
    let prefix = if model.is_empty() {
        provider
    } else {
        format!("{provider}  {model}")
    };
    for time in [
        compact_time(&entry.time, false),
        compact_time(&entry.time, true),
    ] {
        let room = avail.saturating_sub(time.width() + 1);
        if prefix.width() <= room {
            let left = append_place(prefix, &entry.place, room);
            return format!("{} {time}", pad(&left, room));
        }
    }
    if entry.model.is_empty() {
        return append_place(fit(&entry.provider, avail), &entry.place, avail);
    }
    let sep = " · ";
    if sep.width() + entry.model.width() + 3 <= avail {
        let prov_room = avail - sep.width() - entry.model.width();
        let short_prov = fit(&entry.provider, prov_room);
        let base = format!("{short_prov}{sep}{}", entry.model);
        return append_place(base, &entry.place, avail);
    }
    // Still tight: give the model enough room for a distinguishing suffix.
    let tight_prefixes = [fit(&entry.provider, 8), fit(&entry.provider, 5)];
    for prefix in &tight_prefixes {
        let prefix_sep = prefix.width() + sep.width();
        if prefix_sep + 6 <= avail {
            let room = avail - prefix_sep;
            return format!("{prefix}{sep}{}", fit_model(&entry.model, room));
        }
    }
    fit_model(&entry.model, avail)
}

fn entry_lines(
    entry: &Entry,
    index: usize,
    (width, provider): (usize, usize),
    screen: &Screen,
) -> Vec<Line<'static>> {
    let state = screen.state;
    let selected = index == state.selected;
    let focused = selected && !state.body_focus;
    let marked = state.marked.contains(&index);
    let prefix = if marked && selected {
        "›✓"
    } else if marked {
        "✓ "
    } else if selected {
        "› "
    } else {
        "  "
    };
    let avail = width.saturating_sub(2);
    let title = if focused {
        bold().fg(UI.accent)
    } else if selected {
        bold()
    } else {
        Style::new()
    };
    let meta = format_entry_meta(entry, provider, avail);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(prefix, bold().fg(UI.accent)),
            Span::styled(pad(&entry.title, avail), title),
        ]),
        Line::styled(format!("  {}", pad(&meta, avail)), dim()),
    ];
    if !entry.snippet.is_empty() {
        let mut spans = vec![Span::raw("  ")];
        spans.extend(highlight(
            &pad(&entry.snippet, avail),
            screen.finder,
            dim(),
            bold().fg(UI.hit),
        ));
        lines.push(Line::from(spans));
    }
    if selected {
        for line in &mut lines {
            line.style = Style::new().bg(if focused {
                UI.selection
            } else {
                UI.passive
            });
        }
    }
    lines
}

fn position(screen: &Screen) -> String {
    let state = screen.state;
    let body = &state.body;
    if body.total == 0 || screen.view.rows.is_empty() || !body.notice.is_empty()
    {
        return String::new();
    }
    let mut parts = Vec::new();
    if !state.hits.is_empty() {
        parts.push(t(
            "READER_HIT_POSITION",
            screen.zh,
            &[
                ("hit", (state.hit + 1).to_string()),
                ("count", state.hits.len().to_string()),
            ],
        ));
    }
    parts.push(state.context_range(body.total).map_or_else(
        || {
            let view = screen.view;
            if view.first == view.last {
                format!("#{} / {}", view.first + 1, body.total)
            } else {
                format!(
                    "#{}–{} / {}",
                    view.first + 1,
                    view.last + 1,
                    body.total
                )
            }
        },
        |range| {
            t(
                "READER_EXCERPT_RANGE",
                screen.zh,
                &[
                    ("start", (range.start + 1).to_string()),
                    ("end", range.end.to_string()),
                    ("total", body.total.to_string()),
                ],
            )
        },
    ));
    parts.join(" · ")
}

fn draw_body(frame: &mut Frame<'_>, area: Rect, screen: &Screen) {
    let state = screen.state;
    let (header, content) = split_body(area);
    let entry = screen.entries.get(state.selected);
    if let (Some(header), Some(entry)) = (header, entry) {
        let width = usize::from(header.width);
        let position = position(screen);
        let title_style = if state.body_focus {
            bold().fg(UI.accent)
        } else {
            bold()
        };
        let title =
            fit(&entry.title, width.saturating_sub(position.width() + 2));
        frame.render_widget(
            Paragraph::new(vec![
                spread(
                    vec![Span::styled(title, title_style)],
                    vec![Span::styled(
                        position,
                        if state.hits.is_empty() {
                            dim()
                        } else {
                            bold().fg(UI.hit)
                        },
                    )],
                    width,
                ),
                Line::styled(fit(&entry.meta, width), dim()),
                Line::styled("─".repeat(width), UI.line),
            ]),
            header,
        );
    }
    if !state.body.built {
        let text = t(
            "READER_LOADING",
            screen.zh,
            &[("count", entry.map_or_else(String::new, |e| e.count.clone()))],
        );
        frame.render_widget(
            Paragraph::new(Line::styled(text, dim()).centered()),
            Rect {
                y: content.y + content.height / 2,
                height: 1,
                ..content
            },
        );
        return;
    }
    let gutter = gutter_width(state.body.total);
    let body_width = usize::from(content.width.saturating_sub(2));
    let lines = screen
        .view
        .rows
        .iter()
        .map(|row| {
            body_line(
                row,
                gutter,
                body_width,
                state.finder.as_ref(),
                state.body_focus,
            )
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines),
        Rect {
            width: content.width.saturating_sub(2),
            ..content
        },
    );
    if state.body.notice.is_empty() && state.body.total > 0 {
        draw_scrollbar(
            frame,
            Rect {
                x: content.right().saturating_sub(1),
                width: 1,
                ..content
            },
            screen.view,
            state.body.total,
        );
    }
}

fn body_line(
    row: &ViewRow,
    gutter: usize,
    width: usize,
    finder: Option<&TextQuery>,
    body_focus: bool,
) -> Line<'static> {
    let focused = body_focus && row.focused;
    let marker = if row.marker.is_empty() && focused {
        Span::styled("▎ ", UI.accent)
    } else {
        Span::styled(pad(row.marker, 2), UI.hit)
    };
    let mut spans = vec![
        marker,
        Span::styled(pad(&row.row.gutter, gutter - 2), dim()),
    ];
    let text = row.row.text.clone();
    match row.row.kind {
        Kind::User => spans.push(Span::styled(text, bold().fg(UI.accent))),
        Kind::Assistant => spans.push(Span::styled(text, bold())),
        Kind::Role => spans.push(Span::styled(text, dim())),
        Kind::ToolOk => {
            if let Some(rest) = text.strip_prefix("✓ ") {
                spans.push(Span::styled("✓ ", Style::default().fg(UI.accent)));
                push_tool_name_target(&mut spans, rest);
            } else {
                spans.push(Span::styled(text, Style::default().fg(UI.accent)));
            }
        }
        Kind::ToolError => {
            if let Some(rest) = text.strip_prefix("✗ ") {
                spans.push(Span::styled("✗ ", bold().fg(UI.error)));
                spans.push(Span::styled(
                    rest.to_owned(),
                    Style::default().fg(UI.error),
                ));
            } else {
                spans.push(Span::styled(text, Style::default().fg(UI.error)));
            }
        }
        Kind::Tool => {
            if let Some(rest) = text.strip_prefix("▾ ") {
                spans.push(Span::styled("▾ ", Style::default().fg(UI.accent)));
                spans.push(Span::styled(rest.to_owned(), bold()));
            } else if let Some(rest) = text.strip_prefix("· ") {
                spans.push(Span::styled("· ", dim()));
                push_tool_name_target(&mut spans, rest);
            } else {
                spans.push(Span::styled(text, dim()));
            }
        }
        Kind::Text => spans.extend(highlight(
            &text,
            finder,
            Style::default(),
            if row.active {
                bold()
                    .fg(UI.hit)
                    .add_modifier(ratatui::style::Modifier::REVERSED)
            } else {
                bold().fg(UI.hit)
            },
        )),
        Kind::Blank => {}
    }
    let mut line = Line::from(spans);
    if focused {
        line.push_span(" ".repeat(width.saturating_sub(line.width())));
        line.style = Style::new().bg(UI.passive);
    }
    line
}

fn push_tool_name_target(spans: &mut Vec<Span<'static>>, rest: &str) {
    if let Some((name, target)) = rest.split_once(' ') {
        spans.push(Span::raw(name.to_owned()));
        spans.push(Span::styled(format!(" {target}"), dim()));
    } else {
        spans.push(Span::raw(rest.to_owned()));
    }
}

fn draw_scrollbar(
    frame: &mut Frame<'_>,
    area: Rect,
    view: &View,
    total: usize,
) {
    let height = usize::from(area.height);
    if view.rows.is_empty()
        || height == 0
        || (view.first == 0 && view.last + 1 == total)
    {
        return;
    }
    let start = view.first * height / total;
    let length = ((view.last - view.first + 1) * height / total).max(1);
    let lines = (0..height)
        .map(|y| {
            if (start..start + length).contains(&y) {
                Line::styled("┃", Style::default().fg(UI.accent))
            } else {
                Line::styled("│", dim())
            }
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_status(frame: &mut Frame<'_>, area: Rect, screen: &Screen) {
    let zh = screen.zh;
    let state = screen.state;
    let width = usize::from(area.width);
    if let Overlay::Editing(scope, input) = &state.overlay {
        let label = t(
            match scope {
                InputScope::Sessions => "READER_INPUT_SESSIONS",
                InputScope::Messages => "READER_INPUT_MESSAGES",
            },
            zh,
            &[],
        );
        let label = badge(&label, UI.accent);
        let room = width.saturating_sub(label.width() + 4);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                label,
                Span::styled(" › ", Style::default().fg(UI.accent)),
                Span::raw(take_suffix(
                    &render::safe_line(input).chars().collect::<Vec<_>>(),
                    room,
                )),
                Span::styled("▏", Style::default().fg(UI.accent)),
            ])),
            area,
        );
        return;
    }
    let mode = if state.context.is_some() {
        "READER_MODE_EXCERPT"
    } else if screen.finder.is_some() || state.finder.is_some() {
        "READER_MODE_SEARCH"
    } else if state.body_focus {
        "READER_MODE_BODY"
    } else {
        "READER_MODE_BROWSE"
    };
    let label = badge(
        &t(mode, zh, &[]),
        if state.context.is_some() || !state.hits.is_empty() {
            UI.hit
        } else {
            UI.accent
        },
    );
    let export = if screen.entries.is_empty() {
        String::new()
    } else if let Some(range) = state.context_range(state.body.total) {
        t(
            "READER_EXPORT_EXCERPT",
            zh,
            &[
                ("start", (range.start + 1).to_string()),
                ("end", range.end.to_string()),
            ],
        )
    } else if !state.marked.is_empty() {
        t(
            "READER_EXPORT_SELECTED",
            zh,
            &[("count", state.marked.len().to_string())],
        )
    } else {
        t("READER_EXPORT_CURRENT", zh, &[])
    };
    let right = Span::styled(
        fit(&export, width.saturating_sub(label.width() + 1)),
        bold().fg(UI.accent),
    );
    let hints = t(
        if screen.entries.is_empty() {
            "READER_HINTS_EMPTY"
        } else if state.context.is_some() {
            "READER_HINTS_EXCERPT"
        } else if !state.hits.is_empty() {
            "READER_HINTS_HITS"
        } else if state.body_focus {
            "READER_HINTS_BODY"
        } else {
            "READER_HINTS_LIST"
        },
        zh,
        &[],
    );
    let mut room = width.saturating_sub(label.width() + right.width() + 1);
    let mut left = vec![label];
    for hint in hints.split(" · ") {
        let (key, text) = hint.split_once(' ').unwrap_or((hint, ""));
        let size = 3 + key.width() + text.width();
        if size > room {
            break;
        }
        room -= size;
        left.push(Span::raw("  "));
        left.push(Span::styled(key.to_owned(), bold()));
        left.push(Span::styled(format!(" {text}"), dim()));
    }
    frame.render_widget(Paragraph::new(spread(left, vec![right], width)), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_dump_core::session::{Session, Stats, timestamp::Timestamp};
    use ratatui::style::Modifier;
    use ratatui::{Terminal, backend::TestBackend};

    fn session(messages: Vec<Message>) -> SessionData {
        Session::new(
            "test".into(),
            "Reader test".into(),
            std::path::PathBuf::new(),
            Timestamp::UNIX_EPOCH,
            Timestamp::UNIX_EPOCH,
        )
        .payload(messages, Stats::default())
    }

    fn text(role: &str, body: &str) -> Message {
        Message::new("m".into(), role, 0, vec![Part::text(body.into(), 0)])
    }

    fn tool(name: &str) -> Message {
        Message::new(
            "m".into(),
            "assistant",
            0,
            vec![Part::tool(name, "call", serde_json::json!({}), 0)],
        )
    }

    #[test]
    fn list_keeps_offset_when_moving_back_up() {
        let mut offset = 0;
        for end in [2, 4, 6, 8, 10, 12] {
            offset = follow(offset, end - 2, end, 6);
        }
        assert_eq!(offset, 6);
        assert_eq!(follow(offset, 8, 10, 6), 6);
        assert_eq!(follow(offset, 6, 8, 6), 6);
        assert_eq!(follow(offset, 4, 6, 6), 4);
    }

    #[test]
    fn tool_only_messages_fold_unless_they_hit() {
        let data = session(vec![
            text("user", "start"),
            tool("Bash"),
            tool("Bash"),
            tool("Read"),
            text("assistant", "done"),
        ]);
        let mut state = State::default();
        state.rebuild(Some(&data), None, false);
        let spans: Vec<_> = state
            .body
            .chunks
            .iter()
            .map(|chunk| (chunk.first, chunk.last, chunk.folded))
            .collect();
        assert_eq!(spans, [(0, 0, false), (1, 3, true), (4, 4, false)]);
        state.body.set_width(40);
        let texts: Vec<_> = state
            .body
            .rows_of(&data, 1)
            .iter()
            .filter(|row| row.kind != Kind::Blank)
            .map(|row| row.text.as_str())
            .collect();
        assert_eq!(texts, ["· Bash", "· Bash", "· Read"]);

        state.hits = vec![2];
        state.rebuild(Some(&data), None, false);
        let spans: Vec<_> = state
            .body
            .chunks
            .iter()
            .map(|chunk| (chunk.first, chunk.last))
            .collect();
        assert_eq!(spans, [(0, 0), (1, 1), (2, 2), (3, 3), (4, 4)]);
    }

    #[test]
    fn compact_tool_summary_shows_status_target_and_per_chunk_toggle() {
        let ok_read = Message::new(
            "m1".into(),
            "assistant",
            0,
            vec![Part::tool(
                "Read",
                "c1",
                serde_json::json!({
                    "status": "completed",
                    "input": {"file_path": "src/terminal/reader.rs"},
                    "output": "ok"
                }),
                0,
            )],
        );
        let failed_bash = Message::new(
            "m2".into(),
            "assistant",
            0,
            vec![Part::tool(
                "Bash",
                "c2",
                serde_json::json!({
                    "status": "error",
                    "input": {"command": "cargo test\x1b[31m --locked"},
                    "error": "exit code 101"
                }),
                0,
            )],
        );
        let later_tool = Message::new(
            "m3".into(),
            "assistant",
            0,
            vec![Part::tool(
                "Edit",
                "c3",
                serde_json::json!({
                    "status": "completed",
                    "input": {"path": "src/lib.rs"}
                }),
                0,
            )],
        );
        let data = session(vec![
            text("user", "fix tests"),
            ok_read,
            failed_bash,
            text("assistant", "checking lib"),
            later_tool,
        ]);
        let mut state = State::default();
        state.rebuild(Some(&data), None, false);
        state.body.set_width(50);

        let chunk1: Vec<_> = state
            .body
            .rows_of(&data, 1)
            .iter()
            .filter(|row| row.kind != Kind::Blank)
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(
            chunk1,
            vec![
                (Kind::ToolOk, "✓ Read src/terminal/reader.rs".to_owned()),
                (
                    Kind::ToolError,
                    "✗ Bash cargo test [31m --locked".to_owned()
                ),
            ]
        );

        // Expand only chunk 1 from a non-zero row offset; viewport resets to
        // row 0 so the tool header stays visible, while chunk 3 stays collapsed.
        state.body.top = (1, 1);
        assert!(state.body.toggle_focused(&data));
        assert!(state.body.chunks[1].detailed);
        assert_eq!(state.body.top, (1, 0));
        assert!(!state.body.chunks[3].detailed);
        let expanded_chunk1: Vec<_> = state
            .body
            .rows_of(&data, 1)
            .iter()
            .map(|row| row.text.as_str())
            .collect();
        assert!(
            expanded_chunk1
                .iter()
                .any(|line| line.contains("exit code 101")),
            "{expanded_chunk1:?}"
        );
        let still_collapsed: Vec<_> = state
            .body
            .rows_of(&data, 3)
            .iter()
            .filter(|row| row.kind != Kind::Blank)
            .map(|row| row.text.as_str())
            .collect();
        assert_eq!(still_collapsed, ["✓ Edit src/lib.rs"]);

        // Collapse chunk 1 back to compact summary.
        state.body.top = (1, 3);
        assert!(state.body.toggle_focused(&data));
        assert!(!state.body.chunks[1].detailed);
        assert_eq!(state.body.top, (1, 0));

        // Overflow summary reports remaining tool count and failures.
        let many_tools: Vec<Message> = (0..8)
            .map(|i| {
                Message::new(
                    format!("t{i}"),
                    "assistant",
                    0,
                    vec![Part::tool(
                        "Bash",
                        &format!("c{i}"),
                        if i == 7 {
                            serde_json::json!({
                                "status": "error",
                                "input": {"command": format!("cmd-{i}")},
                                "error": "boom"
                            })
                        } else {
                            serde_json::json!({
                                "status": "completed",
                                "input": {"command": format!("cmd-{i}")}
                            })
                        },
                        0,
                    )],
                )
            })
            .collect();
        let overflow_data = session(many_tools);
        let mut overflow_state = State::default();
        overflow_state.rebuild(Some(&overflow_data), None, false);
        overflow_state.body.set_width(60);
        let overflow_rows: Vec<_> = overflow_state
            .body
            .rows_of(&overflow_data, 0)
            .iter()
            .filter(|row| row.kind != Kind::Blank)
            .map(|row| (row.kind, row.text.clone()))
            .collect();
        assert_eq!(overflow_rows.len(), MAX_COLLAPSED_TOOLS + 1);
        assert_eq!(
            overflow_rows.last().unwrap(),
            &(
                Kind::ToolError,
                "▸ +2 more tools (1 failed) · Enter".to_owned()
            )
        );
    }

    #[test]
    fn copy_cited_formats_source_header_for_surrounding_and_excerpt_ranges() {
        let mut reasoning_only = Message::new(
            "r".into(),
            "assistant",
            0,
            vec![Part::Reasoning(agent_dump_core::session::TextPart {
                text: "internal chain".into(),
                time_created: 0,
            })],
        );
        reasoning_only.role = "assistant".into();
        let plan_msg = Message::new(
            "p".into(),
            "assistant",
            0,
            vec![Part::Plan(agent_dump_core::session::PlanPart {
                input: "1. Reuse HTTP pool\n2. Add singleflight lock".into(),
                output: serde_json::Value::Null,
                approval_status: "ok".into(),
                time_created: 0,
            })],
        );
        let data = session(vec![
            text("user", "question one"),
            plan_msg,
            tool("Bash"),
            text("user", "follow up needle"),
            text("assistant", "final reply"),
        ]);
        let mut state = State::default();
        state.rebuild(Some(&data), None, false);
        state.body.set_width(50);

        // Focused on message #2 (plan) -> surrounding range #1..=#3 includes plan body.
        state.body.top = (1, 0);
        assert_eq!(
            state.copy_cited("codex://sess-42", &data),
            Some(CopyTarget::Cited {
                start: 1,
                end: 3,
                text: "source: codex://sess-42#msg-1-3\n\n### #1 user\nquestion one\n\n### #2 assistant\n1. Reuse HTTP pool\n2. Add singleflight lock".into(),
            })
        );

        // In excerpt mode (`x`), uses the exact excerpt range.
        state.query = Query {
            keyword: Some("needle".into()),
            ..Query::default()
        };
        state.search(Some(&data));
        state.context = Some(1);
        state.rebuild(Some(&data), None, false);
        assert_eq!(
            state.copy_cited("codex://sess-42", &data),
            Some(CopyTarget::Cited {
                start: 3,
                end: 5,
                text: "source: codex://sess-42#msg-3-5\n\n### #4 user\nfollow up needle\n\n### #5 assistant\nfinal reply".into(),
            })
        );

        // Reasoning-only session has no visible user/assistant text.
        let hidden = session(vec![reasoning_only]);
        let mut hidden_state = State::default();
        hidden_state.rebuild(Some(&hidden), None, false);
        assert_eq!(hidden_state.copy_cited("codex://hidden", &hidden), None);
    }

    #[test]
    fn filter_strip_and_layout_render_cleanly_on_narrow_and_wide_terminals() {
        use agent_dump_core::query::HasFlag;
        let entries = vec![Arc::new(Entry {
            title: "Investigate panic in parser".into(),
            provider: "Codex".into(),
            model: "gpt-5-codex".into(),
            day: "Today".into(),
            time: "14:20".into(),
            count: "4 msgs".into(),
            place: "agent-dump".into(),
            snippet: "panic in parser loop".into(),
            meta: "Codex · gpt-5-codex · agent-dump · 4 msgs".into(),
            uri: "codex://s1".into(),
        })];
        let slots = slots(&entries);
        let provider_width = max_provider_width(&entries);
        let data = session(vec![
            text("user", "Why did cargo test fail?"),
            Message::new(
                "m2".into(),
                "assistant",
                0,
                vec![
                    Part::text("Running test suite.".into(), 0),
                    Part::tool(
                        "Bash",
                        "c1",
                        serde_json::json!({
                            "status": "error",
                            "input": {"command": "cargo test"},
                            "error": "failed"
                        }),
                        0,
                    ),
                ],
            ),
        ]);
        let mut query = Query {
            providers: Some(BTreeSet::from(["codex".into()])),
            path: Some(std::path::PathBuf::from("/workspace/agent-dump")),
            keyword: Some("panic".into()),
            ..Query::default()
        };
        query.has.insert(HasFlag::Error);

        for (width, height, body_focus) in [
            (20, 7, false),
            (38, 12, false),
            (60, 18, true),
            (140, 30, true),
        ] {
            let mut state = State::with_query(&query, 0);
            state.body_focus = body_focus;
            state.search(Some(&data));
            state.rebuild(Some(&data), None, false);
            let area = Rect::new(0, 0, width, height);
            let geometry = Geometry::new(area, body_focus);
            let view = if let Some(body) = geometry.body {
                let content = split_body(body).1;
                state.body.set_width(
                    usize::from(content.width)
                        .saturating_sub(gutter_width(state.body.total) + 2)
                        .max(1),
                );
                state.body.view(
                    Some(&data),
                    usize::from(content.height),
                    &state.hits,
                    state.hit,
                )
            } else {
                View::default()
            };
            let text_finder = finder(&query);
            let screen = Screen {
                entries: &entries,
                slots: &slots,
                provider_width,
                list_offset: 0,
                query: &query,
                finder: text_finder.as_ref(),
                window: WindowScope::Days(30),
                scope: "test scope",
                state: &state,
                status: "",
                partial: false,
                view: &view,
                zh: false,
            };
            let mut terminal =
                Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| draw(frame, &geometry, &screen))
                .unwrap();
            let buf = terminal.backend().buffer();
            let row_text = |row: u16| -> String {
                let start = usize::from(row) * usize::from(width);
                let end = start + usize::from(width);
                buf.content[start..end]
                    .iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect()
            };
            if width >= 140 {
                let filter_row = row_text(1);
                assert!(filter_row.contains(". agent-dump"), "{filter_row}");
                assert!(filter_row.contains("p codex"), "{filter_row}");
                assert!(filter_row.contains("d 30d"), "{filter_row}");
                assert!(filter_row.contains("f errors"), "{filter_row}");
                assert!(filter_row.contains("s panic"), "{filter_row}");
                let full: String = (0..height).map(row_text).collect();
                assert!(full.contains("gpt-5-codex"), "{full}");
                assert!(full.contains("e export current"), "{full}");
                assert!(full.contains("✗ Bash cargo test"), "{full}");
                // Verify User vs Assistant role header visual distinction.
                let user_cell = buf
                    .content
                    .iter()
                    .find(|cell| cell.symbol() == "u" && cell.fg == UI.accent)
                    .expect("expected accented user header cell");
                assert!(user_cell.modifier.contains(Modifier::BOLD));
                let assistant_row = (0..height)
                    .find(|&r| row_text(r).contains("assistant"))
                    .expect("expected assistant header row");
                let assistant_line = row_text(assistant_row);
                let col = assistant_line.find("assistant").unwrap();
                let assistant_cell = &buf.content
                    [usize::from(assistant_row) * usize::from(width) + col];
                assert!(assistant_cell.modifier.contains(Modifier::BOLD));
                assert_ne!(assistant_cell.fg, UI.dim);
            }
            let status_row = row_text(height - 1);
            assert!(
                status_row.contains("Search"),
                "width={width} height={height} status={status_row:?}"
            );
        }
    }

    #[test]
    fn partial_results_stay_marked_after_status_clears() {
        let mut state = State::default();
        state.rebuild(None, None, false);
        let area = Rect::new(0, 0, 100, 24);
        let geometry = Geometry::new(area, false);
        let screen = Screen {
            entries: &[],
            slots: &[],
            provider_width: 0,
            list_offset: 0,
            query: &Query::default(),
            finder: None,
            window: WindowScope::Days(7),
            scope: "",
            state: &state,
            status: "",
            partial: true,
            view: &View::default(),
            zh: false,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal
            .draw(|frame| draw(frame, &geometry, &screen))
            .unwrap();
        let top = terminal.backend().buffer().content[..100]
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(top.contains("partial results · 0 sessions"), "{top}");
    }

    #[test]
    fn copy_target_uses_focused_message_or_excerpt_range() {
        let data = session(vec![
            text("user", "first prompt"),
            text("assistant", "second needle answer"),
            tool("Bash"),
            tool("Read"),
            text("user", "final note"),
        ]);
        let mut state = State::default();
        state.rebuild(Some(&data), None, false);
        state.body.set_width(40);
        assert_eq!(
            state.copy_target(&data),
            Some(CopyTarget::Message {
                position: 1,
                text: "first prompt".into(),
            })
        );

        state.query = Query {
            keyword: Some("needle".into()),
            ..Query::default()
        };
        state.search(Some(&data));
        state.rebuild(Some(&data), None, false);
        state.body.set_width(40);
        state.jump(Some(&data), 16);
        state.expanded = true;
        state.rebuild(Some(&data), None, false);
        assert_eq!(
            state.copy_target(&data),
            Some(CopyTarget::Message {
                position: 2,
                text: "second needle answer".into(),
            })
        );

        state.body.home();
        assert_eq!(
            state.copy_target(&data),
            Some(CopyTarget::Message {
                position: 1,
                text: "first prompt".into(),
            })
        );

        state.context = Some(1);
        state.rebuild(Some(&data), None, false);
        assert_eq!(
            state.copy_target(&data),
            Some(CopyTarget::Range {
                start: 1,
                end: 3,
                text: "#1 [user]\nfirst prompt\n\n#2 [assistant]\nsecond needle answer\n\n#3 [assistant]\n▸ Bash".into(),
            })
        );
    }

    #[test]
    fn copy_target_handles_folded_tools_and_empty_sessions() {
        let data = session(vec![tool("Bash"), tool("Read")]);
        let mut state = State::default();
        state.rebuild(Some(&data), None, false);
        assert_eq!(
            state.copy_target(&data),
            Some(CopyTarget::Range {
                start: 1,
                end: 2,
                text: "▸ Bash · Read".into(),
            })
        );

        let empty = session(Vec::new());
        state.rebuild(Some(&empty), None, false);
        assert_eq!(state.copy_target(&empty), None);
    }

    #[test]
    fn compact_entry_meta_distinguishes_model_versions_and_keeps_place() {
        let make = |provider: &str, model: &str, place: &str| Entry {
            title: "Session".into(),
            provider: provider.into(),
            model: model.into(),
            day: "Today".into(),
            time: "2026-01-14 14:20".into(),
            count: "12 msgs".into(),
            place: place.into(),
            snippet: String::new(),
            meta: String::new(),
            uri: "claude://s1".into(),
        };

        assert_eq!(
            format_entry_meta(&make("Claude Code", "", "go"), 11, 16),
            "Claude Code · go"
        );

        // 90-col split list width (avail=30): claude-sonnet-4-5 vs -4-6 stay distinct.
        let s45 = format_entry_meta(
            &make(
                "Claude Code",
                "claude-sonnet-4-5",
                "payments-infrastructure",
            ),
            11,
            30,
        );
        let s46 = format_entry_meta(
            &make(
                "Claude Code",
                "claude-sonnet-4-6",
                "payments-infrastructure",
            ),
            11,
            30,
        );
        assert_ne!(s45, s46);
        assert!(s45.width() <= 30 && s46.width() <= 30, "{s45:?} / {s46:?}");
        assert!(
            s45.contains("4-5") && s46.contains("4-6"),
            "{s45:?} / {s46:?}"
        );

        // 20-col narrow list (avail=16): version digits stay distinct for
        // suffix versions (`gpt-5.4` vs `gpt-5.5`) and mid-name versions
        // (`gpt-5.1-codex` vs `gpt-5.2-codex`), and longer provider names
        // shorten rather than disappearing next to a full model name.
        let g54 = format_entry_meta(
            &make("Codex", "gpt-5.4", "payments-infrastructure"),
            5,
            16,
        );
        let g55 = format_entry_meta(
            &make("Codex", "gpt-5.5", "payments-infrastructure"),
            5,
            16,
        );
        assert_ne!(g54, g55);
        assert!(g54.width() <= 16 && g55.width() <= 16, "{g54:?} / {g55:?}");
        assert!(
            g54.contains("5.4") && g55.contains("5.5"),
            "{g54:?} / {g55:?}"
        );

        let c51 = format_entry_meta(
            &make("Codex", "gpt-5.1-codex", "payments-infrastructure"),
            5,
            16,
        );
        let c52 = format_entry_meta(
            &make("Codex", "gpt-5.2-codex", "payments-infrastructure"),
            5,
            16,
        );
        assert_ne!(c51, c52);
        assert!(c51.width() <= 16 && c52.width() <= 16, "{c51:?} / {c52:?}");
        assert!(
            c51.contains("5.1") && c52.contains("5.2"),
            "{c51:?} / {c52:?}"
        );

        let oc = format_entry_meta(
            &make("OpenCode", "gpt-5.4", "payments-infrastructure"),
            8,
            16,
        );
        assert!(oc.width() <= 16, "{oc:?}");
        assert!(oc.contains("Open"), "{oc:?}");
        assert!(oc.contains("gpt-5.4"), "{oc:?}");

        // 21-col and 22-col narrow lists (avail=17, 18): same-version variants
        // (`flash` vs `pro`) and same-variant versions (`2.5` vs `2.6`) stay
        // distinct.
        for avail in [17, 18] {
            let g25f = format_entry_meta(
                &make(
                    "Gemini CLI",
                    "gemini-2.5-flash",
                    "payments-infrastructure",
                ),
                10,
                avail,
            );
            let g25p = format_entry_meta(
                &make(
                    "Gemini CLI",
                    "gemini-2.5-pro",
                    "payments-infrastructure",
                ),
                10,
                avail,
            );
            let g26p = format_entry_meta(
                &make(
                    "Gemini CLI",
                    "gemini-2.6-pro",
                    "payments-infrastructure",
                ),
                10,
                avail,
            );
            assert_ne!(g25f, g25p);
            assert_ne!(g25p, g26p);
            assert!(
                g25f.width() <= avail
                    && g25p.width() <= avail
                    && g26p.width() <= avail
            );
            assert!(
                g25f.contains("2.5-f") && g25p.contains("2.5-p"),
                "avail={avail}: {g25f:?} / {g25p:?}"
            );
            assert!(g26p.contains("2.6-p"), "avail={avail}: {g26p:?}");
        }

        // 140-col split list width (avail=46): both truncated long workspaces
        // and short workspaces that fit verbatim stay visible.
        let wide = format_entry_meta(
            &make("Codex", "gpt-5.4", "payments-infrastructure"),
            5,
            46,
        );
        assert!(wide.width() <= 46, "{wide:?}");
        assert!(wide.contains("gpt-5.4"), "{wide:?}");
        assert!(wide.contains("payment"), "{wide:?}");

        let short_place =
            format_entry_meta(&make("Codex", "gpt-5.4-codex", "go"), 5, 46);
        assert!(short_place.width() <= 46, "{short_place:?}");
        assert!(
            short_place.contains(" · go") && short_place.ends_with("14:20"),
            "{short_place:?}"
        );
    }

    #[test]
    fn lazy_text_matches_legacy_wrap_across_unicode_controls_and_widths() {
        let long_ascii = "abcdefghij".repeat(6000);
        let long_cjk = "中文测试字符".repeat(2500);
        let multi_line = (0..1200)
            .map(|i| format!("line-{i}: alpha beta gamma"))
            .collect::<Vec<_>>()
            .join("\n");
        let cases: [&str; 12] = [
            "",
            "\x1b\u{202e}",
            "\n",
            "\x1b\n\x1b",
            "hello\n",
            "hello\n\n",
            "a\rb\r\nc\x1b[31md",
            "tab\there\tnow",
            "e\u{0301}e\u{0301}x中\u{0301}文🎉ok",
            &long_ascii,
            &long_cjk,
            &multi_line,
        ];
        for width in [1, 2, 3, 5, 17, 60] {
            for case in cases {
                let expected = wrap(&render::safe_body(case), width);
                let mut lazy = LazyText::new(case);
                assert_eq!(lazy.total_rows(case, width), expected.len());
                let mut actual = Vec::with_capacity(expected.len());
                for i in 0..expected.len() {
                    actual.push(lazy.row_text(case, width, i).unwrap());
                }
                assert!(lazy.row_text(case, width, expected.len()).is_none());
                assert_eq!(actual, expected, "width={width}");
            }
        }
    }

    #[test]
    fn lazy_chunk_preserves_cache_on_toggle_search_resize_and_folded_enter() {
        let huge_body =
            format!("{}\nneedle_tail_marker", "word ".repeat(15_000));
        let mut messages = vec![text("assistant", &huge_body)];
        for i in 0..10 {
            messages.push(Message::new(
                format!("t{i}"),
                "assistant",
                0,
                vec![Part::tool(
                    "Bash",
                    &format!("c{i}"),
                    serde_json::json!({
                        "status": "completed",
                        "input": {"command": format!("cmd-{i}")},
                        "output": "x".repeat(4000),
                    }),
                    0,
                )],
            ));
        }
        let data = session(messages);
        let mut state = State::default();
        state.rebuild(Some(&data), None, false);
        state.body.set_width(60);

        let view0 = state.body.view(Some(&data), 20, &state.hits, state.hit);
        assert_eq!(view0.rows.len(), 20);
        assert!(matches!(state.body.rows[0], Some(ChunkRows::Lazy(_))));

        state.expanded = true;
        state.rebuild(Some(&data), None, false);
        assert!(state.body.rows[0].is_some());
        state.expanded = false;
        state.rebuild(Some(&data), None, false);
        assert!(state.body.rows[0].is_some());

        state.query = Query {
            keyword: Some("needle_tail_marker".into()),
            ..Query::default()
        };
        state.search(Some(&data));
        assert_eq!(state.hits, vec![0]);
        state.jump(Some(&data), 20);
        let hit_view = state.body.view(Some(&data), 20, &state.hits, state.hit);
        assert!(
            hit_view
                .rows
                .iter()
                .any(|r| r.row.text.contains("needle_tail_marker"))
        );

        state.body.set_width(80);
        let resized = state.body.view(Some(&data), 20, &state.hits, state.hit);
        assert!(!resized.rows.is_empty());

        state.body.top = (1, 0);
        state.body.focused = Some(1);
        assert!(state.body.toggle_focused(&data));
        let expanded_view =
            state.body.view(Some(&data), 10, &state.hits, state.hit);
        assert_eq!(expanded_view.rows.len(), 10);
        if let Some(ChunkRows::Lazy(lazy)) = &state.body.rows[1] {
            assert!(matches!(
                lazy.segments.last(),
                Some(LazySegment::Fixed(_))
            ));
            let unbuilt_tail = lazy
                .segments
                .iter()
                .filter(|seg| {
                    matches!(
                        seg,
                        LazySegment::FoldedMessage { built: None, .. }
                    )
                })
                .count();
            assert!(
                unbuilt_tail >= 8,
                "expected tail messages to stay unbuilt"
            );
        } else {
            panic!("expected expanded folded tool chunk to be lazy");
        }
    }

    #[test]
    fn lazy_chunk_pins_visible_tool_json_working_set_across_boundary() {
        let payload = "a".repeat(2_200_000);
        let msg = Message::new(
            "m1".into(),
            "assistant",
            0,
            vec![
                Part::text("intro".into(), 0),
                Part::tool(
                    "Read",
                    "c1",
                    serde_json::json!({"status": "completed", "output": payload}),
                    0,
                ),
                Part::tool(
                    "Read",
                    "c2",
                    serde_json::json!({"status": "completed", "output": payload}),
                    0,
                ),
            ],
        );
        let data = session(vec![msg]);
        let mut state = State {
            expanded: true,
            ..State::default()
        };
        state.rebuild(Some(&data), None, false);
        state.body.set_width(100);

        // Find the exact row where Tool 1 ends and Tool 2 begins.
        let tool1_rows = {
            state.body.ensure_chunk(&data, 0);
            let Some(ChunkRows::Lazy(lazy)) = state.body.rows[0].as_mut()
            else {
                panic!("expected lazy chunk");
            };
            // Segments: [Fixed(role), OwnedText/MessagePart("intro"), Fixed(tool1 header), ToolJson(1), Fixed(tool2 header), ToolJson(2), Fixed(blank)]
            let mut before_tool2 = 0usize;
            for seg in &mut lazy.segments[..4] {
                match seg {
                    LazySegment::Fixed(r) => before_tool2 += r.len(),
                    LazySegment::MessagePart {
                        msg_index,
                        part_index,
                        text,
                    } => {
                        let raw =
                            part_trimmed_str(&data, *msg_index, *part_index);
                        before_tool2 += text.total_rows(raw, 100);
                    }
                    LazySegment::ToolJson {
                        msg_index,
                        part_index,
                        ..
                    } => {
                        let rendered = match &data.messages[*msg_index].parts
                            [*part_index]
                        {
                            Part::Tool(tool) => {
                                serde_json::to_string_pretty(&tool.state)
                                    .unwrap()
                            }
                            _ => unreachable!(),
                        };
                        let mut lt = LazyText::new(&rendered);
                        before_tool2 += lt.total_rows(&rendered, 100);
                    }
                    _ => {}
                }
            }
            before_tool2
        };

        // Straddle the boundary between Tool 1 and Tool 2.
        state.body.top = (0, tool1_rows - 10);
        let boundary_view =
            state.body.view(Some(&data), 20, &state.hits, state.hit);
        assert_eq!(boundary_view.rows.len(), 20);
        let (ptr1, ptr2) = {
            let Some(ChunkRows::Lazy(lazy)) = state.body.rows[0].as_ref()
            else {
                panic!("expected lazy chunk");
            };
            assert!(lazy.tool_json_bytes > MAX_CACHED_TOOL_JSON_BYTES);
            assert_eq!(lazy.tool_json_lru.len(), 2);
            let p1 = match &lazy.segments[3] {
                LazySegment::ToolJson {
                    formatted: Some(s), ..
                } => s.as_ptr() as usize,
                _ => panic!("tool 1 should remain cached across boundary"),
            };
            let p2 = match &lazy.segments[5] {
                LazySegment::ToolJson {
                    formatted: Some(s), ..
                } => s.as_ptr() as usize,
                _ => panic!("tool 2 should remain cached across boundary"),
            };
            (p1, p2)
        };

        // Scrolling down and back up across the boundary reuses both allocations.
        state.body.down(Some(&data), 1);
        let _ = state.body.view(Some(&data), 20, &state.hits, state.hit);
        state.body.up(Some(&data), 1);
        let _ = state.body.view(Some(&data), 20, &state.hits, state.hit);
        {
            let Some(ChunkRows::Lazy(lazy)) = state.body.rows[0].as_ref()
            else {
                panic!("expected lazy chunk");
            };
            let p1_after = match &lazy.segments[3] {
                LazySegment::ToolJson {
                    formatted: Some(s), ..
                } => s.as_ptr() as usize,
                _ => panic!("tool 1 evicted during boundary scroll"),
            };
            let p2_after = match &lazy.segments[5] {
                LazySegment::ToolJson {
                    formatted: Some(s), ..
                } => s.as_ptr() as usize,
                _ => panic!("tool 2 evicted during boundary scroll"),
            };
            assert_eq!(p1_after, ptr1);
            assert_eq!(p2_after, ptr2);
        }

        // Scrolling strictly into Tool 2 evicts Tool 1 once it leaves the viewport.
        state.body.top = (0, tool1_rows + 5);
        let _ = state.body.view(Some(&data), 20, &state.hits, state.hit);
        let Some(ChunkRows::Lazy(lazy)) = state.body.rows[0].as_ref() else {
            panic!("expected lazy chunk");
        };
        assert_eq!(lazy.tool_json_lru.len(), 1);
        assert!(lazy.tool_json_bytes <= MAX_CACHED_TOOL_JSON_BYTES);
    }

    #[test]
    fn lazy_text_crlf_ansi_and_split_match_match_legacy_wrap() {
        for c in ('\u{4E00}'..='\u{9FFF}').chain('\u{FF01}'..='\u{FF60}') {
            assert_eq!(char_display_width(c), c.width().unwrap_or(0));
            assert!(!unsafe_body_char(c));
        }
        for b in 0u8..=255 {
            let word = u64::from_ne_bytes([b; 8]);
            let expected_safe = is_printable_ascii(b)
                || (b >= 0x80 && b != 0xC2 && b != 0xD8 && b != 0xE2);
            assert_eq!(
                all_definitely_safe_u64(word),
                expected_safe,
                "b={b:#x}"
            );
        }
        let long_crlf = format!("{}\r\n", "abcdefghij".repeat(6000));
        let long_ansi = format!("\x1b[31m{}\x1b[0m\r\n", "xy".repeat(2500));
        let ansi_combining = format!(
            "head\r\n{}\u{0301}tail\r\n",
            "\x1b".to_owned() + &"a".repeat(BLOCK_MAX_ROWS * 5)
        );
        let mut multi_crlf = String::new();
        for i in 0..600 {
            use std::fmt::Write as _;
            let _ =
                write!(multi_crlf, "\x1b[32mline-{i}\x1b[0m: alpha beta\r\n");
        }
        let wrap_cases: [&str; 8] = [
            "\r\n",
            "\r\n\r\n",
            "hello\r\nworld\r\n",
            "hello\r\r\nworld\r",
            "\x1b\r\x07\nnext\r\n",
            &long_crlf,
            &long_ansi,
            &ansi_combining,
        ];
        for width in [1, 2, 3, 5, 17, 60] {
            for case in wrap_cases {
                let expected = wrap(&render::safe_body(case), width);
                let mut lazy = LazyText::new(case);
                assert_eq!(lazy.total_rows(case, width), expected.len());
                let actual: Vec<String> = (0..expected.len())
                    .map(|i| lazy.row_text(case, width, i).unwrap())
                    .collect();
                assert_eq!(actual, expected, "width={width}");
            }
        }
        for width in [5, 17, 60] {
            let expected = wrap(&render::safe_body(&multi_crlf), width);
            let mut lazy = LazyText::new(&multi_crlf);
            assert_eq!(lazy.total_rows(&multi_crlf, width), expected.len());
            for i in [0, 1, expected.len() / 2, expected.len() - 1] {
                assert_eq!(
                    lazy.row_text(&multi_crlf, width, i).unwrap(),
                    expected[i]
                );
            }
        }

        let match_cases: [(&str, &str); 11] = [
            (&multi_crlf, "missing_needle"),
            ("line0\r\nnee\rdle\r\n", "needle"),
            ("prefix\nfoo n\re\x1be\u{200e}d\u{202e}le bar\n", "needle"),
            ("\x1b[31m中文\x1b[0m\r\n\x1b[32m测试\x1b[0m\r\n", "needle"),
            ("头\n中\x1b文\u{200e}测试\n尾", "中文测试"),
            ("row0\nİ\x1btem\n", "item"),
            ("row0\nı\x1btem\n", "item"),
            ("row0\n\u{212a}\x1belvin\n", "kelvin"),
            ("row0\nſ\x1btart\n", "start"),
            ("xxnee\rdle\nok nee\rdle", "needle"),
            ("a\x1bb\r\nc\x1bd", "x"),
        ];
        for width in [4, 6, 17, 60] {
            for (raw, query) in match_cases {
                let finder = TextQuery::new(query, Mode::Terms);
                let expected = wrap(&render::safe_body(raw), width)
                    .iter()
                    .position(|line| finder.first_literal_span(line).is_some());
                let mut lazy = LazyText::new(raw);
                let actual = lazy.find_first_match(raw, width, &finder);
                assert_eq!(actual, expected, "query={query:?} width={width}");
            }
        }
    }

    #[test]
    fn tool_target_extracts_large_json_keys_without_full_parse() {
        let padding = "x".repeat(JSON_STRING_FAST_THRESHOLD + 4096);
        let cmd_json = format!(
            "{{\"command\": \"cargo test --locked\", \"content\": \"{padding}\"}}"
        );
        let cmd_tool = ToolPart {
            subagent_type: None,
            tool: "Bash".into(),
            call_id: "c1".into(),
            title: String::new(),
            state: serde_json::json!({ "arguments": cmd_json })
                .as_object()
                .unwrap()
                .clone(),
            time_created: 0,
            nickname: None,
            subagent_id: None,
        };
        assert_eq!(tool_target(&cmd_tool), "cargo test --locked");

        let path_after_blob = format!(
            "{{\"content\": \"{padding}\", \"file_path\": \"src/main.rs\"}}"
        );
        let path_tool = ToolPart {
            subagent_type: None,
            tool: "Write".into(),
            call_id: "c2".into(),
            title: String::new(),
            state: serde_json::json!({ "input": path_after_blob })
                .as_object()
                .unwrap()
                .clone(),
            time_created: 0,
            nickname: None,
            subagent_id: None,
        };
        assert_eq!(tool_target(&path_tool), "src/main.rs");

        let patch_json = format!(
            "{{\"patch\": \"*** Begin Patch\\n*** Update File: src/lib.rs\\n{padding}\"}}"
        );
        assert_eq!(
            extract_target_from_large_json(&patch_json).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            extract_target_from_large_json(&format!(
                "{{\"command\": \"broken\" {padding}"
            )),
            None
        );
    }

    #[test]
    #[ignore = "Manual release benchmark; run scripts/benchmark_reader_redraw.py"]
    fn benchmark_reader_redraw() {
        use std::hash::{DefaultHasher, Hash, Hasher};
        use std::time::Instant;

        for (name, chars, row_count) in [
            ("small", 128, 1),
            ("many-sessions", 128, 1000),
            ("large-message", 8 * 1024 * 1024, 1),
        ] {
            let data = session(vec![text(
                "assistant",
                &format!("{}\nneedle", "x".repeat(chars)),
            )]);
            let entries = (0..row_count)
                .map(|i| {
                    Arc::new(Entry {
                        title: format!("Reader benchmark session {i}"),
                        provider: "Codex".into(),
                        model: String::new(),
                        day: "10-02".into(),
                        time: "12:00".into(),
                        count: "1".into(),
                        place: "benchmark".into(),
                        snippet: String::new(),
                        meta: "Codex · benchmark".into(),
                        uri: format!("codex://benchmark-{i}"),
                    })
                })
                .collect::<Vec<_>>();
            let slots = slots(&entries);
            let provider_width = max_provider_width(&entries);
            let mut state = State {
                body_focus: true,
                query: Query {
                    keyword: Some("needle".into()),
                    ..Query::default()
                },
                ..State::default()
            };
            state.search(Some(&data));
            assert_eq!(state.hits, vec![0]);
            state.rebuild(Some(&data), None, false);
            let area = Rect::new(0, 0, 100, 24);
            let geometry = Geometry::new(area, true);
            let content = split_body(geometry.body.unwrap()).1;
            state.body.set_width(
                usize::from(content.width) - gutter_width(state.body.total) - 2,
            );
            state.jump(Some(&data), usize::from(content.height));
            let query = Query::default();
            let mut terminal =
                Terminal::new(TestBackend::new(100, 24)).unwrap();
            let mut redraw = |terminal: &mut Terminal<TestBackend>| {
                let view = state.body.view(
                    Some(&data),
                    usize::from(content.height),
                    &state.hits,
                    state.hit,
                );
                let screen = Screen {
                    entries: &entries,
                    slots: &slots,
                    provider_width,
                    list_offset: 0,
                    query: &query,
                    finder: None,
                    window: WindowScope::Days(7),
                    scope: "",
                    state: &state,
                    status: "benchmark",
                    partial: false,
                    view: &view,
                    zh: false,
                };
                terminal
                    .draw(|frame| draw(frame, &geometry, &screen))
                    .unwrap();
            };
            for _ in 0..5 {
                redraw(&mut terminal);
            }
            let iterations = 200;
            let start = Instant::now();
            for _ in 0..iterations {
                redraw(&mut terminal);
            }
            let elapsed = start.elapsed().as_secs_f64();
            let screen = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect::<String>();
            assert!(screen.contains("needle"));
            let mut digest = DefaultHasher::new();
            format!("{:?}", terminal.backend().buffer()).hash(&mut digest);
            println!(
                "REDRAW_BENCH {}",
                serde_json::json!({
                    "name": name, "chars": chars, "rows": row_count,
                    "iterations": iterations, "elapsed_seconds": elapsed,
                    "screen_hash": format!("{:016x}", digest.finish())
                })
            );
        }
    }

    #[test]
    fn dim_tool_visualization_formats_collapsed_and_expanded_views() {
        let mut msg = Message::new(
            "a1".into(),
            "assistant",
            1_000,
            vec![
                Part::tool(
                    "exec",
                    "c1",
                    serde_json::json!({
                        "status": "completed",
                        "input": { "command": "git status", "title": "Git status" },
                        "output": "clean",
                        "metadata": { "exitCode": 0, "wallTimeMs": 42 }
                    }),
                    1_000,
                ),
                Part::tool(
                    "edit",
                    "c2",
                    serde_json::json!({
                        "status": "completed",
                        "input": { "path": "/repo/src/main.rs" },
                        "metadata": {
                            "fileChange": { "hunks": "@@ -1 +1 @@\n-old\n+new" }
                        }
                    }),
                    1_000,
                ),
                Part::tool(
                    "todo_write",
                    "c3",
                    serde_json::json!({
                        "status": "completed",
                        "input": {
                            "todos": [
                                { "content": "Ship Dim", "status": "completed" }
                            ]
                        }
                    }),
                    1_000,
                ),
            ],
        );
        msg.agent = Some("dim".into());
        let session = Session {
            directory: "/repo".into(),
            ..Session::new(
                "s1".into(),
                "Dim demo".into(),
                std::path::PathBuf::from("/tmp/dimcode.sqlite"),
                "2026-01-15T12:00:00Z".parse().unwrap(),
                "2026-01-15T12:00:00Z".parse().unwrap(),
            )
        };
        let data = session.payload(vec![msg], Stats::default());

        let collapsed = chunk_rows(
            "dim",
            &data,
            Chunk {
                first: 0,
                last: 0,
                folded: true,
                detailed: false,
            },
            100,
            false,
        );
        let collapsed_text: Vec<&str> =
            collapsed.iter().map(|r| r.text.as_str()).collect();
        assert!(
            collapsed_text
                .iter()
                .any(|t| t.contains("exec Git status [exit 0 · 42 ms]")),
            "{collapsed_text:?}"
        );
        assert!(
            collapsed_text
                .iter()
                .any(|t| t.contains("edit src/main.rs")),
            "{collapsed_text:?}"
        );
        assert!(
            collapsed_text
                .iter()
                .any(|t| t.contains("todo_write 1 completed")),
            "{collapsed_text:?}"
        );

        let expanded = chunk_rows(
            "dim",
            &data,
            Chunk {
                first: 0,
                last: 0,
                folded: true,
                detailed: true,
            },
            100,
            false,
        );
        let joined = expanded
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("$ git status"), "{joined}");
        assert!(
            joined.contains("-old") && joined.contains("+new"),
            "{joined}"
        );
        assert!(joined.contains("✓ Ship Dim"), "{joined}");
    }
}
