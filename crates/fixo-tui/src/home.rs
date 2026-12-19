//! Shared layout for the centered start screen and the docked chat editor.
use super::*;
use ratatui::{
    layout::Rect,
    style::Stylize,
    text::{Line, Span},
    widgets::{Block, Clear},
};
pub(super) const BASE: Color = Color::Rgb(19, 20, 23);
pub(super) const PANEL: Color = Color::Rgb(34, 36, 41);
pub(super) const INK: Color = Color::Rgb(235, 235, 232);
pub(super) const SUB: Color = Color::Rgb(166, 170, 181);
pub(super) const MINT: Color = Color::Rgb(126, 220, 193);
const LOGO: [&str; 4] = [
    "██████  ████  ██  ██  ██████",
    "██       ██    ████   ██  ██",
    "█████    ██    ████   ██  ██",
    "██      ████  ██  ██  ██████",
];

pub(super) fn band(area: Rect, offset: u16, height: u16) -> Rect {
    let y = offset.min(area.height);
    Rect::new(area.x, area.y + y, area.width, height.min(area.height - y))
}

pub(super) fn center(area: Rect, width: u16) -> Rect {
    let width = width.min(area.width);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y,
        width,
        area.height,
    )
}
pub(super) fn fill(f: &mut ratatui::Frame<'_>, area: Rect, bg: Color) {
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default().style(Style::default().bg(bg).fg(INK)),
        area,
    );
}

pub(super) fn home_panel(area: Rect) -> Rect {
    let area = center(area, 76);
    let height = area.height.min(if area.height >= 17 {
        15
    } else if area.height >= 9 {
        8
    } else {
        6
    });
    band(area, (area.height - height) / 2, height)
}

pub(super) fn render(frame: &mut ratatui::Frame<'_>, area: Rect, name: &str, hint: &str) {
    let panel = home_panel(area);
    if panel.height >= 15 && panel.width >= 30 {
        for (i, line) in LOGO.iter().enumerate() {
            let (left, right) =
                line.split_at(line.char_indices().nth(12).map_or(line.len(), |x| x.0));
            frame.render_widget(
                Paragraph::new(Line::from(vec![left.fg(INK), right.fg(MINT)])).centered(),
                band(panel, i as u16, 1),
            );
        }
    }
    if panel.height >= 8 {
        let status = if hint.is_empty() {
            if panel.width < 60 { name } else { "" }
        } else {
            hint
        };
        frame.render_widget(
            Paragraph::new(header::clip(status, panel.width.into()))
                .centered()
                .fg(SUB),
            band(panel, panel.height - 1, 1),
        );
    }
}

