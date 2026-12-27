use super::{close, ctrl, key};
use crate::{tmux, ui};
use crossterm::event::{self, KeyCode};
use ratatui::{
    DefaultTerminal, Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const REFRESH: Duration = Duration::from_secs(1);
const FIRST_ROW: u16 = 3;
const ENTRY_PREFIX: usize = 5;

struct Entry {
    name: OsString,
    directory: bool,
}

struct Workspace {
    path: PathBuf,
    entries: Vec<Entry>,
    selected: usize,
    top: usize,
    modified: Option<SystemTime>,
    status: Option<io::Error>,
}

fn entry_icon(entry: &Entry) -> &'static str {
    if entry.name == ".." {
        return "\u{f148}";
    }
    if entry.directory {
        return "\u{f07b}";
    }
    match Path::new(&entry.name)
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("md" | "markdown") => "\u{f48a}",
        Some("rs") => "\u{e7a8}",
        Some("py") => "\u{e606}",
        Some("js" | "mjs" | "jsx") => "\u{e60c}",
        Some("ts" | "tsx") => "\u{e628}",
        Some("json" | "toml" | "yaml" | "yml") => "\u{e60b}",
        Some("png" | "jpg" | "jpeg" | "svg" | "gif" | "webp") => "\u{f03e}",
        _ => "\u{f15b}",
    }
}

impl Workspace {
    fn new(path: PathBuf) -> Self {
        let mut view = Self {
            path: path.clone(),
            entries: Vec::new(),
            selected: 0,
            top: 0,
            modified: None,
            status: None,
        };
        view.open(path, None);
        view
    }

