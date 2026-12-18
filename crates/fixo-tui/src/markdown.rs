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
fn paragraph(row: &str, width: usize) -> Line<'_> {
    let accent = Style::default().fg(Color::LightCyan);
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
    if row == "done" || row.starts_with("done   ·") || row.starts_with("PASS ") {
        return Line::styled(row, Style::default().fg(Color::LightGreen));
    }
    if let Some((digits, rest)) = row.split_once(". ")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        let mut spans = vec![Span::styled(format!("{digits}. "), accent)];
        spans.extend(inline(rest));
        return Line::from(spans);
    }
    if ["Warning", "WARNING", "Error", "ERROR"]
        .iter()
        .any(|prefix| row.starts_with(prefix))
    {
        return Line::from(inline(row)).style(Style::default().fg(Color::LightRed));
    }
    Line::from(inline(row))
}

fn highlight(mut text: &str, language: &str) -> Vec<Span<'static>> {
    let py = matches!(language, "py" | "python" | "python3");
    let shell = matches!(language, "sh" | "bash" | "zsh");
    if !(py
        || shell
        || matches!(
            language,
            "ts" | "typescript"
                | "tsx"
                | "js"
                | "javascript"
                | "jsx"
                | "rs"
                | "rust"
                | "go"
                | "java"
                | "json"
                | "c"
                | "cpp"
        ))
    {
        return vec![Span::raw(text.to_owned())];
    }
    let mut spans = vec![];
    let mut plain = String::new();
    while let Some(first) = text.chars().next() {
        let mut len = first.len_utf8();
        let style = if ((py || shell) && first == '#') || (!py && !shell && text.starts_with("//"))
        {
            len = text.len();
            Some(Style::default().add_modifier(Modifier::DIM))
        } else if matches!(first, '"' | '\'' | '`') {
            let mut escaped = false;
            for c in text[len..].chars() {
                len += c.len_utf8();
                if !escaped && c == first {
                    break;
                }
                escaped = !escaped && c == '\\';
            }
            Some(Style::default().fg(Color::LightGreen))
        } else if first.is_alphanumeric() || first == '_' {
            len = text
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(text.len());
            matches!(
                &text[..len],
                "fn" | "let"
                    | "pub"
                    | "mod"
                    | "use"
                    | "mut"
                    | "match"
                    | "struct"
                    | "enum"
                    | "impl"
                    | "const"
                    | "function"
                    | "var"
                    | "def"
                    | "class"
                    | "interface"
                    | "type"
                    | "import"
                    | "from"
                    | "export"
                    | "return"
                    | "if"
                    | "elif"
                    | "else"
                    | "for"
                    | "while"
                    | "break"
                    | "continue"
                    | "in"
                    | "async"
                    | "await"
                    | "new"
                    | "throw"
                    | "try"
                    | "except"
                    | "catch"
                    | "true"
                    | "false"
                    | "null"
                    | "None"
                    | "True"
                    | "False"
                    | "func"
                    | "package"
                    | "do"
                    | "done"
                    | "then"
                    | "fi"
            )
            .then_some(Style::default().fg(Color::LightMagenta))
        } else {
            None
        };
        let (part, rest) = text.split_at(len);
        if let Some(style) = style {
            if !plain.is_empty() {
                spans.push(Span::raw(std::mem::take(&mut plain)))
            }
            spans.push(Span::styled(part.to_owned(), style));
        } else {
            plain.push_str(part)
        }
        text = rest;
    }
    if !plain.is_empty() {
        spans.push(Span::raw(plain))
    }
    spans
}

