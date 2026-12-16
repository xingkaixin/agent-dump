use super::{
    theme::{UI, badge, bold, dim},
    tui,
};
use agent_dump_core::output::{i18n::t, render};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use std::cmp::Ordering;
use unicode_width::UnicodeWidthChar;

const PROVIDERS: [&str; 2] = ["OpenAI", "Anthropic"];
const KEY: usize = 2;

struct Form {
    labels: [String; 4],
    values: [Vec<char>; 4],
    provider: usize,
    step: usize,
    cursor: usize,
    cancel: bool,
    zh: bool,
}

const fn too_small(area: Rect) -> bool {
    area.width < 24 || area.height < 9
}

impl Form {
    fn draw_label(
        &self,
        frame: &mut Frame<'_>,
        field: Rect,
        n: usize,
        label: &str,
        width: u16,
    ) -> Rect {
        let (marker, style) = match n.cmp(&self.step) {
            Ordering::Equal => {
                frame
                    .buffer_mut()
                    .set_style(field, Style::new().bg(UI.selection));
                ("› ", bold().fg(UI.accent))
            }
            Ordering::Less => ("✓ ", Style::new()),
            Ordering::Greater => ("  ", dim()),
        };
        frame.render_widget(
            Line::styled(format!("{marker}{label}"), style),
            Rect { width, ..field },
        );
        Rect::new(field.x + width, field.y, field.width - width, 1)
    }

    fn draw_value(&self, frame: &mut Frame<'_>, input: Rect, i: usize) {
        let text = &self.values[i];
        let current = self.step == i + 1;
        let visible = |ch: char| if i == KEY { '*' } else { ch };
        let mut start = 0;
        if current {
            start = self.cursor;
            let mut offset = 0;
            while start > 0 {
                let width = visible(text[start - 1]).width().unwrap_or(0);
                if offset + width >= usize::from(input.width) {
                    break;
                }
                start -= 1;
                offset += width;
            }
            frame.set_cursor_position((
                input.x + u16::try_from(offset).unwrap(),
                input.y,
            ));
        }
        let value = text[start..]
            .iter()
            .copied()
            .map(visible)
            .collect::<String>();
        frame.render_widget(
            Line::styled(
                value,
                if i + 1 > self.step {
                    dim()
                } else {
                    Style::new()
                },
            ),
            input,
        );
    }

    fn draw(&self, frame: &mut Frame<'_>) {
        let area = frame.area();
        frame.buffer_mut().set_style(area, UI.base);
        if too_small(area) {
            frame.render_widget(
                Line::raw(if self.zh {
                    "请放大终端，Esc 取消"
                } else {
                    "Resize or Esc to cancel"
                }),
                area,
            );
            return;
        }
        let roomy = area.height >= 18;
        let x = if area.width >= 60 { 3 } else { 1 };
        let row = |y| Rect::new(x, y, area.width - 2 * x, 1);
        let top = u16::from(roomy);
        let first = if roomy { 5 } else { 2 };
        let gap = if roomy { 2 } else { 1 };
        let bottom = area.height - 1;
        let confirm = self.step == 5;
        frame.buffer_mut().set_style(
            Rect::new(0, 0, area.width, top * 2 + 1),
            Style::new().bg(UI.side),
        );
        frame.render_widget(
            Line::from(vec![
                Span::styled(">_ ", bold().fg(UI.accent)),
                Span::styled("agent-dump", bold()),
                Span::styled(
                    if self.zh {
                        "  配置编辑"
                    } else {
                        "  Config"
                    },
                    dim(),
                ),
            ]),
            row(top),
        );
        let title = match self.step {
            0 => t("CONFIG_SELECT_PROVIDER", self.zh, &[]),
            5 => t("CONFIG_CONFIRM_WRITE", self.zh, &[]),
            n => self.labels[n - 1].clone(),
        };
        frame.render_widget(
            Line::styled(format!("{} / 6   {title}", self.step + 1), bold()),
            row(first - gap),
        );
        let label_width = if area.width < 50 {
            2
        } else if self.zh {
            18
        } else {
            25
        };
        let choice = |label: &str, selected: bool| {
            if selected {
                badge(label, UI.accent)
            } else {
                Span::styled(format!(" {label} "), dim())
            }
        };
        let provider_field = self.draw_label(
            frame,
            row(first),
            0,
            if self.zh { "服务商" } else { "Provider" },
            label_width,
        );
        let mut provider = vec![];
        if self.step == 0 {
            provider.extend(
                PROVIDERS
                    .iter()
                    .enumerate()
                    .map(|(i, p)| choice(p, i == self.provider)),
            );
        } else {
            provider.push(Span::raw(PROVIDERS[self.provider]));
        }
        frame.render_widget(Line::from(provider), provider_field);
        for (i, label) in self.labels.iter().enumerate() {
            let n = i + 1;
            let field = row(first + gap * u16::try_from(n).unwrap());
            let input = self.draw_label(frame, field, n, label, label_width);
            self.draw_value(frame, input, i);
        }
        if confirm {
            let yes = if self.zh { "y 写入" } else { "y Yes" };
            let no = if self.zh { "n 取消" } else { "n No" };
            frame.render_widget(
                Line::from(vec![
                    choice(yes, !self.cancel),
                    Span::raw("  "),
                    choice(no, self.cancel),
                ]),
                row(first + 5 * gap),
            );
        }
        frame.buffer_mut().set_style(
            Rect::new(0, bottom, area.width, 1),
            Style::new().bg(UI.bar),
        );
        let hint = if self.zh {
            "  Enter 确认   Esc 取消"
        } else {
            "  Enter confirm   Esc cancel"
        };
        let mut footer =
            vec![badge(if self.zh { "配置" } else { "Config" }, UI.accent)];
        if (self.step == 0 || confirm) && area.width >= 50 {
            footer.push(Span::styled(
                if self.zh {
                    "  ←→ 选择"
                } else {
                    "  ←→ select"
                },
                dim(),
            ));
        }
        footer.push(Span::raw(hint));
        frame.render_widget(Line::from(footer), row(bottom));
    }
}

