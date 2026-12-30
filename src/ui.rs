mod switcher;

use crate::{
    App, Dialog, Row,
    session::{Kind, Message, Model, Preview},
    tmux::WindowState,
};
use chrono::{DateTime, Local};
use pulldown_cmark::{Alignment, Event, Options, Parser, Tag, TagEnd};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const INK: Color = Color::Rgb(55, 37, 16);
pub(crate) const AMBER: Color = Color::Rgb(236, 199, 131);
pub(crate) const AMBER_SOFT: Color = Color::Rgb(244, 214, 156);
const MINT: Color = Color::Rgb(150, 200, 185);
const MINT_INK: Color = Color::Rgb(20, 43, 38);
pub(crate) const MINT_TEXT: Color = Color::Rgb(168, 216, 201);
const MINT_TRACK: Color = Color::Rgb(54, 79, 72);
const PREVIEW_BORDER: Color = Color::Rgb(86, 97, 109);
pub(crate) const SELECTED_BG: Color = Color::Rgb(48, 41, 33);
pub(crate) const SELECTED_TEXT: Color = Color::Rgb(241, 211, 152);
pub(crate) const SELECTED_DETAIL: Color = Color::Rgb(205, 187, 159);
pub(crate) const POPUP_ACCENT: Color = Color::Rgb(184, 206, 228);
const POPUP_SELECTED: Color = Color::Rgb(45, 59, 75);
const POPUP_SELECTED_UNFOCUSED: Color = Color::Rgb(40, 52, 66);
pub(crate) const RULE: Color = Color::Rgb(92, 103, 115);
pub(crate) const MUTED: Color = Color::Rgb(167, 178, 191);
pub(crate) const MIN_LIST_WIDTH: u16 = 22;
pub(crate) const LIST_WIDTH_DIVISOR: u16 = 4;

fn manager_list_width(width: u16) -> u16 {
    width / 5 * 2 + width % 5 * 2 / 5
}
const PROJECTS: [Color; 4] = [
    Color::Rgb(127, 174, 162),
    Color::Rgb(162, 150, 188),
    Color::Rgb(143, 167, 190),
    Color::Rgb(191, 159, 126),
];

pub fn fits(width: u16, height: u16, switcher: bool) -> bool {
    width >= if switcher { 24 } else { 50 } && height >= 9
}

pub(crate) fn color(enabled: bool, color: Color) -> Style {
    if enabled {
        Style::default().fg(color)
    } else {
        Style::default()
    }
}

fn chip(enabled: bool, fg: Color, bg: Color) -> Style {
    let style = Style::default().add_modifier(Modifier::BOLD);
    if enabled {
        style.fg(fg).bg(bg)
    } else {
        style.add_modifier(Modifier::REVERSED)
    }
}

fn window_state(colors: bool, state: WindowState, spinner: char) -> Span<'static> {
    match state {
        WindowState::Idle => Span::raw("  "),
        WindowState::Working => Span::styled(format!("{spinner} "), color(colors, AMBER_SOFT)),
        WindowState::Complete => Span::styled("✓ ", color(colors, MINT_TEXT)),
    }
}

fn project_style(colors: bool, project: &std::path::Path) -> Style {
    let mut hasher = DefaultHasher::new();
    project.hash(&mut hasher);
    color(colors, PROJECTS[hasher.finish() as usize % PROJECTS.len()])
}

pub(crate) fn text(frame: &mut Frame, x: u16, y: u16, width: u16, text: impl Into<Line<'static>>) {
    if width != 0 {
        frame.render_widget(Paragraph::new(text.into()), Rect::new(x, y, width, 1));
    }
}

pub(crate) fn popup_selection(frame: &mut Frame, area: Rect, colors: bool, focused: bool) {
    if colors {
        frame.buffer_mut().set_style(
            area,
            Style::default().bg(if focused {
                POPUP_SELECTED
            } else {
                POPUP_SELECTED_UNFOCUSED
            }),
        );
    }
}

pub(crate) fn popup_marker(selected: bool, colors: bool) -> Span<'static> {
    if selected {
        Span::styled(
            "> ",
            color(colors, POPUP_ACCENT).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::raw("  ")
    }
}

pub(crate) fn draw_left_drawer(frame: &mut Frame, colors: bool) -> Rect {
    let area = frame.area();
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(color(colors, RULE));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

pub(crate) fn scroll_top(top: usize, selected: usize, visible: usize) -> usize {
    top.min(selected)
        .max((selected + 1).saturating_sub(visible.max(1)))
}

pub(crate) struct SessionRow<'a> {
    pub title: &'a str,
    pub cwd: &'a Path,
    pub selected: bool,
    pub marked: bool,
    pub state: Option<WindowState>,
    pub spinner: char,
}