#[derive(Default)]
pub(super) struct Ui {
    pub menu: palette::Menu,
    pub sidebar: bool,
    pub mono: bool,
    pub reduced: bool,
    pub mouse_off: bool,
    pub leader: bool,
    pub clicks: Vec<(Rect, &'static str)>,
    pub session: String,
    pub summary: String,
    pub changes: Vec<String>,
    pub pins: Vec<String>,
}

// Shared by keyboard dispatch and the clickable Ctrl+X menu.
pub(super) const COMMANDS: &[(char, &str, &str)] = &[
    ('c', "Connect", "/connect"),
    ('m', "Models", "/models"),
    ('l', "Sessions", "/sessions"),
    ('d', "Diff", "/diff"),
    ('p', "Retry", "/retry"),
    ('v', "Stream", "/stream"),
    ('h', "Timeline", "/timeline"),
    ('b', "Sidebar", "/sidebar"),
    ('a', "Mode", "/agents"),
    ('u', "Usage", "/usage"),
    ('o', "Overview", "/overview"),
    ('n', "New", "/new"),
    ('e', "Editor", "/editor"),
    ('y', "Copy", "/copy"),
    ('t', "Theme", "/theme"),
    ('?', "Help", "/shortcuts"),
];

impl Ui {
    fn command_grid(&mut self, f: &mut ratatui::Frame<'_>, panel: Rect, accent: Color) {
        let columns = (panel.width / 14).clamp(1, 4);
        let rows = (COMMANDS.len() as u16).div_ceil(columns).min(panel.y);
        if rows == 0 || panel.width < 6 {
            return;
        }
        let area = Rect::new(panel.x, panel.y - rows, panel.width, rows);
        fill(f, area, PANEL);
        let width = area.width / columns;
        for (i, &(key, label, command)) in
            COMMANDS.iter().take((rows * columns) as usize).enumerate()
        {
            let i = i as u16;
            let cell = Rect::new(area.x + i % columns * width, area.y + i / columns, width, 1);
            let row = Line::from(vec![
                format!(" {} ", key.to_ascii_uppercase()).fg(accent).bold(),
                header::clip(label, (width - 3).into()).fg(INK),
            ]);
            f.render_widget(Paragraph::new(row), cell);
            self.clicks.push((cell, command));
        }
    }
}

// Prefer word boundaries in the narrow session panel. Long unbroken
// identifiers still wrap at terminal cell boundaries.
fn panel_lines(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    for line in text.lines() {
        let mut row = String::new();
        for word in line.split_whitespace() {
            if !row.is_empty() && row.width() + 1 + word.width() > width {
                lines.push(std::mem::take(&mut row));
            }
            if word.width() > width {
                for part in wrap(word, width) {
                    if !row.is_empty() {
                        lines.push(std::mem::take(&mut row));
                    }
                    row.push_str(part);
                }
            } else {
                if !row.is_empty() {
                    row.push(' ');
                }
                row.push_str(word);
            }
        }
        if !row.is_empty() {
            lines.push(row);
        }
    }
    lines
}
#[test]
fn panel_wraps_words_before_splitting_long_paths() {
    assert_eq!(
        panel_lines("Fix the arithmetic in math.rs", 26),
        ["Fix the arithmetic in", "math.rs"]
    );
    assert_eq!(panel_lines("one 中中中", 4), ["one", "中中", "中"]);
}

impl Ui {
    pub fn sidebar(
        &self,
        f: &mut ratatui::Frame<'_>,
        area: Rect,
        title: &Header,
        workspace: &str,
        pastes: usize,
    ) {
        fill(f, area, PANEL);
        let mut lines = vec![Line::from("  SESSION").fg(MINT).bold(), Line::default()];
        let mut item = |label: &str, value: &str| {
            lines.push(Line::from(format!("  {label}")).fg(SUB));
            for chunk in panel_lines(value, usize::from(area.width.saturating_sub(4).max(1)))
                .into_iter()
                .take(3)
            {
                lines.push(Line::from(format!("  {chunk}")).fg(INK));
            }
            lines.push(Line::default());
        };
        item("Workspace", workspace);
        item(
            "Conversation",
            if self.session.is_empty() {
                "New session"
            } else {
                &self.session
            },
        );
        if !self.summary.is_empty() {
            item("Last turn", &self.summary.replace("  ·  ", "\n"));
        }
        if !self.changes.is_empty() {
            item("Files touched", &self.changes.join("\n"));
        }
        if let Some(percent) = title.percent {
            let n = percent / 5;
            item(
                "History",
                &format!("{}{} {percent}%", "━".repeat(n), "─".repeat(20 - n)),
            );
        }
        item(
            "Attachments",
            &format!("{} pinned  ·  {pastes} pastes", self.pins.len()),
        );
        for pin in self.pins.iter().take(5) {
            lines.push(Line::from(format!("  {pin}")));
        }
        f.render_widget(
            Paragraph::new(lines),
            band(area, 1, area.height.saturating_sub(2)),
        );
        f.render_widget(
            Paragraph::new("  Ctrl+B  Hide").fg(SUB),
            band(area, area.height.saturating_sub(1), 1),
        );
    }

