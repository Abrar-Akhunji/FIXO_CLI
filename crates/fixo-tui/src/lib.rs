//! Terminal ownership lives here. The agent sends events and never writes stdout.
mod activity;
pub use activity::{Dashboard, DashboardSnapshot, activity_channel};
mod completion;
mod dialog;
mod diff;
mod drafts;
use markdown::Role;
mod header;
mod home;
mod palette;
pub use header::Header;
mod markdown;
mod scroll;
mod secret;
mod terminal_info;
use anyhow::Result;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyCode, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Style},
    widgets::Paragraph,
};
use std::{
    io::{self, IsTerminal, Stdout, Write},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn restore() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        crossterm::cursor::Show
    );
}
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        restore()
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Line(String),
    Timeout,
    Closed,
}
#[derive(Default, Clone)]
struct Editor {
    anchor: Option<usize>,
    pasted: bool,
    files: Vec<String>,
    value: String,
    at: usize,
}
impl Editor {
    fn selection(&self) -> Option<std::ops::Range<usize>> {
        let anchor = self.anchor?;
        let range = anchor.min(self.at)..anchor.max(self.at);
        (!range.is_empty() && self.value.get(range.clone()).is_some()).then_some(range)
    }
    fn remove_selection(&mut self) -> bool {
        let range = self.selection();
        self.anchor = None;
        if let Some(range) = range {
            self.at = range.start;
            self.value.drain(range);
            true
        } else {
            false
        }
    }
    fn select_motion(&mut self, key: event::KeyEvent) -> bool {
        let select = key.modifiers.contains(KeyModifiers::SHIFT);
        let word = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if !matches!(
            key.code,
            KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Home
                | KeyCode::End
        ) {
            return false;
        }
        if !select {
            if let Some(range) = self.selection()
                && !word
                && matches!(key.code, KeyCode::Left | KeyCode::Right)
            {
                self.at = if key.code == KeyCode::Left {
                    range.start
                } else {
                    range.end
                };
                self.anchor = None;
                return true;
            }
            self.anchor = None;
            return false;
        }
        self.anchor.get_or_insert(self.at);
        match key.code {
            KeyCode::Left | KeyCode::Right if word => self.word(key.code == KeyCode::Left),
            KeyCode::Left => self.left(),
            KeyCode::Right => self.right(),
            KeyCode::Up | KeyCode::Down => self.vertical(key.code == KeyCode::Up),
            KeyCode::Home if word => self.at = 0,
            KeyCode::End if word => self.at = self.value.len(),
            KeyCode::Home => self.control('a'),
            KeyCode::End => self.control('e'),
            _ => return false,
        }
        if self.anchor == Some(self.at) {
            self.anchor = None;
        }
        true
    }
    fn insert(&mut self, text: &str) {
        self.remove_selection();
        self.value.insert_str(self.at, text);
        self.at += text.len();
    }
    fn left(&mut self) {
        self.at = self.value[..self.at]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |p| p.0);
    }
    fn right(&mut self) {
        self.at += self.value[self.at..]
            .graphemes(true)
            .next()
            .map_or(0, str::len);
    }
    fn vertical(&mut self, up: bool) {
        let current = self.value[..self.at].rfind('\n').map_or(0, |i| i + 1);
        let column = self.value[current..self.at].width();
        let target = if up {
            if current == 0 {
                return;
            }
            self.value[..current - 1].rfind('\n').map_or(0, |i| i + 1)
        } else {
            let Some(i) = self.value[self.at..].find('\n') else {
                return;
            };
            self.at + i + 1
        };
        let mut remaining = column;
        self.at = target;
        for g in self.value[target..].graphemes(true) {
            if g == "\n" || g.width() > remaining {
                break;
            }
            self.at += g.len();
            remaining -= g.width();
        }
    }
    fn word(&mut self, left: bool) {
        if left {
            let mut started = false;
            for g in self.value[..self.at].graphemes(true).rev() {
                if started && g.trim().is_empty() {
                    break;
                }
                self.at -= g.len();
                started |= !g.trim().is_empty();
            }
        } else {
            let mut started = false;
            for g in self.value[self.at..].graphemes(true) {
                if started && g.trim().is_empty() {
                    break;
                }
                self.at += g.len();
                started |= !g.trim().is_empty();
            }
        }
    }
    fn erase_word(&mut self, left: bool) {
        if self.remove_selection() {
            return;
        }
        let old = self.at;
        self.word(left);
        let start = old.min(self.at);
        self.value.drain(start..old.max(self.at));
        self.at = start;
    }
    fn backspace(&mut self) {
        if self.remove_selection() {
            return;
        }
        let end = self.at;
        self.left();
        self.value.drain(self.at..end);
    }
    fn delete(&mut self) {
        if self.remove_selection() {
            return;
        }
        let at = self.at;
        self.right();
        self.value.drain(at..self.at);
        self.at = at;
    }
    fn control(&mut self, key: char) {
        if matches!(key, 'w' | 'u' | 'k') && self.remove_selection() {
            return;
        }
        let left = &self.value[..self.at];
        let right = &self.value[self.at..];
        match key {
            'a' => self.at = left.rfind('\n').map_or(0, |n| n + 1),
            'e' => self.at += right.find('\n').unwrap_or(right.len()),
            'u' | 'w' => {
                let start = if key == 'u' {
                    left.rfind('\n').map_or(0, |n| n + 1)
                } else {
                    // Treat paths and emoji as intact words. Erase trailing spaces first.
                    left.grapheme_indices(true)
                        .rev()
                        .skip_while(|(_, g)| g.trim().is_empty())
                        .take_while(|(_, g)| !g.trim().is_empty())
                        .last()
                        .map_or(0, |(i, _)| i)
                };
                self.value.drain(start..self.at);
                self.at = start;
            }
            'k' => {
                let count = right.find('\n').map_or(right.len(), |n| n.max(1));
                self.value.drain(self.at..self.at + count);
            }
            _ => {}
        }
    }
    fn set(&mut self, text: String) {
        self.anchor = None;
        self.pasted = false;
        self.files.clear();
        self.at = text.len();
        self.value = text;
    }
    fn display(&self) -> String {
        let (left, right) = self.value.split_at(self.at);
        format!("› {left}▏{right}")
    }
}
// Recolor the complete frame after rendering, including dialogs and
// markdown spans that override widget styles.
fn finish(frame: &mut ratatui::Frame<'_>, inverted: bool, mono: bool) {
    contrast(frame, inverted);
    if mono {
        for cell in &mut frame.buffer_mut().content {
            if cell.bg == home::MINT || cell.fg == home::BASE {
                cell.modifier.insert(ratatui::style::Modifier::REVERSED);
            }
            cell.fg = Color::Reset;
            cell.bg = Color::Reset;
            cell.modifier.remove(ratatui::style::Modifier::DIM);
        }
    }
}
fn contrast(frame: &mut ratatui::Frame<'_>, inverted: bool) {
    if !inverted {
        return;
    }
    for cell in &mut frame.buffer_mut().content {
        cell.bg = Color::White;
        cell.fg = match cell.fg {
            Color::LightRed | Color::Red => Color::Rgb(125, 15, 34),
            Color::LightGreen | Color::Green => Color::Rgb(0, 78, 35),
            Color::LightMagenta | Color::Magenta => Color::Rgb(88, 35, 114),
            Color::LightBlue | Color::Cyan | Color::LightCyan => Color::Rgb(0, 50, 100),
            _ => Color::Black,
        };
        cell.modifier.remove(ratatui::style::Modifier::DIM);
    }
}
fn screen_areas(area: ratatui::layout::Rect) -> [ratatui::layout::Rect; 4] {
    use ratatui::layout::Rect;
    let head = u16::from(area.height >= 4);
    let footer = u16::from(area.height >= 3);
    let prompt = if area.height >= 14 && area.width >= 30 {
        5
    } else if area.height >= 6 {
        3
    } else {
        area.height.min(1)
    };
    let body = area.height - head - footer - prompt;
    let row = |offset, height| Rect::new(area.x, area.y + offset, area.width, height);
    [
        row(0, head),
        row(head, body),
        row(head + body, footer),
        row(head + body + footer, prompt),
    ]
}
fn composer_view(editor: &Editor, width: usize, height: usize) -> ratatui::text::Text<'static> {
    composer_layout(editor, width, height).0
}
fn composer_layout(
    editor: &Editor,
    width: usize,
    height: usize,
) -> (ratatui::text::Text<'static>, (u16, u16)) {
    use ratatui::text::{Line, Span, Text};
    if height == 0 || width == 0 {
        return (Text::default(), (0, 0));
    }
    let line = editor.display();
    let rows = wrap(&line, width);
    // A literal cursor glyph can occur inside pasted text. Locate our own
    // marker by its byte offset in the formatted line instead of its value.
    let marker = line.as_ptr() as usize + "› ".len() + editor.at;
    let cursor = rows
        .iter()
        .position(|row| {
            let start = row.as_ptr() as usize;
            (start..start + row.len()).contains(&marker)
        })
        .unwrap_or_default();
    let start = (cursor + 1).saturating_sub(height);
    let col = rows
        .get(cursor)
        .and_then(|row| row.get(..marker.saturating_sub(row.as_ptr() as usize)))
        .map_or(0, UnicodeWidthStr::width);
    let selection = editor.selection().map(|range| {
        let offset = "› ".len()
            + if editor.at == range.start {
                "▏".len()
            } else {
                0
            };
        range.start + offset..range.end + offset
    });
    let visible = rows[start..(start + height).min(rows.len())]
        .iter()
        .map(|row| {
            let Some(selected) = &selection else {
                return Line::from((*row).to_owned());
            };
            let offset = row.as_ptr() as usize - line.as_ptr() as usize;
            let lo = selected.start.saturating_sub(offset).min(row.len());
            let hi = selected.end.saturating_sub(offset).min(row.len());
            if lo == hi {
                return Line::from((*row).to_owned());
            }
            Line::from(vec![
                Span::raw(row[..lo].to_owned()),
                Span::styled(
                    row[lo..hi].to_owned(),
                    Style::default().add_modifier(ratatui::style::Modifier::REVERSED),
                ),
                Span::raw(row[hi..].to_owned()),
            ])
        })
        .collect::<Vec<_>>();
    (Text::from(visible), (col as u16, (cursor - start) as u16))
}
pub struct Screen {
    prompts: Option<tokio::sync::mpsc::Receiver<fixo_core::LocalPrompt>>,
    terminal: Option<Terminal<CrosstermBackend<Stdout>>>,
    _guard: Option<Guard>,
    ui: home::Ui,
    turn_files: Vec<String>,
    workspace: String,
    last_answer: String,
    plain_review: bool,
    cooldown: Option<std::time::Instant>,
    transcript: markdown::Transcript,
    input: Editor,
    drafts: drafts::Drafts,
    inverted: bool,
    pastes: Vec<String>,
    lines: Option<std::sync::mpsc::Receiver<io::Result<String>>>,
    request: Option<std::sync::mpsc::Sender<()>>,
    reading: bool,
    scroll: scroll::Scroll,
    history: Vec<String>,
    draft: Option<Editor>,
    at: usize,
}
impl Screen {
    pub fn open(inline: bool) -> Result<Self> {
        let mut s = Self {
            prompts: None,
            terminal: None,
            _guard: None,
            ui: home::Ui::default(),
            turn_files: vec![],
            workspace: String::new(),
            last_answer: String::new(),
            plain_review: false,
            cooldown: None,
            transcript: Default::default(),
            input: Editor::default(),
            drafts: Default::default(),
            inverted: false,
            pastes: vec![],
            lines: None,
            request: None,
            reading: false,
            scroll: Default::default(),
            history: vec![],
            draft: None,
            at: 0,
        };
        if inline {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            // Read one ordinary line per request. Never compete with a hidden prompt.
            let (request, requests) = std::sync::mpsc::channel();
            s.request = Some(request);
            std::thread::spawn(move || {
                let mut input = io::stdin().lines();
                while requests.recv().is_ok() {
                    let Some(line) = input.next() else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            s.lines = Some(rx);
        } else {
            terminal::enable_raw_mode()?;
            s._guard = Some(Guard);
            execute!(
                io::stdout(),
                EnterAlternateScreen,
                EnableMouseCapture,
                EnableBracketedPaste
            )?;
            s.terminal = Some(Terminal::new(CrosstermBackend::new(io::stdout()))?);
        }
        Ok(s)
    }
    pub fn toggle_theme(&mut self) -> &'static str {
        self.inverted = !self.inverted;
        if self.inverted {
            "High contrast"
        } else {
            "Dark"
        }
    }
    pub fn pastes(&self) -> String {
        if self.pastes.is_empty() {
            return "No paste attachments".into();
        }
        self.pastes
            .iter()
            .enumerate()
            .map(|(i, s)| {
                format!(
                    "#{}   {} lines   {} bytes   /view {}   /edit {}",
                    i + 1,
                    s.lines().count(),
                    s.len(),
                    i + 1,
                    i + 1
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn paste(&mut self, text: &str) {
        let clean = completion::paste_text(text);
        if clean.is_empty() {
            return;
        }
        self.input.pasted = true;
        if self.pastes.len() < 32 {
            self.pastes.push(clean.clone());
        }
        self.input.insert(&clean);
    }
    fn paste_at(&self, id: usize) -> Result<&str> {
        self.pastes
            .get(
                id.checked_sub(1)
                    .ok_or_else(|| anyhow::anyhow!("invalid paste id"))?,
            )
            .map(String::as_str)
            .ok_or_else(|| anyhow::anyhow!("paste not found"))
    }
    pub fn view_paste(&self, id: usize) -> Result<String> {
        let text = self.paste_at(id)?;
        Ok(format!(
            "Paste #{id} · {} lines\n{text}",
            text.lines().count()
        ))
    }
    pub fn clear_pastes(&mut self) {
        self.pastes.clear();
    }
    pub fn edit_paste(&mut self, id: usize) -> Result<()> {
        self.input.set(self.paste_at(id)?.to_owned());
        self.input.pasted = true;
        Ok(())
    }
    // A restored draft may have originated from a multi-line paste. Never
    // automatically persist it when the user resubmits after setup.
    pub fn restore_draft(&mut self, input: &str) {
        if !self.input.value.trim().is_empty() {
            self.stash();
            if !self.input.value.trim().is_empty() {
                return;
            }
        }
        self.prefill(input.to_owned());
        self.input.pasted = true;
        self.input.files = std::mem::take(&mut self.turn_files);
    }
    pub fn take_turn_files(&mut self) -> Vec<String> {
        std::mem::take(&mut self.turn_files)
    }
    pub fn prefill(&mut self, input: String) {
        self.drafts.reset();
        self.input.set(completion::paste_text(&input));
    }
    pub fn clear(&mut self) {
        self.clear_pastes();
        self.transcript.clear();
        self.last_answer.clear();
        self.ui.changes.clear();
        self.ui.summary.clear();
        self.scroll.reset();
    }
    pub fn push(&mut self, text: &str) {
        self.append(Role::Local, text);
    }
    pub fn user(&mut self, text: &str) {
        self.append(Role::User, text);
    }
    pub fn assistant(&mut self, text: &str) {
        self.last_answer = fixo_telemetry::display_text(text);
        self.append(Role::Assistant, text);
    }
    pub fn report(&mut self, result: &fixo_core::RunResult) {
        let mut status = fixo_telemetry::display_text(&result.status_line());
        if status == "done"
            && result
                .response
                .trim()
                .trim_end_matches('.')
                .eq_ignore_ascii_case("done")
        {
            if result.verification == fixo_core::VerificationStatus::Passed
                && !result.checks.is_empty()
            {
                status = "Verification passed".into();
            } else if self.terminal.is_none() {
                return;
            }
        }
        if !result.modified.is_empty()
            && result.checks.is_empty()
            && result.verification == fixo_core::VerificationStatus::Unverified
            && result.outcome == fixo_core::TaskOutcome::Changed
        {
            status.push_str(" · Changes saved. No checks ran. Review /diff or run /test.");
        }
        if result
            .stats
            .as_ref()
            .is_some_and(|stats| !stats.evidence.is_empty())
        {
            status.push_str(" · /evidence shows source lines");
        }
        if self.terminal.is_none() {
            self.push(&status);
            return;
        }
        self.ui.changes = result
            .modified
            .iter()
            .take(3)
            .map(|p| fixo_telemetry::display_text(&p.to_string_lossy()))
            .collect();
        let mut details = vec![];
        if let Some(stats) = &result.stats
            && stats.duration_ms > 0
        {
            details.push(fixo_core::duration(stats.duration_ms));
        }
        let usage = result.usage;
        if usage.requests > 0
            && usage.input_reports == usage.requests
            && usage.output_reports == usage.requests
        {
            details.push(format!(
                "{} tokens",
                usage.input_tokens.saturating_add(usage.output_tokens)
            ));
        }
        if !result.modified.is_empty() {
            let count = result.modified.len();
            details.push(format!(
                "{count} {} touched",
                if count == 1 { "file" } else { "files" }
            ));
        }
        if !result.rolled_back.is_empty() {
            details.push(format!("{} rolled back", result.rolled_back.len()));
        }
        if !result.checks.is_empty() {
            details.push(format!(
                "{}/{} checks passed",
                result.checks.iter().filter(|c| c.passed()).count(),
                result.checks.len()
            ));
        }
        self.ui.summary = if details.is_empty() {
            status.clone()
        } else {
            details.join("  ·  ")
        };
        if details.is_empty() {
            self.push(&status);
        } else {
            self.push(&format!("{status}   ·   {}", self.ui.summary));
        }
    }
    pub fn patch(&mut self, text: &str) {
        self.append(Role::Diff, text);
    }
    fn append(&mut self, role: Role, text: &str) {
        let safe: String = text
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\n' || (role == Role::Diff && *ch == '\t'))
            .collect();
        if self.terminal.is_none() {
            println!("{safe}");
            return;
        }
        self.transcript.push(role, safe);
        self.scroll.reset();
    }
    pub fn configure(
        &mut self,
        light: bool,
        mono: bool,
        reduced: bool,
        no_mouse: bool,
    ) -> Result<()> {
        self.inverted = light;
        self.ui.mono = mono || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        self.ui.reduced = reduced;
        if self.terminal.is_some() && self.ui.mouse_off != no_mouse {
            if no_mouse {
                execute!(io::stdout(), DisableMouseCapture)?;
            } else {
                execute!(io::stdout(), EnableMouseCapture)?;
            }
        }
        self.ui.mouse_off = no_mouse;
        Ok(())
    }
    pub fn appearance(&self) -> [bool; 4] {
        [
            self.inverted,
            self.ui.mono,
            self.ui.reduced,
            self.ui.mouse_off,
        ]
    }
    pub fn settings(&mut self) -> Result<()> {
        loop {
            let mut prefs = self.appearance();
            let mut options = [
                "High contrast",
                "No color",
                "Reduced motion",
                "Native mouse selection",
            ]
            .into_iter()
            .zip(prefs)
            .map(|(label, enabled)| format!("{label:<30} {}", if enabled { "On" } else { "Off" }))
            .collect::<Vec<_>>();
            options.push("Done".into());
            let Some(i) = self.choose("Settings   ·   Enter toggles", &options)? else {
                break;
            };
            if i >= 4 {
                break;
            }
            prefs[i] = !prefs[i];
            self.configure(prefs[0], prefs[1], prefs[2], prefs[3])?;
        }
        Ok(())
    }
    pub fn sidebar(&mut self) -> Result<()> {
        if self
            .terminal
            .as_ref()
            .and_then(|t| t.size().ok())
            .is_some_and(|s| s.width < 100)
        {
            let mut items = vec![
                format!("Workspace   {}", self.workspace),
                format!(
                    "Session   {}",
                    if self.ui.session.is_empty() {
                        "New session"
                    } else {
                        &self.ui.session
                    }
                ),
                format!(
                    "{} pinned files   {} pastes",
                    self.ui.pins.len(),
                    self.pastes.len()
                ),
            ];
            items.extend(self.ui.pins.clone());
            self.choose("Session details", &items)?;
        } else {
            self.ui.sidebar = !self.ui.sidebar;
        }
        Ok(())
    }
    pub fn find_message(&mut self) -> Result<()> {
        let Some(t) = self.terminal.as_ref() else {
            return Ok(());
        };
        let width = t.size()?.width;
        let width = width
            .saturating_sub(if self.ui.sidebar && width >= 100 {
                31
            } else {
                1
            })
            .clamp(1, 107);
        let lines = self
            .transcript
            .lines(width.into())
            .iter()
            .enumerate()
            .rev()
            .map(|(i, l)| (i, l.to_string()))
            .filter(|(_, s)| !s.trim().is_empty())
            .collect::<Vec<_>>();
        let labels = lines.iter().map(|(_, s)| s.clone()).collect::<Vec<_>>();
        if let Some(i) = self.choose("Find in conversation", &labels)? {
            self.scroll.jump(lines[i].0);
        }
        Ok(())
    }
    pub fn shortcuts(&mut self) -> Result<()> {
        let list = [
            "Ctrl+P or F1     Search commands",
            "Ctrl+F           Find in conversation",
            "Ctrl+B           Session details",
            "Ctrl+R           Search history",
            "Shift+Tab        Cycle modes",
            "Ctrl+Z / Y       Undo / redo prompt edits",
            "Ctrl+X S / R     Save / restore draft",
            "Ctrl+X E or F7   Open external editor",
            "Ctrl+X Y         Copy latest answer",
            "Ctrl+X H         Conversation timeline",
            "Ctrl+O           Open recent sessions",
            "Ctrl+L           Redraw screen",
            "Ctrl+X P         Retry a failed prompt",
            "Ctrl+X Q         Quit",
            "Ctrl+X then M    Switch model",
            "Ctrl+X then L    Open sessions",
            "Ctrl+X then N    New session",
            "F2   Provider    F3   Sessions    F4   Mode",
            "F5   Models      F6   Guided setup",
            "/ or @           Complete commands or paths",
            "↑ ↓   Tab        Select and insert",
            "Ctrl / Alt / Shift+Enter    Insert a newline",
            "Alt+B / F        Move by word",
            "Alt+Backspace    Erase previous word",
            "Alt+D / Delete   Erase next word (hold Alt)",
            "Ctrl+U / K       Erase to line start / end",
            "Ctrl+X           Show clickable shortcuts",
            "Ctrl+X C / V     Connect / stream settings",
            "Ctrl+X O / U     Local overview / usage",
            "Ctrl+X D         Review changes",
            "Ctrl+A / E       Line start / end",
            "Shift+arrows     Select text (Ctrl for words)",
            "Shift+Home / End Select to start / end of line",
            "Ctrl+C           Copy selection · Esc deselect",
            "Ctrl+W           Erase previous word",
            "Ctrl+← / →       Move by word",
            "↑ / ↓            Move between lines or recall history",
            "PgUp / PgDn      Scroll transcript",
            "Ctrl+Home / End  First / latest message",
            "Esc              Dismiss or cancel",
            "Ctrl+C           Clear draft, quit if empty",
            "Ctrl+D / Q       Quit",
            "/settings        Appearance, motion and mouse",
            "--accessible     Plain scrolling interface",
        ]
        .map(String::from);
        self.choose("Keyboard shortcuts", &list)?;
        Ok(())
    }
    fn draw(
        &mut self,
        title: &Header,
        status: &str,
        progress: Option<&DashboardSnapshot>,
    ) -> Result<()> {
        let Some(t) = self.terminal.as_mut() else {
            return Ok(());
        };
        t.draw(|f| {
            let mut area = f.area();
            home::fill(f, area, home::BASE);
            self.ui.clicks.clear();
            self.ui.menu.hits.clear();
            if self.ui.sidebar && area.width >= 100 {
                area.width -= 30;
                self.ui.sidebar(
                    f,
                    ratatui::layout::Rect::new(area.right(), area.y, 30, area.height),
                    title,
                    &self.workspace,
                    self.pastes.len(),
                );
            }
            let width = area.width.min(108).saturating_sub(4).max(1) as usize;
            let expand = if self.input.value.len() < width.saturating_sub(3)
                && !self.input.value.contains('\n')
            {
                0
            } else {
                wrap(&self.input.display(), width)
                    .len()
                    .saturating_sub(3)
                    .min(8) as u16
            };
            let start = expand == 0
                && self.transcript.is_empty()
                && progress.is_none()
                && !self.workspace.is_empty();
            if start {
                let panel = home::home_panel(area);
                let hint = if self.input.value.is_empty() {
                    title.home_hint()
                } else {
                    ""
                };
                home::render(f, area, &self.workspace, hint);
                let field = if self.ui.menu.open() {
                    let h = area.height.min(7);
                    let top = area.height.saturating_sub(h).min(10).max(
                        (panel.y + if panel.height >= 15 { 6 } else { 0 }).min(area.height - h),
                    );
                    home::band(home::center(area, 76), top, h)
                } else {
                    home::band(panel, if panel.height >= 15 { 6 } else { 0 }, 7)
                };
                self.ui
                    .compose(f, field, &self.input, title, &self.workspace, status);
            } else {
                let area = home::center(area, 108);
                let [head, body, footer, prompt] = screen_areas(area);
                f.render_widget(Paragraph::new(title.line(head.width.into())), head);
                let dock_height = if progress.is_none() && area.height < 13 {
                    area.height.saturating_sub(5).clamp(1, 5)
                } else {
                    (7 + expand).min(area.height.saturating_sub(5).max(7))
                };
                let dock = home::band(area, area.height.saturating_sub(dock_height), dock_height);
                let body = if progress.is_none() {
                    home::band(area, head.height, dock.y.saturating_sub(head.bottom()))
                } else {
                    body
                };
                let width = usize::from(body.width.saturating_sub(1).max(1));
                let rows = self.transcript.lines(width);
                let mut live = vec![];
                if let Some(p) = progress {
                    if !p.recent.is_empty() {
                        live.extend(markdown::turn(Role::Activity, &p.recent.join("\n"), width));
                    }
                    if !p.preview.is_empty() {
                        live.extend(markdown::turn(Role::Assistant, &p.preview, width));
                    }
                }
                let total = rows.len() + live.len();
                let range = self.scroll.viewport(body, total);
                let first = range.start;
                let visible = range
                    .filter_map(|i| {
                        if i < rows.len() {
                            rows.get(i)
                        } else {
                            live.get(i - rows.len())
                        }
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                f.render_widget(Paragraph::new(visible), body);
                if total > body.height as usize && body.width > 1 && !body.is_empty() {
                    use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
                    let mut bar =
                        ScrollbarState::new(total.saturating_sub(body.height as usize) + 1)
                            .position(first)
                            .viewport_content_length(body.height as usize);
                    f.render_stateful_widget(
                        Scrollbar::new(ScrollbarOrientation::VerticalRight),
                        body,
                        &mut bar,
                    );
                }
                if let Some(snapshot) = progress {
                    let label = if self.ui.reduced {
                        status
                            .split_whitespace()
                            .filter(|s| !s.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)))
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        status.to_string()
                    };
                    f.render_widget(
                        Paragraph::new(format!(" {label}"))
                            .style(Style::default().fg(Color::LightYellow)),
                        footer,
                    );
                    home::fill(f, prompt, home::PANEL);
                    if self.input.value.is_empty() {
                        f.render_widget(
                            Paragraph::new(
                                snapshot.details(prompt.width.into(), prompt.height.into()),
                            ),
                            prompt,
                        );
                    } else {
                        let body = home::band(prompt, 1, prompt.height.saturating_sub(1));
                        f.render_widget(
                            Paragraph::new(" Next message   ·   Review when the task finishes")
                                .style(Style::default().fg(home::MINT)),
                            home::band(prompt, 0, 1),
                        );
                        f.render_widget(
                            Paragraph::new(composer_view(
                                &self.input,
                                body.width.into(),
                                body.height.into(),
                            )),
                            body,
                        );
                    }
                } else {
                    self.ui
                        .compose(f, dock, &self.input, title, &self.workspace, status);
                }
            }
            finish(f, self.inverted, self.ui.mono);
        })?;
        Ok(())
    }
    // Terminal::clear queries the cursor. Multiplexers and PTYs can ignore
    // that query, swallowing typed keys while the terminal waits for a reply.
    fn redraw(&mut self) -> Result<()> {
        if self.terminal.is_some() {
            execute!(
                io::stdout(),
                terminal::Clear(terminal::ClearType::All),
                crossterm::cursor::MoveTo(0, 0)
            )?;
            self.terminal = Some(Terminal::new(CrosstermBackend::new(io::stdout()))?);
        }
        Ok(())
    }
    pub fn set_cooldown(&mut self, wait: Duration) {
        self.cooldown = (!wait.is_zero()).then(|| std::time::Instant::now() + wait);
    }
    // Use the same editing keys while waiting for a reply. This handler
    // cannot submit a draft or approve a tool.
    fn edit_shortcut(&mut self, key: event::KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if self.input.select_motion(key) {
            self.drafts.boundary();
            return true;
        }
        match key.code {
            KeyCode::Char('c') if ctrl && self.input.selection().is_some() => {
                if let Some(range) = self.input.selection() {
                    match Self::copy_text(&self.input.value[range]) {
                        Ok(()) => {
                            self.input.anchor = None;
                            self.push("Selection copied");
                        }
                        Err(e) => self.push(&e.to_string()),
                    }
                }
            }
            KeyCode::Char('a' | 'A') if ctrl && key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.input.anchor = Some(0);
                self.input.at = self.input.value.len();
                self.drafts.boundary();
            }
            KeyCode::Char('z' | 'y') if ctrl => {
                self.drafts
                    .undo(&mut self.input, key.code == KeyCode::Char('y'));
            }
            KeyCode::Char('b' | 'f') if alt && !ctrl => {
                self.drafts.boundary();
                self.input.anchor = None;
                self.input.word(key.code == KeyCode::Char('b'));
            }
            KeyCode::Left | KeyCode::Right if ctrl || alt => {
                self.drafts.boundary();
                self.input.word(key.code == KeyCode::Left);
            }
            KeyCode::Backspace | KeyCode::Delete if ctrl || alt => {
                self.drafts.checkpoint(&self.input, false);
                self.input.erase_word(key.code == KeyCode::Backspace);
            }
            KeyCode::Char('d') if alt && !ctrl => {
                self.drafts.checkpoint(&self.input, false);
                self.input.erase_word(false);
            }
            KeyCode::Char(c @ ('a' | 'e' | 'k' | 'u' | 'w')) if ctrl => {
                if matches!(c, 'a' | 'e') {
                    self.input.anchor = None;
                    self.drafts.boundary();
                } else {
                    self.drafts.checkpoint(&self.input, false);
                }
                self.input.control(c);
            }
            KeyCode::Enter
                if key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT,
                ) =>
            {
                self.drafts.checkpoint(&self.input, false);
                self.input.insert("\n");
            }
            KeyCode::Char('j') if ctrl => {
                self.drafts.checkpoint(&self.input, false);
                self.input.insert("\n");
            }
            _ => return false,
        }
        true
    }
    pub fn read(
        &mut self,
        title: &Header,
        deadline: Option<std::time::Instant>,
        help: &str,
        paths: impl Fn(&str) -> Vec<String>,
    ) -> Result<Input> {
        self.turn_files.clear();
        if let Some(lines) = &self.lines {
            if !self.reading {
                if self.request.as_ref().is_none_or(|tx| tx.send(()).is_err()) {
                    return Ok(Input::Closed);
                }
                self.reading = true;
            }
            print!("› ");
            io::stdout().flush()?;
            let line = if let Some(end) = deadline {
                match lines.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
                    Ok(line) => line?,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Ok(Input::Timeout),
                    Err(_) => return Ok(Input::Closed),
                }
            } else {
                match lines.recv() {
                    Ok(line) => line?,
                    Err(_) => return Ok(Input::Closed),
                }
            };
            self.reading = false;
            return Ok(Input::Line(line));
        }
        loop {
            self.input.files.retain(|file| {
                self.input
                    .value
                    .split_whitespace()
                    .any(|token| token.strip_prefix('@') == Some(file.as_str()))
            });
            self.ui.menu.sync(&self.input, help, &paths);
            let now = std::time::Instant::now();
            let remaining = self
                .cooldown
                .map(|t| t.saturating_duration_since(now))
                .unwrap_or_default();
            let hint = if !remaining.is_zero() && !self.input.value.starts_with('/') {
                format!(
                    "Try again in {}s   ·   /connect switch provider   /overview local",
                    remaining.as_secs() + 1
                )
            } else {
                self.suggest(help)
            };
            self.draw(title, &hint, None)?;
            let refresh =
                (!remaining.is_zero()).then(|| now + remaining.min(Duration::from_secs(1)));
            if let Some(end) = deadline.into_iter().chain(refresh).min()
                && !event::poll(end.saturating_duration_since(std::time::Instant::now()))?
            {
                if deadline == Some(end) {
                    return Ok(Input::Timeout);
                }
                continue;
            }
            match event::read()? {
                event::Event::Key(k)
                    if k.kind == KeyEventKind::Press || k.kind == KeyEventKind::Repeat =>
                {
                    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                    if self.ui.leader {
                        self.ui.leader = false;
                        let command = match k.code {
                            KeyCode::Char('s') => {
                                self.stash();
                                continue;
                            }
                            KeyCode::Char('r') => {
                                self.pick_draft()?;
                                continue;
                            }
                            KeyCode::Char('q') => return Ok(Input::Closed),
                            KeyCode::Char(c) => home::COMMANDS
                                .iter()
                                .find(|(key, _, _)| *key == c.to_ascii_lowercase())
                                .map_or("/shortcuts", |(_, _, cmd)| *cmd),
                            KeyCode::Esc => continue,
                            _ => "/shortcuts",
                        };
                        return Ok(Input::Line(command.into()));
                    }
                    if self.edit_shortcut(k) {
                        continue;
                    }
                    match k.code {
                        KeyCode::Char(c) if !ctrl => {
                            self.drafts.checkpoint(&self.input, !c.is_whitespace())
                        }
                        KeyCode::Delete | KeyCode::Backspace | KeyCode::Tab => {
                            self.drafts.checkpoint(&self.input, false)
                        }
                        KeyCode::Enter if !k.modifiers.is_empty() || self.ui.menu.open() => {
                            self.drafts.checkpoint(&self.input, false)
                        }
                        _ => self.drafts.boundary(),
                    }
                    match k.code {
                        KeyCode::Char('o') if ctrl && !help.is_empty() => {
                            return Ok(Input::Line("/sessions".into()));
                        }
                        KeyCode::Char('l') if ctrl => self.redraw()?,
                        KeyCode::F(7) if !help.is_empty() => {
                            return Ok(Input::Line("/editor".into()));
                        }
                        KeyCode::Char('c') if ctrl && !self.input.value.is_empty() => {
                            self.drafts.reset();
                            self.input = Editor::default();
                            self.at = self.history.len();
                            self.draft = None;
                        }
                        KeyCode::Char('c' | 'd' | 'q') if ctrl => return Ok(Input::Closed),
                        KeyCode::Char('x') if ctrl && !help.is_empty() => self.ui.leader = true,
                        KeyCode::Char('p') if ctrl && !help.is_empty() => {
                            if let Some(command) = self.palette(help)? {
                                return Ok(command);
                            }
                        }
                        KeyCode::Char('b' | 'f' | 'g' | ',') if ctrl && !help.is_empty() => {
                            return Ok(Input::Line(
                                match k.code {
                                    KeyCode::Char('b') => "/sidebar",
                                    KeyCode::Char('f') => "/search",
                                    KeyCode::Char(',') => "/settings",
                                    _ => "/shortcuts",
                                }
                                .into(),
                            ));
                        }
                        KeyCode::Char('r') if ctrl => self.recall()?,
                        KeyCode::Char('n') if ctrl => self.navigate_history(false),
                        KeyCode::Char(c) if ctrl => self.input.control(c),
                        KeyCode::F(1) if !help.is_empty() => {
                            if let Some(command) = self.palette(help)? {
                                return Ok(command);
                            }
                        }
                        KeyCode::BackTab if !help.is_empty() => {
                            return Ok(Input::Line("/mode next".into()));
                        }
                        KeyCode::F(n @ 2..=6)
                            if !help.is_empty() && self.input.value.is_empty() =>
                        {
                            let shortcut = match n {
                                2 => "/providers use",
                                3 => "/sessions",
                                4 => "/mode",
                                5 => "/model list",
                                _ => "/setup",
                            };
                            return Ok(Input::Line(shortcut.into()));
                        }
                        KeyCode::Esc if self.input.selection().is_some() => {
                            self.input.anchor = None
                        }
                        KeyCode::Esc if self.ui.menu.open() => self.ui.menu.hidden = true,
                        KeyCode::Up | KeyCode::Down if self.ui.menu.open() => {
                            self.ui.menu.step(k.code == KeyCode::Up)
                        }
                        KeyCode::Enter
                            if self.ui.menu.open()
                                && (self.ui.menu.moved
                                    || (self.input.value.starts_with('/')
                                        && self.input.value != "/"
                                        && self.ui.menu.items[0]
                                            .0
                                            .starts_with(&self.input.value)
                                        && self.input.value != self.ui.menu.items[0].0))
                                && k.modifiers.is_empty() =>
                        {
                            self.ui.menu.accept(&mut self.input)
                        }
                        KeyCode::Tab | KeyCode::Enter
                            if !help.is_empty()
                                && self.input.value == "/"
                                && !self.input.pasted
                                && !self.ui.menu.moved
                                && k.modifiers.is_empty() =>
                        {
                            if let Some(command) = self.palette(help)? {
                                return Ok(command);
                            }
                        }
                        KeyCode::Tab if self.ui.menu.open() => self.ui.menu.accept(&mut self.input),
                        KeyCode::Tab => self.complete(help, &paths)?,
                        KeyCode::Left => self.input.left(),
                        KeyCode::Right => self.input.right(),
                        KeyCode::Home if ctrl => self.scroll.jump(0),
                        KeyCode::End if ctrl => self.scroll.reset(),
                        KeyCode::Home => self.input.at = 0,
                        KeyCode::End => self.input.at = self.input.value.len(),
                        KeyCode::Delete => self.input.delete(),
                        KeyCode::Char(c) => self.input.insert(c.encode_utf8(&mut [0; 4])),
                        KeyCode::Backspace => self.input.backspace(),
                        KeyCode::Enter
                            if self.input.value.trim().is_empty() && !help.is_empty() =>
                        {
                            self.input = Editor::default();
                        }
                        KeyCode::Enter => {
                            self.drafts.reset();
                            let submitted = std::mem::take(&mut self.input);
                            let s = submitted.value;
                            let mut words = s.split_whitespace();
                            let setup = matches!(
                                words.next(),
                                Some(
                                    "/connector"
                                        | "/connect"
                                        | "/connectors"
                                        | "/setup"
                                        | "/auth"
                                        | "/login"
                                        | "/lock"
                                        | "/unlock"
                                )
                            );
                            if setup
                                && (words.next().is_some_and(|s| {
                                    s.len() > 48
                                        || s.starts_with("sk-")
                                        || !s.bytes().all(|c| {
                                            c.is_ascii_alphanumeric() || b"_-".contains(&c)
                                        })
                                }) || words.next().is_some())
                            {
                                self.push("Use /connect with a provider ID only. Enter keys at the hidden prompt.");
                                continue;
                            }
                            if !submitted.pasted && s.trim() == "/commands" && !help.is_empty() {
                                if let Some(command) = self.palette(help)? {
                                    return Ok(command);
                                }
                                continue;
                            }
                            self.turn_files = submitted.files;
                            self.draft = None;
                            if !submitted.pasted && !setup {
                                self.remember(&s);
                            } else {
                                self.at = self.history.len();
                            }
                            if !setup
                                && (remaining.is_zero() || s.starts_with('/'))
                                && !matches!(
                                    s.trim(),
                                    "/retry"
                                        | "/undo"
                                        | "/redo"
                                        | "/stream"
                                        | "/shortcuts"
                                        | "/sessions"
                                        | "/commands"
                                        | "/terminal-setup"
                                )
                            {
                                self.user(&fixo_telemetry::display_text(&s));
                            }
                            return Ok(Input::Line(s));
                        }
                        KeyCode::Esc => {
                            self.drafts.checkpoint(&self.input, false);
                            self.input = self.draft.take().unwrap_or_default();
                            self.at = self.history.len();
                        }
                        KeyCode::Up | KeyCode::Down if self.input.value.contains('\n') => {
                            self.input.vertical(k.code == KeyCode::Up)
                        }
                        KeyCode::Up | KeyCode::Down => self.navigate_history(k.code == KeyCode::Up),
                        KeyCode::PageUp => self.scroll.page(true),
                        KeyCode::PageDown => self.scroll.page(false),
                        _ => {}
                    }
                }
                event::Event::Paste(s) => {
                    self.ui.leader = false;
                    self.drafts.checkpoint(&self.input, false);
                    self.paste(&s)
                }
                event::Event::Mouse(m) if !self.ui.mouse_off => {
                    let hit = |r: &ratatui::layout::Rect| r.contains((m.column, m.row).into());
                    if m.kind == MouseEventKind::Down(event::MouseButton::Left) {
                        self.ui.leader = false;
                        if let Some((_, index)) = self.ui.menu.hits.iter().find(|(r, _)| hit(r)) {
                            self.ui.menu.at = *index;
                            self.ui.menu.accept(&mut self.input);
                            continue;
                        }
                        if !help.is_empty()
                            && let Some((_, cmd)) = self.ui.clicks.iter().find(|(r, _)| hit(r))
                        {
                            if *cmd == "/commands" {
                                if let Some(command) = self.palette(help)? {
                                    return Ok(command);
                                }
                                continue;
                            }
                            return Ok(Input::Line((*cmd).to_owned()));
                        }
                    }
                    if self.ui.menu.open()
                        && matches!(
                            m.kind,
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        )
                    {
                        self.ui.menu.step(m.kind == MouseEventKind::ScrollUp)
                    } else {
                        self.scroll.mouse(m, std::time::Instant::now());
                    }
                }
                _ => {}
            }
        }
    }
    pub fn enable_plain_review(&mut self) {
        self.plain_review =
            self.lines.is_some() && io::stdin().is_terminal() && io::stdout().is_terminal();
    }
    pub fn approvals(&mut self) -> Option<tokio::sync::mpsc::Sender<fixo_core::LocalPrompt>> {
        if self.terminal.is_none() && !self.plain_review {
            return None;
        }
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        self.prompts = Some(rx);
        Some(tx)
    }
    pub async fn wait<T>(
        &mut self,
        title: &Header,
        future: impl std::future::Future<Output = T>,
        cancel: &CancellationToken,
        events: Dashboard,
    ) -> Result<T> {
        tokio::pin!(future);
        let mut announced = 0;
        let mut interval = tokio::time::interval(Duration::from_millis(50));

        let started = std::time::Instant::now();
        loop {
            tokio::select! {
            result=&mut future=>{
                if self.terminal.is_some() {
                    let snapshot=events.snapshot(started.elapsed(),cancel.is_cancelled(),80);
                    if !snapshot.recent.is_empty(){
                        self.append(Role::Activity,&snapshot.recent.join("\n").replace("… ","· "));
                    }
                }
                if self.plain_review && self.terminal.is_none() {
                    for line in events.announcements(&mut announced) {
                        self.push(&fixo_telemetry::display_text(&line));
                    }
                }
                return Ok(result)
            },
            _=tokio::signal::ctrl_c(),if self.terminal.is_none()&&!cancel.is_cancelled()=>cancel.cancel(),
            _=interval.tick()=>{

            if let Some(prompt)=self.prompts.as_mut().and_then(|rx|rx.try_recv().ok()){
            match prompt {
                fixo_core::LocalPrompt::Edit(edit)=>{
                    let choice=self.review(&edit,cancel)?;
                    (edit.decide)(choice);
                }
                fixo_core::LocalPrompt::Question{question,options,decide}=>{
                    let title=format!("Question • {question}");
                    let choice=self.choose(&title,&options)?;
                    decide(choice);
                }
            }
            }
            if self.plain_review && self.terminal.is_none() {
                for line in events.announcements(&mut announced) {
                    self.push(&fixo_telemetry::display_text(&line));
                }
            }
            if self.terminal.is_some(){
            // Drain a bounded burst per frame. A single key per frame sends
            // the rest of a fast draft to an unrelated approval dialog.
            for _ in 0..128 {
                if !event::poll(Duration::ZERO)? {break;}
                match event::read()?{
                    event::Event::Key(k) if k.kind != KeyEventKind::Release && k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) => cancel.cancel(),
                    event::Event::Key(k) if k.kind != KeyEventKind::Release && self.edit_shortcut(k) => {},
                    event::Event::Key(k) if k.kind!=KeyEventKind::Release => match k.code{
                        KeyCode::Esc=>cancel.cancel(),
                        KeyCode::PageUp=>self.scroll.page(true),
                        KeyCode::PageDown=>self.scroll.page(false),
                        KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL|KeyModifiers::ALT) && !c.is_control() && self.input.value.len()<100_000=>{
                            self.drafts.checkpoint(&self.input,!c.is_whitespace());
                            self.input.insert(c.encode_utf8(&mut [0;4]));
                        },
                        KeyCode::Left=>{self.drafts.boundary(); self.input.left()},
                        KeyCode::Right=>{self.drafts.boundary(); self.input.right()},
                        KeyCode::Backspace=>{self.drafts.checkpoint(&self.input,false);self.input.backspace()},
                        KeyCode::Delete=>{self.drafts.checkpoint(&self.input,false);self.input.delete()},
                        _=>{}
                    },
                    event::Event::Paste(s)=>{
                        self.drafts.checkpoint(&self.input,false);
                        self.input.pasted=true;
                        self.input.insert(&completion::paste_text(&s));
                    },
                    event::Event::Mouse(m)=>self.scroll.mouse(m,std::time::Instant::now()),
                    _=>{}
                }
            }
            let width=self.terminal.as_ref().and_then(|t|t.size().ok()).map_or(80,|s|s.width as usize);
            let frame=events.snapshot(started.elapsed(),cancel.is_cancelled(),width);self.draw(title,&frame.status,Some(&frame))?;
            }
            }
            }
        }
    }
}
fn wrap(text: &str, width: usize) -> Vec<&str> {
    let mut lines = vec![];
    for line in text.lines() {
        let mut start = 0;
        let mut cols = 0;
        for (i, c) in line.grapheme_indices(true) {
            let size = UnicodeWidthStr::width(c);
            if i > start && cols + size > width {
                lines.push(&line[start..i]);
                start = i;
                cols = 0
            }
            cols += size;
        }
        lines.push(&line[start..]);
    }
    lines
}
#[test]
fn compact_screens_keep_the_real_cursor_and_never_overlap_the_transcript() {
    let mut editor = Editor::default();
    editor.set("▏\nold\nline\nfinal😀".into());
    for height in 1..40 {
        let areas = screen_areas(ratatui::layout::Rect::new(0, 0, 20, height));
        assert!(areas[3].height > 0);
        assert_eq!(areas[3].bottom(), height);
        assert!(areas.windows(2).all(|pair| pair[0].bottom() == pair[1].y));
        assert!(
            composer_view(&editor, 20, areas[3].height.into())
                .to_string()
                .ends_with("final😀▏")
        );
    }
    editor.at = 0;
    assert_eq!(composer_view(&editor, 20, 1).to_string(), "› ▏▏");
}
#[test]
fn word_edits_keep_unicode_and_whitespace_intact() {
    let mut editor = Editor::default();
    editor.insert("東京 👩🏽‍💻 src/one.rs");
    editor.word(true);
    editor.erase_word(true);
    assert_eq!(editor.display(), "› 東京 ▏src/one.rs");
    editor.erase_word(false);
    assert_eq!(editor.display(), "› 東京 ▏");
}
#[test]
fn selection_handles_wrapped_unicode_and_reverse_motion() {
    let mut editor = Editor::default();
    editor.insert("α\n🧑🏾‍💻東京");
    let shift = |code| event::KeyEvent::new(code, KeyModifiers::SHIFT);
    editor.select_motion(shift(KeyCode::Home));
    let view = composer_view(&editor, 4, 8);
    let highlighted = view
        .lines
        .iter()
        .flat_map(|l| &l.spans)
        .filter(|s| {
            s.style
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED)
        })
        .map(|s| s.content.as_ref())
        .collect::<String>();
    assert_eq!(highlighted, "🧑🏾‍💻東京");
    editor.insert("new");
    assert_eq!(editor.value, "α\nnew");
    editor.select_motion(shift(KeyCode::Up));
    editor.backspace();
    assert_eq!(editor.value, "α");
    editor.at = 0;
    editor.select_motion(shift(KeyCode::Right));
    editor.delete();
    assert_eq!(editor.value, "");
    assert!(editor.selection().is_none());
}