impl SessionRow<'_> {
    pub fn title(&self, frame: &mut Frame, area: Rect, colors: bool) {
        if self.selected && colors {
            frame
                .buffer_mut()
                .set_style(area, Style::default().bg(SELECTED_BG));
        }
        let style = if self.selected {
            color(colors, SELECTED_TEXT).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let mut spans = vec![Span::styled(if self.selected { ">" } else { " " }, style)];
        if self.marked {
            spans.push(Span::styled("* ", style));
        } else {
            spans.push(Span::raw(" "));
        }
        if let Some(state) = self.state {
            spans.push(window_state(colors, state, self.spinner));
        }
        let prefix: usize = spans.iter().map(Span::width).sum();
        spans.push(Span::styled(
            truncate(self.title, usize::from(area.width).saturating_sub(prefix)),
            style,
        ));
        text(frame, area.x, area.y, area.width, Line::from(spans));
    }

    pub fn detail(&self, frame: &mut Frame, area: Rect, colors: bool, stamp: &str) {
        if self.selected && colors {
            frame
                .buffer_mut()
                .set_style(area, Style::default().bg(SELECTED_BG));
        }
        let style = color(
            colors,
            if self.selected {
                SELECTED_DETAIL
            } else {
                MUTED
            },
        );
        let stamp_width = (stamp.width() as u16).min(area.width);
        let left = area.width.saturating_sub(stamp_width + 4);
        if left >= 2 {
            text(
                frame,
                area.x + 3,
                area.y,
                left,
                Line::from(vec![
                    Span::styled("• ", project_style(colors, self.cwd)),
                    Span::styled(
                        truncate(&project_name(self.cwd), usize::from(left - 2)),
                        style,
                    ),
                ]),
            );
        }
        text(
            frame,
            area.right() - stamp_width,
            area.y,
            stamp_width,
            Line::styled(stamp.to_owned(), style),
        );
    }
}

fn project_name(cwd: &Path) -> String {
    if cwd.as_os_str().is_empty() {
        return "Unknown project".into();
    }
    crate::session::single_line(&cwd.file_name().unwrap_or(cwd.as_os_str()).to_string_lossy())
}