    fn footer(
        &mut self,
        f: &mut ratatui::Frame<'_>,
        area: Rect,
        text: &str,
        workspace: &str,
        empty: bool,
    ) {
        if area.is_empty() {
            return;
        }
        let mut x = area.x;
        if self.leader || self.menu.open() || !empty {
            let label = if self.leader {
                if area.width < 50 {
                    "Ctrl+X  S save  R restore  ? help  Esc"
                } else {
                    "Ctrl+X   S save draft   R restore   ? help   Q quit   Esc cancel"
                }
            } else if self.menu.open() {
                "↑↓ select   Tab insert   Esc dismiss   Enter confirm"
            } else {
                text
            };
            f.render_widget(
                Paragraph::new(header::clip(label, area.width.into())).fg(SUB),
                area,
            );
            return;
        }
        if area.width >= 60 {
            let label = header::clip(workspace, usize::from(area.width - 52).min(24));
            f.render_widget(Paragraph::new(label).fg(SUB), area);
            x = area.right() - 50;
        }
        let links = [
            ("Ctrl+P", "Commands", "/commands"),
            ("F3", "Sessions", "/sessions"),
            ("Alt+Enter", "newline", ""),
        ];
        for (key, label, cmd) in links {
            let width = (key.len() + label.len() + 1) as u16;
            if x + width > area.right() {
                break;
            }
            let hit = Rect::new(x, area.y, width, 1);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    key.fg(INK),
                    Span::styled(format!(" {label}"), Style::default().fg(SUB)),
                ])),
                hit,
            );
            if !cmd.is_empty() {
                self.clicks.push((hit, cmd));
            }
            x += width + 3;
        }
    }

    pub fn compose(
        &mut self,
        f: &mut ratatui::Frame<'_>,
        region: Rect,
        editor: &Editor,
        title: &Header,
        workspace: &str,
        status: &str,
    ) {
        self.clicks.clear();
        self.menu.hits.clear();
        let height = region
            .height
            .saturating_sub(u16::from(region.height >= 3))
            .min(14);
        let panel = band(region, 0, height);
        if panel.is_empty() {
            return;
        }
        let accent = match title.mode.as_str() {
            "PLAN" => Color::Rgb(239, 192, 118),
            "EXPLORE" => Color::Rgb(155, 190, 251),
            "SCOUT" => Color::Rgb(208, 163, 252),
            _ => MINT,
        };
        fill(f, panel, PANEL);
        let pad = if panel.width >= 9 { 2 } else { 0 };
        let rail = Rect::new(panel.x, panel.y, 1, panel.height);
        if pad > 0 {
            f.render_widget(
                Paragraph::new("┃\n".repeat(height as usize)).fg(accent),
                rail,
            );
        }
        let mut field = Rect::new(
            panel.x + pad,
            panel.y,
            panel.width.saturating_sub(pad * 2),
            height,
        );
        if height >= 3 {
            field.height -= 2;
            if height >= 5 {
                field.y += 1;
                field.height -= 1;
            }
            let info = Rect::new(field.x, panel.bottom() - 2, field.width, 1);
            let mode = &title.mode;
            let model = if title.provider == "no provider" {
                "Connect provider  F6".to_owned()
            } else if title.model == "no model" {
                "Choose model  F5".into()
            } else {
                format!("{}  ·  {}", title.model, title.provider)
            };
            let mode_width = mode.len() as u16;
            let mut spans = vec![
                mode.clone().fg(accent).bold(),
                "   ".into(),
                header::clip(
                    &model,
                    usize::from(info.width.saturating_sub(mode_width + 3)),
                )
                .fg(INK),
            ];
            let used = spans.iter().map(Span::width).sum::<usize>();
            let suffix = "Shift+Tab mode";
            if used + suffix.len() + 2 <= info.width as usize {
                spans.push(" ".repeat(info.width as usize - used - suffix.len()).into());
                spans.push(suffix.fg(SUB));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), info);
            self.clicks.push((
                Rect::new(info.x, info.y, mode_width.min(info.width), 1),
                "/mode",
            ));
            if info.width > mode_width + 3 {
                self.clicks.push((
                    Rect::new(
                        info.x + mode_width + 3,
                        info.y,
                        (info.width - mode_width - 3).min(model.width() as u16),
                        1,
                    ),
                    if title.provider == "no provider" {
                        "/setup"
                    } else {
                        "/models"
                    },
                ));
            }
            if info.width >= suffix.len() as u16 + used as u16 + 2 {
                self.clicks.push((
                    Rect::new(
                        info.right() - suffix.len() as u16,
                        info.y,
                        suffix.len() as u16,
                        1,
                    ),
                    "/mode next",
                ));
            }
            f.render_widget(
                Paragraph::new("▀".repeat(panel.width as usize))
                    .fg(PANEL)
                    .bg(BASE),
                band(panel, height - 1, 1),
            );
        }
        let (view, cursor) = composer_layout(editor, field.width.into(), field.height.into());
        if editor.value.is_empty() && field.width > 18 {
            let example = if field.width >= 53 {
                "Ask anything…  \"Where is the entry point?\""
            } else {
                "Ask anything…"
            };
            f.render_widget(
                Paragraph::new(Line::from(vec!["› ▏".fg(accent), example.fg(SUB)])),
                field,
            );
        } else {
            f.render_widget(Paragraph::new(view).fg(INK), field);
        }
        if !field.is_empty() {
            f.set_cursor_position((
                field.x + cursor.0.min(field.width - 1),
                field.y + cursor.1.min(field.height - 1),
            ));
        }
        let attachment_hint = format!(
            "{} {} attached   ·   Remove @path to detach   ·   Enter send",
            editor.files.len(),
            if editor.files.len() == 1 {
                "file"
            } else {
                "files"
            }
        );
        let multiline = format!(
            "{} lines   ·   F7 editor   Ctrl+Z undo   Ctrl+X S save   Enter send",
            editor.value.split('\n').count()
        );
        let waiting = status.starts_with("Try again in ");
        let hint = if waiting {
            status
        } else if !editor.files.is_empty() {
            &attachment_hint
        } else if editor.value.contains('\n') {
            &multiline
        } else if editor.value.starts_with("/providers use ") {
            "Enter model ID   Enter switch   Esc cancel"
        } else {
            status
        };
        self.footer(
            f,
            band(region, height, 1),
            hint,
            workspace,
            editor.value.is_empty() && !workspace.is_empty() && !waiting,
        );
        if self.leader {
            self.command_grid(f, panel, accent);
        } else if self.menu.open() && panel.y > 0 {
            let count = (self.menu.items.len() as u16).min(9).min(panel.y);
            let start = (self.menu.at + 1).saturating_sub(count as usize);
            let menu = Rect::new(panel.x, panel.y - count, panel.width, count);
            fill(f, menu, PANEL);
            for (n, (cmd, desc)) in self
                .menu
                .items
                .iter()
                .skip(start)
                .take(count.into())
                .enumerate()
            {
                let selected = start + n == self.menu.at;
                let row = band(menu, n as u16, 1);
                let label = if row.width < 30 || cmd.width() + desc.width() + 4 > row.width as usize
                {
                    format!("  {cmd}")
                } else {
                    format!("  {cmd:<18} {desc}")
                };
                let style = if selected {
                    Style::default().bg(accent).fg(BASE).bold()
                } else {
                    Style::default().fg(INK)
                };
                f.render_widget(
                    Paragraph::new(header::clip(&label, row.width.into())).style(style),
                    row,
                );
                self.menu.hits.push((row, start + n));
            }
        }
    }
}