fn cells(row: &str) -> Vec<&str> {
    if !row.contains('|') {
        return vec![];
    }
    row.trim()
        .trim_matches('|')
        .split('|')
        .take(13)
        .map(str::trim)
        .collect()
}
fn table(lines: &[&str], width: usize, out: &mut Vec<Line<'static>>) -> Option<usize> {
    use unicode_width::UnicodeWidthStr;
    let header = cells(lines[0]);
    let n = header.len();
    if !(2..=12).contains(&n) || width < 5 * n + 1 {
        return None;
    }
    let rule = cells(lines.get(1)?);
    if rule.len() != n
        || !rule.iter().all(|s| {
            let dashes = s.trim_matches(':');
            dashes.len() >= 3 && dashes.bytes().all(|b| b == b'-')
        })
    {
        return None;
    }
    let mut rows = vec![header];
    for line in lines.iter().skip(2).take(256) {
        let row = cells(line);
        if row.len() != n {
            break;
        }
        rows.push(row);
    }
    let consumed = rows.len() + 1;
    let mut sizes = vec![2; n];
    let mut breaks = 0;
    let rows = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .enumerate()
                .map(|(i, s)| {
                    let s = s
                        .replace("<br />", "\n")
                        .replace("<br/>", "\n")
                        .replace("<br>", "\n");
                    for part in s.split('\n') {
                        sizes[i] = sizes[i].max(part.width().min(width));
                        breaks += 1;
                    }
                    s
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    // Bound whitespace amplification on long, unbalanced or adversarial tables.
    if breaks > 4096 || rows.iter().flatten().any(|s| s.len() > 4096) {
        return None;
    }
    let budget = width - 3 * n - 1;
    let mut used = sizes.iter().sum::<usize>();
    while used > budget {
        *sizes.iter_mut().max()? -= 1;
        used -= 1;
    }
    let border = |left: &str, join: &str, right: &str| {
        let bars = sizes
            .iter()
            .map(|size| "─".repeat(*size + 2))
            .collect::<Vec<_>>()
            .join(join);
        Line::styled(
            format!("{left}{bars}{right}"),
            Style::default().fg(Color::LightCyan),
        )
    };
    let mut block = vec![border("┌", "┬", "┐")];
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            block.push(border("├", "┼", "┤"))
        }
        let wrapped = row
            .iter()
            .zip(&sizes)
            .map(|(cell, &size)| super::wrap(cell, size))
            .collect::<Vec<_>>();
        let count = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
        if (block.len() + count) * width > 256_000 {
            return None;
        }
        for j in 0..count {
            let mut content = String::from("│");
            for (column, &size) in wrapped.iter().zip(&sizes) {
                let cell = column.get(j).copied().unwrap_or("");
                content.push(' ');
                content.push_str(cell);
                content.push_str(&" ".repeat(size.saturating_sub(cell.width()) + 1));
                content.push('│');
            }
            let mut line = Line::from(content);
            if i == 0 {
                line.style = line.style.add_modifier(Modifier::BOLD)
            }
            block.push(line)
        }
    }
    block.push(border("└", "┴", "┘"));
    out.extend(block);
    Some(consumed)
}

pub(super) fn layout(text: &str, width: usize) -> Vec<Line<'static>> {
    let width = width.clamp(1, 512);
    let accent = Style::default().fg(Color::LightCyan);
    let lines = text.lines().collect::<Vec<_>>();
    let mut code = None;
    let mut i = 0;
    let mut out = vec![];
    while let Some(&row) = lines.get(i) {
        if let Some(tag) = row.trim_start().strip_prefix("```") {
            let label = if code.take().is_none() {
                let tag = tag.split_whitespace().next().unwrap_or("");
                code = Some(tag.to_ascii_lowercase());
                format!("┌─ {tag}")
            } else {
                String::from("└─")
            };
            out.push(Line::styled(
                super::wrap(&label, width)[0].to_owned(),
                accent,
            ));
        } else if let Some(lang) = &code {
            let mark = if width > 3 { "│ " } else { "" };
            for part in parts(row, width - mark.chars().count()) {
                let mut spans = vec![Span::styled(mark, accent)];
                spans.extend(highlight(part, lang));
                out.push(Line::from(spans))
            }
        } else if out.len().saturating_mul(width) < 1_000_000
            && row.contains('|')
            && let Some(count) = table(&lines[i..], width, &mut out)
        {
            i += count;
            continue;
        } else {
            for part in prose(row, width) {
                let line = paragraph(part, width);
                let spans = line
                    .spans
                    .into_iter()
                    .map(|s| Span::styled(s.content.into_owned(), s.style))
                    .collect::<Vec<_>>();
                out.push(Line::from(spans).style(line.style));
            }
            if row.starts_with("# ") {
                out.push(Line::default())
            }
        }
        i += 1;
    }
    if code.is_some() {
        out.push(Line::styled(if width > 1 { "└─" } else { "└" }, accent))
    }
    out
}
// Prefer whole words for prose. Split only oversized words, and never split
// an extended grapheme. Code, patch lines, and the live cursor stay literal.
fn prose(text: &str, width: usize) -> Vec<&str> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let width = width.max(1);
    let mut lines = vec![];
    for line in text.split('\n') {
        let mut start = 0;
        let mut cols = 0;
        let mut boundary = None;
        for (i, g) in line.grapheme_indices(true) {
            let size = g.width();
            if i > start && cols + size > width {
                if g == " " {
                    lines.push(&line[start..i]);
                    start = i + 1;
                    cols = 0;
                    boundary = None;
                    continue;
                }
                if let Some((at, before)) = boundary.take() {
                    lines.push(&line[start..at]);
                    start = at + 1;
                    cols -= before + 1;
                } else {
                    lines.push(&line[start..i]);
                    start = i;
                    cols = 0;
                }
                if cols + size > width && i > start {
                    lines.push(&line[start..i]);
                    start = i;
                    cols = 0;
                }
            }
            if g == " " && i > start {
                boundary = Some((i, cols));
            }
            cols += size;
        }
        if start < line.len() || line.is_empty() {
            lines.push(&line[start..]);
        }
    }
    lines
}