pub fn draw(frame: &mut Frame, app: &mut App, windows: &HashMap<Model, u64>) {
    let Rect { width, height, .. } = frame.area();
    if !fits(width, height, app.switcher.is_some()) {
        text(frame, 0, 0, width, "Terminal too small.");
        return;
    }
    if app.switcher.is_some() {
        switcher::draw(frame, app);
        return;
    }
    let divider = manager_list_width(width);
    let right = divider + 3;
    let right_width = width.saturating_sub(right + 2);
    let footer_top = height - 3;
    let available = usize::from(footer_top - 2);
    let rule = color(app.colors, RULE);
    let quiet = color(app.colors, MUTED);
    let label = Style::default().add_modifier(Modifier::BOLD);
    let title = if app.marked.is_empty() {
        "Pi sessions".to_owned()
    } else {
        format!("Pi sessions [{}]", app.marked.len())
    };
    text(frame, 2, 0, divider - 3, Line::styled(title, label));
    for y in [1, height - 2] {
        text(
            frame,
            0,
            y,
            width,
            Line::styled("─".repeat(usize::from(width)), rule),
        );
    }
    for y in 2..height - 2 {
        text(frame, divider, y, 1, Line::styled("│", rule));
    }
    if let Some(&position) = app.positions.get(app.selected) {
        let row_height = if matches!(app.current_row(), Some(Row::Session(..) | Row::Live(..))) {
            2
        } else {
            1
        };
        app.top = app
            .top
            .min(position.saturating_sub(1))
            .max((position + row_height).saturating_sub(available));
    } else {
        app.top = 0;
    }
    for (i, row) in app.rows.iter().skip(app.top).take(available).enumerate() {
        let y = 2 + i as u16;
        match *row {
            Row::Heading(title) => text(
                frame,
                2,
                y,
                divider - 4,
                Line::styled(title, quiet.add_modifier(Modifier::BOLD)),
            ),
            Row::Running(count) => text(
                frame,
                2,
                y,
                divider - 4,
                Line::styled(
                    format!("Running · {count}"),
                    color(app.colors, MINT_TEXT).add_modifier(Modifier::BOLD),
                ),
            ),
            Row::Blank => {}
            Row::More => {
                let selected = matches!(app.current_row(), Some(Row::More));
                let style = if selected {
                    chip(app.colors, INK, AMBER)
                } else {
                    color(app.colors, AMBER_SOFT).add_modifier(Modifier::BOLD)
                };
                let title = if app.revealing {
                    " Loading… "
                } else {
                    " Load more "
                };
                text(
                    frame,
                    2,
                    y,
                    divider - 4,
                    Line::from(vec![
                        Span::styled(if selected { "> " } else { "  " }, label),
                        Span::styled(title, style),
                    ]),
                );
            }
            Row::Live(index, detail) => {
                let live = &app.live[index];
                let row = SessionRow {
                    title: &live.title,
                    cwd: &live.cwd,
                    selected: matches!(app.current_row(), Some(Row::Live(current, _)) if current == index),
                    marked: false,
                    state: Some(live.state),
                    spinner: app.spinner,
                };
                let area = Rect::new(1, y, divider - 2, 1);
                if detail {
                    row.detail(frame, area, app.colors, "");
                } else {
                    row.title(frame, area, app.colors);
                }
            }
            Row::Session(index, detail) => {
                let session = &app.sessions[index];
                let active = app.active_window(&session.file.path);
                let row = SessionRow {
                    title: app.row_title(*row).unwrap_or(&session.title),
                    cwd: &session.cwd,
                    selected: matches!(app.current_row(), Some(Row::Session(current, _)) if current == index),
                    marked: app.marked.contains(&session.file.path),
                    state: active.map(|window| window.state),
                    spinner: app.spinner,
                };
                let area = Rect::new(1, y, divider - 2, 1);
                if detail {
                    let time = DateTime::<Local>::from(session.file.modified)
                        .format(if session.file.today() {
                            "%H:%M"
                        } else {
                            "%b %d"
                        })
                        .to_string();
                    row.detail(frame, area, app.colors, &time);
                } else {
                    row.title(frame, area, app.colors);
                }
            }
        }
    }
    if let Some(cwd) = app
        .current()
        .map(|session| &session.cwd)
        .or_else(|| app.current_live().map(|window| &window.cwd))
    {
        let accent = project_style(app.colors, cwd);
        text(
            frame,
            right,
            0,
            right_width,
            Line::from(vec![
                Span::styled("Preview / ", label),
                Span::styled("• ", accent),
                Span::styled(project_name(cwd), quiet),
            ]),
        );
        if let Some(preview) = &app.preview {
            if app.preview_layout.width != right_width {
                app.preview_layout = PreviewLayout::new(preview, app.colors, right_width);
            }
            app.preview_layout.draw(
                frame,
                Rect::new(right, 2, right_width, available as u16),
                &mut app.offset,
                app.colors,
            );
        } else {
            let message = match app.current_live() {
                Some(window) if window.path.as_os_str().is_empty() => "No session file yet.",
                Some(window) if window.file.is_none() => "Session file not found.",
                _ => "Loading preview…",
            };
            text(frame, right, 2, right_width, Line::styled(message, quiet));
        }
    } else {
        text(frame, right, 0, right_width, Line::styled("Preview", label));
        if !app.remaining {
            text(
                frame,
                2,
                2,
                divider - 4,
                Line::styled(
                    if app.loading {
                        "Loading sessions…"
                    } else {
                        "No saved sessions."
                    },
                    quiet,
                ),
            );
        }
    }
    footer(frame, app, windows, width, height - 1);
    if let Some(dialog) = &app.dialog {
        draw_dialog(frame, app, dialog, width, height, quiet);
    }
}

fn count(n: u64) -> String {
    let (scale, unit) = if n >= 1_000_000 {
        (1_000_000, "m")
    } else if n >= 1_000 {
        (1_000, "k")
    } else {
        return n.to_string();
    };
    if n % scale < scale / 10 || n / scale >= 10 {
        format!("{}{unit}", n / scale)
    } else {
        format!("{:.1}{unit}", n as f64 / scale as f64)
    }
}

pub(crate) fn truncate(value: &str, room: usize) -> String {
    if value.width() <= room {
        return value.to_owned();
    }
    if room == 0 {
        return String::new();
    }
    let mut free = room - 1;
    let mut out: String = value
        .chars()
        .take_while(|ch| {
            let width = ch.width().unwrap_or(0);
            if width > free {
                false
            } else {
                free -= width;
                true
            }
        })
        .collect();
    out.push('…');
    out
}

