use agent_dump_core::output::render;
use crossterm::{
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode,
        KeyEventKind, KeyModifiers,
    },
    execute,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Text},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
};
use std::io::{self, IsTerminal};

pub fn available() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

pub(super) struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
}

pub(super) fn init() -> crate::Result<ratatui::DefaultTerminal> {
    let terminal = ratatui::try_init()?;
    super::theme::detect();
    // Register SIGWINCH before the first frame can prompt an immediate resize.
    event::poll(std::time::Duration::ZERO)?;
    execute!(io::stdout(), EnableBracketedPaste)?;
    Ok(terminal)
}

pub struct Row {
    pub title: String,
    pub detail: String,
    pub group: String,
}

const fn help(zh: bool, multiple: bool) -> &'static str {
    match (zh, multiple) {
        (true, true) => {
            "↑↓ 移动 · 空格选择 · a 全选 · i 反选 · Enter 确认 · q/Esc 取消"
        }
        (false, true) => {
            "↑↓ move · Space select · a all · i invert · Enter confirm · q/Esc cancel"
        }
        (true, false) => "↑↓ 移动 · Enter 确认 · q/Esc 取消",
        (false, false) => "↑↓ move · Enter confirm · q/Esc cancel",
    }
}

pub fn select(
    title: &str,
    rows: &[Row],
    multiple: bool,
    initial: usize,
    zh: bool,
) -> crate::Result<Option<Vec<usize>>> {
    if rows.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let _restore = Restore;
    let mut terminal = init()?;
    let mut cursor = initial.min(rows.len() - 1);
    let mut selected = vec![false; rows.len()];
    let mut state = ListState::default().with_selected(Some(cursor));
    loop {
        terminal.draw(|frame| {
            draw_selection(
                frame, title, rows, multiple, &selected, &mut state, zh,
            );
        })?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.code == KeyCode::Esc
            || matches!(key.code, KeyCode::Char('q' | 'Q'))
            || (key.code == KeyCode::Char('c')
                && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            return Ok(None);
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                cursor = cursor.checked_sub(1).unwrap_or(rows.len() - 1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                cursor = (cursor + 1) % rows.len();
            }
            KeyCode::Home => cursor = 0,
            KeyCode::End => cursor = rows.len() - 1,
            KeyCode::PageUp => {
                cursor = cursor.saturating_sub(
                    terminal.size()?.height.saturating_sub(4).max(1) as usize,
                );
            }
            KeyCode::PageDown => {
                cursor = (cursor
                    + terminal.size()?.height.saturating_sub(4).max(1)
                        as usize)
                    .min(rows.len() - 1);
            }
            KeyCode::Char(' ') if multiple => {
                selected[cursor] = !selected[cursor];
            }
            KeyCode::Char('a') if multiple => {
                let select = !selected.iter().all(|v| *v);
                selected.fill(select);
            }
            KeyCode::Char('i') if multiple => {
                for v in &mut selected {
                    *v = !*v;
                }
            }
            KeyCode::Enter => {
                return Ok(Some(if multiple {
                    selected
                        .iter()
                        .enumerate()
                        .filter_map(|(i, s)| s.then_some(i))
                        .collect()
                } else {
                    vec![cursor]
                }));
            }
            _ => {}
        }
        state.select(Some(cursor));
    }
}

fn draw_selection(
    frame: &mut Frame<'_>,
    title: &str,
    rows: &[Row],
    multiple: bool,
    selected: &[bool],
    state: &mut ListState,
    zh: bool,
) {
    let compact = frame.area().height < 10;
    let header_height = if compact { 1 } else { 2 };
    let areas = Layout::vertical([
        Constraint::Length(header_height),
        Constraint::Min(1),
        Constraint::Length(header_height),
    ])
    .split(frame.area());
    frame.render_widget(
        Paragraph::new(title)
            .style(Style::default().add_modifier(Modifier::BOLD)),
        areas[0],
    );
    let items = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let prefix = if !multiple {
                ""
            } else if selected[index] {
                "[x] "
            } else {
                "[ ] "
            };
            let mut lines = Vec::new();
            if !compact && !row.group.is_empty() {
                lines.push(Line::styled(
                    row.group.clone(),
                    Style::default().fg(Color::Cyan),
                ));
            }
            lines.push(Line::raw(format!("{prefix}{}", row.title)));
            if !compact && !row.detail.is_empty() {
                lines.push(Line::styled(
                    format!("    {}", row.detail),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            ListItem::new(Text::from(lines))
        })
        .collect::<Vec<_>>();
    frame.render_stateful_widget(
        List::new(items)
            .highlight_symbol("› ")
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
        areas[1],
        state,
    );
    frame.render_widget(
        Paragraph::new(help(zh, multiple)).block(if compact {
            Block::default()
        } else {
            Block::default().borders(Borders::TOP)
        }),
        areas[2],
    );
}

pub fn secret_line(prompt: &str) -> crate::Result<Option<String>> {
    use std::io::Write;
    struct RestoreInput;
    impl Drop for RestoreInput {
        fn drop(&mut self) {
            let _ = crossterm::terminal::disable_raw_mode();
            let _ = execute!(io::stderr(), DisableBracketedPaste);
        }
    }
    let mut output = io::stderr();
    let guard = RestoreInput;
    crossterm::terminal::enable_raw_mode()?;
    execute!(output, EnableBracketedPaste)?;
    write!(output, "{prompt}")?;
    output.flush()?;
    let mut text = String::new();
    let result = loop {
        match event::read()? {
            Event::Paste(value) => text.push_str(&render::safe_line(&value)),
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                match key.code {
                    KeyCode::Enter => break Some(text),
                    KeyCode::Esc => break None,
                    KeyCode::Char('c')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        break None;
                    }
                    KeyCode::Char('u')
                        if key.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        text.clear();
                    }
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.intersects(
                            KeyModifiers::CONTROL | KeyModifiers::ALT,
                        ) && !c.is_control() =>
                    {
                        text.push(c);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    };
    drop(guard);
    writeln!(output)?;
    Ok(result)
}
