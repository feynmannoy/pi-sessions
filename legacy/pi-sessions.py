#!/usr/bin/env python3
import argparse
import curses
import json
import os
import re
import shutil
import subprocess
import sys
import unicodedata
from collections import Counter
from contextlib import suppress
from datetime import datetime
from functools import lru_cache
from pathlib import Path
from time import time


BACK_EXTENSION = Path(__file__).resolve().parents[1] / "extensions" / "back.ts"
CONTROL = re.compile(r"[\x00-\x08\x0b-\x1f\x7f-\x9f]")
FENCE = re.compile(r" {0,3}(`{3,}|~{3,})(.*)")
HEADING = re.compile(r" {0,3}#{1,6} +(.+?)(?: +#+ *)?$")
LIST_ITEM = re.compile(r"( *)([-*+]|\d{1,9}[.)]) +(.+)")
QUOTE = re.compile(r" {0,3}> ?(.*)")
INLINE = re.compile(
    r"`[^`]+`|\*\*(?=\S).+?(?<=\S)\*\*|(?<!\w)__(?=\S).+?(?<=\S)__(?!\w)"
    r"|(?<![\\*])\*(?![\s*])[^*]+?(?<![\s\\])\*(?!\*)"
    r"|(?<![\w\\])_(?![\s_]).+?(?<![\s\\])_(?!\w)"
)
TABLE_PIPE = re.compile(r"(?<!\\)\|")
TABLE_RULE = re.compile(r":?-{3,}:?")
ITALIC = getattr(curses, "A_ITALIC", 0)
ENTER = ("\n", "\r", curses.KEY_ENTER)
SESSION_INFO = re.compile(rb'^\s*\{\s*"type"\s*:\s*"session_info"')
USER_ROLE = re.compile(rb'"role"\s*:\s*"user"')
SKILL_TAG = re.compile(r'^<skill name="([^"\n]+)" location="[^"\n]+">(?=\n|$)')
SKILL_END = re.compile(r'^</skill> *$', re.MULTILINE)
DATE_COLORS = {"today": (109, curses.COLOR_GREEN), "week": (187, curses.COLOR_YELLOW), "older": (248, curses.COLOR_WHITE)}
PROJECT_COLORS = ((153, curses.COLOR_CYAN), (151, curses.COLOR_GREEN),
                  (182, curses.COLOR_MAGENTA), (223, curses.COLOR_YELLOW))


def parse(line):
    try:
        entry = json.loads(line)
    except ValueError:
        return {}
    return entry if isinstance(entry, dict) else {}


def session_root(override):
    root = override or os.environ.get("PI_CODING_AGENT_SESSION_DIR")
    if not root:
        agent = Path(os.environ.get("PI_CODING_AGENT_DIR") or "~/.pi/agent").expanduser()
        try:
            root = parse((agent / "settings.json").read_bytes()).get("sessionDir")
        except OSError:
            pass
        root = root or agent / "sessions"
    return Path(root).expanduser().resolve()


def content_text(content):
    if isinstance(content, str):
        return content
    parts = []
    for block in content or []:
        kind = block.get("type")
        if kind == "text":
            parts.append(block.get("text", ""))
        elif kind == "image":
            parts.append("[Image]")
    return "\n".join(parts)


def skill_summary(text):
    tag = SKILL_TAG.match(text)
    if not tag:
        return None, text
    tail = text[tag.end():]
    if closing := SKILL_END.search(tail):
        tail = tail[closing.end():]
    return f"Skill · {tag[1]}", tail.lstrip("\n")


def metadata(path):
    with path.open("rb") as file:
        header = parse(file.readline())
        if header.get("type") != "session" or not header.get("cwd"):
            return None
        first_prompt = name = ""
        for line in file:
            if SESSION_INFO.match(line):
                entry = parse(line)
                if entry:
                    name = entry.get("name") or ""
            elif not first_prompt and USER_ROLE.search(line):
                entry = parse(line)
                message = entry.get("message", {})
                if message.get("role") == "user":
                    first_prompt = content_text(message.get("content"))
        return header["cwd"], name or first_prompt or "Untitled session"