fn context(tokens: Option<u64>, window: Option<u64>, wide: bool, enabled: bool) -> Line<'static> {
    match (tokens, window) {
        (Some(tokens), Some(cap)) => {
            let pct = ((tokens as f64 / cap as f64) * 100.0).round() as u32;
            let highlight = color(
                enabled,
                if pct >= 90 {
                    Color::LightRed
                } else {
                    MINT_TEXT
                },
            );
            if wide {
                let fill = (pct.min(100) * 8 + 50) as usize / 100;
                Line::from(vec![
                    Span::raw(format!("Ctx  {} / {}  ", count(tokens), count(cap))),
                    Span::styled("━".repeat(fill), highlight),
                    Span::styled("━".repeat(8 - fill), color(enabled, MINT_TRACK)),
                    Span::styled(format!("  {pct}%"), highlight),
                ])
            } else {
                Line::from(Span::styled(format!("Ctx {pct}%"), highlight))
            }
        }
        (Some(tokens), None) => Line::raw(format!("Ctx {}", count(tokens))),
        (None, _) => Line::styled("Ctx —", color(enabled, MUTED)),
    }
}

fn footer(frame: &mut Frame, app: &App, windows: &HashMap<Model, u64>, width: u16, row: u16) {
    let quiet = color(app.colors, MUTED);
    let status_style = color(app.colors, MINT_TEXT);
    let opening = app
        .opening
        .map(|(label, spinner)| format!("{spinner} {label}"));
    if opening.is_none() && !app.status.is_empty() {
        text(
            frame,
            2,
            row,
            width - 4,
            Line::styled(app.status.clone(), status_style),
        );
        return;
    }
    if app.current().is_none() {
        if let Some(opening) = opening {
            text(
                frame,
                2,
                row,
                width - 4,
                Line::styled(opening, status_style),
            );
        }
        return;
    }
    let model = app
        .preview
        .as_ref()
        .and_then(|preview| preview.model.as_ref());
    let tokens = app.preview.as_ref().and_then(|preview| preview.tokens);
    let cap = model.and_then(|model| windows.get(model).copied());
    let position = format!(
        " {}/{}{} ",
        app.selected + 1,
        app.sessions.len() + app.live.len(),
        if app.remaining { "+" } else { "" }
    );
    let position_width = position.width() as u16;
    let position_x = width.saturating_sub(position_width + 2);
    text(
        frame,
        position_x,
        row,
        position_width,
        Line::styled(position, chip(app.colors, MINT_INK, MINT)),
    );
    let context = if app.preview.is_none() {
        Line::styled("Loading…", quiet)
    } else {
        context(tokens, cap, width >= 76, app.colors)
    };
    let context_width = context.width() as u16;
    let context_x = position_x.saturating_sub(context_width + 2);
    text(frame, context_x, row, context_width, context);
    let room = context_x.saturating_sub(6);
    if let Some(opening) = opening {
        let room = context_x.saturating_sub(4);
        text(
            frame,
            2,
            row,
            room,
            Line::styled(truncate(&opening, usize::from(room)), status_style),
        );
    } else if room > 0 {
        let name = model.map_or(
            if app.preview.is_none() {
                "…"
            } else {
                "Unknown model"
            },
            |model| model.name.as_str(),
        );
        text(
            frame,
            2,
            row,
            room + 2,
            Line::styled(
                format!(" {} ", truncate(name, usize::from(room))),
                chip(app.colors, MINT_INK, MINT),
            ),
        );
    }
}

fn draw_field(frame: &mut Frame, x: u16, y: u16, width: u16, label: &str, value: &str) {
    let capacity = usize::from(width).saturating_sub(label.width());
    let mut used = 0;
    let mut start = value.len();
    for (i, ch) in value.char_indices().rev() {
        used += ch.width().unwrap_or(0);
        if used > capacity {
            break;
        }
        start = i;
    }
    let rendered = format!("{label}{}", &value[start..]);
    let len = rendered.width() as u16;
    text(frame, x, y, width, rendered);
    frame.set_cursor_position((x + len, y));
}

