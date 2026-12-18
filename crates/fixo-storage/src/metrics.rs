//! Optional, profile-local health counts. Keep the schema closed: no model
//! content, workspace identifiers, command lines, paths or server tool names.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Detail {
    retries: u64,
    cooldown: bool,
    interrupted: bool,
    failed_checks: u64,
    compacted: bool,
    deferred_reads: u64,
    failures: BTreeMap<String, u64>,
}

impl Detail {
    fn from_run(result: &RunResult) -> Self {
        let reason = result.reason.as_deref().unwrap_or_default();
        let mut detail = Self {
            retries: result.usage.retries,
            cooldown: reason.starts_with("Provider in cooldown")
                || reason == "provider returned HTTP 429",
            interrupted: reason.contains("interrupted stream")
                || reason.contains("text continuation"),
            failed_checks: result
                .previous_checks
                .iter()
                .flatten()
                .chain(&result.checks)
                .filter(|check| !check.passed())
                .count() as u64,
            ..Default::default()
        };
        if let Some(stats) = &result.stats {
            detail.compacted = stats.history_shortened;
            detail.deferred_reads = stats.deferred_reads;
            for (name, n) in &stats.tool_failures {
                let key = match name.as_str() {
                    "read_file"
                    | "list_dir"
                    | "glob_files"
                    | "search_code"
                    | "extract_symbols"
                    | "extract_imports"
                    | "write_file"
                    | "str_replace"
                    | "apply_patch"
                    | "replace_range"
                    | "insert_after"
                    | "rename_file"
                    | "delete_file"
                    | "run_command"
                    | "run_command_async"
                    | "get_command_output"
                    | "kill_command"
                    | "create_branch"
                    | "commit_changes"
                    | "push_branch"
                    | "create_pull_request"
                    | "lsp_goto_definition"
                    | "lsp_find_references"
                    | "lsp_hover"
                    | "web_fetch"
                    | "web_search"
                    | "todo_read"
                    | "todo_write"
                    | "spawn_subagent"
                    | "ask_user_question" => name.as_str(),
                    _ => "other",
                };
                let count = detail.failures.entry(key.to_owned()).or_default();
                *count = count.saturating_add(*n);
            }
        }
        detail
    }
}

#[derive(Serialize)]
pub struct Sample {
    timestamp: i64,
    outcome: fixo_core::TaskOutcome,
    requests: u64,
    checks: u64,
    detail: Detail,
}

