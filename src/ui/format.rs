use crate::models::UiStyle;
use crate::ui::theme::{BAR_EMPTY, BAR_FILLED, BAR_WIDTH, TG_MAX_MSG_LEN};
use grammers_client::parsers::parse_html_message;

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let prefix: String = s.chars().take(max_chars - 1).collect();
    format!("{prefix}…")
}

/// Menyederhanakan teks untuk kolom `<pre>` agar lebar karakter monospace tetap rata.
/// Karakter kontrol dan karakter non-ASCII di luar blok Latin dasar/umum diganti/dilewati,
/// lalu dipotong ke `max_chars`.
pub fn sanitize_table_text(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .filter(|&c| !c.is_control())
        .map(|c| {
            if c.is_ascii() || ('\u{00A0}'..='\u{024F}').contains(&c) {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    let normalized = if cleaned.is_empty() {
        "-".to_string()
    } else {
        cleaned
    };
    truncate_chars(&normalized, max_chars)
}

pub fn pad_right(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        truncate_chars(s, width)
    } else {
        format!("{s}{}", " ".repeat(width - len))
    }
}

pub fn pad_left(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        truncate_chars(s, width)
    } else {
        format!("{}{s}", " ".repeat(width - len))
    }
}

pub fn progress_bar(done: usize, total: usize) -> String {
    let filled = ((done.min(total) * BAR_WIDTH) + (total / 2))
        .checked_div(total)
        .unwrap_or(0)
        .min(BAR_WIDTH);
    let empty = BAR_WIDTH - filled;
    format!(
        "{}{}",
        BAR_FILLED.to_string().repeat(filled),
        BAR_EMPTY.to_string().repeat(empty)
    )
}

pub fn percent(done: usize, total: usize) -> usize {
    (done.min(total) * 100).checked_div(total).unwrap_or(0)
}

pub fn strip_html_to_plain(html: &str) -> String {
    parse_html_message(html).0
}

pub fn render_style(style: UiStyle, html: String) -> String {
    match style {
        UiStyle::Rich => html,
        UiStyle::Plain => strip_html_to_plain(&html),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OpenTag {
    open: String,
    close: String,
}

fn tag_pair(raw_tag: &str) -> Option<(bool, OpenTag)> {
    let trimmed = raw_tag.trim();
    if let Some(name) = trimmed.strip_prefix('/') {
        let lower = name.trim().to_ascii_lowercase();
        let close = format!("</{lower}>");
        return Some((
            false,
            OpenTag {
                open: String::new(),
                close,
            },
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let tag_name = lower.split_whitespace().next()?;
    let supported = matches!(
        tag_name,
        "b" | "strong"
            | "i"
            | "em"
            | "u"
            | "s"
            | "del"
            | "code"
            | "pre"
            | "blockquote"
            | "details"
            | "a"
    );
    if !supported {
        return None;
    }
    Some((
        true,
        OpenTag {
            open: format!("<{trimmed}>"),
            close: format!("</{tag_name}>"),
        },
    ))
}

fn update_tag_stack(line: &str, stack: &mut Vec<OpenTag>) {
    let mut rest = line;
    while let Some(start) = rest.find('<') {
        let after_lt = &rest[start + 1..];
        let Some(end) = after_lt.find('>') else {
            break;
        };
        let raw_tag = &after_lt[..end];
        if let Some((is_open, tag)) = tag_pair(raw_tag) {
            if is_open {
                stack.push(tag);
            } else if let Some(pos) = stack.iter().rposition(|t| t.close == tag.close) {
                stack.remove(pos);
            }
        }
        rest = &after_lt[end + 1..];
    }
}

fn close_tags(stack: &[OpenTag]) -> String {
    stack.iter().rev().map(|t| t.close.as_str()).collect()
}

fn reopen_tags(stack: &[OpenTag]) -> String {
    stack.iter().map(|t| t.open.as_str()).collect()
}

/// Memecah pesan melebihi `max_len` karakter pada batas baris,
/// menutup tag terbuka di akhir potongan dan membukanya ulang di potongan berikutnya.
pub fn split_message(text: &str, max_len: usize) -> Vec<String> {
    let limit = max_len.max(64);
    if text.chars().count() <= limit {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut open_stack: Vec<OpenTag> = Vec::new();

    for line in text.split('\n') {
        let mut next_stack = open_stack.clone();
        update_tag_stack(line, &mut next_stack);
        let closing_len = close_tags(&next_stack).chars().count();
        let added_len = if current.is_empty() {
            line.chars().count()
        } else {
            1 + line.chars().count()
        };

        if !current.is_empty() && current.chars().count() + added_len + closing_len > limit {
            current.push_str(&close_tags(&open_stack));
            chunks.push(current);
            current = reopen_tags(&open_stack);
        }

        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
        open_stack = next_stack;
    }

    if !current.is_empty() {
        current.push_str(&close_tags(&open_stack));
        chunks.push(current);
    }

    if chunks.is_empty() {
        vec![truncate_chars(text, limit)]
    } else {
        chunks
    }
}

pub fn split_telegram(text: &str) -> Vec<String> {
    split_message(text, TG_MAX_MSG_LEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html_and_prevents_injection() {
        let raw = r#"Grup <b>Promo</b> & "Diskon" <script>"#;
        let escaped = escape_html(raw);
        assert_eq!(
            escaped,
            "Grup &lt;b&gt;Promo&lt;/b&gt; &amp; &quot;Diskon&quot; &lt;script&gt;"
        );
        let (plain, entities) = parse_html_message(&format!("<b>{escaped}</b>"));
        assert_eq!(plain, raw);
        assert_eq!(entities.len(), 1);
    }

    #[test]
    fn truncates_and_aligns_table_columns() {
        assert_eq!(truncate_chars("Grup Promosi Panjang", 10), "Grup Prom…");
        assert_eq!(pad_right("ABC", 6), "ABC   ");
        assert_eq!(pad_left("42", 5), "   42");

        let clean = sanitize_table_text("🔥 Promo   Kilat 🚀", 12);
        assert_eq!(clean, "Promo Kilat");
        assert!(clean.chars().count() <= 12);
    }

    #[test]
    fn progress_bar_renders_0_50_100() {
        assert_eq!(progress_bar(0, 10), "░░░░░░░░░░");
        assert_eq!(progress_bar(5, 10), "▓▓▓▓▓░░░░░");
        assert_eq!(progress_bar(10, 10), "▓▓▓▓▓▓▓▓▓▓");
        assert_eq!(progress_bar(0, 0), "░░░░░░░░░░");
    }

    #[test]
    fn splits_long_message_and_balances_open_tags() {
        let mut body = String::from("<b>Daftar</b>\n<pre>");
        for i in 1..=20 {
            body.push_str(&format!("baris-{i:02}\n"));
        }
        body.push_str("</pre>");

        let parts = split_message(&body, 90);
        assert!(parts.len() >= 2);
        for part in &parts {
            assert!(part.chars().count() <= 90, "chunk terlalu panjang: {part}");
        }
        assert!(parts[0].ends_with("</pre>"));
        assert!(parts[1].starts_with("<pre>"));
    }
}
