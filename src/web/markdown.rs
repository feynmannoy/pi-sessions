use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};

pub(super) fn render(text: &str) -> String {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut link = false;
    let events = Parser::new_ext(text, options).filter_map(|event| match event {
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
