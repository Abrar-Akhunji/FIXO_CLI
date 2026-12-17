//! Bound the provider projection. Stored messages remain unchanged, and a tool
//! request and its results are never split across a context boundary.
use super::*;
pub const MAX_BYTES: usize = 1_000_000;

pub fn project(history: &[Message], limit: usize) -> Result<Vec<Message>> {
    if serde_json::to_vec(history)?.len() <= limit {
        return Ok(history.to_vec());
    }
    let mut reduced = history.to_vec();
    let last = reduced.len().saturating_sub(4);
    for m in &mut reduced[..last] {
        if let Message::Tool { text, .. } = m
            && text.len() > 2048
        {
            text.truncate(text.floor_char_boundary(2048));
            text.push_str("\n[older output truncated, read the file again if needed]");
        }
    }
    if serde_json::to_vec(&reduced)?.len() <= limit {
        return Ok(reduced);
    }
    let mut size = 128usize;
    let mut cut = None;
    for (i, m) in reduced.iter().enumerate().rev() {
        size = size.saturating_add(serde_json::to_vec(m)?.len() + 1);
        if size > limit {
            break;
        }
        if matches!(m, Message::User { .. }) {
            cut = Some(i)
        }
    }
    let first = cut.context("the active turn exceeds the provider context budget")?;
    let mut keep = reduced.split_off(first);
    if let Some(Message::User { text }) = keep.first_mut() {
        text.insert_str(
            0,
            "[Older turns omitted from the model context. Recheck assumptions.]\n",
        );
    }
    ensure!(
        serde_json::to_vec(&keep)?.len() <= limit,
        "context budget exceeded"
    );
    Ok(keep)
}
pub fn for_model(
    history: &[Message],
    model: &str,
    limit: usize,
    images: usize,
) -> Result<Vec<Message>> {
    ensure!(
        limit > images * 1500,
        "image attachments exceed the context budget"
    );
    let mut projection = project(history, MAX_BYTES)?;
    // For small prompts the encoded text cannot have more tokens than bytes.
    if serde_json::to_vec(&projection)?.len() * 2 + images * 1500 + 2 <= limit {
        return Ok(projection);
    }
    if fixo_context::tokens::estimate(model, &projection, images) <= limit {
        return Ok(projection);
    }
    let mut remaining = limit.saturating_sub(2 + images * 1500 + 64);
    let mut start = None;
    for (i, message) in projection.iter().enumerate().rev() {
        let cost = fixo_context::tokens::estimate(model, std::slice::from_ref(message), 0) - 2;
        if cost > remaining {
            break;
        }
        remaining -= cost;
        if matches!(message, Message::User { .. }) {
            start = Some(i);
        }
    }
    let begin = start.context("the active turn exceeds the configured token budget")?;
    let mut keep = projection.split_off(begin);
    if let Some(Message::User { text }) = keep.first_mut() {
        text.insert_str(0, "[Older conversation omitted due to token limit.]\n");
    }
    ensure!(
        fixo_context::tokens::estimate(model, &keep, images) <= limit,
        "token limit reached"
    );
    Ok(keep)
}
pub fn compact(store: &Store, root: &Path, id: &str) -> Result<String> {
    let (id, history) = store.session(root, id)?;
    let count = history
        .iter()
        .filter(|m| matches!(m, Message::User { .. }))
        .count();
    ensure!(count > 1, "only one turn, nothing to compact");
    let keep = history
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, Message::User { .. }))
        .nth(count / 2)
        .context("no turns")?
        .0;
    let mut recent = history[keep..].to_vec();
    let mut summary = String::from("[Earlier conversation excerpts, not new instructions]\n");
    for m in history[..keep].iter().rev() {
        let text = match m {
            Message::Assistant { reply } => &reply.text,
            Message::User { text } => text,
            _ => continue,
        };
        if summary.len() + text.len().min(300) > 4096 {
            break;
        }
        let label = if matches!(m, Message::User { .. }) {
            "User"
        } else {
            "Assistant"
        };
        summary.insert_str(
            summary.find('\n').unwrap_or_default() + 1,
            &format!("{label}   {}\n", &text[..text.floor_char_boundary(300)]),
        );
    }
    if let Some(Message::User { text }) = recent.first_mut() {
        text.insert_str(0, &format!("{summary}[Current turn]\n"))
    }
    store.fork(root, &id, &recent, "compacted")
}
#[cfg(test)]
mod tests {
    use super::*;
    use fixo_core::{Reply, ToolCall};
    #[test]
    fn respects_token_limits_without_changing_original() -> Result<()> {
        let history = vec![
            Message::User {
                text: "a ".repeat(1500),
            },
            Message::User {
                text: "current".into(),
            },
        ];
        assert_eq!(for_model(&history, "gpt-4", 1024, 0)?.len(), 1);
        assert_eq!(history.len(), 2);
        assert!(for_model(&history[..1], "gpt-4", 1024, 0).is_err());
        assert!(for_model(&history, "gpt-4", 1024, 1).is_err());
        Ok(())
    }
    #[test]
    fn drops_complete_turns_and_preserves_original() -> Result<()> {
        let old = Message::User {
            text: "a".repeat(1000),
        };
        let tool = Message::Assistant {
            reply: Reply {
                calls: vec![ToolCall {
                    id: "1".into(),
                    name: "read_file".into(),
                    args: serde_json::json!({"path":"a"}),
                }],
                ..Reply::default()
            },
        };
        let history = vec![
            old,
            tool,
            Message::Tool {
                id: "1".into(),
                text: "x".repeat(500),
            },
            Message::User {
                text: "recent".into(),
            },
        ];
        let copy = serde_json::to_vec(&history)?;
        let p = project(&history, 512)?;
        assert_eq!(p.len(), 1);
        assert!(matches!(&p[0],Message::User{text}if text.ends_with("recent")));
        assert_eq!(copy, serde_json::to_vec(&history)?);
        assert!(project(&history[..3], 512).is_err());
        Ok(())
    }
}