    fn read(path: &Path) -> io::Result<Vec<Entry>> {
        let mut entries: Vec<_> = fs::read_dir(path)?
            .filter_map(Result::ok)
            .map(|entry| {
                let directory = entry
                    .file_type()
                    .is_ok_and(|kind| kind.is_dir() || kind.is_symlink() && entry.path().is_dir());
                Entry {
                    name: entry.file_name(),
                    directory,
                }
            })
            .collect();
        entries.sort_unstable_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.name.cmp(&b.name))
        });
        if path.parent().is_some() {
            entries.insert(
                0,
                Entry {
                    name: "..".into(),
                    directory: true,
                },
            );
        }
        Ok(entries)
    }

    fn open(&mut self, path: PathBuf, preserve: Option<OsString>) {
        let modified = modified(&path);
        match Self::read(&path) {
            Ok(entries) => {
                let first = usize::from(path.parent().is_some() && entries.len() > 1);
                self.selected = preserve
                    .and_then(|name| entries.iter().position(|entry| entry.name == name))
                    .unwrap_or(first);
                if self.path != path {
                    self.top = 0;
                }
                self.entries = entries;
                self.path = path;
                self.modified = modified;
                self.status = None;
            }
            Err(error) => {
                if self.path == path {
                    self.entries.clear();
                    self.selected = 0;
                    self.top = 0;
                    self.modified = modified;
                }
                self.status = Some(error);
            }
        }
    }

    fn parent(&mut self) {
        if let Some(parent) = self.path.parent() {
            self.open(
                parent.to_owned(),
                self.path.file_name().map(OsStr::to_owned),
            );
        }
    }

    fn enter(&mut self) {
        if let Some(entry) = self
            .entries
            .get(self.selected)
            .filter(|entry| entry.directory)
        {
            if entry.name == ".." {
                self.parent();
            } else {
                self.open(self.path.join(&entry.name), None);
            }
        }
    }

    fn draw(&self, frame: &mut Frame, colors: bool) {
        let area = ui::draw_left_drawer(frame, colors);
        let x = area.x + 1;
        let width = area.width.saturating_sub(2);
        if width < 6 || area.height <= FIRST_ROW + 1 {
            return;
        }
        let room = usize::from(width);
        let quiet = ui::color(colors, ui::MUTED);
        ui::text(
            frame,
            x,
            0,
            width,
            Line::styled("Workspace", Style::default().add_modifier(Modifier::BOLD)),
        );
        let path = std::env::home_dir()
            .and_then(|home| self.path.strip_prefix(home).ok())
            .map_or_else(
                || display(self.path.as_os_str()),
                |path| display(Path::new("~").join(path).as_os_str()),
            );
        ui::text(
            frame,
            x,
            1,
            width,
            Line::styled(path_tail(&path, room), quiet),
        );
        let capacity = usize::from(area.height - FIRST_ROW - 1);
        for (i, entry) in self
            .entries
            .iter()
            .enumerate()
            .skip(self.top)
            .take(capacity)
        {
            let y = FIRST_ROW + (i - self.top) as u16;
            let selected = i == self.selected;
            let style = if selected {
                if colors {
                    frame.buffer_mut().set_style(
                        Rect::new(x, y, width, 1),
                        Style::default().bg(ui::SELECTED_BG),
                    );
                }
                ui::color(colors, ui::SELECTED_TEXT).add_modifier(Modifier::BOLD)
            } else if entry.directory {
                Style::default()
            } else {
                quiet
            };
            let mut name = display(&entry.name);
            if entry.directory {
                name.push('/');
            }
            ui::text(
                frame,
                x,
                y,
                width,
                Line::from(vec![
                    Span::styled(if selected { "> " } else { "  " }, style),
                    Span::styled(
                        // Kitty can borrow adjacent space cells for a wide Nerd Font glyph.
                        // Keep both padding cells styled like the icon in either row state.
                        format!("{}  ", entry_icon(entry)),
                        ui::color(
                            colors,
                            if entry.directory {
                                Color::Rgb(163, 185, 207)
                            } else {
                                ui::MUTED
                            },
                        ),
                    ),
                    Span::styled(ui::truncate(&name, room - ENTRY_PREFIX), style),
                ]),
            );
        }
        if self.status.is_none()
            && self.entries.len() == usize::from(self.path.parent().is_some())
            && self.entries.len() < capacity
        {
            ui::text(
                frame,
                x + 2,
                FIRST_ROW + self.entries.len() as u16,
                width - 2,
                Line::styled("Empty directory", quiet),
            );
        }
        let can_enter = self
            .entries
            .get(self.selected)
            .is_some_and(|entry| entry.directory);
        let hint = if can_enter && room >= 21 {
            "Enter In · h Up · Esc"
        } else if can_enter {
            "Enter In · h Up"
        } else {
            "h Up · Esc"
        };
        let (footer, style) = self.status.as_ref().map_or_else(
            || (hint.into(), quiet),
            |error| {
                (
                    format!("Cannot read: {}", error.kind()),
                    ui::color(colors, Color::LightRed),
                )
            },
        );
        ui::text(
            frame,
            x,
            area.height - 1,
            width,
            Line::styled(ui::truncate(&footer, room), style),
        );
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

fn display(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect()
}

fn path_tail(path: &str, width: usize) -> String {
    if path.width() <= width {
        return path.to_owned();
    }
    let mut remaining = width.saturating_sub(1);
    let mut start = path.len();
    for (offset, ch) in path.char_indices().rev() {
        let Some(rest) = remaining.checked_sub(ch.width().unwrap_or(0)) else {
            break;
        };
        remaining = rest;
        start = offset;
    }
    format!("…{}", &path[start..])
}

pub(super) fn run(terminal: &mut DefaultTerminal, pane: &str) -> io::Result<()> {
    let colors = std::env::var_os("NO_COLOR").is_none();
    let mut view = Workspace::new(std::env::current_dir()?);
    let mut refresh = Instant::now();
    let mut redraw = true;
    loop {
        if refresh.elapsed() >= REFRESH {
            refresh = Instant::now();
            if modified(&view.path) != view.modified {
                view.open(
                    view.path.clone(),
                    view.entries
                        .get(view.selected)
                        .map(|entry| entry.name.clone()),
                );
                redraw = true;
            }
        }
        if redraw {
            let visible = usize::from(terminal.size()?.height.saturating_sub(FIRST_ROW + 1));
            view.top = ui::scroll_top(view.top, view.selected, visible);
            terminal.draw(|frame| view.draw(frame, colors))?;
            redraw = false;
        }
        if !event::poll(REFRESH.saturating_sub(refresh.elapsed()))? {
            continue;
        }
        let input = event::read()?;
        if matches!(input, event::Event::Resize(..)) {
            redraw = true;
            continue;
        }
        let Some(input) = key(input) else { continue };
        if ctrl(input, 'q') {
            return tmux::back_to_picker(pane);
        }
        if close(input, 'e') {
            return Ok(());
        }
        if !input.modifiers.is_empty() {
            continue;
        }
        match input.code {
            KeyCode::Char('q') => return Ok(()),
            KeyCode::Up | KeyCode::Char('k') => view.selected = view.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                view.selected = (view.selected + 1).min(view.entries.len().saturating_sub(1))
            }
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => view.parent(),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => view.enter(),
            _ => continue,
        }
        redraw = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_one_level_and_only_enters_directories() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        fs::create_dir(&child).unwrap();
        fs::write(root.path().join("README.md"), "untouched").unwrap();
        fs::write(child.join("nested"), "").unwrap();
        let mut view = Workspace::new(root.path().into());
        let names: Vec<_> = view
            .entries
            .iter()
            .map(|entry| entry.name.to_str().unwrap())
            .collect();
        assert_eq!(names, ["..", "child", "README.md"]);
        view.enter();
        assert_eq!(view.path, child);
        assert_eq!(view.entries[view.selected].name, "nested");
        view.enter();
        assert_eq!(view.path, child);
        view.parent();
        assert_eq!(view.path, root.path());
        assert_eq!(view.entries[view.selected].name, "child");
    }

    #[test]
    fn file_icon_and_its_padding_keep_the_same_style_when_selection_moves() {
        use ratatui::{Terminal, backend::TestBackend};
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("README.md"), "").unwrap();
        let mut view = Workspace::new(root.path().into());
        let mut terminal = Terminal::new(TestBackend::new(34, 12)).unwrap();
        for selected in [1, 0, 1] {
            view.selected = selected;
            terminal.draw(|frame| view.draw(frame, true)).unwrap();
            let buf = terminal.backend().buffer();
            let y = FIRST_ROW + 1;
            let icon = &buf[(3, y)];
            assert_eq!(icon.symbol(), "\u{f48a}");
            assert_eq!(
                icon.bg,
                if selected == 1 {
                    ui::SELECTED_BG
                } else {
                    Color::Reset
                }
            );
            for x in 4..6 {
                let pad = &buf[(x, y)];
                assert_eq!(pad.symbol(), " ");
                assert_eq!(
                    (pad.fg, pad.bg, pad.modifier),
                    (icon.fg, icon.bg, icon.modifier)
                );
            }
            assert_eq!(buf[(6, y)].symbol(), "R");
        }
    }

    #[test]
    fn long_paths_keep_the_directory_name_without_splitting_wide_text() {
        assert_eq!(path_tail("~/work/目录", 5), "…目录");
        assert_eq!(display(OsStr::new("x\ny")), "x�y");
    }
}
