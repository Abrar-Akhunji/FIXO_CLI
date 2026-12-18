//! Render patches literally. Markdown formatting must never hide edits.
use super::*;
use ratatui::style::Modifier;
use ratatui::text::Line;

pub(super) struct Patch {
    pub rows: Vec<Line<'static>>,
    pub hunks: Vec<usize>,
    pub added: usize,
    pub removed: usize,
}

impl Patch {
    pub fn new(text: &str, width: usize) -> Self {
        let mut patch = Self {
            rows: vec![],
            hunks: vec![],
            added: 0,
            removed: 0,
        };
        let mut hunk = false;
        for raw in text.lines() {
            let (color, bold) = if raw.starts_with("diff --git ") {
                hunk = false;
                (Color::LightBlue, true)
            } else if raw.starts_with("@@ ") {
                hunk = true;
                patch.hunks.push(patch.rows.len());
                (Color::LightCyan, true)
            } else if !hunk && (raw.starts_with("--- ") || raw.starts_with("+++ ")) {
                (Color::LightYellow, true)
            } else if hunk && raw.starts_with('+') {
                patch.added += 1;
                (Color::LightGreen, false)
            } else if hunk && raw.starts_with('-') {
                patch.removed += 1;
                (Color::LightRed, false)
            } else if raw == "[preview truncated]" {
                (Color::LightYellow, true)
            } else {
                (Color::Reset, false)
            };
            let mut style = Style::default().fg(color);
            if bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            let row = raw.replace('\t', "    ");
            for part in wrap(&row, width.max(1)) {
                patch.rows.push(Line::styled(part.to_owned(), style));
            }
        }
        patch
    }
    pub fn summary(&self) -> String {
        format!(
            "+{}  -{}  ·  {} hunks",
            self.added,
            self.removed,
            self.hunks.len()
        )
    }
}

#[test]
fn patch_keeps_literal_source_and_distinguishes_file_headers_from_code() {
    let patch = Patch::new(
        "--- a/a\n+++ b/a\n@@ -1 +1 @@\n--- old\n+++ new\n@@ -8 +8 @@\n-**old**\n+中中中",
        5,
    );
    assert_eq!((patch.added, patch.removed, patch.hunks.len()), (2, 2, 2));
    let joined = patch
        .rows
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert!(joined.contains("-**old**+中中中"));
    assert_eq!(
        patch.rows.last().and_then(|l| l.style.fg),
        Some(Color::LightGreen)
    );
}