#[test]
fn wraps_prose_on_spaces_but_keeps_wide_characters_and_paths() {
    assert_eq!(
        prose("Start by interacting with files", 15),
        ["Start by", "interacting", "with files"]
    );
    assert_eq!(prose("hi 猫猫猫 ok", 5), ["hi", "猫猫", "猫 ok"]);
    assert_eq!(prose("abcde fghij", 5), ["abcde", "fghij"]);
    assert_eq!(prose("a\n\nb", 4), ["a", "", "b"]);
    assert_eq!(prose("src/verylong", 5), ["src/v", "erylo", "ng"]);
}

fn parts(row: &str, width: usize) -> Vec<&str> {
    if row.is_empty() {
        vec![""]
    } else {
        super::wrap(row, width)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    User,
    Assistant,
    Local,
    Diff,
    Activity,
}

pub(super) fn turn(role: Role, text: &str, width: usize) -> Vec<Line<'static>> {
    let (name, color) = match role {
        Role::User => ("You", super::home::INK),
        Role::Assistant => ("FIXO", super::home::MINT),
        Role::Activity => ("Activity", super::home::SUB),
        Role::Diff => {
            let patch = super::diff::Patch::new(text, width);
            if patch.hunks.is_empty() {
                return patch.rows;
            }
            let mut rows = vec![Line::styled(
                format!("Changes   {}", patch.summary()),
                Style::default()
                    .fg(Color::LightCyan)
                    .add_modifier(Modifier::BOLD),
            )];
            rows.extend(patch.rows);
            return rows;
        }
        Role::Local => return layout(text, width),
    };
    let accent = Style::default().fg(color);
    let user = role == Role::User;
    let mut rows = vec![
        Line::default(),
        Line::from(vec![
            Span::styled(
                if user { "┃ " } else { "  " },
                Style::default().fg(super::home::MINT),
            ),
            Span::styled(name, accent.add_modifier(Modifier::BOLD)),
        ]),
    ];
    let inner = width.saturating_sub(2).max(1);
    let body = if role == Role::Assistant {
        layout(text, inner)
    } else {
        prose(text, inner)
            .into_iter()
            .map(|s| Line::from(s.to_owned()))
            .collect()
    };
    for mut line in body {
        if width > 2 {
            line.spans.insert(
                0,
                Span::styled(
                    if user { "┃ " } else { "  " },
                    Style::default()
                        .fg(super::home::MINT)
                        .remove_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                ),
            );
        }
        if role == Role::Activity {
            let status = line
                .spans
                .last()
                .map(|s| s.content.as_ref())
                .unwrap_or_default();
            let color = if status.starts_with('✓') {
                super::home::MINT
            } else if status.starts_with('✗') {
                Color::LightRed
            } else {
                super::home::SUB
            };
            line.style = Style::default().fg(color);
        }
        rows.push(line);
    }
    if user {
        for line in rows.iter_mut().skip(1) {
            let space = width.saturating_sub(line.width());
            line.spans.push(Span::raw(" ".repeat(space)));
            line.style = line.style.bg(super::home::PANEL);
        }
    }
    rows
}

