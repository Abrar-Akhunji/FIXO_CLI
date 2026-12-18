//! First frame for empty interactive sessions. No I/O or background discovery.
use super::*;
use ratatui::{
    layout::Rect,
    style::{Modifier, Stylize},
    text::{Line, Span},
};

const LOGO: [&str; 5] = [
    "██████  ███  ██  ██  █████ ",
    "██       █    ████  ██   ██",
    "█████    █     ██   ██   ██",
    "██       █    ████  ██   ██",
    "██      ███  ██  ██  █████ ",
];

pub(super) fn render(frame: &mut ratatui::Frame<'_>, area: Rect, name: &str, hint: &str) {
    if area.is_empty() {
        return;
    }
    let wide = area.width >= 54;
    let mut lines = vec![];
    if area.height >= 13 && area.width >= 32 {
        for (i, row) in LOGO.iter().enumerate() {
            lines.push(Line::from(*row).fg(if i < 3 { Color::LightCyan } else { Color::Cyan }));
        }
        lines.push(Line::default());
    }
    let room = usize::from(area.width.saturating_sub(5));
    let mut folder = String::new();
    for g in name.graphemes(true) {
        if folder.width() + g.width() > room {
            folder.push('…');
            break;
        }
        folder.push_str(g);
    }
    if area.height >= 4 {
        lines.push(Line::from(vec!["◇  ".light_cyan(), folder.bold()]));
        if area.height >= 8 {
            lines.push(Line::default());
        }
    }
    if wide && area.height >= 7 && !hint.is_empty() {
        lines.push(Line::from(hint));
        lines.push(Line::default());
    }
    let shortcut = |key: &'static str, label: &'static str| -> Vec<Span<'static>> {
        vec![
            key.light_cyan().add_modifier(Modifier::BOLD),
            Span::raw(label),
        ]
    };
    for ((a, b), (c, d)) in [
        (("F1", "  Commands "), ("F2", "  Provider")),
        (("F3", "  Sessions "), ("F4", "  Mode    ")),
        (("F5", "  Models   "), ("F6", "  Setup   ")),
    ] {
        if hint.is_empty() {
            break;
        }
        let mut row = shortcut(a, b);
        if area.width >= 30 {
            row.push("    ".into());
            row.extend(shortcut(c, d));
        }
        lines.push(Line::from(row));
    }
    let offset = area.height.saturating_sub(lines.len() as u16) / 2;
    let target = Rect::new(area.x, area.y + offset, area.width, area.height - offset);
    frame.render_widget(Paragraph::new(lines).centered(), target);
}

impl Screen {
    pub fn set_workspace(&mut self, path: &std::path::Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.workspace = fixo_telemetry::display_text(&name)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }

    // Display help as the user types, without changing how Enter submits an
    // exact command or how pasted text and history navigation behave.
    pub(super) fn suggestions(&self, help: &str) -> Vec<String> {
        let value = self.input.value.as_str();
        if help.is_empty() || self.input.pasted || !value.starts_with('/') {
            return vec![];
        }
        if let Some(id) = value
            .strip_prefix("/providers use ")
            .and_then(|s| s.split_whitespace().next())
        {
            return vec![
                format!("Choose a model for {}", fixo_telemetry::display_text(id)),
                "Enter the model ID after the provider name.".to_owned(),
                "This starts a new conversation for this session.".to_owned(),
                "For saved defaults, run fixo-rs setup in your shell.".to_owned(),
                "Keep API keys out of the message box.".to_owned(),
            ];
        }
        let commands = completion::ranked(value, help);
        if commands.is_empty() {
            return vec![];
        }
        let rows = Self::command_rows(help);
        let mut matches = vec!["Commands   ·   Tab to complete".to_owned()];
        for cmd in commands.into_iter().take(5) {
            if let Some(row) = rows
                .iter()
                .find(|s| s.split_whitespace().nth(1) == Some(cmd))
            {
                matches.push(row.clone());
            }
        }
        matches
    }

    // Keep usage and categories in sync with the CLI's built-in help.
    fn command_rows(help: &str) -> Vec<String> {
        let mut rows = vec![];
        for line in help.lines() {
            let mut fields = line.split("  ").map(str::trim).filter(|s| !s.is_empty());
            let category = fields.next().unwrap_or_default();
            for usage in fields.filter(|s| s.starts_with('/')) {
                rows.push(format!("{category:<11} {usage}"));
            }
        }
        rows
    }

    pub(super) fn commands(&mut self, help: &str) -> Result<()> {
        let rows = Self::command_rows(help);
        if let Some(i) = self.choose("Commands", &rows)?
            && let Some(cmd) = rows[i].split_whitespace().nth(1)
        {
            self.prefill(format!("{cmd} "));
        }
        Ok(())
    }
}

#[test]
fn picker_preserves_usage_but_only_inserts_command_names() {
    let rows = Screen::command_rows(
        "Agent   /mode PLAN|BUILD  /providers [health|use ID MODEL]\nTerminal   /exit",
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].split_whitespace().nth(1), Some("/providers"));
    assert!(rows[1].ends_with("[health|use ID MODEL]"));
}

#[test]
fn home_fits_compact_and_regular_terminals() -> Result<()> {
    for (width, height) in [(1, 1), (26, 5), (40, 9), (80, 17), (120, 34)] {
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(width, height))?;
        term.draw(|frame| render(frame, frame.area(), "project🦀", "Choose a provider"))?;
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        if width >= 40 {
            assert!(text.contains("Commands") && text.contains("Provider"));
        }
        if height >= 13 {
            assert!(text.contains("██████") && text.contains("Choose a provider"));
        }
    }
    Ok(())
}