impl Store {
    pub(super) fn record_metrics(&self, result: &RunResult) -> Result<()> {
        if self.preference("telemetry")? != true {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO metrics(outcome,calls,checks) VALUES(?,?,?)",
            params![
                serde_json::to_string(&result.outcome)?,
                result.usage.requests,
                result.checks.len()
            ],
        )?;
        tx.execute(
            "INSERT INTO metric_details(sample,detail) VALUES(?,?)",
            params![
                tx.last_insert_rowid(),
                serde_json::to_string(&Detail::from_run(result))?
            ],
        )?;
        tx.execute(
            "DELETE FROM metrics WHERE id<=(SELECT max(id)-1000 FROM metrics)",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn clear_metrics(&self) -> Result<usize> {
        Ok(self.db.execute("DELETE FROM metrics", [])?)
    }

    pub fn recent_metrics(&self, limit: usize) -> Result<Vec<Sample>> {
        let mut stmt = self.db.prepare(
            "SELECT m.happened,m.outcome,m.calls,m.checks,d.detail
            FROM metrics m LEFT JOIN metric_details d ON m.id=d.sample
            WHERE m.happened BETWEEN unixepoch()-86400 AND unixepoch()
            ORDER BY m.id DESC LIMIT ?",
        )?;
        let mut rows = stmt.query([limit.min(1000)])?;
        let mut events = vec![];
        while let Some(row) = rows.next()? {
            let raw: Option<String> = row.get(4)?;
            let detail: Detail = serde_json::from_str(raw.as_deref().unwrap_or("{}"))?;
            let outcome: fixo_core::TaskOutcome = serde_json::from_str(&row.get::<_, String>(1)?)?;
            events.push(Sample {
                timestamp: row.get(0)?,
                outcome,
                requests: row.get(2)?,
                checks: row.get(3)?,
                detail,
            });
        }
        Ok(events)
    }

    pub fn diagnostics(&self) -> Result<Vec<String>> {
        let mut result = vec![];
        let mut counts = BTreeMap::<String, u64>::new();
        let mut deferred_reads = 0u64;
        let (mut retries, mut cooldowns, mut interruptions, mut compactions, mut failed) =
            (0u64, 0, 0, 0, 0u64);
        for event in self.recent_metrics(1000)? {
            let detail = event.detail;
            retries = retries.saturating_add(detail.retries);
            cooldowns += usize::from(detail.cooldown);
            interruptions += usize::from(detail.interrupted);
            compactions += usize::from(detail.compacted);
            deferred_reads = deferred_reads.saturating_add(detail.deferred_reads);
            failed = failed.saturating_add(detail.failed_checks);
            for (name, n) in detail.failures {
                let count = counts.entry(name).or_default();
                *count = count.saturating_add(n);
            }
        }
        if retries >= 3 {
            result.push(format!(
                "{retries} provider retries. Check connectivity and rate limits."
            ));
        }
        if cooldowns > 0 {
            result.push(format!(
                "{cooldowns} provider cooldowns. Wait for the retry window."
            ));
        }
        if interruptions > 0 {
            result.push(format!(
                "{interruptions} interrupted responses. Inspect the last run before resuming."
            ));
        }
        if compactions > 0 {
            result.push(format!(
                "{compactions} runs with shortened history. Inspect /context."
            ));
        }
        if deferred_reads > 0 {
            result.push(format!("{deferred_reads} reads deferred for context limits. Try smaller line ranges or /compact."));
        }
        if failed > 0 {
            result.push(format!(
                "{failed} failed checks. Review /show-run for details."
            ));
        }
        for (name, n) in counts {
            if n >= 3 {
                result.push(format!(
                    "{name} failed {n} times. Check the arguments and grants."
                ));
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fixo_core::{RunStats, TaskOutcome};

    #[test]
    fn local_metrics_are_opt_in_bounded_private_and_clearable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Store::open(temp.path())?;
        let mut r = RunResult::new(TaskOutcome::Failed, "private-content");
        r.reason = Some("provider returned HTTP 429".into());
        r.usage.retries = 3;
        r.stats = Some(RunStats {
            history_shortened: true,
            tool_failures: BTreeMap::from([
                ("read_file".into(), 3),
                ("private-server-name".into(), 1),
            ]),
            ..Default::default()
        });
        db.record_metrics(&r)?;
        assert!(db.recent_metrics(10)?.is_empty());
        db.set_preference("telemetry", &json!(true))?;
        db.record_metrics(&r)?;
        r.reason = Some("text continuation attempts exhausted".into());
        r.usage.retries = 0;
        r.stats = None;
        db.record_metrics(&r)?;
        let recent = db.recent_metrics(1)?;
        assert_eq!(recent.len(), 1);
        assert!(recent[0].detail.interrupted);
        assert!(!serde_json::to_string(&db.recent_metrics(10)?)?.contains("private"));
        let report = db.diagnostics()?.join(" ");
        for text in [
            "read_file failed 3",
            "3 provider retries",
            "cooldowns",
            "interrupted responses",
            "shortened history",
        ] {
            assert!(report.contains(text), "{report}");
        }
        db.db
            .execute("UPDATE metrics SET happened=unixepoch()-86401", [])?;
        assert!(db.diagnostics()?.is_empty());
        db.db.execute("WITH RECURSIVE n(v) AS (VALUES(1) UNION ALL SELECT v+1 FROM n WHERE v<999) INSERT INTO metrics(outcome,calls,checks) SELECT '\"answered\"',1,0 FROM n",[])?;
        db.record_metrics(&r)?;
        assert_eq!(db.metric_count()?, 1000);
        assert_eq!(db.recent_metrics(1001)?.len(), 1000);
        assert_eq!(db.clear_metrics()?, 1000);
        assert_eq!(
            db.db
                .query_row("SELECT count(*) FROM metric_details", [], |row| row
                    .get::<_, usize>(0))?,
            0
        );
        Ok(())
    }

    #[test]
    fn telemetry_io_errors_do_not_prevent_saving_the_run() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path();
        let db = Store::open(root)?;
        db.set_preference("telemetry", &json!(true))?;
        db.db.execute_batch("CREATE TRIGGER fail_metric BEFORE INSERT ON metrics BEGIN SELECT RAISE(FAIL,'metric error'); END;")?;
        let r = RunResult::new(TaskOutcome::Answered, "done");
        db.begin_run(root, "fixture", None, "test", &[])?;
        db.finish(root, "fixture", &[], &r)?;
        assert_eq!(db.report(root, "fixture")?.response, "done");
        assert_eq!(db.metric_count()?, 0);
        Ok(())
    }
}