fn draw_dialog(
    frame: &mut Frame,
    app: &App,
    dialog: &Dialog,
    width: u16,
    height: u16,
    quiet: Style,
) {
    let mut field = None;
    let mut error = None;
    let (title, mut lines, actions) = match dialog {
        Dialog::Rename(name) => {
            field = Some(("Name: ", name.as_str()));
            (
                "Rename session".into(),
                app.current()
                    .map(|item| vec![item.title.clone()])
                    .unwrap_or_default(),
                "Enter Save   Esc Cancel",
            )
        }
        Dialog::New {
            directory,
            error: message,
            ..
        } => {
            field = Some(("Directory: ", directory.as_str()));
            error = message.as_deref();
            ("New session".into(), Vec::new(), "Enter Start   Esc Cancel")
        }
        #[cfg(unix)]
        Dialog::Pairing(info) => {
            let mut lines = vec![
                format!("Address: {}", info.url),
                format!("Pairing code: {}", info.code),
                "Same Wi-Fi · one use · expires in 5 minutes".into(),
            ];
            if let Some(ca) = &info.ca {
                let certificate = std::env::home_dir()
                    .and_then(|home| ca.certificate.strip_prefix(home).ok())
                    .map(|path| format!("~/{}", path.display()))
                    .unwrap_or_else(|| ca.certificate.display().to_string());
                lines.push("First use: install and trust this CA on your phone once.".into());
                lines.push(certificate);
                lines.push("Root certificate SHA-256 (two halves):".into());
                let hash = &ca.fingerprint;
                lines.push(hash[..32].into());
                lines.push(hash[32..].into());
            }
            (
                "Phone pairing".into(),
                lines,
                "Ctrl+K New code   s Stop web   Esc Hide",
            )
        }
        Dialog::Trash(targets) => {
            let limit = usize::from(height.saturating_sub(6)).clamp(1, 4);
            let mut labels: Vec<_> = targets
                .iter()
                .take(limit)
                .map(|item| item.title.clone())
                .collect();
            if targets.len() > limit {
                labels[limit - 1] = format!("… and {} more", targets.len() + 1 - limit);
            }
            (
                if targets.len() == 1 {
                    "Move session to Trash?".into()
                } else {
                    format!("Move {} sessions to Trash?", targets.len())
                },
                labels,
                "Enter / Y Trash   Esc / N Cancel",
            )
        }
    };
    let extra = u16::from(field.is_some()) + u16::from(error.is_some());
    let w = (width - 4).min(64);
    lines.truncate(usize::from(height.saturating_sub(extra + 5)));
    let h = lines.len() as u16 + extra + 5;
    let x = (width - w) / 2;
    let y = (height - h) / 2;
    let area = Rect::new(x, y, w, h);
    frame.render_widget(Clear, area);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" {title} ")),
        area,
    );
    let mut row = y + 2;
    for line in lines.drain(..) {
        text(
            frame,
            x + 2,
            row,
            w - 4,
            truncate(&line, usize::from(w - 4)),
        );
        row += 1;
    }
    if let Some((label, value)) = field {
        draw_field(frame, x + 2, row, w - 4, label, value);
        row += 1;
    }
    if let Some(message) = error {
        let style = if app.colors {
            Style::default().fg(Color::LightRed)
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        text(
            frame,
            x + 2,
            row,
            w - 4,
            Line::styled(truncate(message, usize::from(w - 4)), style),
        );
    }
    text(frame, x + 2, y + h - 2, w - 4, Line::styled(actions, quiet));
}

#[derive(Default)]
pub struct PreviewLayout {
    width: u16,
    entries: Vec<PreviewEntry>,
}

struct PreviewEntry {
    role: Option<Span<'static>>,
    body: Paragraph<'static>,
    height: usize,
}

impl PreviewEntry {
    fn new(message: &Message, colors: bool, body_width: u16) -> Self {
        let role = match message.kind {
            Kind::User => Some(("You", Color::Rgb(184, 213, 231))),
            Kind::Assistant => Some(("Pi", Color::Rgb(196, 217, 188))),
            Kind::Tools | Kind::Notice => None,
        }
        .map(|(name, tone)| Span::styled(name, color(colors, tone).add_modifier(Modifier::BOLD)));
        let mut lines = Vec::new();
        if role.is_some() {
            if let Some(name) = &message.skill {
                lines.push(Line::styled(
                    format!("Skill · {name}"),
                    color(colors, Color::LightMagenta),
                ));
            }
            markdown(&message.body, colors, usize::from(body_width), &mut lines);
            if message.truncated {
                lines.push(Line::styled(
                    "… Open in Pi for the rest.",
                    color(colors, MUTED),
                ));
            }
        } else {
            lines.push(Line::styled(message.body.clone(), color(colors, MUTED)));
        }
        let body = Paragraph::new(lines).wrap(Wrap { trim: false });
        let height = body.line_count(body_width).max(1) + if role.is_some() { 2 } else { 0 };
        Self { role, body, height }
    }
}

