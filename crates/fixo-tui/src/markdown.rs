//! Use styled spans without terminal hyperlinks or escape sequences.
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
fn inline(mut text: &str) -> Vec<Span<'_>> {
    let mut spans = vec![];
    while !text.is_empty() {
        let Some(i) = text.find(['*', '`', '[']) else {
            spans.push(Span::raw(text));
            break;
        };
        if i > 0 {
            spans.push(Span::raw(&text[..i]));
            text = &text[i..];
        }
        let (marker, style) = if text.starts_with("**") {
            ("**", Style::default().add_modifier(Modifier::BOLD))
        } else if text.starts_with('*') {
            ("*", Style::default().add_modifier(Modifier::ITALIC))
        } else if text.starts_with('`') {
            ("`", Style::default().fg(Color::LightMagenta))
        } else {
            if let Some((label, rest)) = text[1..].split_once("](")
                && let Some((url, after)) = rest.split_once(')')
            {
                spans.push(Span::styled(
                    label,
                    Style::default()
                        .fg(Color::LightBlue)
                        .add_modifier(Modifier::UNDERLINED),
                ));
                spans.push(Span::raw(format!(" ({url})")));
                text = after;
                continue;
            }
            spans.push(Span::raw("["));
            text = &text[1..];
            continue;
        };
        let rest = &text[marker.len()..];
        if let Some((body, after)) = rest.split_once(marker) {
            spans.push(Span::styled(body, style));
            text = after;
        } else {
            spans.push(Span::raw(marker));
            text = rest;
        }
    }
    spans
}
pub fn render<'a>(rows: &[&'a str], mut code: bool, width: usize) -> Vec<Line<'a>> {
    let accent = Style::default().fg(Color::LightCyan);
    rows.iter()
        .map(|&row| {
            if let Some(tag) = row.trim_start().strip_prefix("```") {
                code = !code;
                let title = if code {
                    format!("┌─ {}", tag.trim())
                } else {
                    "└─".to_string()
                };
                return Line::styled(title, accent);
            }
            if code {
                return Line::from(vec![Span::styled("│ ", accent), Span::raw(row)]);
            }
            if let Some(text) = row.strip_prefix("# ") {
                return Line::styled(
                    text,
                    accent.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                );
            }
            if let Some(text) = row.strip_prefix("## ").or_else(|| row.strip_prefix("### ")) {
                return Line::styled(text, accent.add_modifier(Modifier::BOLD));
            }
            if let Some(text) = row.strip_prefix("> ") {
                return Line::from(vec![
                    Span::styled("│ ", accent),
                    Span::styled(text, Style::default().add_modifier(Modifier::DIM)),
                ]);
            }
            if row.trim() == "---" {
                return Line::styled("─".repeat(width), accent);
            }
            if let Some(text) = row.strip_prefix("- ").or_else(|| row.strip_prefix("* ")) {
                let mut spans = vec![Span::styled("• ", accent)];
                spans.extend(inline(text));
                return Line::from(spans);
            }
            if row.starts_with("incomplete:") || row.starts_with("FAIL ") {
                return Line::styled(row, Style::default().fg(Color::LightRed));
            }
            if row == "done" || row.starts_with("PASS ") {
                return Line::styled(row, Style::default().fg(Color::LightGreen));
            }
            Line::from(inline(row))
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn markdown_keeps_code_literal_and_shows_link_destinations() {
        let lines = [
            "# TITLE",
            "- **bold**",
            "[label](https://example.org)",
            "```",
            "**a**",
            "```",
            "---",
        ];
        let v = render(&lines, false, 10);
        assert!(v[0].style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(v[1].to_string(), "• bold");
        assert_eq!(v[2].to_string(), "label (https://example.org)");
        assert_eq!(v[4].to_string(), "│ **a**");
        assert_eq!(v[6].width(), 10);
    }
}
