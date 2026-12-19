use super::*;

/// Rank exact commands, prefixes and then nearby spellings. Selection inserts text.
/// Submitting a complete command is always a separate action.
fn distance(a: &str, b: &str) -> usize {
    let mut row = (0..=b.len()).collect::<Vec<_>>();
    for (i, x) in a.bytes().enumerate() {
        let mut last = row[0];
        row[0] = i + 1;
        for (j, y) in b.bytes().enumerate() {
            let old = row[j + 1];
            row[j + 1] = (last + usize::from(x != y)).min(old.min(row[j]) + 1);
            last = old;
        }
    }
    row[b.len()]
}
pub(super) fn ranked<'a>(value: &str, help: &'a str) -> Vec<&'a str> {
    if !value.starts_with('/')
        || !value.is_ascii()
        || value.len() > 64
        || value.contains(char::is_whitespace)
    {
        return Vec::new();
    }
    let value = value.to_ascii_lowercase();
    let mut choices = help
        .split_whitespace()
        .filter(|s| s.starts_with('/'))
        .filter_map(|s| {
            let score = if s == value {
                0
            } else if s.starts_with(&value) {
                1
            } else if value.len() >= 4 && distance(&value, s) <= 2 {
                2
            } else {
                return None;
            };
            Some((score, s.len(), s))
        })
        .collect::<Vec<_>>();
    choices.sort_unstable();
    choices.into_iter().map(|(_, _, s)| s).collect()
}
pub(super) fn paste_text(value: &str) -> String {
    let mut text = value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(100_000)
        .collect::<String>();
    if !text.trim_end_matches('\n').contains('\n') {
        text.truncate(text.trim_end_matches('\n').len());
    }
    text
}
impl Editor {
    pub(super) fn token(&self) -> (usize, &str) {
        let left = &self.value[..self.at];
        let start = left.rfind(char::is_whitespace).map_or(0, |i| {
            i + left[i..].chars().next().map_or(0, char::len_utf8)
        });
        (start, &left[start..])
    }
    pub(super) fn replace_token(&mut self, start: usize, value: &str) {
        if let Some(path) = value.strip_prefix('@')
            && !path.ends_with('/')
            && !path.is_empty()
            && self.files.len() < 16
            && !self.files.iter().any(|f| f == path)
        {
            self.files.push(path.to_owned());
        }
        self.anchor = None;
        let rest = &self.value[self.at..];
        let end = self.at + rest.find(char::is_whitespace).unwrap_or(rest.len());
        let replacement = if value.ends_with('/') {
            value.into()
        } else {
            format!("{value} ")
        };
        let trim = usize::from(!value.ends_with('/') && self.value[end..].starts_with(' '));
        self.value.replace_range(start..end + trim, &replacement);
        self.at = start + replacement.len();
    }
}
impl Screen {
    pub fn set_history(&mut self, mut previous: Vec<String>) {
        previous.retain(|s| history_safe(s));
        previous.drain(..previous.len().saturating_sub(500));
        self.draft = None;
        self.history = previous;
        self.at = self.history.len();
    }
    pub fn history(&self) -> &[String] {
        &self.history
    }
    pub(super) fn remember(&mut self, value: &str) {
        if history_safe(value) && !self.history.last().is_some_and(|s| s == value) {
            if self.history.len() >= 500 {
                self.history.remove(0);
            }
            self.history.push(value.to_owned());
        }
        self.at = self.history.len();
    }
    fn select_history(&mut self, index: usize) {
        if index == self.history.len() {
            if let Some(draft) = self.draft.take() {
                self.input = draft;
            }
        } else if let Some(value) = self.history.get(index) {
            if self.draft.is_none() {
                self.draft = Some(std::mem::take(&mut self.input));
            }
            self.input.set(value.clone());
        } else {
            return;
        }
        self.at = index;
    }
    pub(super) fn navigate_history(&mut self, up: bool) {
        let next = if up {
            self.at.saturating_sub(1)
        } else {
            (self.at + 1).min(self.history.len())
        };
        if next != self.at {
            self.select_history(next);
        }
    }
    pub(super) fn recall(&mut self) -> Result<()> {
        let rows = self.history.iter().rev().cloned().collect::<Vec<_>>();
        if !rows.is_empty()
            && let Some(i) = self.choose("Prompt history", &rows)?
        {
            self.select_history(rows.len() - 1 - i);
        }
        Ok(())
    }
    pub(super) fn suggest(&self, help: &str) -> String {
        if help.is_empty() {
            return "Enter submit   Ctrl+C cancel".into();
        }
        if self.input.selection().is_some() {
            return "Ctrl+C copy   Type to replace   Esc deselect".into();
        }
        let value = &self.input.value;
        if value == "/" && !self.input.pasted {
            return "Enter browse commands   Type to filter   Tab complete   Esc clear".into();
        }
        if value.starts_with("/providers use ") && value.split_whitespace().count() >= 3 {
            return "Type the model ID   Enter switch provider   Esc cancel".into();
        }
        let default = if value.is_empty() {
            "F1 commands   Alt+Enter newline   Ctrl+R history   Tab complete   Ctrl+D quit"
        } else {
            "Enter send   Alt+Enter newline   Tab complete   Esc clear"
        };
        if value.len() > 1
            && let Some(command) = ranked(value, help).first()
            && *command != value
        {
            return format!("Tab complete   {command}     Alt+Enter newline");
        }
        default.into()
    }
    pub(super) fn complete(
        &mut self,
        help: &str,
        paths: &impl Fn(&str) -> Vec<String>,
    ) -> Result<()> {
        let (start, token) = self.input.token();
        let rows = if let Some(path) = token.strip_prefix('@') {
            paths(path)
                .into_iter()
                .map(|s| format!("@{s}"))
                .collect::<Vec<_>>()
        } else if start == 0 {
            let mut matches = ranked(token, help);
            if token != "/"
                && matches.first().is_some_and(|s| {
                    *s == token || !matches.get(1).is_some_and(|s| s.starts_with(token))
                })
            {
                matches.truncate(1);
            }
            matches.into_iter().map(str::to_owned).collect()
        } else {
            return Ok(());
        };
        let selected = match rows.len() {
            0 => None,
            1 => Some(0),
            _ => self.choose("Complete", &rows)?,
        };
        if let Some(i) = selected {
            self.input.replace_token(start, &rows[i]);
        }
        Ok(())
    }
}
fn history_safe(s: &str) -> bool {
    !s.trim().is_empty()
        && s.len() <= 4096
        && !s.contains(['\n', '\r'])
        && !s.starts_with(' ')
        && !matches!(
            s.split_whitespace().next(),
            Some("/btw" | "/remember" | "/history" | "/forget" | "/exit" | "/quit" | "/mcp")
        )
        && fixo_telemetry::display_text(s) == s
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completion_preserves_exact_commands_and_unicode_suffixes() {
        let help = "/model /providers /plan /help /model-routing";
        for (value, target) in [
            ("/provi", "/providers"),
            ("/modle", "/model"),
            ("/model", "/model"),
        ] {
            assert_eq!(ranked(value, help).first(), Some(&target));
        }
        assert!(ranked("model", help).is_empty());
        let mut e = Editor::default();
        e.set("查 @src/file.ts please".into());
        e.at = "查 @src/fi".len();
        let (start, token) = e.token();
        assert_eq!(token, "@src/fi");
        e.replace_token(start, "@src/other.ts");
        assert_eq!(e.value, "查 @src/other.ts please");
        assert_eq!(e.at, "查 @src/other.ts ".len());
    }
    #[test]
    fn history_skips_tokens_and_pasted_blocks() {
        assert_eq!(paste_text("hello\r\n"), "hello");
        assert_eq!(paste_text("ab\r\ncd\n"), "ab\ncd\n");
        assert!(
            !history_safe("/remember private")
                && !history_safe("/mcp add server command private")
                && !history_safe("sk-test-token")
                && !history_safe("two\nlines")
                && history_safe("review this")
        );
    }
}