impl PreviewLayout {
    fn new(preview: &Preview, colors: bool, width: u16) -> Self {
        let entries = preview
            .messages
            .iter()
            .map(|message| PreviewEntry::new(message, colors, width - 4))
            .collect();
        Self { width, entries }
    }

    fn latest(preview: &Preview, colors: bool, width: u16) -> Self {
        let messages = &preview.messages;
        let entry = messages
            .iter()
            .rev()
            .find(|m| matches!(m.kind, Kind::User | Kind::Assistant) && !m.body.trim().is_empty())
            .or_else(|| messages.iter().find(|m| matches!(m.kind, Kind::Notice)))
            .map(|message| PreviewEntry::new(message, colors, width));
        Self {
            width,
            entries: entry.into_iter().collect(),
        }
    }

    fn draw(&self, frame: &mut Frame, area: Rect, offset: &mut u16, colors: bool) {
        let height = self
            .entries
            .iter()
            .map(|entry| entry.height + 1)
            .sum::<usize>()
            .saturating_sub(1);
        let max_scroll = height.saturating_sub(usize::from(area.height));
        *offset = usize::from(*offset).min(max_scroll) as u16;
        let top = usize::from(*offset);
        let bottom = top + usize::from(area.height);
        let border = color(colors, PREVIEW_BORDER);
        let screen_y = |row| area.y + (row - top) as u16;
        let mut start = 0;
        for entry in &self.entries {
            if start >= bottom {
                break;
            }
            let end = start + entry.height;
            if end > top {
                let framed = entry.role.is_some();
                let body_start = start + usize::from(framed);
                let body_end = end - usize::from(framed);
                let visible_start = body_start.max(top);
                let visible_end = body_end.min(bottom);
                if let Some(role) = &entry.role {
                    if start >= top {
                        let line = Line::from(vec![
                            Span::styled("╭─ ", border),
                            role.clone(),
                            Span::styled(
                                format!(
                                    " {}╮",
                                    "─".repeat(usize::from(area.width) - role.width() - 5)
                                ),
                                border,
                            ),
                        ]);
                        text(frame, area.x, screen_y(start), area.width, line);
                    }
                    for y in visible_start..visible_end {
                        text(frame, area.x, screen_y(y), 1, Line::styled("│", border));
                        text(
                            frame,
                            area.right() - 1,
                            screen_y(y),
                            1,
                            Line::styled("│", border),
                        );
                    }
                    if (top..bottom).contains(&body_end) {
                        let line = format!("╰{}╯", "─".repeat(usize::from(area.width) - 2));
                        text(
                            frame,
                            area.x,
                            screen_y(body_end),
                            area.width,
                            Line::styled(line, border),
                        );
                    }
                }
                if visible_start < visible_end {
                    frame.render_widget(
                        entry
                            .body
                            .clone()
                            .scroll(((visible_start - body_start) as u16, 0)),
                        Rect::new(
                            area.x + 2,
                            screen_y(visible_start),
                            area.width - 4,
                            (visible_end - visible_start) as u16,
                        ),
                    );
                }
            }
            start = end + 1;
        }
    }
}

