use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path};
const LIMIT: usize = 5 * 1024 * 1024;
#[derive(Clone)]
pub struct Attachment {
    bytes: usize,
    mime: &'static str,
    data: String,
}
impl Attachment {
    pub fn load(file: &Path) -> Result<Self> {
        let meta = file.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= LIMIT as u64,
            "expected a regular image up to 5 MiB"
        );
        let mut bytes = Vec::new();
        fs::File::open(file)?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut bytes)?;
        Self::new(&bytes)
    }
    fn new(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= LIMIT, "image exceeds 5 MiB");
        let mime = match bytes {
            [137, 80, 78, 71, 13, 10, 26, 10, ..] => "image/png",
            [255, 216, 255, ..] => "image/jpeg",
            [b'G', b'I', b'F', b'8', b'9' | b'7', b'a', ..] => "image/gif",
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => "image/webp",
            _ => anyhow::bail!("expected PNG, JPEG, GIF or WebP"),
        };
        Ok(Self {
            bytes: bytes.len(),
            mime,
            data: STANDARD.encode(bytes),
        })
    }
    pub fn label(&self) -> String {
        format!("{} ({} bytes)", self.mime, self.bytes)
    }
}
pub(super) fn attach(body: &mut Value, images: &[Attachment], anthropic: bool) -> Result<()> {
    if images.is_empty() {
        return Ok(());
    }
    ensure!(images.len() <= 4, "at most four images per task");
    let row = body["messages"]
        .as_array_mut()
        .context("missing messages")?
        .iter_mut()
        .rev()
        .find(|m| m["role"] == "user" && m["content"].is_string())
        .context("missing user prompt")?;
    let mut blocks = vec![json!({"type":"text","text":row["content"]})];
    for image in images {
        blocks.push(if anthropic{json!({"type":"image","source":{"type":"base64","media_type":image.mime,"data":image.data}})}
 else{json!({"type":"image_url","image_url":{"url":format!("data:{};base64,{}",image.mime,image.data)}})});
    }
    row["content"] = Value::Array(blocks);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_attachments_for_both_wire_formats() -> Result<()> {
        for signature in [
            &b"\x89PNG\r\n\x1a\n"[..],
            b"\xff\xd8\xff",
            b"GIF89a",
            b"GIF87a",
            b"RIFF1234WEBP",
        ] {
            let image = Attachment::new(signature)?;
            for anthropic in [true, false] {
                let mut req = json!({"messages":[{"role":"user","content":"describe"},{"role":"user","content":[{"type":"tool_result"}]}]});
                attach(&mut req, std::slice::from_ref(&image), anthropic)?;
                let blocks = &req["messages"][0]["content"];
                assert_eq!(blocks[0]["text"], "describe");
                if anthropic {
                    assert_eq!(blocks[1]["source"]["media_type"], image.mime)
                } else {
                    assert!(
                        blocks[1]["image_url"]["url"]
                            .as_str()
                            .is_some_and(|s| s.ends_with(&image.data))
                    )
                }
            }
        }
        assert!(Attachment::new(b"text").is_err());
        assert!(Attachment::new(&vec![0; LIMIT + 1]).is_err());
        Ok(())
    }
}
