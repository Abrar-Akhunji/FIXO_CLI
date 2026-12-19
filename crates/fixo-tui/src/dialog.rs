use super::*;
use ratatui::{
    style::Modifier,
    widgets::{Block, List, ListState},
};
#[derive(Default)]
struct Picker {
    query: String,
    at: usize,
}
impl Picker {
    fn matching(&self, rows: &[String]) -> Vec<usize> {
        let query = self.query.to_lowercase();
        let words = query.split_whitespace().collect::<Vec<_>>();
        if words.is_empty() {
            return (0..rows.len()).collect();
        }
        let mut matches = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let label = row.to_lowercase();
            if words.iter().all(|word| label.contains(word)) {
                let label = label.trim_start();
                let rank = if label == query.trim() {
                    0
                } else if label.starts_with(query.trim()) {
                    1
                } else if label.contains(query.trim()) {
                    2
                } else {
                    3
                };
                matches.push((rank, i));
            }
        }
        matches.sort_unstable();
        matches.into_iter().map(|(_, i)| i).collect()
    }
    fn step(&mut self, n: isize, count: usize) {
        self.at = self
            .at
            .saturating_add_signed(n)
            .min(count.saturating_sub(1))
    }
    fn append(&mut self, s: &str) {
        self.query.extend(
            s.chars()
                .filter(|c| !c.is_control())
                .take(128usize.saturating_sub(self.query.len())),
        );
        self.at = 0;
    }
}
fn dialog_area(area: ratatui::layout::Rect, rows: usize) -> ratatui::layout::Rect {
    let width = area.width.min(88);
    let height = area.height.min(
        u16::try_from(rows)
            .unwrap_or(u16::MAX)
            .saturating_add(7)
            .max(9),
    );
    ratatui::layout::Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

impl Screen {
    fn line_answer(&mut self) -> Result<Option<String>> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Ok(None);
        }
        match self.read(&Header::setup(""), None, "", |_| vec![])? {
            Input::Line(s) if !s.trim().is_empty() => Ok(Some(s.trim().to_owned())),
            _ => Ok(None),
        }
    }
    fn line_choice(&mut self, title: &str, rows: &[String]) -> Result<Option<usize>> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Ok(None);
        }
        let mut picker = Picker::default();
        loop {
            println!("{}", fixo_telemetry::display_text(title));
            let found = picker.matching(rows);
            for (i, index) in found.iter().enumerate().skip(picker.at).take(10) {
                println!("{}. {}", i + 1, fixo_telemetry::display_text(&rows[*index]));
            }
            println!(
                "{} results. Enter a number or filter. + next, - back, * clear, blank cancels.",
                found.len()
            );
            let Some(answer) = self.line_answer()? else {
                return Ok(None);
            };
            match answer.as_str() {
                "+" => {
                    if picker.at + 10 < found.len() {
                        picker.at += 10
                    }
                }
                "-" => picker.at = picker.at.saturating_sub(10),
                "*" => picker = Picker::default(),
                s => {
                    if let Ok(n) = s.parse::<usize>() {
                        if let Some(i) = n.checked_sub(1).and_then(|n| found.get(n)) {
                            return Ok(Some(*i));
                        }
                        println!("Choice out of range.")
                    } else {
                        picker.query = s.to_owned();
                        picker.at = 0;
                    }
                }
            }
        }
    }
    /// A local field that never enters chat, prompt history or paste attachments.
    pub fn model_id(&mut self, provider: &str) -> Result<Option<String>> {
        self.setup_field(
            &format!(" Setup   3/4   ·   {provider}"),
            " Model ID ",
            "Enter a model ID only. Keep API keys out of this field.",
        )
    }
    pub fn setup_field(&mut self, title: &str, label: &str, help: &str) -> Result<Option<String>> {
        let Some(t) = self.terminal.as_mut() else {
            println!("{title} · {label}\n{help} Blank cancels.");
            let answer = self.line_answer()?;
            anyhow::ensure!(
                answer
                    .as_ref()
                    .is_none_or(|s| s.len() <= 512 && !s.chars().any(char::is_control)),
                "Enter one line of up to 512 bytes"
            );
            return Ok(answer);
        };
        let mut input = Editor::default();
        loop {
            t.draw(|f| {
                let [top, field, hint] = Layout::vertical([
                    Constraint::Length(2),
                    Constraint::Min(1),
                    Constraint::Length(2),
                ])
                .areas(dialog_area(f.area(), 2));
                f.render_widget(
                    Paragraph::new(title).style(Style::default().fg(Color::LightCyan)),
                    top,
                );
                let block = Block::bordered()
                    .border_type(ratatui::widgets::BorderType::Rounded)
                    .border_style(Style::default().fg(Color::Cyan))
                    .title(label);
                let area = block.inner(field);
                f.render_widget(block, field);
                f.render_widget(
                    Paragraph::new(composer_view(&input, area.width.into(), area.height.into())),
                    area,
                );
                f.render_widget(
                    Paragraph::new(format!(" Enter continue   Esc cancel\n {help}")),
                    hint,
                );
                super::finish(f, self.inverted, self.ui.mono);
            })?;
            match event::read()? {
                event::Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(None);
                    }
                    KeyCode::Enter if !input.value.trim().is_empty() => {
                        return Ok(Some(input.value.trim().to_owned()));
                    }
                    KeyCode::Left => input.left(),
                    KeyCode::Right => input.right(),
                    KeyCode::Home => input.at = 0,
                    KeyCode::End => input.at = input.value.len(),
                    KeyCode::Backspace => input.backspace(),
                    KeyCode::Delete => input.delete(),
                    KeyCode::Char(c) if k.modifiers == KeyModifiers::CONTROL => input.control(c),
                    KeyCode::Char(c)
                        if !c.is_control() && input.value.len() + c.len_utf8() <= 512 =>
                    {
                        input.insert(c.encode_utf8(&mut [0; 4]))
                    }
                    _ => {}
                },
                event::Event::Paste(s)
                    if !s.trim().chars().any(char::is_control)
                        && s.trim().len() + input.value.len() <= 512 =>
                {
                    input.insert(s.trim())
                }
                _ => {}
            }
        }
    }
    pub fn choose(&mut self, title: &str, rows: &[String]) -> Result<Option<usize>> {
        let Some(t) = self.terminal.as_mut() else {
            return self.line_choice(title, rows);
        };
        let mut picker = Picker::default();
        loop {
            let found = picker.matching(rows);
            let mut hits = vec![];
            t.draw(|f| {
                let canvas = f.area();
                home::fill(f, canvas, home::BASE);
                let panel = home::center(canvas, 68);
                let height = panel
                    .height
                    .min((rows.len().saturating_add(7)).clamp(10, 19) as u16);
                let area = home::band(panel, (panel.height - height) / 2, height);
                home::fill(f, area, home::PANEL);
                let width = usize::from(area.width.saturating_sub(4).max(1));
                let title = fixo_telemetry::display_text(title);
                let title = wrap(&title, width);
                let head = title.len().min((height as usize / 3).max(1)) as u16;
                let [heading, bar, body, help] = Layout::vertical([
                    Constraint::Length(head),
                    Constraint::Length(2),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .areas(area);
                f.render_widget(
                    Paragraph::new(
                        title
                            .iter()
                            .map(|s| format!("  {s}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                    .style(Style::default().fg(home::INK).add_modifier(Modifier::BOLD)),
                    heading,
                );
                let mut search = format!("  Search   {}▏", picker.query);
                if search.width() > bar.width as usize {
                    let mut width = 2;
                    let suffix = picker
                        .query
                        .grapheme_indices(true)
                        .rev()
                        .take_while(|(_, g)| {
                            width += g.width();
                            width <= bar.width as usize
                        })
                        .last()
                        .map_or("", |(at, _)| &picker.query[at..]);
                    search = format!("…{suffix}▏");
                }
                let count = format!("{} / {}  ", found.len(), rows.len());
                let space = bar.width as usize;
                let line = if search.width() + count.width() + 1 < space {
                    format!(
                        "{}{}{}",
                        search,
                        " ".repeat(space - search.width() - count.width()),
                        count
                    )
                } else {
                    search
                };
                f.render_widget(
                    Paragraph::new(line).style(Style::default().fg(home::MINT)),
                    bar,
                );
                if found.is_empty() {
                    f.render_widget(
                        Paragraph::new("  No matches   ·   Ctrl+U clears the search"),
                        body,
                    );
                } else {
                    // Keep the selected row visible, including wrapped Unicode labels.
                    let mut start = picker.at;
                    let mut used = 0usize;
                    let item = |i: usize| fixo_telemetry::display_text(&rows[found[i]]);
                    for i in (0..=picker.at).rev() {
                        used += wrap(&item(i), width).len().max(1);
                        if used > body.height as usize {
                            break;
                        }
                        start = i;
                    }
                    let mut y = 0;
                    for i in start..found.len() {
                        if y >= body.height {
                            break;
                        }
                        let text = item(i);
                        let parts = wrap(&text, width);
                        let row = home::band(body, y, parts.len().max(1) as u16);
                        let focused = i == picker.at;
                        let style = if focused {
                            Style::default()
                                .fg(home::BASE)
                                .bg(home::MINT)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(home::INK)
                        };
                        let lines = parts
                            .iter()
                            .enumerate()
                            .map(|(n, s)| {
                                format!("{}{s}", if focused && n == 0 { "› " } else { "  " })
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        f.render_widget(Paragraph::new(lines).style(style), row);
                        if focused && !row.is_empty() {
                            f.set_cursor_position((row.x, row.y));
                        }
                        hits.push((row, i));
                        y += row.height;
                    }
                }
                f.render_widget(
                    Paragraph::new("  ↑ ↓ move   Enter select   Esc close")
                        .style(Style::default().fg(home::SUB)),
                    help,
                );
                super::finish(f, self.inverted, self.ui.mono);
            })?;
            match event::read()? {
                event::Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                    KeyCode::Esc => return Ok(None),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(None);
                    }
                    KeyCode::Enter if !found.is_empty() => {
                        return Ok(found.get(picker.at).copied());
                    }
                    KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        picker = Picker::default()
                    }
                    KeyCode::Char('n' | 'p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        picker.step(
                            if key.code == KeyCode::Char('n') {
                                1
                            } else {
                                -1
                            },
                            found.len(),
                        )
                    }
                    KeyCode::Tab => picker.step(1, found.len()),
                    KeyCode::BackTab => picker.step(-1, found.len()),
                    KeyCode::Home => picker.at = 0,
                    KeyCode::End => picker.at = found.len().saturating_sub(1),
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        picker.append(&c.to_string())
                    }
                    KeyCode::Backspace => {
                        let len = picker
                            .query
                            .grapheme_indices(true)
                            .next_back()
                            .map_or(0, |(i, _)| i);
                        picker.query.truncate(len);
                        picker.at = 0;
                    }
                    KeyCode::Up => picker.step(-1, found.len()),
                    KeyCode::Down => picker.step(1, found.len()),
                    KeyCode::PageUp => picker.step(-8, found.len()),
                    KeyCode::PageDown => picker.step(8, found.len()),
                    _ => {}
                },
                event::Event::Paste(text) => picker.append(&text),
                event::Event::Mouse(m) if !self.ui.mouse_off => match m.kind {
                    MouseEventKind::Down(event::MouseButton::Left) => {
                        if let Some((_, index)) = hits
                            .iter()
                            .find(|(r, _)| r.contains((m.column, m.row).into()))
                        {
                            picker.at = *index;
                        }
                    }
                    MouseEventKind::ScrollDown => picker.step(1, found.len()),
                    MouseEventKind::ScrollUp => picker.step(-1, found.len()),
                    _ => {}
                },
                _ => {}
            }
        }
    }
}
impl Screen {
    /// Deny on close, escape, undersized display, or cancellation. Ignore paste
    /// and repeat events. Never truncate a path at the approval boundary.
    pub(super) fn review(
        &mut self,
        request: &fixo_core::EditPrompt,
        cancel: &CancellationToken,
    ) -> Result<fixo_core::EditChoice> {
        use fixo_core::EditChoice;

        // Path's Debug representation already escapes control characters and
        // preserves non-UTF8 bytes. Do not escape the surrounding quotes twice.
        let paths = request
            .paths
            .iter()
            .map(|p| format!("{p:?}"))
            .collect::<Vec<_>>()
            .join("  ");
        let heading = format!(
            "Review edit   {}   {paths}",
            request.operation.escape_default()
        );
        let Some(t) = &mut self.terminal else {
            if !self.plain_review || cancel.is_cancelled() {
                return Ok(EditChoice::Deny);
            }
            // User input may already be queued. An unpredictable code ties a decision
            // to this exact displayed edit. Blank, EOF and every other input deny it.
            let code = uuid::Uuid::new_v4().simple().to_string();
            let code = &code[..6];
            println!(
                "{}\n{}\nEnd of proposed edit.",
                heading,
                fixo_telemetry::display_text(&request.preview)
            );
            println!("Type approve {code} to allow once. Press Enter to deny.");
            let answer = self.line_answer()?;
            return Ok(
                if !cancel.is_cancelled() && answer == Some(format!("approve {code}")) {
                    EditChoice::Once
                } else {
                    EditChoice::Deny
                },
            );
        };
        let mut scroll = 0usize;
        let mut at = 0usize;
        let actions = [
            "Deny",
            "Allow once",
            "Same operation on these paths this task",
        ];
        let mut cached = None;
        loop {
            let size = t.size()?;
            if size.width < 48 || size.height < 9 || cancel.is_cancelled() {
                return Ok(EditChoice::Deny);
            }
            let width = size.width as usize;
            let header = wrap(&heading, width);
            if header.len() + 7 > size.height as usize {
                return Ok(EditChoice::Deny);
            }
            if cached.as_ref().is_none_or(|(w, _)| *w != width) {
                cached = Some((width, super::diff::Patch::new(&request.preview, width)));
            }
            let Some((_, patch)) = &cached else {
                return Ok(EditChoice::Deny);
            };
            let rows = &patch.rows;
            let visible = (size.height as usize).saturating_sub(header.len() + 5);
            // A hunk jump may deliberately place the final hunk at the top,
            // even if there are fewer than a page of lines left.
            scroll = scroll.min(rows.len().saturating_sub(1));
            t.draw(|f| {
                let [title, body, buttons, help] = Layout::vertical([
                    Constraint::Length(header.len() as u16),
                    Constraint::Min(1),
                    Constraint::Length(3),
                    Constraint::Length(2),
                ])
                .areas(f.area());
                f.render_widget(
                    Paragraph::new(header.join("\n")).style(Style::default().fg(Color::Yellow)),
                    title,
                );
                f.render_widget(
                    Paragraph::new(
                        rows.iter()
                            .skip(scroll)
                            .take(visible)
                            .cloned()
                            .collect::<Vec<_>>(),
                    ),
                    body,
                );
                let mut state = ListState::default().with_selected(Some(at));
                let list = List::new(actions)
                    .highlight_symbol("› ")
                    .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
                f.render_stateful_widget(list, buttons, &mut state);
                f.render_widget(
                    Paragraph::new(format!(
                        "↑ ↓ choose   Enter confirm   Esc deny\nPgUp/PgDn   [ ] hunks   {}   {}/{}",
                        patch.summary(),
                        (scroll + visible).min(rows.len()),
                        rows.len()
                    )),
                    help,
                );
                super::finish(f, self.inverted, self.ui.mono);
            })?;
            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            if let event::Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                match key.code {
                    KeyCode::Esc => return Ok(EditChoice::Deny),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        cancel.cancel();
                        return Ok(EditChoice::Deny);
                    }
                    KeyCode::Char(']') => {
                        if let Some(next) = patch.hunks.iter().find(|&&i| i > scroll) {
                            scroll = *next;
                        }
                    }
                    KeyCode::Char('[') => {
                        scroll = patch
                            .hunks
                            .iter()
                            .rev()
                            .find(|&&i| i < scroll)
                            .copied()
                            .unwrap_or(0);
                    }
                    KeyCode::PageUp => scroll = scroll.saturating_sub(visible),
                    KeyCode::PageDown => {
                        let last_page = rows.len().saturating_sub(visible);
                        if scroll < last_page {
                            scroll = scroll.saturating_add(visible).min(last_page);
                        }
                    }
                    KeyCode::Home => scroll = 0,
                    KeyCode::End => scroll = rows.len().saturating_sub(visible),
                    KeyCode::Up => at = at.saturating_sub(1),
                    KeyCode::Down => at = (at + 1).min(2),
                    KeyCode::Enter => {
                        return Ok([EditChoice::Deny, EditChoice::Once, EditChoice::ThisTask][at]);
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picker_accepts_reordered_words_and_prefers_exact_names() {
        let rows = [
            "local groq model",
            "model via Groq",
            "groq model",
            "Groq Model preview",
        ]
        .map(str::to_owned);
        let mut p = Picker::default();
        p.append("GROQ model");
        assert_eq!(p.matching(&rows), [2, 3, 0, 1]);
        p.query = "model   local".into();
        assert_eq!(p.matching(&rows), [0]);
    }
    #[test]
    fn picker_search_and_scroll_always_map_to_original_rows() {
        let rows = ["one", "selected two", "three", "selected four"].map(str::to_owned);
        let mut p = Picker::default();
        p.append("SELECTED\n");
        let matches = p.matching(&rows);
        assert_eq!(matches, [1, 3]);
        p.step(9, matches.len());
        assert_eq!(matches[p.at], 3);
        p.append("no match");
        assert!(p.matching(&rows).is_empty());
        assert_eq!(p.at, 0);
    }
}
