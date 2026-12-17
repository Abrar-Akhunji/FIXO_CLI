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
pub fn estimate(model: &str, history: &[Message], images: usize) -> usize {
    let mut total = 2 + images * 1500;
    let mut arguments = 0;
    for message in history {
        let text = match message {
            Message::User { text } | Message::Tool { text, .. } => text,
            Message::Assistant { reply } => {
                for call in &reply.calls {
                    arguments += call.name.len() + call.id.len() + call.args.to_string().len() + 64;
                }
                &reply.text
            }
        };
        total += 4 + count(model, text);
    }
    total + arguments.div_ceil(3)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encoder_selection_and_message_costs() {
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
        for model in ["", "gpt-3.5", "gpt-4", "qwen", "llama", "claude", "o10"] {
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
        }
    }
}
