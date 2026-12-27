use super::{
    AMBER_SOFT, App, Line, MUTED, Modifier, POPUP_ACCENT, PreviewLayout, RULE, Rect, Span, Style,
    color, popup_marker, popup_selection, project_style, scroll_top, text, truncate, window_state,
};
use ratatui::{
    Frame,
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(super) fn draw(frame: &mut Frame, app: &mut App) {
    let switcher = app.switcher.as_ref().unwrap();
    let area = frame.area();
    let left = area.width / 5 * 2 + area.width % 5 * 2 / 5;
    let body = area.height - 1;
    let searching = switcher.searching;
    let quiet = color(app.colors, MUTED);
    let accent = color(app.colors, POPUP_ACCENT).add_modifier(Modifier::BOLD);
    let panel = |frame: &mut Frame, area| {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(color(app.colors, RULE));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    };
    let search = panel(frame, Rect::new(0, 0, left, 3));
    // The results' top edge replaces the search's bottom edge (one shared cell row).
    let results = panel(frame, Rect::new(0, 2, left, body - 2));
    frame.buffer_mut()[(0, 2)].set_symbol("├");
    frame.buffer_mut()[(left - 1, 2)].set_symbol("┤");
    let preview = panel(frame, Rect::new(left + 1, 0, area.width - left - 1, body));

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

    // Running windows already sort before history, including in filtered results.
    let running = app.positions.partition_point(|&at| match app.rows[at] {
        crate::Row::Live(..) => true,
        crate::Row::Session(i, _) => app.active_window(&app.sessions[i].file.path).is_some(),
        _ => false,
    });
    let height = usize::from(results.height);
    app.top = scroll_top(app.top, app.selected, height.saturating_sub(1) / 2);
    let crosses_groups = app.top < running && app.selected >= running;
    if crosses_groups && 2 * (app.selected - app.top + 1) + 3 > height {
        app.top += 1; // Reserve space for both headings and the gap.
    }
    let folded = query.to_lowercase();
    let mut y = results.y;
    for (i, &at) in app.positions.iter().enumerate().skip(app.top) {
        let heading = i == app.top || i == running;
        let gap = u16::from(i == running && i > app.top);
        if results.bottom().saturating_sub(y) < 2 + u16::from(heading) + gap {
            break; // Never draw an orphan heading or half a session.
        }
        y += gap;
        if heading {
            let (label, count, style) = if i < running {
                ("Running", running, accent)
            } else {
                ("History", app.positions.len() - running, quiet)
            };
            let count = format!("{label} · {count}");
            let inset = u16::from(results.width > label.width() as u16);
            let width = results.width - inset;
            let title = if count.width() <= usize::from(width) {
                count
            } else {
                label.into()
            };
            text(
                frame,
                results.x + inset,
                y,
                width,
                Line::styled(title, style),
            );
            y += 1;
        }
        let row = app.rows[at];
        let Some(title) = app.row_title(row) else {
            continue;
        };
        let (cwd, state) = match row {
            crate::Row::Session(i, _) => {
                let session = &app.sessions[i];
                (
                    &session.cwd,
                    app.active_window(&session.file.path).map(|w| w.state),
                )
            }
            crate::Row::Live(i, _) => (&app.live[i].cwd, Some(app.live[i].state)),
            _ => continue,
        };
        let selected = i == app.selected;
        if selected {
            popup_selection(
                frame,
                Rect::new(results.x, y, results.width, 2),
                app.colors,
                !searching,
            );
        }
        let mark = popup_marker(selected, app.colors);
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
        let room = results.width.saturating_sub(4);
        let dir = display_directory(cwd);
        text(
            frame,
            results.x + 4,
            y + 1,
            room,
            Line::from(vec![
                Span::styled("• ", project_style(app.colors, cwd)),
                Span::styled(truncate(&dir, room.saturating_sub(2).into()), quiet),
            ]),
        );
        y += 2;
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

fn draw_preview(frame: &mut Frame, app: &mut App, area: Rect, accent: Style, quiet: Style) {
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
        text(
            frame,
            x,
            area.y + 1,
            width,
            Line::styled(truncate(&display_directory(cwd), width.into()), quiet),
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
    let notice = if app.preview.is_some() {
        "No messages to preview."
    } else if let Some(window) = live.filter(|w| w.file.is_none()) {
        if window.path.as_os_str().is_empty() {
            "No session file yet."
        } else {
            "Session file not found."
        }
    } else {
        "Loading preview…"
    };
    let body_area = Rect::new(x, y, width, area.bottom() - y);
    if let Some(preview) = &app.preview {
        if app.preview_layout.width != width {
            app.preview_layout = PreviewLayout::latest(preview, app.colors, width);
        }
        if let Some(entry) = app.preview_layout.entries.first() {
            frame.render_widget(&entry.body, body_area);
            return;
        }
    }
    frame.render_widget(
        Paragraph::new(notice)
            .style(quiet)
            .wrap(Wrap { trim: true }),
        body_area,
    );
}

fn display_directory(cwd: &Path) -> String {
    let path = std::env::home_dir()
        .and_then(|home| cwd.strip_prefix(home).ok())
        .map_or_else(
            || cwd.to_path_buf(),
            |rest| {
                if rest.as_os_str().is_empty() {
                    "~".into()
                } else {
                    Path::new("~").join(rest)
                }
            },
        );
    crate::session::single_line(&path.to_string_lossy())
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
                "/ Search · ↑/↓ or j/k Browse · Enter Switch · Esc Close",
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
    use ratatui::style::Color;

    #[test]
    fn panes_share_a_border_and_only_the_selected_session_has_a_background() {
        use crate::{
            Switcher,
            tmux::{ActiveWindow, WindowState},
        };
        use ratatui::{Terminal, backend::TestBackend};
        let windows = ["First", "Second"]
            .into_iter()
            .enumerate()
            .map(|(i, title)| {
                (
                    std::path::PathBuf::new(),
                    ActiveWindow {
                        id: format!("@{i}"),
                        entered: 0,
                        state: WindowState::Idle,
                        cwd: "/work/example".into(),
                        title: title.into(),
                    },
                )
            })
            .collect();
        let mut app = App::new(None, None, windows);
        app.switcher = Some(Switcher::default());
        app.colors = true;
        app.rebuild_rows();
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 2)].symbol(), "├");
        assert_eq!(buffer[(23, 2)].symbol(), "┤");
        assert_eq!(buffer[(0, 10)].symbol(), "╰");
        assert_eq!(buffer[(5, 4)].symbol(), "F");
        assert_eq!(buffer[(5, 5)].symbol(), "•");
        assert_eq!(buffer[(7, 5)].symbol(), "/");
        assert_eq!(buffer[(7, 5)].fg, MUTED);
        assert_eq!(buffer[(5, 6)].symbol(), "S");
        assert_eq!(buffer[(5, 7)].symbol(), "•");
        for y in [4, 5] {
            assert_eq!(buffer[(1, y)].bg, super::super::POPUP_SELECTED);
        }
        for (x, y) in [(2, 1), (5, 3), (5, 6), (5, 7), (25, 2)] {
            assert_eq!(buffer[(x, y)].bg, Color::Reset);
        }
    }

    #[test]
    fn running_and_history_headings_follow_filtering_and_scrolling() {
        use crate::{
            Switcher,
            session::{FileKey, Session},
            tmux::{ActiveWindow, WindowState},
        };
        use ratatui::{Terminal, backend::TestBackend};
        let saved = |title: &str| Session {
            file: FileKey {
                path: format!("{title}.jsonl").into(),
                modified: std::time::SystemTime::UNIX_EPOCH,
                size: 0,
            },
            cwd: "/work/example".into(),
            title: title.into(),
        };
        let running = saved("Active");
        let windows = vec![(
            running.file.path.clone(),
            ActiveWindow {
                id: "@1".into(),
                entered: 0,
                state: WindowState::Idle,
                cwd: running.cwd.clone(),
                title: running.title.clone(),
            },
        )];
        let mut app = App::new(None, None, windows);
        app.switcher = Some(Switcher::default());
        app.sessions = vec![saved("Past"), running];
        app.rebuild_rows();
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let left_line = |buf: &ratatui::buffer::Buffer, y: u16| {
            (1..buf.area.width * 2 / 5 - 1)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        };
        let buf = terminal.backend().buffer();
        assert_eq!(left_line(buf, 3).trim(), "Running · 1");
        assert!(left_line(buf, 4).contains("Active"));
        assert!(left_line(buf, 6).trim().is_empty());
        assert_eq!(left_line(buf, 7).trim(), "History · 1");
        assert!(left_line(buf, 8).contains("Past"));

        let mut narrow = Terminal::new(TestBackend::new(24, 9)).unwrap();
        narrow.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(left_line(narrow.backend().buffer(), 6).trim().is_empty());
        app.move_to(1);
        narrow.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(left_line(narrow.backend().buffer(), 3).trim(), "History");
        assert_eq!(narrow.backend().buffer()[(1, 4)].symbol(), ">");

        app.switcher.as_mut().unwrap().query = "past".into();
        app.rebuild_rows();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(left_line(buf, 3).trim(), "History · 1");
        assert!(left_line(buf, 4).contains("Past"));
        assert_eq!(app.positions.len(), 1);
    }

    #[test]
    fn all_frame_edges_are_titleless_and_the_same_color_in_both_modes() {
        use crate::Switcher;
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = App::new(None, None, vec![]);
        app.colors = true;
        let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
        for searching in [false, true] {
            app.switcher = Some(Switcher {
                searching,
                ..Switcher::default()
            });
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let buf = terminal.backend().buffer();
            for y in [0, 2, 10] {
                for x in 1..23 {
                    assert_eq!(buf[(x, y)].symbol(), "─");
                    assert_eq!(buf[(x, y)].fg, RULE);
                }
            }
            for y in [0, 10] {
                for x in 26..59 {
                    assert_eq!(buf[(x, y)].symbol(), "─");
                    assert_eq!(buf[(x, y)].fg, RULE);
                }
            }
            for (x, y) in [(0, 1), (0, 2), (23, 2), (23, 6), (25, 6), (59, 6)] {
                assert_eq!(buf[(x, y)].fg, RULE);
            }
        }
    }

    #[test]
    fn footer_drops_whole_hints_and_preserves_escape() {
        for (width, expected) in [
            (
                55,
                "/ Search · ↑/↓ or j/k Browse · Enter Switch · Esc Close",
            ),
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