#[derive(Default)]
pub(super) struct Transcript {
    entries: std::collections::VecDeque<(Role, String)>,
    bytes: usize,
    rows: Vec<Line<'static>>,
    width: usize,
}
impl Transcript {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn subject(&self) -> Option<String> {
        self.entries
            .iter()
            .find(|(r, s)| *r == Role::User && !s.trim_start().starts_with('/'))
            .map(|(_, s)| {
                super::header::clip(&s.split_whitespace().collect::<Vec<_>>().join(" "), 64)
            })
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn push(&mut self, role: Role, mut text: String) {
        if text.len() > 160_000 {
            text.drain(..text.ceil_char_boundary(text.len() - 120_000));
        }
        self.bytes += text.len() + 1;
        self.entries.push_back((role, text));
        while self.bytes > 160_001 || self.entries.len() > 1000 {
            if let Some((_, old)) = self.entries.pop_front() {
                self.bytes -= old.len() + 1;
            } else {
                break;
            }
        }
        self.rows.clear();
    }
    pub fn lines(&mut self, width: usize) -> &[Line<'static>] {
        if self.width != width || self.rows.is_empty() {
            self.width = width;
            self.rows = self
                .entries
                .iter()
                .flat_map(|(role, text)| turn(*role, text, width))
                .collect();
        }
        &self.rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_wrap_wide_cells_preserve_breaks_and_flush_before_text() {
        let text = "| Name | Description | Note |\n|----|:---:|---|\n| 中😀 | abcdefghijklmnopqrstuv | hi<br>yo |\n| b | 2 | 3 |\nNext\n\nFinal";
        let v = layout(text, 26);
        assert!(v.iter().all(|l| l.width() <= 26));
        assert!(v[0].to_string().starts_with('┌'));
        assert!(v[1].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(
            v.iter().filter(|l| l.to_string().starts_with('├')).count(),
            2
        );
        assert!(v.iter().any(|l| l.to_string().contains("yo")));
        assert_eq!(v[v.len() - 3].to_string(), "Next");
        assert_eq!(v[v.len() - 2].to_string(), "");
        assert!(
            !layout(text, 10)
                .iter()
                .any(|l| l.to_string().starts_with('┌'))
        );
    }
    #[test]
    fn partial_fences_are_closed_and_styled_without_interpreting_code_as_markdown() {
        let mut s = String::new();
        for part in ["``", "`typescript\nco", "nst x = \"**literal**\";"] {
            s.push_str(part);
            let _ = layout(&s, 40);
        }
        let v = layout(&s, 40);
        assert_eq!(v[1].to_string(), "│ const x = \"**literal**\";");
        assert_eq!(v[1].spans[1].style.fg, Some(Color::LightMagenta));
        assert_eq!(v[1].spans[3].style.fg, Some(Color::LightGreen));
        assert_eq!(v[2].to_string(), "└─");
        let v = layout("```py\ndef x(): # ok\n```\nDone", 40);
        assert!(
            v[1].spans
                .last()
                .is_some_and(|s| s.style.add_modifier.contains(Modifier::DIM))
        );
        assert_eq!(v[3].to_string(), "Done");
        assert_eq!(highlight("const", "unknown")[0].style, Style::default());
    }
    #[test]
    fn transcript_reflows_on_resize_and_forgets_cleared_rows() {
        let mut t = Transcript::default();
        t.push(Role::Local, "中中test".into());
        assert_eq!(t.lines(8).len(), 1);
        assert_eq!(t.lines(4).len(), 2);
        t.clear();
        t.push(Role::Local, "next".into());
        assert_eq!(t.lines(4)[0].to_string(), "next");
        t.push(Role::Assistant, "```rs\nlet x = 1;".into());
        t.push(Role::User, "**literal**".into());
        let rows = t
            .lines(40)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(
            rows.iter().any(|s| s.trim_end() == "┃ **literal**")
                && rows.iter().any(|s| s.trim_end() == "┃ You")
        );
    }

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
        let v = layout(&lines.join("\n"), 32);
        assert!(v[0].style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(v[2].to_string(), "• bold");
        assert_eq!(v[3].to_string(), "label (https://example.org)");
        assert_eq!(v[5].to_string(), "│ **a**");
        assert_eq!(v[7].width(), 32);
    }
}