#[test]
fn wraps_wide_input() {
    assert_eq!(wrap("ab中cd", 4), vec!["ab中", "cd"]);
}

#[cfg(test)]
#[test]
fn multiline_navigation_respects_display_width_and_graphemes() {
    let mut e = Editor::default();
    e.set("foo bar\n中xx\nab".into());
    e.vertical(true);
    assert_eq!(&e.value[e.at..], "xx\nab");
    e.vertical(true);
    assert_eq!(e.at, 2);
    e.word(false);
    assert_eq!(e.at, 3);
    e.word(true);
    assert_eq!(e.at, 0);
    e.vertical(false);
    assert_eq!(e.at, 8);
}

#[test]
fn editing_preserves_unicode_boundaries() {
    let mut editor = Editor::default();
    editor.insert("ab中");
    editor.left();
    editor.insert("🙂");
    assert_eq!(editor.display(), "› ab🙂▏中");
    editor.backspace();
    editor.delete();
    editor.right();
    assert_eq!(editor.value, "ab");
    editor.left();
    editor.left();
    editor.backspace();
    assert_eq!(editor.at, 0);
    editor.insert("👩🏽‍💻");
    editor.backspace();
    assert_eq!(editor.value, "ab");
}

#[cfg(test)]
#[test]
fn high_contrast_applies_to_every_cell_and_preserves_diff_semantics() -> Result<()> {
    use ratatui::backend::TestBackend;
    let mut terminal = Terminal::new(TestBackend::new(14, 5))?;
    terminal.draw(|frame| {
        frame.render_widget(
            Paragraph::new("+diff").style(Style::default().fg(Color::LightGreen)),
            ratatui::layout::Rect::new(0, 0, 5, 1),
        );
        contrast(frame, true);
    })?;
    let buf = terminal.backend().buffer();
    assert!(
        buf.content
            .iter()
            .all(|cell| cell.bg == Color::White && cell.fg != Color::White)
    );
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0, 78, 35));
    assert_eq!(buf[(10, 4)].fg, Color::Black);
    Ok(())
}

#[test]
fn control_edits_preserve_graphemes_line_boundaries_and_paste_privacy() {
    let mut editor = Editor {
        pasted: true,
        ..Default::default()
    };
    editor.insert("一行目\nsrc/two.rs 👩🏽‍💻   ");
    editor.control('w');
    assert_eq!(editor.display(), "› 一行目\nsrc/two.rs ▏");
    editor.control('a');
    editor.insert("prefix ");
    editor.control('u');
    assert_eq!(editor.display(), "› 一行目\n▏src/two.rs ");
    editor.control('e');
    editor.left();
    editor.control('k');
    assert_eq!(editor.display(), "› 一行目\nsrc/two.rs▏");
    assert!(editor.pasted);
}