fn markdown(body: &str, colors: bool, width: usize, out: &mut Vec<Line<'static>>) {
    let mut spans = Vec::new();
    let mut style = Style::default();
    let mut stack = Vec::new();
    let mut lists = Vec::new();
    let mut table = None;
    let mut quote = 0;
    let mut code = false;
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    for (event, range) in Parser::new_ext(body, options).into_offset_iter() {
        match event {
            Event::Start(
                tag @ (Tag::Strong | Tag::Emphasis | Tag::Heading { .. } | Tag::Strikethrough),
            ) => {
                stack.push(style);
                style = style.add_modifier(match tag {
                    Tag::Emphasis => Modifier::ITALIC,
                    Tag::Strikethrough => Modifier::CROSSED_OUT,
                    _ => Modifier::BOLD,
                });
            }
            Event::End(
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Heading(_) | TagEnd::Strikethrough,
            ) => {
                style = stack.pop().unwrap_or_default();
                if matches!(event, Event::End(TagEnd::Heading(_))) {
                    push_line(out, &mut spans);
                }
            }
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                push_line(out, &mut spans);
                let bullet = if let Some(Some(n)) = lists.last_mut() {
                    let bullet = format!("{n}. ");
                    *n += 1;
                    bullet
                } else {
                    "• ".into()
                };
                spans.push(Span::raw(format!(
                    "{}{bullet}",
                    "  ".repeat(lists.len().saturating_sub(1))
                )));
            }
            Event::Start(Tag::BlockQuote(_)) => quote += 1,
            Event::End(TagEnd::BlockQuote(_)) => quote -= 1,
            Event::Start(Tag::CodeBlock(_)) => {
                code = true;
                push_line(out, &mut spans);
            }
            Event::End(TagEnd::CodeBlock) => {
                code = false;
                push_line(out, &mut spans);
            }
            Event::Start(Tag::Table(align)) => {
                push_line(out, &mut spans);
                table = Some(MarkdownTable {
                    align,
                    rows: Vec::new(),
                    row: Vec::new(),
                    source: &body[range],
                });
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(table) = &mut table {
                    table.row.push(std::mem::take(&mut spans));
                }
            }
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                if let Some(table) = &mut table {
                    table.rows.push(std::mem::take(&mut table.row));
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(table) = table.take() {
                    table.render(width, color(colors, RULE), out);
                }
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item) => push_line(out, &mut spans),
            Event::SoftBreak | Event::HardBreak => push_line(out, &mut spans),
            Event::Code(text) => spans.push(Span::styled(
                text.into_string(),
                style
                    .patch(color(colors, Color::LightMagenta))
                    .add_modifier(Modifier::UNDERLINED),
            )),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                if code {
                    for row in text.lines() {
                        out.push(Line::styled(
                            format!("  {}", row.replace('\t', "    ")),
                            color(colors, MUTED),
                        ));
                    }
                } else {
                    if quote > 0 && spans.is_empty() {
                        spans.push(Span::styled("│ ".repeat(quote), color(colors, RULE)));
                    }
                    spans.push(Span::styled(
                        text.into_string().replace('\t', "    "),
                        style,
                    ));
                }
            }
            Event::Rule => {
                push_line(out, &mut spans);
                out.push(Line::styled("────────", color(colors, RULE)));
            }
            _ => {}
        }
    }
    push_line(out, &mut spans);
}

struct MarkdownTable<'a> {
    align: Vec<Alignment>,
    rows: Vec<Vec<Vec<Span<'static>>>>,
    row: Vec<Vec<Span<'static>>>,
    source: &'a str,
}

impl MarkdownTable<'_> {
    fn render(self, width: usize, rule: Style, out: &mut Vec<Line<'static>>) {
        let count = self.align.len();
        if count == 0 {
            return;
        }
        let mut columns = vec![2; count];
        for row in &self.rows {
            for (column, cell) in columns.iter_mut().zip(row) {
                *column = (*column).max(cell.iter().map(Span::width).sum());
            }
        }
        let limits: Vec<_> = columns.iter().map(|&n| n.min(4)).collect();
        let budget = width.saturating_sub((count - 1) * 3);
        if limits.iter().sum::<usize>() > budget {
            out.extend(self.source.lines().map(|line| Line::raw(line.to_owned())));
            return;
        }
        for _ in budget..columns.iter().sum() {
            if let Some(i) = (0..count)
                .filter(|&i| columns[i] > limits[i])
                .max_by_key(|&i| columns[i])
            {
                columns[i] -= 1;
            }
        }
        for (n, row) in self.rows.into_iter().enumerate() {
            let parts: Vec<_> = row
                .into_iter()
                .zip(&columns)
                .map(|(cell, &width)| wrap_cell(cell, width))
                .collect();
            for line in 0..parts.iter().map(Vec::len).max().unwrap_or(0) {
                let mut spans = Vec::new();
                for (i, (&width, align)) in columns.iter().zip(&self.align).enumerate() {
                    let cell = parts.get(i).and_then(|cell| cell.get(line));
                    let used = cell.map_or(0, |cell| cell.iter().map(Span::width).sum());
                    let spare = width.saturating_sub(used);
                    let before = match align {
                        Alignment::Right => spare,
                        Alignment::Center => spare / 2,
                        _ => 0,
                    };
                    if i > 0 {
                        spans.push(Span::styled(" │ ", rule));
                    }
                    if before > 0 {
                        spans.push(Span::raw(" ".repeat(before)));
                    }
                    if let Some(cell) = cell {
                        spans.extend(cell.iter().cloned());
                    }
                    if i + 1 != count && spare > before {
                        spans.push(Span::raw(" ".repeat(spare - before)));
                    }
                }
                out.push(Line::from(spans));
            }
            if n == 0 {
                let divider = columns
                    .iter()
                    .map(|&width| "─".repeat(width))
                    .collect::<Vec<_>>()
                    .join("─┼─");
                out.push(Line::styled(divider, rule));
            }
        }
    }
}

