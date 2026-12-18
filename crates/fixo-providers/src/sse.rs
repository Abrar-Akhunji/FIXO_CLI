//! Buffer a single SSE line and event across arbitrary network chunk boundaries.
//! CR, LF, and CRLF each delimit one line. Only an explicit [DONE] can omit a blank line.
use super::{Publish, StreamState};
use anyhow::{Result, ensure};

#[derive(Default)]
pub(super) struct Decoder {
    line: Vec<u8>,
    frame: String,
    skip_lf: bool,
    started: bool,
}
impl Decoder {
    pub fn at_boundary(&self) -> bool {
        self.frame.is_empty() && self.line.iter().all(u8::is_ascii_whitespace)
    }

    pub fn push(
        &mut self,
        bytes: &[u8],
        state: &mut StreamState,
        anthropic: bool,
        emit: &Publish<'_>,
    ) -> Result<()> {
        for &b in bytes {
            if std::mem::take(&mut self.skip_lf) && b == b'\n' {
                continue;
            }
            if !matches!(b, b'\n' | b'\r') {
                self.line.push(b);
                continue;
            }
            self.skip_lf = b == b'\r';
            let line = std::str::from_utf8(&self.line)?;
            let line = if std::mem::replace(&mut self.started, true) {
                line
            } else {
                line.trim_start_matches('\u{feff}')
            };
            if line.is_empty() && !self.frame.is_empty() {
                state.event(&self.frame, anthropic, emit)?;
                self.frame.clear()
            } else if let Some(data) = line.strip_prefix("data:") {
                if !self.frame.is_empty() {
                    self.frame.push('\n')
                }
                self.frame.push_str(data.strip_prefix(' ').unwrap_or(data))
            }
            self.line.clear();
        }
        Ok(())
    }

    pub fn finish(
        mut self,
        state: &mut StreamState,
        anthropic: bool,
        emit: &Publish<'_>,
    ) -> Result<()> {
        if !self.line.is_empty() {
            let last = std::str::from_utf8(&self.line)?.trim();
            ensure!(
                self.frame.is_empty() && matches!(last, "data: [DONE]" | "data:[DONE]"),
                "incomplete stream event"
            );
            self.frame.push_str("[DONE]");
        }
        if !self.frame.is_empty() {
            ensure!(self.frame.trim() == "[DONE]", "incomplete stream event");
            state.event(&self.frame, anthropic, emit)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_byte_boundary_keeps_multiline_unicode_events_and_split_crlf_intact() -> Result<()> {
        for eol in ["\n", "\r\n", "\r"] {
            let stream = [
                "\u{feff}: ping",
                "",
                "event: message",
                "data: {\"choices\":",
                "data:[{\"delta\":{\"content\":\"中😀\"}}]}",
                "",
                "data: [DONE]",
            ]
            .join(eol);
            for cut in 0..=stream.len() {
                let mut dec = Decoder::default();
                let mut state = StreamState::default();
                let (a, b) = stream.as_bytes().split_at(cut);
                dec.push(a, &mut state, false, &|_| {})?;
                dec.push(b, &mut state, false, &|_| {})?;
                dec.finish(&mut state, false, &|_| {})?;
                assert_eq!(state.complete()?.text, "中😀");
            }
        }
        Ok(())
    }
    #[test]
    fn cuts_inside_events_are_never_eligible_for_continuation() -> Result<()> {
        for tail in [
            "data: {",
            "data: {}\n",
            "data: [DO",
            "data: {}\rdata: [DONE]",
        ] {
            let mut dec = Decoder::default();
            let mut state = StreamState::default();
            dec.push(tail.as_bytes(), &mut state, false, &|_| {})?;
            assert!(!dec.at_boundary());
            assert!(dec.finish(&mut state, false, &|_| {}).is_err());
        }
        Ok(())
    }
}