pub fn edit(
    default_provider: &str,
    defaults: [&str; 4],
    zh: bool,
) -> crate::Result<Option<(&'static str, [String; 4])>> {
    let _restore = tui::Restore;
    let mut terminal = tui::init()?;
    let mut form = Form {
        labels: [
            "CONFIG_INPUT_BASE_URL",
            "CONFIG_INPUT_MODEL",
            "CONFIG_INPUT_API_KEY",
            "CONFIG_INPUT_EXPORT_OUTPUT",
        ]
        .map(|key| t(key, zh, &[])),
        values: std::array::from_fn(|i| {
            if i == KEY {
                defaults[i].chars().collect()
            } else {
                render::safe_line(defaults[i]).chars().collect()
            }
        }),
        provider: usize::from(default_provider == "anthropic"),
        step: 0,
        cursor: 0,
        cancel: false,
        zh,
    };
    loop {
        let small = too_small(terminal.draw(|frame| form.draw(frame))?.area);
        let event = event::read()?;
        let key = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            Event::Paste(value) if !small && (1..=4).contains(&form.step) => {
                let added = render::safe_line(&value);
                form.values[form.step - 1]
                    .splice(form.cursor..form.cursor, added.chars());
                form.cursor += added.chars().count();
                continue;
            }
            _ => continue,
        };
        if key.code == KeyCode::Esc
            || key.code == KeyCode::Char('c')
                && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(None);
        }
        if small {
            continue;
        }
        if form.step == 0 || form.step == 5 {
            let confirm = form.step == 5;
            match key.code {
                KeyCode::Char('q' | 'Q') => return Ok(None),
                KeyCode::Char('y' | 'Y') if confirm => form.cancel = false,
                KeyCode::Char('n' | 'N') if confirm => return Ok(None),
                KeyCode::Enter => {}
                code => {
                    let second = match code {
                        KeyCode::Up
                        | KeyCode::Down
                        | KeyCode::Char('k' | 'j') => {
                            if confirm {
                                !form.cancel
                            } else {
                                form.provider == 0
                            }
                        }
                        KeyCode::Left | KeyCode::Home | KeyCode::PageUp => {
                            false
                        }
                        KeyCode::Right | KeyCode::End | KeyCode::PageDown => {
                            true
                        }
                        _ => continue,
                    };
                    if confirm {
                        form.cancel = second;
                    } else {
                        form.provider = usize::from(second);
                    }
                    continue;
                }
            }
            if confirm {
                if form.cancel {
                    return Ok(None);
                }
                let provider = if form.provider == 0 {
                    "openai"
                } else {
                    "anthropic"
                };
                let values = std::array::from_fn(|i| {
                    let value = form.values[i].iter().collect::<String>();
                    if i != KEY && value == render::safe_line(defaults[i]) {
                        defaults[i].to_owned()
                    } else {
                        value
                    }
                });
                return Ok(Some((provider, values)));
            }
        } else if key.code != KeyCode::Enter {
            let text = &mut form.values[form.step - 1];
            let mut cursor = form.cursor;
            match key.code {
                KeyCode::Left => cursor = cursor.saturating_sub(1),
                KeyCode::Right => cursor = (cursor + 1).min(text.len()),
                KeyCode::Home => cursor = 0,
                KeyCode::End => cursor = text.len(),
                KeyCode::Backspace if cursor > 0 => {
                    cursor -= 1;
                    text.remove(cursor);
                }
                KeyCode::Delete if cursor < text.len() => {
                    text.remove(cursor);
                }
                KeyCode::Char('u')
                    if key.modifiers.contains(KeyModifiers::CONTROL) =>
                {
                    text.drain(..cursor);
                    cursor = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT,
                    ) && !c.is_control() =>
                {
                    text.insert(cursor, c);
                    cursor += 1;
                }
                _ => {}
            }
            form.cursor = cursor;
            continue;
        }
        form.step += 1;
        form.cursor = form.values.get(form.step - 1).map_or(0, Vec::len);
    }
}
