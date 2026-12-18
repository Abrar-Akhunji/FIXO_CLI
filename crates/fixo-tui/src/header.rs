//! Responsive session labels. Always clip on grapheme boundaries, never bytes.
use super::*;
use ratatui::{
    style::Modifier,
    text::{Line, Span},
};
pub struct Header {
    mode: String,
    provider: String,
    model: String,
    percent: Option<usize>,
}
impl Header {
    pub fn new(
        mode: fixo_core::AgentMode,
        provider: &str,
        model: &str,
        history: Option<(usize, usize)>,
    ) -> Self {
        let sanitize = |s: &str| {
            fixo_telemetry::display_text(s)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        Self {
            mode: format!("{mode:?}").to_uppercase(),
            provider: sanitize(provider),
            model: sanitize(model),
            percent: history
                .and_then(|(used, limit)| used.min(limit).saturating_mul(100).checked_div(limit)),
        }
    }
    pub fn setup(provider: &str) -> Self {
        Self {
            mode: "SETUP".into(),
            ..Self::new(fixo_core::AgentMode::Build, provider, "", None)
        }
    }
    pub(super) fn home_hint(&self) -> &'static str {
        if self.provider == "no provider" {
            "Choose a provider with F2 or explore with /index"
        } else if self.model == "no model" {
            "Choose a model with /model ID or /model list"
        } else {
            "Ask about your code or start with /plan"
        }
    }
    pub(super) fn line(&self, width: usize) -> Line<'static> {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let name = match self.provider.as_str() {
            "openai" | "groq" | "mistral" => Color::LightGreen,
            "anthropic" | "cerebras" => Color::LightYellow,
            "google" | "github" => Color::LightBlue,
            _ => Color::LightMagenta,
        };
        let badge = match self.mode.as_str() {
            "BUILD" => Color::LightGreen,
            "EXPLORE" => Color::LightBlue,
            "PLAN" => Color::LightYellow,
            _ => Color::LightMagenta,
        };
        let context = if width >= 50 {
            self.percent
                .map(|p| format!("  ~{p}% history "))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let space = width.saturating_sub(context.width());
        let mut spans = vec![];
        let mut left = space;
        for (label, style) in [
            (" FIXO ", bold.fg(Color::LightCyan)),
            (&format!(" {} ", self.mode), bold.fg(Color::Black).bg(badge)),
            (&format!("  {}", self.provider), bold.fg(name)),
            (
                &format!("  {}", self.model),
                Style::default().fg(Color::LightBlue),
            ),
        ] {
            if left == 0 {
                break;
            }
            let text = clip(label, left);
            left -= text.width();
            spans.push(Span::styled(text, style));
        }
        if !context.is_empty() {
            let color = if self.percent.is_some_and(|n| n >= 90) {
                Color::LightYellow
            } else {
                Color::Cyan
            };
            spans.push(Span::raw(" ".repeat(left)));
            spans.push(Span::styled(context, Style::default().fg(color)));
        }
        Line::from(spans)
    }
}
fn clip(value: &str, limit: usize) -> String {
    if value.width() <= limit {
        return value.into();
    }
    if limit == 0 {
        return String::new();
    }
    let mut left = limit - 1;
    let mut output = String::new();
    for g in value.graphemes(true) {
        if g.width() > left {
            break;
        }
        left -= g.width();
        output.push_str(g)
    }
    output.push('…');
    output
}
#[cfg(test)]
mod tests {
    use super::*;
    use fixo_core::AgentMode;
    #[test]
    fn narrow_headers_fit_unicode_labels_and_clamp_history_without_hiding_mode() {
        for mode in [
            AgentMode::Build,
            AgentMode::Plan,
            AgentMode::Explore,
            AgentMode::Scout,
        ] {
            let title = Header::new(
                mode,
                "anthropic",
                "🔧中👩‍💻 very long name for a custom model",
                Some((120, 100)),
            );
            for width in 0..128 {
                let row = title.line(width);
                assert!(row.width() <= width);
                if width >= 16 {
                    assert!(
                        row.to_string()
                            .contains(&format!("{mode:?}").to_uppercase())
                    )
                }
                if width >= 50 {
                    assert!(row.to_string().contains("~100% history"))
                }
            }
        }
        let header = Header::new(
            AgentMode::Plan,
            "openai",
            "test\nBearer private-token",
            Some((9, 0)),
        )
        .line(100)
        .to_string();
        assert!(
            !header.contains("private-token")
                && !header.contains('\n')
                && !header.contains("history")
        );
        assert_eq!(clip("e\u{301}abc", 2), "e\u{301}…");
    }
}