impl Screen {
    pub fn set_workspace(&mut self, path: &std::path::Path) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.workspace = fixo_telemetry::display_text(&name)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }
    pub fn session_info(&mut self, id: Option<&str>, pins: &[std::path::PathBuf]) {
        self.ui.session = self.transcript.subject().unwrap_or_else(|| {
            header::clip(&fixo_telemetry::display_text(id.unwrap_or_default()), 24)
        });
        self.ui.pins = pins
            .iter()
            .map(|p| fixo_telemetry::display_text(&p.to_string_lossy()))
            .collect();
    }
}

#[test]
fn home_fits_compact_and_regular_terminals() -> Result<()> {
    for (width, height) in [(1, 1), (26, 5), (40, 9), (80, 17), (120, 34)] {
        let mut term = Terminal::new(ratatui::backend::TestBackend::new(width, height))?;
        term.draw(|frame| {
            let area = frame.area();
            let home = home_panel(area);
            render(frame, area, "project🦀", "Choose a provider");
            let mut ui = Ui::default();
            let h = Header::new(fixo_core::AgentMode::Build, "no provider", "no model", None);
            ui.compose(
                frame,
                band(home, if home.height >= 15 { 6 } else { 0 }, 7),
                &Editor::default(),
                &h,
                "project🦀",
                "",
            );
        })?;
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        if width >= 40 {
            assert!(text.contains("Commands") && text.contains("Connect provider"));
        }
        if height >= 17 {
            assert!(text.contains("██████") && text.contains("Choose a provider"));
        }
    }
    Ok(())
}
