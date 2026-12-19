//! User-requested clipboard writes only. No terminal escape sequences for remote clipboard access.
use super::*;
use anyhow::{Context, ensure};
use std::{
    env,
    path::Path,
    process::{Command, Stdio},
};

fn clipboard() -> Option<(&'static str, &'static [&'static str])> {
    if ["SSH_CLIENT", "SSH_CONNECTION", "SSH_TTY"]
        .iter()
        .any(|v| env::var_os(v).is_some())
    {
        return None;
    }
    if cfg!(target_os = "macos") {
        return Some(("/usr/bin/pbcopy", &[]));
    }
    if cfg!(windows) {
        return Some((r"C:\Windows\System32\clip.exe", &[]));
    }
    if env::var_os("WAYLAND_DISPLAY").is_some() && Path::new("/usr/bin/wl-copy").is_file() {
        return Some(("/usr/bin/wl-copy", &[]));
    }
    if env::var_os("DISPLAY").is_some() {
        if Path::new("/usr/bin/xclip").is_file() {
            return Some(("/usr/bin/xclip", &["-selection", "clipboard"]));
        }
        if Path::new("/usr/bin/xsel").is_file() {
            return Some(("/usr/bin/xsel", &["--clipboard", "--input"]));
        }
    }
    None
}
impl Screen {
    pub fn copy_answer(&self) -> Result<()> {
        ensure!(!self.last_answer.is_empty(), "No answer to copy yet.");
        Self::copy_text(&self.last_answer)
    }
    pub(super) fn copy_text(text: &str) -> Result<()> {
        let (bin, args) =
            clipboard().context("No local clipboard. Use native selection or /export instead.")?;
        let data = if cfg!(windows) {
            text.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        } else {
            text.as_bytes().to_vec()
        };
        let mut child = Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Clipboard helper unavailable. Try /export.")?;
        let written = child
            .stdin
            .take()
            .context("Clipboard input closed")?
            .write_all(&data);
        let status = child.wait()?;
        written?;
        ensure!(
            status.success(),
            "Clipboard unavailable. Use /export or native selection."
        );
        Ok(())
    }
    pub fn terminal_setup(&self) -> String {
        let size =
            terminal::size().map_or("unknown".into(), |(w, h)| format!("{w} columns × {h} rows"));
        let mut lines = vec![format!("Terminal · {size}")];
        if self.terminal.is_none() {
            lines.push("Plain line mode · no redraws or mouse capture".into());
        } else {
            lines.push(format!(
                "Full screen · {} · {} · {}",
                if self.ui.mono {
                    "no color"
                } else if self.inverted {
                    "high contrast"
                } else {
                    "color"
                },
                if self.ui.reduced {
                    "reduced motion"
                } else {
                    "animated"
                },
                if self.ui.mouse_off {
                    "native selection"
                } else {
                    "mouse navigation"
                }
            ));
            lines.push(
                "Use /settings for appearance or start with --accessible for a screen reader."
                    .into(),
            );
            lines.push("New line · Ctrl+J or Alt+Enter. Keyboard guide · Ctrl+G.".into());
        }
        lines.push(format!(
            "Clipboard · {}",
            clipboard().map_or("native selection or /export", |(bin, _)| bin)
        ));
        lines.push(format!(
            "External editor · {}",
            if ["EDITOR", "VISUAL"]
                .iter()
                .any(|k| env::var_os(k).is_some_and(|v| !v.is_empty()))
            {
                "configured · F7 in full screen"
            } else {
                "set VISUAL or EDITOR"
            }
        ));
        if env::var_os("TMUX").is_some() || env::var_os("ZELLIJ").is_some() {
            lines.push("Multiplexer detected · use /commands if shortcuts are intercepted.".into());
        }
        lines.join("\n")
    }
}
