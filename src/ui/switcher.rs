use super::{
    AMBER_SOFT, App, Color, Kind, Line, MUTED, Modifier, PREVIEW_BORDER, RULE, Rect, Span, Style,
    color, scroll_top, text, truncate, window_state,
};
use ratatui::{
    Frame,
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const PANEL: Color = Color::Rgb(28, 36, 46);
const PREVIEW: Color = Color::Rgb(21, 25, 31);
const FOCUS: Color = Color::Rgb(163, 185, 207);
const ACCENT: Color = Color::Rgb(184, 206, 228);
const SELECTED: Color = Color::Rgb(45, 59, 75);
const SELECTED_UNFOCUSED: Color = Color::Rgb(40, 52, 66);

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let switcher = app.switcher.as_ref().unwrap();
    let area = frame.area();
    let left = area.width / 5 * 2 + area.width % 5 * 2 / 5;
    let body = area.height - 1;
    let searching = switcher.searching;
    let quiet = color(app.colors, MUTED);
    let accent = color(app.colors, ACCENT).add_modifier(Modifier::BOLD);
    let panel = |frame: &mut Frame, area, title, focused, preview| {
        let border = if focused {
            FOCUS
        } else if preview {
            PREVIEW_BORDER
        } else {
            RULE
        };
        let fill = if preview { PREVIEW } else { PANEL };
        let mut style = Style::default();
        if app.colors {
            style = style.bg(fill);
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(color(app.colors, border))
            .style(style)
            .title(Line::styled(title, if focused { accent } else { quiet }).centered());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    };
    let search = panel(
        frame,
        Rect::new(0, 0, left, 3),
        " Search sessions ",
        searching,
        false,
    );
    let results = panel(
        frame,
        Rect::new(0, 4, left, body - 4),
        " Results ",
        !searching,
        false,
    );
    let preview = panel(
        frame,
        Rect::new(left + 1, 0, area.width - left - 1, body),
        " Preview ",
        false,
        true,
    );

    let count = format!("{} / {}", app.positions.len(), switcher.total);
    let mut room = search.width.saturating_sub(3);
    if usize::from(room) >= count.len() + 8 {
        let width = count.len() as u16;
        text(
            frame,
            search.right() - width - 1,
            search.y,
            width,
            Line::styled(count, quiet),
        );
        room -= width + 2;
    }
    let query = &switcher.query;
    let mut remaining = usize::from(room.saturating_sub(1));
    let start = query
        .char_indices()
        .rev()
        .take_while(|&(_, c)| {
            let len = c.width().unwrap_or(0);
            if len > remaining {
                return false;
            }
            remaining -= len;
            true
        })
        .last()
        .map_or(query.len(), |(at, _)| at);
    let visible = &query[start..];
    text(frame, search.x, search.y, 2, Line::styled("/", accent));
    let placeholder = truncate("Search by title…", usize::from(room));
    let input = if !searching && query.is_empty() {
        Span::styled(placeholder, quiet)
    } else {
        Span::raw(visible.to_owned())
    };
    text(frame, search.x + 2, search.y, room, Line::from(input));
    if searching && app.opening.is_none() {
        frame.set_cursor_position((search.x + 2 + visible.width() as u16, search.y));
    }

    app.top = scroll_top(app.top, app.selected, usize::from(results.height));
    let folded = query.to_lowercase();
    for (y, &at) in app
        .positions
        .iter()
        .enumerate()
        .skip(app.top)
        .take(usize::from(results.height))
    {
        let row = app.rows[at];
        let Some(title) = app.row_title(row) else {
            continue;
        };
        let state = match row {
            crate::Row::Session(i, _) => app
                .active_window(&app.sessions[i].file.path)
                .map(|w| w.state),
            crate::Row::Live(i, _) => Some(app.live[i].state),
            _ => None,
        };
        let selected = y == app.selected;
        let y = results.y + (y - app.top) as u16;
        if selected && app.colors {
            frame.buffer_mut().set_style(
                Rect::new(results.x, y, results.width, 1),
                Style::default().bg(if searching {
                    SELECTED_UNFOCUSED
                } else {
                    SELECTED
                }),
            );
        }
        let mark = if selected {
            Span::styled("> ", accent)
        } else {
            Span::raw("  ")
        };
        let status = state.map_or_else(
            || Span::raw("  "),
            |state| window_state(app.colors, state, app.spinner),
        );
        let mut spans = vec![mark, status];
        let title = truncate(title, usize::from(results.width.saturating_sub(4)));
        if let Some(range) = match_range(&title, &folded) {
            spans.push(Span::raw(title[..range.start].to_owned()));
            spans.push(Span::styled(title[range.clone()].to_owned(), accent));
            spans.push(Span::raw(title[range.end..].to_owned()));
        } else {
            spans.push(Span::raw(title));
        }
        text(frame, results.x, y, results.width, Line::from(spans));
    }
    if app.positions.is_empty() {
        let message = if app.loading {
            "Loading sessions…"
        } else if query.is_empty() {
            "No saved sessions."
        } else {
            "No matching titles."
        };
        text(
            frame,
            results.x + 1,
            results.y,
            results.width.saturating_sub(1),
            Line::styled(message, quiet),
        );
    }

    draw_preview(frame, app, preview, accent, quiet);
    let width = area.width.saturating_sub(2);
    let (message, style) = if let Some((_, spinner)) = app.opening {
        let label = fit_hint(
            width.saturating_sub(2),
            &[
                "Opening session… · Esc Cancel",
                "Opening… · Esc",
                "Opening…",
            ],
        );
        (format!("{spinner} {label}"), color(app.colors, AMBER_SOFT))
    } else if !app.status.is_empty() {
        (
            truncate(
                &crate::session::single_line(&app.status),
                usize::from(width),
            ),
            quiet,
        )
    } else {
        (
            footer_hint(width, searching, !app.positions.is_empty()).into(),
            quiet,
        )
    };
    text(frame, 1, body, width, Line::styled(message, style));
}

fn draw_preview(frame: &mut Frame, app: &App, area: Rect, accent: Style, quiet: Style) {
    let Some(title) = app.current_row().and_then(|row| app.row_title(row)) else {
        return;
    };
    let live = app.current_live();
    let cwd = app
        .current()
        .map(|s| &s.cwd)
        .or_else(|| live.map(|w| &w.cwd));
    let x = area.x + 1;
    let width = area.width.saturating_sub(2);
    text(
        frame,
        x,
        area.y,
        width,
        Line::styled(truncate(title, width.into()), accent),
    );
    if let Some(cwd) = cwd {
        let cwd = std::env::var_os("HOME")
            .and_then(|home| {
                cwd.strip_prefix(home).ok().map(|rest| {
                    if rest.as_os_str().is_empty() {
                        "~".into()
                    } else {
                        format!("~/{}", rest.display())
                    }
                })
            })
            .unwrap_or_else(|| cwd.display().to_string());
        text(
            frame,
            x,
            area.y + 1,
            width,
            Line::styled(
                truncate(&crate::session::single_line(&cwd), width.into()),
                quiet,
            ),
        );
    }
    text(
        frame,
        x,
        area.y + 3,
        width,
        Line::styled("Last message", quiet),
    );
    let y = area.y + 4;
    if y >= area.bottom() {
        return;
    }
    let (body, style) =
        if let Some(preview) = &app.preview {
            if let Some(message) = preview.messages.iter().rev().find(|m| {
                matches!(m.kind, Kind::User | Kind::Assistant) && !m.body.trim().is_empty()
            }) {
                (message.body.as_str(), Style::default())
            } else {
                (
                    preview
                        .messages
                        .iter()
                        .find(|m| matches!(m.kind, Kind::Notice))
                        .map_or("No messages to preview.", |m| m.body.as_str()),
                    quiet,
                )
            }
        } else if let Some(window) = live.filter(|w| w.file.is_none()) {
            (
                if window.path.as_os_str().is_empty() {
                    "No session file yet."
                } else {
                    "Session file not found."
                },
                quiet,
            )
        } else {
            ("Loading preview…", quiet)
        };
    frame.render_widget(
        Paragraph::new(body).style(style).wrap(Wrap { trim: true }),
        Rect::new(x, y, width, area.bottom() - y),
    );
}

fn match_range(title: &str, folded_query: &str) -> Option<std::ops::Range<usize>> {
    if folded_query.is_empty() {
        return None;
    }
    let start = title.to_lowercase().find(folded_query)?;
    let end = start + folded_query.len();
    let mut offset = 0;
    let mut first = None;
    for (original, ch) in title.char_indices() {
        offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if offset > start {
            first.get_or_insert(original);
        }
        if offset >= end {
            return Some(first?..original + ch.len_utf8());
        }
    }
    None
}

fn fit_hint<'a>(width: u16, options: &[&'a str]) -> &'a str {
    options
        .iter()
        .copied()
        .find(|hint| hint.width() <= usize::from(width))
        .unwrap_or("")
}

