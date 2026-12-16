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
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MAX_COLLAPSED_TOOLS: usize = 6;
// Long enough to swallow key repeat while scrolling the list, short enough
// that a single keypress still feels immediate.
const SETTLE: Duration = Duration::from_millis(120);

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
    rows: Vec<Option<Vec<Row>>>,
    notice: String,
    provider: String,
    width: usize,
    top: (usize, usize),
    active: Option<(usize, usize)>,
    focused: Option<usize>,
    total: usize,
    built: bool,
    zh: bool,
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
    entries: Vec<Entry>,
    slots: Vec<Slot>,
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
        entries: Vec<Entry>,
        query: &Query,
        window: WindowScope,
        scope: String,
        zh: bool,
    ) -> crate::Result<Self> {
        let restore = tui::Restore;
        Ok(Self {
            terminal: tui::init()?,
            _restore: restore,
            slots: slots(&entries),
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

    pub fn set_results(&mut self, entries: Vec<Entry>, query: &Query) {
        self.set_results_preserving(entries, query, None);
    }

    pub fn set_results_preserving(
        &mut self,
        entries: Vec<Entry>,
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
        let previous_hit = self.state.hit;
        self.state.search(data);
        self.state.hit =
            previous_hit.min(self.state.hits.len().saturating_sub(1));
        let fresh = !self.state.body.built;
        self.reload(data, error, fresh && !self.state.hits.is_empty())?;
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
                self.reload(data, error, true)?;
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

fn slots(entries: &[Entry]) -> Vec<Slot> {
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
        let anchor = body
            .chunks
            .get(body.top.0)
            .map(|chunk| (chunk.first, body.top.1));
        let focused_message = body
            .focused
            .and_then(|i| body.chunks.get(i))
            .map(|c| c.first);
        body.chunks.clear();
        body.notice.clear();
        body.active = None;
        body.built = true;
        body.zh = zh;
        body.total = data.map_or(0, |data| data.messages.len());
        if let Some(error) = error {
            error.clone_into(&mut body.notice);
        } else if let Some(data) = data {
            for index in range.unwrap_or(0..data.messages.len()) {
                let detailed =
                    self.expanded || self.hits.binary_search(&index).is_ok();
                let folded = !detailed
                    && message_texts(&data.messages[index]).is_empty();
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
        body.rows = vec![None; body.chunks.len()];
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

impl Body {
    fn set_width(&mut self, width: usize) {
        if width != self.width {
            self.width = width;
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

    fn rows_of(&mut self, data: &SessionData, chunk: usize) -> &[Row] {
        let (span, width, zh) = (self.chunks[chunk], self.width, self.zh);
        let provider = self.provider.as_str();
        self.rows[chunk]
            .get_or_insert_with(|| chunk_rows(provider, data, span, width, zh))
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
                .rows_of(data, chunk)
                .get(row)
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
            .any(|m| m.parts.iter().any(|p| matches!(p, Part::Tool(_))));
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
            if row + 1 < self.rows_of(data, chunk).len() {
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
                row = self.rows_of(data, chunk).len().saturating_sub(1);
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
        let row = self.rows_of(found, last).len().saturating_sub(1);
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
            .and_then(|finder| {
                self.rows_of(data, chunk).iter().position(|row| {
                    row.kind == Kind::Text
                        && finder.first_literal_span(&row.text).is_some()
                })
            })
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
        if let Some(rows) =
            (chunk < self.chunks.len()).then(|| self.rows_of(data, chunk).len())
        {
            row = row.min(rows.saturating_sub(1));
            self.top = (chunk, row);
        }
        view.first = self.chunks.get(chunk).map_or(0, |chunk| chunk.first);
        let focused = self.focused_chunk_index(data);
        let active = self.active;
        let target = hits.get(hit).copied();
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
            for (index, item) in
                self.rows_of(data, chunk).iter().enumerate().skip(row)
            {
                if view.rows.len() == height {
                    break;
                }
                view.rows.push(ViewRow {
                    marker: if index == 0 { marker } else { "" },
                    row: item.clone(),
                    active: active == Some((chunk, index)),
                    focused: focused == Some(chunk) && item.kind != Kind::Blank,
                });
            }
            view.last = span.last;
            chunk += 1;
            row = 0;
        }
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

fn chunk_rows(
    provider: &str,
    data: &SessionData,
    chunk: Chunk,
    width: usize,
    zh: bool,
) -> Vec<Row> {
    let gutter = format!("#{}", chunk.first + 1);
    let messages = &data.messages[chunk.first..=chunk.last];
    let mut rows = Vec::new();
    if chunk.folded && !chunk.detailed {
        let tool_rows =
            collapsed_tool_rows(provider, &gutter, messages, width, zh);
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
            append_detailed_tools(provider, &mut rows, message, width);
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
            append_detailed_tools(provider, &mut rows, message, width);
        } else {
            rows.extend(collapsed_tool_rows(provider, "", messages, width, zh));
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
    for line in text.lines() {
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

fn extract_target_from_map(
    map: &serde_json::Map<String, Value>,
) -> Option<String> {
    const KEYS: &[&str] = &[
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
    for key in KEYS {
        if let Some(Value::String(text)) = map.get(*key) {
            let clean = render::safe_line(text);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    for key in ["patch", "raw", "diff"] {
        if let Some(Value::String(text)) = map.get(key)
            && let Some(path) = first_patch_path(text)
        {
            return Some(path);
        }
    }
    None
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
                if trimmed.starts_with('{')
                    && let Ok(Value::Object(map)) =
                        serde_json::from_str::<Value>(trimmed)
                    && let Some(target) = extract_target_from_map(&map)
                {
                    return target;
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
    tool: &ToolPart,
    width: usize,
) -> (Kind, String) {
    let status = tool_status(provider, tool);
    let name = render::safe_line(&tool.tool);
    let target = tool_target(tool);
    let raw = if target.is_empty() {
        format!("{} {name}", status.icon())
    } else {
        format!("{} {name} {target}", status.icon())
    };
    let text = if width > 0 { fit(&raw, width) } else { raw };
    (status.kind(), text)
}

fn collapsed_tool_rows(
    provider: &str,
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
        let (kind, text) = format_tool_summary(provider, tool, width);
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
    rows: &mut Vec<Row>,
    message: &Message,
    width: usize,
) {
    for part in &message.parts {
        if let Part::Tool(tool) = part {
            let status = tool_status(provider, tool);
            let name = render::safe_line(&tool.tool);
            let target = tool_target(tool);
            let header = if target.is_empty() {
                format!("▾ {} {name}", status.icon())
            } else {
                format!("▾ {} {name} {target}", status.icon())
            };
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
            let state =
                serde_json::to_string_pretty(&tool.state).unwrap_or_default();
            rows.extend(
                wrap(&render::safe_body(&state), width)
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
    entries: &'a [Entry],
    slots: &'a [Slot],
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
    let provider = screen
        .entries
        .iter()
        .map(|entry| entry.provider.width())
        .max()
        .unwrap_or(0)
        .min(16);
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
        let entries = vec![Entry {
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
        }];
        let slots = slots(&entries);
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
                .map(|i| Entry {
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
                .collect::<Vec<_>>();
            let slots = slots(&entries);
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
}