fn wrap_cell(cell: Vec<Span<'static>>, width: usize) -> Vec<Vec<Span<'static>>> {
    let mut out = vec![Vec::new()];
    let mut used = 0;
    for span in cell {
        let mut text = String::new();
        for ch in span.content.chars() {
            let cells = ch.width().unwrap_or(0);
            if used + cells > width {
                if !text.is_empty() {
                    out.last_mut()
                        .unwrap()
                        .push(Span::styled(std::mem::take(&mut text), span.style));
                }
                out.push(Vec::new());
                used = 0;
            }
            text.push(ch);
            used += cells;
        }
        if !text.is_empty() {
            out.last_mut().unwrap().push(Span::styled(text, span.style));
        }
    }
    out
}

fn push_line(out: &mut Vec<Line<'static>>, spans: &mut Vec<Span<'static>>) {
    if !spans.is_empty() {
        out.push(Line::from(std::mem::take(spans)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn manager_list_is_two_fifths_of_the_terminal() {
        assert_eq!(manager_list_width(120), 48);
        assert_eq!(manager_list_width(68), 27);
        assert_eq!(manager_list_width(50), 20);
    }

    #[test]
    fn session_row_highlight_survives_truncated_title() {
        let mut terminal = Terminal::new(TestBackend::new(24, 2)).unwrap();
        terminal
            .draw(|frame| {
                let row = SessionRow {
                    title: "一个很长的会话标题，应当省略超出宽度的文字",
                    cwd: Path::new("/tmp/studio"),
                    selected: true,
                    marked: false,
                    state: Some(WindowState::Complete),
                    spinner: '◐',
                };
                row.title(frame, Rect::new(1, 0, 22, 1), true);
                row.detail(frame, Rect::new(1, 1, 22, 1), true, "");
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let indicator = &buffer[(1, 0)];
        assert_eq!(indicator.symbol(), ">");
        assert_eq!(indicator.fg, SELECTED_TEXT);
        assert_eq!(indicator.bg, SELECTED_BG);
        assert!(!indicator.modifier.contains(Modifier::REVERSED));
        assert!((1..23).any(|x| buffer[(x, 0)].symbol() == "…"));
        assert_eq!(buffer[(4, 1)].symbol(), "•");
    }

    #[test]
    fn latest_preview_uses_the_same_markdown_as_the_outer_preview() {
        let message = |kind, body: &str| Message {
            kind,
            body: body.into(),
            skill: None,
            truncated: false,
        };
        let preview = Preview {
            messages: [
                message(Kind::User, "old prompt"),
                message(
                    Kind::Assistant,
                    "## Summary\n\n- **Done**\n- `cargo test`\n- [Docs](https://example.org)",
                ),
                message(Kind::Tools, "tool output"),
            ]
            .into(),
            model: None,
            tokens: None,
        };
        let latest = PreviewLayout::latest(&preview, true, 44);
        let outer = PreviewLayout::new(&preview, true, 48);
        assert_eq!(latest.entries.len(), 1);
        assert_eq!(latest.entries[0].body, outer.entries[1].body);
        let mut terminal = Terminal::new(TestBackend::new(44, 5)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(&latest.entries[0].body, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 0)].symbol(), "S");
        assert!(buffer[(0, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(0, 1)].symbol(), "•");
        assert_eq!(buffer[(2, 1)].symbol(), "D");
        assert!(buffer[(2, 1)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(2, 2)].symbol(), "c");
        assert_eq!(buffer[(2, 2)].fg, Color::LightMagenta);
        assert_eq!(buffer[(2, 3)].symbol(), "D");
    }

    #[test]
    fn wraps_and_aligns_table_cells_or_keeps_the_source() {
        let body = "| Name | Qty |\n| --- | ---: |\n| **Long name** | 12 |\n| 短 | 3 |\n";
        let mut lines = Vec::new();
        markdown(body, false, 12, &mut lines);
        let rendered: Vec<_> = lines.iter().map(ToString::to_string).collect();
        assert!(rendered.iter().any(|line| line.contains('┼')));
        let dividers: Vec<_> = rendered
            .iter()
            .filter_map(|line| line.split_once('│').map(|(prefix, _)| prefix.width()))
            .collect();
        assert_eq!(dividers, vec![7; 4]);
        assert!(rendered.iter().any(|line| line.ends_with("│   3")));
        assert!(lines.iter().all(|line| line.width() <= 12));
        lines.clear();
        markdown(body, false, 6, &mut lines);
        assert_eq!(lines.first().unwrap().to_string(), "| Name | Qty |");
    }
}