fn footer_hint(width: u16, searching: bool, can_switch: bool) -> &'static str {
    match (searching, can_switch) {
        (true, true) => fit_hint(
            width,
            &["Enter Switch · Esc Back to Results", "Esc Back to Results"],
        ),
        (true, false) => fit_hint(width, &["Esc Back to Results"]),
        (false, true) => fit_hint(
            width,
            &[
                "/ Search · j/k Browse · Enter Switch · Esc Close",
                "/ Search · Enter Switch · Esc Close",
                "Enter Switch · Esc Close",
                "Esc Close",
            ],
        ),
        (false, false) => fit_hint(width, &["/ Search · Esc Close", "Esc Close"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footer_drops_whole_hints_and_preserves_escape() {
        for (width, expected) in [
            (48, "/ Search · j/k Browse · Enter Switch · Esc Close"),
            (40, "/ Search · Enter Switch · Esc Close"),
            (24, "Enter Switch · Esc Close"),
            (20, "Esc Close"),
        ] {
            assert_eq!(footer_hint(width, false, true), expected);
        }
        assert_eq!(footer_hint(24, true, true), "Esc Back to Results");
        assert_eq!(footer_hint(80, true, false), "Esc Back to Results");
    }

    #[test]
    fn matching_highlight_uses_original_unicode_boundaries() {
        let title = "🔎 İSTANBUL 测试";
        assert_eq!(&title[match_range(title, "i\u{307}stan").unwrap()], "İSTAN");
        assert_eq!(&title[match_range(title, "测试").unwrap()], "测试");
        assert_eq!(match_range(title, "missing"), None);
    }
}
