//! Terminal ownership lives here. The agent sends events and never writes stdout.
mod activity;
pub use activity::{Dashboard, DashboardSnapshot, activity_channel};
mod completion;
mod dialog;
mod diff;
use markdown::Role;
mod header;
mod home;
pub use header::Header;
mod markdown;
mod scroll;
mod secret;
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
    io::{self, Stdout, Write},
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
#[derive(Default)]
struct Editor {
    pasted: bool,
    value: String,
    at: usize,
}
impl Editor {
    fn insert(&mut self, text: &str) {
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
    fn backspace(&mut self) {
        let end = self.at;
        self.left();
        self.value.drain(self.at..end);
    }
    fn delete(&mut self) {
        let at = self.at;
        self.right();
        self.value.drain(at..self.at);
        self.at = at;
    }
    fn control(&mut self, key: char) {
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
        self.pasted = false;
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
fn composer_view(editor: &Editor, width: usize, height: usize) -> String {
    if height == 0 || width == 0 {
        return String::new();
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
    rows[start..(start + height).min(rows.len())].join("\n")
}
pub struct Screen {
    prompts: Option<tokio::sync::mpsc::Receiver<fixo_core::LocalPrompt>>,
    terminal: Option<Terminal<CrosstermBackend<Stdout>>>,
    _guard: Option<Guard>,
    workspace: String,
    transcript: markdown::Transcript,
    input: Editor,
    inverted: bool,
    pastes: Vec<String>,
    lines: Option<std::sync::mpsc::Receiver<io::Result<String>>>,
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
            workspace: String::new(),
            transcript: Default::default(),
            input: Editor::default(),
            inverted: false,
            pastes: vec![],
            lines: None,
            scroll: Default::default(),
            history: vec![],
            draft: None,
            at: 0,
        };
        if inline {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            std::thread::spawn(move || {
                for line in io::stdin().lines() {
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
        self.prefill(input.to_owned());
        self.input.pasted = true;
    }
    pub fn prefill(&mut self, input: String) {
        self.input.set(completion::paste_text(&input));
    }
    pub fn clear(&mut self) {
        self.clear_pastes();
        self.transcript.clear();
        self.scroll.reset();
    }
    pub fn push(&mut self, text: &str) {
        self.append(Role::Local, text);
    }
    pub fn user(&mut self, text: &str) {
        self.append(Role::User, text);
    }
    pub fn assistant(&mut self, text: &str) {
        self.append(Role::Assistant, text);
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
    fn draw(
        &mut self,
        title: &Header,
        status: &str,
        progress: Option<&DashboardSnapshot>,
        suggestions: Vec<String>,
    ) -> Result<()> {
        let Some(t) = self.terminal.as_mut() else {
            return Ok(());
        };
        t.draw(|f| {
            let [head, body, footer, prompt] = screen_areas(f.area());
            let accent = if self.inverted {
                Style::default().bg(Color::White).fg(Color::Black)
            } else {
                Style::default().fg(Color::Cyan)
            };
            f.render_widget(Paragraph::new(title.line(head.width.into())), head);
            let width = usize::from(body.width.saturating_sub(1).max(1));
            let empty = self.transcript.is_empty();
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
            let start = range.start;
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
            if empty && progress.is_none() {
                let home_area = if suggestions.is_empty() || body.height < 3 {
                    body
                } else {
                    ratatui::layout::Rect {
                        height: body.height.saturating_sub(suggestions.len() as u16 + 2),
                        ..body
                    }
                };
                let hint = if self.input.value.is_empty() {
                    title.home_hint()
                } else {
                    ""
                };
                home::render(f, home_area, &self.workspace, hint);
            } else {
                f.render_widget(Paragraph::new(visible), body);
            }
            if total > body.height as usize && body.width > 1 {
                use ratatui::widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState};
                let mut rail = ScrollbarState::new(total.saturating_sub(body.height as usize) + 1)
                    .position(start)
                    .viewport_content_length(body.height as usize);
                f.render_stateful_widget(
                    Scrollbar::new(ScrollbarOrientation::VerticalRight),
                    body,
                    &mut rail,
                )
            }
            if !suggestions.is_empty() && body.height >= 3 {
                use ratatui::widgets::{Block, Clear};
                let height = body.height.min(suggestions.len() as u16 + 2);
                let panel =
                    ratatui::layout::Rect::new(body.x, body.bottom() - height, body.width, height);
                let block = Block::bordered()
                    .border_style(accent)
                    .title(format!(" {} ", suggestions[0]));
                let rows = suggestions[1..]
                    .iter()
                    .map(|s| ratatui::text::Line::from(format!(" {s}")))
                    .collect::<Vec<_>>();
                f.render_widget(Clear, panel);
                f.render_widget(Paragraph::new(rows).block(block), panel);
            }
            let status = if progress.is_none()
                && self.input.value.is_empty()
                && !self.workspace.is_empty()
            {
                match footer.width {
                    0..=27 => "F1 help   Ctrl+D quit",
                    28..=46 => "F1 menu   F5 models   F6 setup",
                    47..=77 => "F1 menu   F5 models   F6 setup   Ctrl+D quit",
                    _ => status,
                }
            } else {
                status
            };
            let footer_style = if progress.is_some() {
                accent.fg(Color::LightYellow)
            } else {
                accent
            };
            f.render_widget(
                Paragraph::new(format!(" {status}")).style(footer_style),
                footer,
            );
            let mut area = prompt;
            if prompt.height == 5 {
                use ratatui::widgets::{Block, Padding};
                let label = match progress {
                    Some(_) => " Activity ",
                    None if self.input.value.starts_with("/providers use ") => " Enter model ID ",
                    None => " Message ",
                };
                let border = Block::bordered()
                    .border_type(ratatui::widgets::BorderType::Rounded)
                    .border_style(accent)
                    .padding(Padding::horizontal(1))
                    .title(label);
                area = border.inner(prompt);
                f.render_widget(border, prompt);
            }
            if let Some(snapshot) = progress {
                f.render_widget(
                    Paragraph::new(snapshot.details(area.width.into(), area.height.into())),
                    area,
                );
            } else if self.input.value.is_empty() && area.width >= 44 && !self.workspace.is_empty()
            {
                use ratatui::text::{Line, Span};
                f.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled("› ▏", accent),
                        Span::styled(
                            "Ask a question or type / for commands",
                            Style::default().fg(Color::DarkGray),
                        ),
                    ])),
                    area,
                );
            } else {
                f.render_widget(
                    Paragraph::new(composer_view(
                        &self.input,
                        area.width.into(),
                        area.height.into(),
                    )),
                    area,
                );
            }
            contrast(f, self.inverted);
        })?;
        Ok(())
    }
    pub fn read(
        &mut self,
        title: &Header,
        deadline: Option<std::time::Instant>,
        help: &str,
        paths: impl Fn(&str) -> Vec<String>,
    ) -> Result<Input> {
        if let Some(lines) = &self.lines {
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
            return Ok(Input::Line(line));
        }
        loop {
            self.draw(title, &self.suggest(help), None, self.suggestions(help))?;
            if let Some(end) = deadline
                && !event::poll(end.saturating_duration_since(std::time::Instant::now()))?
            {
                return Ok(Input::Timeout);
            }
            match event::read()? {
                event::Event::Key(k)
                    if k.kind == KeyEventKind::Press || k.kind == KeyEventKind::Repeat =>
                {
                    match k.code {
                        KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            return Ok(Input::Closed);
                        }
                        KeyCode::Char('r') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            self.recall()?
                        }
                        KeyCode::Char('p') if k.modifiers == KeyModifiers::CONTROL => {
                            self.navigate_history(true)
                        }
                        KeyCode::Char('n') if k.modifiers == KeyModifiers::CONTROL => {
                            self.navigate_history(false)
                        }
                        KeyCode::Char(c) if k.modifiers == KeyModifiers::CONTROL => {
                            self.input.control(c)
                        }
                        KeyCode::F(1) if !help.is_empty() && self.input.value.is_empty() => {
                            self.commands(help)?
                        }
                        KeyCode::BackTab if !help.is_empty() && self.input.value.is_empty() => {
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
                        KeyCode::Tab | KeyCode::Enter
                            if !help.is_empty()
                                && self.input.value == "/"
                                && !self.input.pasted
                                && k.modifiers.is_empty() =>
                        {
                            self.commands(help)?;
                        }
                        KeyCode::Tab => self.complete(help, &paths)?,
                        KeyCode::Left => self.input.left(),
                        KeyCode::Right => self.input.right(),
                        KeyCode::Home => self.input.at = 0,
                        KeyCode::End => self.input.at = self.input.value.len(),
                        KeyCode::Delete => self.input.delete(),
                        KeyCode::Char(c) => self.input.insert(c.encode_utf8(&mut [0; 4])),
                        KeyCode::Backspace => self.input.backspace(),
                        KeyCode::Enter
                            if k.modifiers
                                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                        {
                            self.input.insert("\n")
                        }
                        KeyCode::Enter
                            if self.input.value.trim().is_empty() && !help.is_empty() =>
                        {
                            self.input = Editor::default();
                        }
                        KeyCode::Enter => {
                            let submitted = std::mem::take(&mut self.input);
                            let s = submitted.value;
                            self.draft = None;
                            if !submitted.pasted {
                                self.remember(&s);
                            } else {
                                self.at = self.history.len();
                            }
                            self.user(&fixo_telemetry::display_text(&s));
                            return Ok(Input::Line(s));
                        }
                        KeyCode::Esc => {
                            self.input = self.draft.take().unwrap_or_default();
                            self.at = self.history.len();
                        }
                        KeyCode::Up | KeyCode::Down => self.navigate_history(k.code == KeyCode::Up),
                        KeyCode::PageUp => self.scroll.page(true),
                        KeyCode::PageDown => self.scroll.page(false),
                        _ => {}
                    }
                }
                event::Event::Paste(s) => self.paste(&s),
                event::Event::Mouse(m) => self.scroll.mouse(m, std::time::Instant::now()),
                _ => {}
            }
        }
    }
    pub fn approvals(&mut self) -> Option<tokio::sync::mpsc::Sender<fixo_core::LocalPrompt>> {
        self.terminal.as_ref()?;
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
            if self.terminal.is_some(){
            if event::poll(Duration::ZERO)? {
                match event::read()?{
                    event::Event::Key(k) if k.kind!=KeyEventKind::Release => match k.code{
                        KeyCode::Esc=>cancel.cancel(),
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL)=>cancel.cancel(),
                        KeyCode::PageUp=>self.scroll.page(true),
                        KeyCode::PageDown=>self.scroll.page(false),
                        _=>{}
                    },
                    event::Event::Mouse(m)=>self.scroll.mouse(m,std::time::Instant::now()),
                    _=>{}
                }
            }
            let width=self.terminal.as_ref().and_then(|t|t.size().ok()).map_or(80,|s|s.width as usize);
            let frame=events.snapshot(started.elapsed(),cancel.is_cancelled(),width);self.draw(title,&frame.status,Some(&frame), vec![])?;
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
        assert!(composer_view(&editor, 20, areas[3].height.into()).ends_with("final😀▏"));
    }
    editor.at = 0;
    assert_eq!(composer_view(&editor, 20, 1), "› ▏▏");
}
#[test]
fn wraps_wide_input() {
    assert_eq!(wrap("ab中cd", 4), vec!["ab中", "cd"]);
}

#[cfg(test)]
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
