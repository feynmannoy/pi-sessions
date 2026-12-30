use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};

// In CJK prose, CommonMark doesn't close ** after punctuation when the
// following character is a letter. Repair only otherwise-literal delimiters.
fn repair_cjk_strong(text: &str, options: Options) -> (String, Vec<usize>) {
    const PUNCTUATION: &str = "。！？；：，、…）】》」』”’";
    const BOUNDARY: &str = "<!---->";
    let closing = |start: usize| {
        text[..start].ends_with(|c| PUNCTUATION.contains(c))
            && text[start + 2..].starts_with(|c| matches!(c, '\u{3400}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7a3}'))
    };
    let mut fixed = String::new();
    let mut inserted = Vec::new();
    let mut copied = 0;
    if !text.match_indices("**").any(|(start, _)| closing(start)) {
        return (fixed, inserted);
    }
    let mut open = false;
    let mut events = Parser::new_ext(text, options).into_offset_iter().peekable();
    while let Some((event, span)) = events.next() {
        match event {
            Event::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::TableCell,
            ) => open = false,
            Event::Text(mark)
                if mark.as_ref() == "*"
                    && &text[span.clone()] == "*"
                    && !text[..span.start].ends_with(['*', '\\'])
                    && matches!(events.peek(), Some((Event::Text(next), range))
                        if next.as_ref() == "*" && range.start == span.end && range.len() == 1) =>
            {
                let end = events.next().unwrap().1.end;
                if open && closing(span.start) {
                    fixed.push_str(&text[copied..end]);
                    inserted.push(fixed.len());
                    fixed.push_str(BOUNDARY);
                    copied = end;
                    open = false;
                } else if text[end..].starts_with(|c: char| !c.is_whitespace() && c != '*') {
                    open = true;
                }
            }
            _ => {}
        }
    }
    if copied > 0 {
        fixed.push_str(&text[copied..]);
    }
    (fixed, inserted)
}

pub(super) fn render(text: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let (fixed, inserted) = repair_cjk_strong(text, options);
    let text = if inserted.is_empty() { text } else { &fixed };
    let mut link = false;
    let events = Parser::new_ext(text, options)
        .into_offset_iter()
        .filter_map(|(event, span)| match event {
            Event::InlineHtml(_) if inserted.binary_search(&span.start).is_ok() => None,
            Event::Html(text) | Event::InlineHtml(text) => Some(Event::Text(text)),
            // Images are attachments, not arbitrary URLs supplied in Markdown.
            Event::Start(Tag::Image { .. }) | Event::End(TagEnd::Image) => None,
            Event::Start(Tag::Link { ref dest_url, .. }) => {
                const PREFIXES: [&str; 3] = ["https://", "http://", "mailto:"];
                link = PREFIXES.iter().any(|prefix| dest_url.starts_with(prefix));
                if link {
                    Some(event)
                } else {
                    Some(Event::InlineHtml("<span>".into()))
                }
            }
            Event::End(TagEnd::Link) if !link => Some(Event::InlineHtml("</span>".into())),
            Event::SoftBreak => Some(Event::HardBreak),
            _ => Some(event),
        });
    let mut output = String::new();
    html::push_html(&mut output, events);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_basic_markdown_and_tables() {
        let html = render("**bold** and `code`\n\n| A | B |\n|---|---|\n| 1 | 2 |");
        for expected in [
            "<strong>bold</strong>",
            "<code>code</code>",
            "<table>",
            "<td>2</td>",
        ] {
            assert!(html.contains(expected), "{html}");
        }
    }

    #[test]
    fn cjk_punctuation_before_closing_strong_keeps_following_text_outside() {
        let html =
            render("2. **第二张：拿卡卡罗讲了个冷笑话。**玩家说，**升级都升满了。**还有下文。");
        assert!(html.contains("<strong>第二张：拿卡卡罗讲了个冷笑话。</strong>玩家说，<strong>升级都升满了。</strong>还有下文。"), "{html}");
        let html = render("`**代码。**玩家`\n\n\\*\\*字面量。\\*\\*玩家\n\n孤立标记。**玩家");
        assert!(!html.contains("<strong>"), "{html}");
        assert!(html.contains("<code>**代码。**玩家</code>"));
    }

    #[test]
    fn raw_html_unsafe_links_and_external_images_stay_inert() {
        let html = render(
            "<img src=x onerror=alert(1)>\n\n[bad](java&#115;cript:alert%281%29) ![private](https://example.org/track.png) [ok](https://example.org)",
        );
        assert!(html.contains("&lt;img"));
        assert!(html.contains("<span>bad</span> private"));
        assert_eq!(html.matches("href=").count(), 1);
        assert!(html.contains("href=\"https://example.org\""));
        assert!(!html.contains("track.png"));
    }
}