def scan(root):
    sessions = []
    for path in root.rglob("*.jsonl"):
        try:
            mtime = path.stat().st_mtime
            info = metadata(path)
        except OSError:
            continue
        if info:
            cwd, title = info
            sessions.append((mtime, path, cwd, title))
    return sorted(sessions, reverse=True)


def branch(entries):
    if not entries or not entries[-1].get("id"):
        return entries  # Legacy linear sessions.
    by_id = {entry.get("id"): entry for entry in entries if entry.get("id")}
    path = []
    entry = entries[-1]
    while entry:
        path.append(entry)
        by_id.pop(entry["id"], None)
        entry = by_id.get(entry.get("parentId"))
    return path[::-1]


def conversation(path):
    try:
        with path.open("rb") as file:
            header = parse(file.readline())
            entries = branch([entry for line in file if (entry := parse(line))])
    except OSError:
        return [("notice", "Session file unavailable.")]
    if header.get("type") != "session":
        return [("notice", "Session file unavailable.")]
    messages = []
    tools = Counter()

    def flush_tools():
        if tools:
            summary = " · ".join(f"{name} ×{count}" if count > 1 else name for name, count in tools.items())
            messages.append(("tools", f"Tools  {summary}"))
            tools.clear()

    for entry in entries:
        if entry.get("type") != "message":
            continue
        message = entry.get("message", {})
        role, content = message.get("role"), message.get("content")
        if role not in ("user", "assistant"):
            continue
        body = CONTROL.sub("", content_text(content)).strip("\n")
        if body.strip():
            flush_tools()
            messages.append((role, body))
        if role == "assistant" and isinstance(content, list):
            for block in content:
                if block.get("type") == "toolCall":
                    name = " ".join(CONTROL.sub("", block.get("name") or "tool").split())
                    tools[name or "tool"] += 1
    flush_tools()
    return messages[-16:] or [("notice", "No messages to preview.")]


def inline_spans(text, style=0):
    position = 0
    for match in INLINE.finditer(text):
        if (start := match.start()) > position:
            yield text[position:start], style
        markup = match[0]
        if markup.startswith("`"):
            yield markup[1:-1], style | curses.A_UNDERLINE
        elif markup.startswith(("**", "__")):
            yield markup[2:-2], style | curses.A_BOLD
        else:
            yield markup[1:-1], style | ITALIC
        position = match.end()
    if position < len(text):
        yield text[position:], style


def wrapped_spans(spans, width, prefix="", hanging=None, literal=False):
    spans = list(spans)
    text = "".join(part for part, _ in spans)
    ranges = []
    end = 0
    for part, style in spans:
        ranges.append((end, end + len(part), style))
        end += len(part)
    if not text:
        yield [(prefix, 0)] if prefix else []
        return
    start = 0
    while start < len(text):
        lead, cells = fit(prefix, width - 2)
        chunk, _ = fit(text[start:], width - cells)
        end = start + len(chunk)
        if not literal and end < len(text) and not text[end].isspace() and chunk[-1].isascii() and text[end].isascii():
            # Prefer a word boundary for Latin text; CJK can wrap between characters.
            space = chunk.rfind(" ")
            if space > 0 and chunk[:space].strip():
                end = start + space
        row = [(lead, 0)] if lead else []
        row.extend((text[max(start, left):min(end, right)], style)
                   for left, right, style in ranges if left < end and right > start)
        yield row
        start = end
        if not literal:
            while start < len(text) and text[start].isspace():
                start += 1
        if hanging is not None:
            prefix = hanging


def table_cells(line):
    cells = TABLE_PIPE.split(line.strip())
    if len(cells) == 1:
        return []
    if not cells[0]:
        cells = cells[1:]
    if cells and not cells[-1]:
        cells.pop()
    return [cell.strip().replace(r"\|", "|") for cell in cells]


