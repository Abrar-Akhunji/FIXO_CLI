//! Text uses the same two BPE vocabularies as v1. Message framing, tool
//! arguments and images are estimates and are separate from reported usage.
use fixo_core::Message;
use regex::Regex;
use std::sync::LazyLock;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoder {
    Cl100k,
    O200k,
}
pub fn encoder(model: &str) -> Encoder {
    static LARGE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)\b(gpt-4o|gpt-4\.1|o1|o3|o4)\b").ok());
    if LARGE.as_ref().is_some_and(|r| r.is_match(model)) {
        Encoder::O200k
    } else {
        Encoder::Cl100k
    }
}
pub fn count(model: &str, text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bpe = match encoder(model) {
        Encoder::Cl100k => tiktoken_rs::cl100k_base_singleton(),
        Encoder::O200k => tiktoken_rs::o200k_base_singleton(),
    };
    bpe.encode_ordinary(text).len()
}
#[derive(Default, Debug)]
pub struct Breakdown {
    pub user: usize,
    pub assistant: usize,
    pub tools: usize,
    pub framing: usize,
    pub images: usize,
}
impl Breakdown {
    pub fn total(&self) -> usize {
        self.user + self.assistant + self.tools + self.framing + self.images
    }
}
pub fn breakdown(model: &str, history: &[Message], images: usize) -> Breakdown {
    let mut parts = Breakdown {
        framing: 2 + 4 * history.len(),
        images: images * 1500,
        ..Default::default()
    };
    let mut arguments = 0;
    for message in history {
        match message {
            Message::User { text } => parts.user += count(model, text),
            Message::Tool { text, .. } => parts.tools += count(model, text),
            Message::Assistant { reply } => {
                for call in &reply.calls {
                    arguments += call.name.len() + call.id.len() + call.args.to_string().len() + 64;
                }
                parts.assistant += count(model, &reply.text);
            }
        }
    }
    parts.tools += arguments.div_ceil(3);
    parts
}
pub fn estimate(model: &str, history: &[Message], images: usize) -> usize {
    breakdown(model, history, images).total()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoder_selection_and_message_costs() -> Result<(), Box<dyn std::error::Error>> {
        for model in [
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-4.1",
            "o1",
            "o3-mini",
            "o4-mini",
        ] {
            assert_eq!(encoder(model), Encoder::O200k)
        }
        for model in [
            "",
            "gpt-3.5-turbo",
            "gpt-4",
            "qwen-3-235b",
            "llama-3.3-70b",
            "claude-3-5-sonnet",
            "gemini-2.5-pro",
            "mistral-large",
            "deepseek-v3",
            "codestral",
            "o10",
        ] {
            assert_eq!(encoder(model), Encoder::Cl100k)
        }
        assert_eq!(count("", ""), 0);
        assert_eq!(estimate("", &[], 0), 2);
        for model in ["gpt-4o", "gpt-4"] {
            assert_eq!(count(model, "hello world"), 2);
            let history = [Message::User {
                text: "hello".into(),
            }];
            assert_eq!(estimate(model, &history, 1), 1507);
            let mut messages = history.to_vec();
            messages.push(Message::Assistant {
                reply: fixo_core::Reply {
                    text: "ok".into(),
                    calls: vec![fixo_core::ToolCall {
                        id: "1".into(),
                        name: "read_file".into(),
                        args: r#"{"path":"x"}"#.parse()?,
                    }],
                    ..Default::default()
                },
            });
            messages.push(Message::Tool {
                id: "1".into(),
                text: "hi".into(),
            });
            let parts = breakdown(model, &messages, 0);
            assert_eq!((parts.user, parts.assistant, parts.framing), (1, 1, 14));
            assert!(parts.tools > 1);
            assert_eq!(parts.total(), estimate(model, &messages, 0));
        }
        Ok(())
    }
}
