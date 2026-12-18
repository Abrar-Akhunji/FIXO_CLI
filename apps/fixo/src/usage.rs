//! Local session analytics. Reports describe the selected branch of runs.
//! A separate estimate describes the next conversation projection.
use super::*;
use fixo_context::tokens;
use fixo_core::{Message, RunStats, Usage};
use std::collections::BTreeMap;

fn number(n: impl std::fmt::Display) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn utilization(used: usize, limit: usize) -> String {
    let filled = (used.min(limit) * 20) / limit;
    let percent = used * 100 / limit;
    format!(
        "[{}{}] {percent}% · {} used / {} limit · {} remaining",
        "#".repeat(filled),
        "-".repeat(20 - filled),
        number(used),
        number(limit),
        number(limit.saturating_sub(used))
    )
}

impl Client<'_> {
    pub(super) fn selected_model<'a>(&'a self, routes: &'a Value) -> Option<&'a str> {
        self.model_override
            .as_deref()
            .or_else(|| self.args.model.as_ref().and(self.settings.model.as_deref()))
            .or_else(|| {
                self.args
                    .tier
                    .as_deref()
                    .and_then(|tier| routes[tier].as_str())
            })
            .or(self.settings.model.as_deref())
            .or_else(|| routes["default"].as_str())
    }

    pub(super) fn analytics(
        &self,
        cmd: &str,
        id: Option<&str>,
        history: &[Message],
    ) -> Result<String> {
        let runs = if let Some(id) = id {
            self.store.run_stats(self.root, id)?
        } else {
            vec![]
        };
        let mut usage = Usage::default();
        let mut routes = BTreeMap::<&str, Usage>::new();
        let mut elapsed = 0u64;
        for run in &runs {
            elapsed = elapsed.saturating_add(run.duration_ms);
            for (route, part) in &run.routes {
                usage.add(*part);
                routes.entry(route).or_default().add(*part);
            }
        }
        let turns = history
            .iter()
            .filter(|m| matches!(m, Message::User { .. }))
            .count();
        let tools = history
            .iter()
            .filter(|m| matches!(m, Message::Tool { .. }))
            .count();
        let calls = format!(
            "{turns} turns · {tools} tool results · {} bytes of history",
            serde_json::to_vec(history)?.len()
        );
        let time = format!(
            "{} completed runs · {} recorded runtime · {} retries · {} fallback requests",
            runs.len(),
            fixo_core::duration(elapsed),
            usage.retries,
            usage.fallback_requests
        );
        let configured = self.routes()?;
        let model = self
            .selected_model(&configured)
            .or_else(|| {
                runs.iter()
                    .find_map(|run| run.routes.keys().next()?.split_once('/').map(|(_, m)| m))
            })
            .unwrap_or("default");
        if cmd == "/stats" {
            let compacted=if history.first().is_some_and(|m|matches!(m,Message::User{text} if text.starts_with("[Earlier conversation excerpts"))){ " (compacted)" }else {""};
            let context = self.context_report(model, history, runs.first());
            return Ok(format!(
                "{calls}{compacted}\n{time}\n{} requests · {} reported tokens\n{context}",
                usage.requests,
                number(usage.input_tokens.saturating_add(usage.output_tokens))
            ));
        }
        if cmd != "/usage" {
            return Ok(self.context_report(model, history, runs.first()));
        }
        let mut lines = vec![
            "Session Token Usage & Cost Analytics".to_owned(),
            format!(
                "Input {} · output {} tokens · usage reported for {} of {} replies",
                number(usage.input_tokens),
                number(usage.output_tokens),
                usage.reported_requests,
                usage.requests
            ),
            time,
            calls,
            format!(
                "Active history estimate · {} tokens ({})",
                number(tokens::estimate(model, history, self.images.len())),
                display_text(model)
            ),
        ];
        let mut total = 0.0;
        let mut priced = 0;
        for (route, part) in routes {
            let estimate = self
                .settings
                .usd_per_million
                .get(route)
                .filter(|_| {
                    part.requests > 0
                        && part.input_reports == part.requests
                        && part.output_reports == part.requests
                })
                .map(|rate| {
                    (part.input_tokens as f64 * rate.input
                        + part.output_tokens as f64 * rate.output)
                        / 1_000_000.0
                })
                .filter(|v| v.is_finite());
            let price = match estimate {
                Some(amount) => {
                    total += amount;
                    priced += part.requests;
                    format!("${amount:.6}")
                }
                None if part.input_reports != part.requests
                    || part.output_reports != part.requests =>
                {
                    "incomplete token counts".into()
                }
                None => "no configured rate".into(),
            };
            lines.push(format!(
                "{} · {} in / {} out · {price}",
                display_text(route),
                number(part.input_tokens),
                number(part.output_tokens)
            ));
        }
        let price = if priced == 0 || !total.is_finite() {
            "unavailable".to_owned()
        } else if priced < usage.requests {
            format!(
                "${total:.6} subtotal · {priced} of {} requests priced",
                usage.requests
            )
        } else {
            format!("${total:.6}")
        };
        lines.push(format!("Estimated Cost (USD) · {price}"));
        lines.push("Based on recorded replies and current local rates. Excludes unreported requests, cache discounts and other fees.".into());
        Ok(lines.join("\n"))
    }

    fn context_report(&self, model: &str, history: &[Message], last: Option<&RunStats>) -> String {
        let images = self.images.len();
        let limit = self.args.context_tokens as usize;
        let mut lines = vec![format!(
            "Context Window Utilization · {} · estimated history budget",
            display_text(model)
        )];
        let projection = fixo_agent::budget::for_model(history, model, limit, images);
        let messages = match &projection {
            Ok(keep) => {
                if keep.len() < history.len() {
                    lines.push(format!(
                        "{} older messages omitted from next request",
                        history.len() - keep.len()
                    ));
                }
                keep.as_slice()
            }
            Err(e) => {
                lines.push(format!("Cannot fit current history · {e}"));
                history
            }
        };
        let parts = tokens::breakdown(model, messages, images);
        lines.push(utilization(parts.total(), limit));
        lines.push(format!("Context Breakdown · {} messages", messages.len()));
        lines.push(format!(
            "User {} · assistant {} · tools {} · framing {} · queued images {}",
            number(parts.user),
            number(parts.assistant),
            number(parts.tools),
            number(parts.framing),
            number(parts.images)
        ));
        let overhead = if let Some(stats) = last.filter(|s| s.system_estimate > 0) {
            format!(
                "~{} · tool schemas ~{} (last parent request, bytes / 3)",
                number(stats.system_estimate),
                number(stats.schema_estimate)
            )
        } else {
            "no prior estimate".into()
        };
        lines.push(format!("System & instructions · {overhead}"));
        if let Some(last) = last
            && (last.deferred_reads > 0 || last.outputs_shortened > 0)
        {
            lines.push(format!(
                "Last task · {} deferred reads · {} shortened results",
                last.deferred_reads, last.outputs_shortened
            ));
        }
        lines
            .push("System text, tool schemas and generated output are outside this budget.".into());
        lines.join("\n")
    }
}

#[cfg(test)]
#[test]
fn context_limit_and_thousands_are_readable() {
    assert_eq!(
        utilization(25000, 100000),
        "[#####---------------] 25% · 25,000 used / 100,000 limit · 75,000 remaining"
    );
    assert!(utilization(1200, 1024).contains("0 remaining"));
    assert_eq!(number(u64::MAX), "18,446,744,073,709,551,615");
}