def read_table(lines, start):
    header = table_cells(lines[start])
    rules = table_cells(lines[start + 1])
    if not header or len(header) != len(rules) or not all(TABLE_RULE.fullmatch(rule) for rule in rules):
        return None
    body = [header]
    end = start + 2
    while end < len(lines):
        line = lines[end]
        cells = table_cells(line)
        if len(cells) != len(header) or FENCE.fullmatch(line):
            break
        body.append(cells)
        end += 1
    return body, rules, end


def table_rows(body, rules, width, source):
    size = len(rules)
    widths = [2] * size
    styled = []
    for index, row in enumerate(body):
        cells = [list(inline_spans(cell, 0 if index else curses.A_BOLD)) for cell in row]
        styled.append(cells)
        for column, spans in enumerate(cells):
            _, length = fit("".join(text for text, _ in spans), width)
            widths[column] = max(widths[column], length)
    limits = [min(4, value) for value in widths]
    content_width = width - 3 * (size - 1)
    if sum(limits) > content_width:
        for line in source:
            yield from wrapped_spans([(line, 0)], width, literal=True)
        return
    excess = sum(widths) - content_width
    for _ in range(excess):
        column = max((i for i in range(size) if widths[i] > limits[i]), key=widths.__getitem__)
        widths[column] -= 1
    for index, cells in enumerate(styled):
        wrapped = [list(wrapped_spans(cell, w)) for cell, w in zip(cells, widths)]
        for row in range(max(map(len, wrapped))):
            spans = []
            for column, (lines, w, rule) in enumerate(zip(wrapped, widths, rules)):
                piece = lines[row] if row < len(lines) else []
                _, used = fit("".join(text for text, _ in piece), w)
                space = w - used
                before = (space // 2 if rule.startswith(":") else space) if rule.endswith(":") else 0
                if column:
                    spans.append((" │ ", curses.A_DIM))
                if before:
                    spans.append((" " * before, 0))
                spans.extend(piece)
                if column < size - 1 and space > before:
                    spans.append((" " * (space - before), 0))
            yield spans
        if index == 0:
            yield [("─┼─".join("─" * w for w in widths), curses.A_DIM)]


def markdown_rows(body, width):
    fence = ""
    lines = body.expandtabs(4).splitlines()
    table_end = 0
    for index, line in enumerate(lines):
        if index < table_end:
            continue
        marker = FENCE.fullmatch(line)
        if fence:
            if marker and marker[1].startswith(fence) and not marker[2].strip():
                fence = ""
                continue
            spans = wrapped_spans([(line, 0)], width, "  ", literal=True)
        elif marker and (marker[1][0] == "~" or "`" not in marker[2]):
            fence = marker[1]
            continue
        elif heading := HEADING.fullmatch(line):
            spans = wrapped_spans(inline_spans(heading[1], curses.A_BOLD), width)
        elif item := LIST_ITEM.fullmatch(line):
            bullet = "•" if item[2] in "-+*" else item[2]
            prefix = f"{item[1]}{bullet} "
            spans = wrapped_spans(inline_spans(item[3]), width, prefix, " " * len(prefix))
        elif quote := QUOTE.fullmatch(line):
            spans = wrapped_spans(inline_spans(quote[1]), width, "│ ")
        elif "|" in line and index + 1 < len(lines) and (table := read_table(lines, index)):
            data, rules, table_end = table
            spans = table_rows(data, rules, width, lines[index:table_end])
        elif line.lstrip().startswith("|"):
            spans = wrapped_spans([(line, 0)], width, literal=True)
        else:
            spans = wrapped_spans(inline_spans(line), width)
        yield from spans


@lru_cache(maxsize=24)
def preview(path, _mtime, width):
    rows = []
    for kind, body in conversation(path):
        if kind in ("user", "assistant"):
            rows.append((kind, [("You" if kind == "user" else "Pi", curses.A_BOLD)]))
            if kind == "user":
                skill, body = skill_summary(body)
                if skill:
                    rows.extend(("code", row) for row in wrapped_spans([(skill, curses.A_BOLD)], width))
                    if body:
                        rows.append(("body", []))
            truncated = len(body) > 8000
            rows.extend(("body", row) for row in markdown_rows(body[:8000], width))
            if truncated:
                rows.append(("notice", [("… Open in Pi for the rest.", curses.A_DIM)]))
        else:
            rows.append((kind, [(body, curses.A_DIM)]))
        rows.append(("body", []))
    return rows[:-1]


def fit(text, limit):
    end = used = 0
    for char in text:
        cells = 0 if unicodedata.combining(char) else 2 if unicodedata.east_asian_width(char) in ("W", "F") else 1
        if used + cells > limit:
            break
        used += cells
        end += 1
    return text[:end], used


def single_line(text):
    return " ".join(CONTROL.sub("", text).split())


def draw(screen, row, col, limit, text, style=0):
    text, cells = fit(CONTROL.sub("", text).expandtabs(4), limit)
    if text:
        with suppress(curses.error):
            screen.addstr(row, col, text, style)
    return cells


def session_label(title):
    skill, _ = skill_summary(title)
    return single_line(skill or title)


def grouped_rows(sessions):
    recent, older = [], {}
    now = time()
    for session in sessions:
        if now - session[0] < 86400:
            recent.append(session)
        else:
            older.setdefault(session[2], []).append(session)

    names = {cwd: Path(cwd).name or cwd for cwd in older}
    counts = Counter(names.values())
    groups = [("Within 24h", "today", recent)] if recent else []
    for cwd in sorted(older, key=lambda path: (names[path].casefold(), path.casefold(), path)):
        name = names[cwd] if counts[names[cwd]] == 1 else cwd
        groups.append((f"Older · {single_line(name)}", "older", older[cwd]))

    ordered, rows, positions = [], [], []
    for heading, group_color, members in groups:
        if rows:
            rows.append((None, "", "", ""))
        rows.append((None, heading, "", group_color))
        for session in members:
            mtime, _, cwd, title = session
            age = (now - mtime) / 86400
            bucket = "today" if age < 1 else "week" if age < 7 else "older"
            index = len(ordered)
            ordered.append(session)
            positions.append(len(rows))
            rows.append((index, session_label(title), "", bucket))
            stamp = datetime.fromtimestamp(mtime).strftime("%H:%M" if bucket == "today" else "%b %d")
            rows.append((index, single_line(Path(cwd).name or cwd), stamp, bucket))
    return ordered, rows, positions


def terminal_styles():
    if not curses.has_colors():
        return {}
    with suppress(curses.error):
        curses.use_default_colors()
    if os.environ.get("NO_COLOR"):
        return {}
    extended = curses.COLORS >= 256
    selection = 236 if extended else curses.COLOR_BLUE
    palette = {
        "chrome": (250, curses.COLOR_WHITE),
        "user": (116, curses.COLOR_CYAN),
        "assistant": (151, curses.COLOR_GREEN),
        "code": (189, curses.COLOR_MAGENTA),
        **DATE_COLORS,
    }
    projects = {f"project_{index}": colors for index, colors in enumerate(PROJECT_COLORS)}
    pairs = [(name, colors[0 if extended else 1], -1) for name, colors in {**palette, **projects}.items()]
    pairs.append(("selected", 252 if extended else curses.COLOR_WHITE, selection))
    pairs.extend((f"selected_{name}", colors[0] if extended else curses.COLOR_WHITE, selection)
                 for name, colors in {**DATE_COLORS, **projects}.items())
    styles = {}
    with suppress(curses.error):
        for number, (name, foreground, background) in enumerate(pairs, 1):
            curses.init_pair(number, foreground, background)
            styles[name] = curses.color_pair(number)
    return styles


def draw_dialog(screen, title, lines, actions, entry=None):
    height, width = screen.getmaxyx()
    dialog_width = min(64, width - 4)
    dialog_height = 6 + len(lines) + (entry is not None)
    top, left = (height - dialog_height) // 2, (width - dialog_width) // 2
    dialog = screen.derwin(dialog_height, dialog_width, top, left)
    dialog.bkgd(" ", curses.A_NORMAL)
    dialog.erase()
    edge = "─" * (dialog_width - 2)
    draw(dialog, 0, 0, dialog_width, f"┌{edge}┐")
    draw(dialog, dialog_height - 1, 0, dialog_width, f"└{edge}┘")
    for row in range(1, dialog_height - 1):
        draw(dialog, row, 0, 1, "│")
        draw(dialog, row, dialog_width - 1, 1, "│")
    inner_width = dialog_width - 4
    draw(dialog, 1, 2, inner_width, title, curses.A_BOLD)
    for row, label in enumerate(lines, 3):
        compact, _ = fit(label, inner_width)
        if compact != label:
            compact = fit(label, inner_width - 1)[0] + "…"
        draw(dialog, row, 2, inner_width, compact)
    if entry is not None:
        field = entry
        limit = inner_width - len("Name: ") - 1
        while fit(field, limit)[0] != field:
            field = field[1:]
        row = 3 + len(lines)
        cells = draw(dialog, row, 2, inner_width, f"Name: {field}")
        screen.move(top + row, left + 2 + cells)
    draw(dialog, dialog_height - 2, 2, inner_width, actions)
    dialog.syncup()


def picker(screen, root, command, previous, status, project_slots, marked):
    with suppress(curses.error):
        curses.curs_set(0)
    if hasattr(curses, "set_escdelay"):
        curses.set_escdelay(35)
    styles = terminal_styles()

    sessions, rows, positions = [], [], []
    index = top = offset = 0

    def refresh(selected):
        nonlocal sessions, rows, positions, index, offset
        sessions = scan(root)
        for directory in sorted({session[2] for session in sessions} - project_slots.keys()):
            project_slots[directory] = len(project_slots) % len(PROJECT_COLORS)
        sessions, rows, positions = grouped_rows(sessions)
        marked.intersection_update(session[1] for session in sessions)
        fallback = max(0, min(index, len(sessions) - 1))
        index = next((i for i, item in enumerate(sessions) if item[1] == selected), fallback)
        offset = 0

    refresh(previous)
    dialog = ""
    name = ""
    targets = []
    pending_g = False
    while True:
        height, width = screen.getmaxyx()
        screen.erase()
        item = sessions[index] if sessions else None
        if height < 9 or width < 50:
            draw(screen, 0, 0, width, "Terminal too small (minimum 50 × 9). Esc quits.")
        else:
            divider = min(52, max(22, width * 2 // 5))
            right = divider + 3
            preview_width = width - right - 2
            available = height - 5
            footer = "Space Mark  a New  r Rename  d Trash  j/k Move"
            if width >= 76:
                footer += "  o/l/Enter Open"
            if width >= 88:
                footer += "  gg/G Top/End"
            if width >= 112:
                footer += "  PgUp/PgDn Preview  Esc Quit"
            if width >= 132:
                footer += "  ^U/^D Half page"
            heading_style = curses.A_BOLD | styles.get("chrome", 0)
            heading = f"Pi sessions [{len(marked)}]" if marked else "Pi sessions"
            draw(screen, 0, 2, divider - 3, heading, heading_style)
            title = "Preview / " if item else "Preview"
            used = draw(screen, 0, right, preview_width, title, heading_style)
            if item:
                project = single_line(Path(item[2]).name or item[2])
                project_style = styles.get(f"project_{project_slots[item[2]]}", 0)
                draw(screen, 0, right + used, preview_width - used, project, curses.A_BOLD | project_style)
            screen.hline(1, 0, curses.ACS_HLINE, width)
            screen.vline(2, divider, curses.ACS_VLINE, height - 4)
            screen.hline(height - 2, 0, curses.ACS_HLINE, width)
            draw(screen, height - 1, 2, width - 3, status or footer)
            if item:
                position = positions[index]
                top = max(0, min(top, position - 1))
                top = max(top, position + 2 - available)
                for y, (owner, label, stamp, bucket) in enumerate(rows[top:top + available], 2):
                    if owner is None:
                        draw(screen, y, 2, divider - 4, label, curses.A_BOLD | styles.get(bucket, 0))
                        continue
                    selected = owner == index
                    selection_style = styles.get("selected", 0) if selected else 0
                    if selection_style:
                        screen.chgat(y, 1, divider - 2, selection_style)
                    if stamp:
                        x = divider - 3 - len(stamp)
                        date_style = styles.get(f"selected_{bucket}" if selected else bucket, selection_style)
                        draw(screen, y, x, len(stamp), stamp, date_style)
                        draw(screen, y, 4, x - 5, label, selection_style if selected else curses.A_DIM)
                    else:
                        slot = project_slots[sessions[owner][2]]
                        color = styles.get(f"{'selected_' if selected else ''}project_{slot}", selection_style)
                        if selected:
                            draw(screen, y, 1, 1, ">", curses.A_BOLD | selection_style)
                        if sessions[owner][1] in marked:
                            draw(screen, y, 2, 1, "*", curses.A_BOLD | color)
                        draw(screen, y, 4, divider - 6, label, curses.A_BOLD | color)
                body = preview(item[1], item[0], preview_width)
                offset = min(offset, max(0, len(body) - available))
                for y, (kind, spans) in enumerate(body[offset:offset + available], 2):
                    col = right
                    for text, attr in spans:
                        color = styles.get(kind, 0)
                        if attr & curses.A_UNDERLINE and (code_style := styles.get("code", 0)):
                            color, attr = code_style, attr & ~curses.A_UNDERLINE
                        col += draw(screen, y, col, right + preview_width - col, text, color | attr)
                        if col >= right + preview_width:
                            break
            else:
                draw(screen, 3, 2, divider - 4, "No saved sessions.")
                draw(screen, 2, right, preview_width, "Press a to start a Pi session here.", curses.A_DIM)
            if dialog == "trash":
                count = len(targets)
                title = "Move session to Trash?" if count == 1 else f"Move {count} sessions to Trash?"
                limit = min(4, height - 7)
                labels = [session_label(target[3]) for target in targets[:limit]]
                if count > limit:
                    labels[-1] = f"… and {count - limit + 1} more"
                draw_dialog(screen, title, labels, "Enter / Y  Trash    Esc / N  Cancel")
            elif dialog == "rename":
                draw_dialog(screen, "Rename session", [session_label(item[3])],
                            "Enter  Save    Esc  Cancel", entry=name)
            elif dialog == "new":
                directory = item[2] if item else str(Path.cwd())
                project = Path(directory).name or directory
                draw_dialog(screen, "Start new session?", [single_line(project), single_line(directory)],
                            "Enter  Start    Esc  Cancel")
        screen.refresh()
        key = screen.get_wch()
        if key != "g":
            pending_g = False
        if key == curses.KEY_RESIZE:
            continue
        if dialog:
            if key == "\x1b" or (dialog == "trash" and key in ("n", "N")):
                if dialog == "rename":
                    with suppress(curses.error):
                        curses.curs_set(0)
                dialog = ""
            elif height >= 9 and width >= 50:
                if dialog == "trash" and key in (*ENTER, "y", "Y"):
                    status = trash_sessions(targets)
                    dialog = ""
                    refresh(item[1])
                elif dialog == "new" and key in ENTER:
                    if not item or Path(item[2]).is_dir():
                        return "new", item
                    status = "Cannot start in this project: its directory no longer exists."
                    dialog = ""
                elif dialog == "rename":
                    if key in ENTER and name.strip():
                        status = rename(command, item[1], name.strip())
                        dialog = ""
                        with suppress(curses.error):
                            curses.curs_set(0)
                        refresh(item[1])
                    elif key in ("\b", "\x7f", curses.KEY_BACKSPACE):
                        name = name[:-1]
                    elif key == "\x15":  # Ctrl+U
                        name = ""
                    elif isinstance(key, str) and key.isprintable() and len(name) < 200:
                        name += key
            continue
        if key in ("\x1b", "q"):
            return "quit", item
        if height < 9 or width < 50:
            continue
        status = ""
        if key == "a":
            dialog = "new"
            continue
        if not item:
            continue
        if key in ("o", "l", *ENTER):
            return "open", item
        if key == "r":
            dialog, name = "rename", ""
            with suppress(curses.error):
                curses.curs_set(1)
        elif key == "d":
            targets = [session for session in sessions if session[1] in marked] if marked else [item]
            dialog = "trash"
        elif key == " ":
            marked.symmetric_difference_update((item[1],))
        elif key == "g":
            if pending_g:
                index = top = offset = 0
            pending_g = not pending_g
        elif key == "G":
            index = len(sessions) - 1
            offset = 0
        elif key in ("j", curses.KEY_DOWN, "k", curses.KEY_UP, "\x04", "\x15"):
            direction = 1 if key in ("j", curses.KEY_DOWN, "\x04") else -1
            # Each session occupies two rows; half a screen is about a quarter as many sessions.
            step = max(1, available // 4) if key in ("\x04", "\x15") else 1
            index = min(len(sessions) - 1, max(0, index + direction * step))
            offset = 0
        elif key in (curses.KEY_NPAGE, curses.KEY_PPAGE):
            offset = max(0, offset + (available if key == curses.KEY_NPAGE else -available))


def rename(command, path, name):
    request = json.dumps({"id": "rename", "type": "set_session_name", "name": name})
    try:
        result = subprocess.run(
            command + ["--mode", "rpc", "--offline", "--no-approve", "--no-extensions", "--no-mcp", "--session", str(path)],
            input=request + "\n", text=True, capture_output=True, timeout=15,
        )
    except subprocess.TimeoutExpired:
        return "Rename timed out. Check the session title before retrying."
    for line in result.stdout.split("\n"):
        response = parse(line)
        if response.get("type") == "response" and response.get("id") == "rename":
            if response.get("success"):
                return f"Renamed to {name}"
            return f"Rename failed: {single_line(response.get('error') or 'Pi rejected the title')}"
    return "Rename failed: Pi did not confirm the change."


def trash_session(path, mtime):
    trash = shutil.which("trash")
    if not trash:
        return "Trash unavailable: the trash command is not installed."
    try:
        if path.stat().st_mtime != mtime:
            return "Session changed on disk. It was not moved; review it before trying again."
        result = subprocess.run([trash, str(path)], stdin=subprocess.DEVNULL, capture_output=True, text=True)
    except OSError as error:
        return f"Could not move session to Trash: {error.strerror}"
    if result.returncode:
        return f"Could not move session to Trash: {single_line(result.stderr) or 'trash failed'}"
    return ""


def trash_sessions(targets):
    failures = [error for mtime, path, _, _ in targets if (error := trash_session(path, mtime))]
    if len(targets) == 1:
        return failures[0] if failures else "Moved session to Trash."
    count = len(targets) - len(failures)
    if failures:
        return f"Trashed {count}, failed {len(failures)}. {failures[0]}"
    return f"Moved {count} sessions to Trash."


def main():
    parser = argparse.ArgumentParser(description="Browse and resume saved Pi sessions.")
    parser.add_argument("--session-dir", help="Use a different Pi session directory.")
    args = parser.parse_args()
    if not shutil.which("pi"):
        parser.exit(1, "Required command not found: pi\n")
    if not sys.stdin.isatty() or not sys.stdout.isatty():
        parser.exit(1, "Run pi-sessions in a terminal.\n")
    root = session_root(args.session_dir)
    command = ["pi"]
    if args.session_dir:
        command.extend(["--session-dir", str(root)])
    previous = None
    status = ""
    project_slots = {}
    marked = set()
    while True:
        action, item = curses.wrapper(picker, root, command, previous, status, project_slots, marked)
        if action == "quit":
            return 0
        if item:
            _, previous, cwd, _ = item
        launch = command + ["-e", str(BACK_EXTENSION)]
        if action == "open":
            launch.extend(["--session", str(previous)])
        code = subprocess.call(launch, cwd=cwd if action == "new" and item else None)
        status = f"Pi exited with code {code}." if code else ""


if __name__ == "__main__":
    raise SystemExit(main())
