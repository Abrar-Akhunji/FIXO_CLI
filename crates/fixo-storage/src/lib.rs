//! Imported records are immutable. Resuming creates a new session linked to its parent.
pub mod credentials;
pub mod lock;
mod memory;
mod metrics;
mod outputs;
mod protected;
use anyhow::{Context, Result, ensure};
use fixo_core::{Message, Reply, RunResult};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn valid_label(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && text.encode_utf16().count() <= 64
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
}

pub struct Store {
    db: Connection,
}
fn workspace(root: &Path) -> Result<String> {
    Ok(root
        .canonicalize()?
        .to_str()
        .context("invalid workspace path")?
        .to_string())
}

impl Store {
    /// Inspect existing state without running migrations, changing permissions,
    /// expiring stored output or creating a database.
    pub fn open_read_only(home: &Path) -> Result<Option<Self>> {
        let dir = home.join("v2");
        ensure!(!dir.is_symlink(), "v2 directory must not be a symlink");
        let path = dir.join("state.db");
        ensure!(!path.is_symlink(), "unexpected database link");
        if !path.try_exists()? {
            return Ok(None);
        }
        ensure!(path.is_file(), "invalid database file");
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Self::check_version(&db)?;
        Ok(Some(Self { db }))
    }
    fn check_version(db: &Connection) -> Result<()> {
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(version <= 3, "state schema newer than this binary");
        Ok(())
    }
    pub fn open(home: &Path) -> Result<Self> {
        let dir = home.join("v2");
        ensure!(!dir.is_symlink(), "v2 directory must not be a symlink");
        fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        let dbpath = dir.join("state.db");
        ensure!(!dbpath.is_symlink(), "unexpected database link");
        let db = Connection::open(dbpath)?;
        Self::check_version(&db)?;
        db.execute_batch("BEGIN IMMEDIATE;
 CREATE TABLE IF NOT EXISTS migrations(name TEXT PRIMARY KEY, state TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS legacy_data(workspace TEXT,kind TEXT,body TEXT NOT NULL,PRIMARY KEY(workspace,kind));
 CREATE TABLE IF NOT EXISTS notes(workspace TEXT,body TEXT NOT NULL,PRIMARY KEY(workspace,body));
 CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, workspace TEXT NOT NULL, parent TEXT, model TEXT, history TEXT NOT NULL, original TEXT, outcome TEXT, updated INTEGER DEFAULT (unixepoch()));
 CREATE INDEX IF NOT EXISTS session_workspace ON sessions(workspace,updated);
 CREATE TABLE IF NOT EXISTS tool_outputs(session TEXT NOT NULL,ordinal INTEGER NOT NULL,created INTEGER NOT NULL DEFAULT (unixepoch()),body TEXT NOT NULL,PRIMARY KEY(session,ordinal));
 CREATE TRIGGER IF NOT EXISTS remove_tool_outputs AFTER DELETE ON sessions BEGIN DELETE FROM tool_outputs WHERE session=OLD.id; END;
 DELETE FROM tool_outputs WHERE created<=unixepoch()-604800;
 CREATE TABLE IF NOT EXISTS plans(workspace TEXT PRIMARY KEY, revision INTEGER NOT NULL, content TEXT NOT NULL, files TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS changes(id TEXT PRIMARY KEY,workspace TEXT NOT NULL,body TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS todos(workspace TEXT PRIMARY KEY,body TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS forgotten(workspace TEXT PRIMARY KEY);
 CREATE TABLE IF NOT EXISTS memory_runs(session TEXT PRIMARY KEY);
 CREATE TRIGGER IF NOT EXISTS clear_run_memory AFTER DELETE ON sessions BEGIN DELETE FROM memory_runs WHERE session=OLD.id; END;
 CREATE TABLE IF NOT EXISTS labels(id TEXT PRIMARY KEY,label TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS preferences(name TEXT PRIMARY KEY, value TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS workspace_servers(workspace TEXT NOT NULL,name TEXT NOT NULL,config TEXT NOT NULL,PRIMARY KEY(workspace,name));
 CREATE TABLE IF NOT EXISTS metrics(id INTEGER PRIMARY KEY, happened INTEGER DEFAULT (unixepoch()),outcome TEXT NOT NULL, calls INTEGER NOT NULL, checks INTEGER NOT NULL);
 CREATE TABLE IF NOT EXISTS metric_details(sample INTEGER PRIMARY KEY,detail TEXT NOT NULL);
 CREATE TRIGGER IF NOT EXISTS clean_metric_detail AFTER DELETE ON metrics BEGIN DELETE FROM metric_details WHERE sample=OLD.id; END;
 PRAGMA user_version=3; COMMIT;")?;
        Ok(Self { db })
    }
    pub fn preference(&self, name: &str) -> Result<Value> {
        use rusqlite::OptionalExtension;
        let raw: Option<String> = self
            .db
            .query_row("SELECT value FROM preferences WHERE name=?", [name], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(if let Some(s) = raw {
            serde_json::from_str(&s)?
        } else {
            Value::Null
        })
    }
    pub fn profile_names(&self) -> Result<Vec<String>> {
        let mut stmt = self.db.prepare(
            "SELECT substr(name,10) FROM preferences WHERE name GLOB 'provider:*' ORDER BY name",
        )?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub fn add_profile(&self, name: &str, profile: &Value) -> Result<()> {
        let k = format!("provider:{name}");
        self.db.execute(
            "INSERT OR IGNORE INTO preferences VALUES(?,?)",
            params![k, profile.to_string()],
        )?;
        ensure!(
            self.preference(&k)? == *profile,
            "a different provider is already registered with this ID"
        );
        Ok(())
    }
    pub fn set_preference(&self, name: &str, value: &Value) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO preferences VALUES(?,?)",
            params![name, value.to_string()],
        )?;
        Ok(())
    }
    pub fn workspace_servers(
        &self,
        cwd: &Path,
    ) -> Result<std::collections::BTreeMap<String, Value>> {
        let mut stmt = self
            .db
            .prepare("SELECT name,config FROM workspace_servers WHERE workspace=? ORDER BY name")?;
        let mut rows = stmt.query([workspace(cwd)?])?;
        let mut result = std::collections::BTreeMap::new();
        while let Some(row) = rows.next()? {
            result.insert(
                row.get::<_, String>(0)?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            );
        }
        Ok(result)
    }

    pub fn register_server(&self, cwd: &Path, name: &str, config: &Value) -> Result<()> {
        let added = self.db.execute(
            "INSERT OR IGNORE INTO workspace_servers(workspace,name,config) VALUES(?,?,?)",
            params![workspace(cwd)?, name, serde_json::to_string(config)?],
        )?;
        ensure!(
            added == 1,
            "server already registered here, remove it first"
        );
        Ok(())
    }
    pub fn unregister_server(&self, cwd: &Path, name: &str) -> Result<()> {
        let removed = self.db.execute(
            "DELETE FROM workspace_servers WHERE workspace=? AND name=?",
            params![workspace(cwd)?, name],
        )?;
        ensure!(removed == 1, "no workspace registration with this name");
        Ok(())
    }
    pub fn metric_count(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row("SELECT count(*) FROM metrics", [], |r| r.get(0))?)
    }
    pub fn begin_run(
        &self,
        cwd: &Path,
        id: &str,
        parent: Option<&str>,
        model: &str,
        history: &[Message],
    ) -> Result<fixo_core::RunInfo> {
        let mut interrupted = RunResult::new(
            fixo_core::TaskOutcome::Failed,
            "Run did not reach completion. Check the workspace before resuming.",
        );
        interrupted.reason = Some("unfinished run".into());
        interrupted.session_id = Some(id.into());
        let task = match history.last() {
            Some(Message::User { text }) => text.chars().take(512).collect(),
            _ => String::new(),
        };
        let info = fixo_core::RunInfo {
            task,
            model: model.to_owned(),
            started_ms: fixo_core::RunInfo::now_ms(),
            ended_ms: None,
        };
        interrupted.run = Some(info.clone());
        self.db.execute(
            "INSERT INTO sessions(id,workspace,parent,model,history,outcome) VALUES(?,?,?,?,?,?)",
            params![
                id,
                workspace(cwd)?,
                parent,
                model,
                serde_json::to_string(history)?,
                serde_json::to_string(&interrupted)?
            ],
        )?;
        Ok(info)
    }
    pub fn checkpoint_jobs(&self, cwd: &Path, id: &str, jobs: &[Value]) -> Result<()> {
        let changed=self.db.execute("UPDATE sessions SET outcome=json_set(outcome,'$.jobs',json(?)) WHERE workspace=? AND id=? AND original IS NULL AND json_extract(outcome,'$.reason')='unfinished run'",params![serde_json::to_string(jobs)?,workspace(cwd)?,id])?;
        ensure!(changed == 1, "job journal not writable");
        Ok(())
    }
    pub fn checkpoint(&self, cwd: &Path, id: &str, history: &[Message]) -> Result<()> {
        let changed=self.db.execute("UPDATE sessions SET history=?,updated=unixepoch() WHERE workspace=? AND id=? AND original IS NULL AND json_extract(outcome,'$.reason')='unfinished run'",params![serde_json::to_string(history)?,workspace(cwd)?,id])?;
        ensure!(changed == 1, "run journal not writable");
        Ok(())
    }
    pub fn finish(
        &self,
        cwd: &Path,
        id: &str,
        history: &[Message],
        result: &RunResult,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let changed=tx.execute("UPDATE sessions SET history=?,outcome=?,updated=unixepoch() WHERE workspace=? AND id=? AND original IS NULL AND json_extract(outcome,'$.reason')='unfinished run'",params![serde_json::to_string(history)?,serde_json::to_string(result)?,workspace(cwd)?,id])?;
        ensure!(changed == 1, "run journal already closed");
        if result
            .run
            .as_ref()
            .is_some_and(|info| info.ended_ms.is_some())
        {
            tx.execute("INSERT INTO memory_runs(session) VALUES(?)", [id])?;
        }
        tx.commit()?;
        // Diagnostic writes are optional. A full metrics table must not turn
        // a completed session into an unfinished one.
        let _ = self.record_metrics(result);
        Ok(())
    }
    /// A separate connection lets a synchronous worker journal its changes
    /// without borrowing the conversation store across a model await point.
    pub fn edit_journal(
        &self,
        cwd: &Path,
        id: &str,
    ) -> Result<impl Fn(&Value) -> Result<()> + Send + Sync + use<>> {
        let db = self.db.path().context("missing database path")?.to_owned();
        let project = workspace(cwd)?;
        let id = id.to_owned();
        Ok(move |changes: &Value| {
            let db = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            db.execute(
                "INSERT OR REPLACE INTO changes VALUES(?,?,?)",
                params![id, project, changes.to_string()],
            )?;
            Ok(())
        })
    }
    pub fn save_changes(&self, cwd: &Path, id: &str, changes: &Value) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO changes VALUES(?,?,?)",
            params![id, workspace(cwd)?, changes.to_string()],
        )?;
        Ok(())
    }
    pub fn changes(&self, cwd: &Path, id: &str) -> Result<Value> {
        use rusqlite::OptionalExtension;
        let data: Option<String> = self
            .db
            .query_row(
                "SELECT body FROM changes WHERE id=? AND workspace=?",
                params![id, workspace(cwd)?],
                |r| r.get(0),
            )
            .optional()?;
        match data {
            Some(data) => Ok(serde_json::from_str(&data)?),
            None => {
                // Read-only and failed runs normally have no edit journal.
                self.session(cwd, id)?;
                Ok(serde_json::json!({}))
            }
        }
    }
    pub fn session(&self, cwd: &Path, prefix: &str) -> Result<(String, Vec<Message>)> {
        ensure!(!prefix.is_empty(), "empty session id");
        let mut stmt=self.db.prepare("SELECT id,history FROM sessions WHERE workspace=? AND instr(id,?)=1 ORDER BY id=? DESC LIMIT 2")?;
        let matches = stmt
            .query_map(params![workspace(cwd)?, prefix, prefix], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Exact IDs and unambiguous prefixes take priority over labels.
        if matches.is_empty() && valid_label(prefix) {
            let mut labels=self.db.prepare("SELECT s.id,l.label FROM sessions s JOIN labels l ON l.id=s.id WHERE s.workspace=?")?;
            let folded = prefix.trim().to_lowercase();
            let mut candidate = None;
            let mut rows = labels.query([workspace(cwd)?])?;
            while let Some(row) = rows.next()? {
                if row.get::<_, String>(1)?.to_lowercase() == folded {
                    ensure!(
                        candidate.is_none(),
                        "ambiguous session label, use the session ID"
                    );
                    candidate = Some(row.get::<_, String>(0)?);
                }
            }
            if let Some(id) = candidate {
                let history: String = self.db.query_row(
                    "SELECT history FROM sessions WHERE workspace=? AND id=?",
                    params![workspace(cwd)?, id],
                    |r| r.get(0),
                )?;
                return Ok((id, serde_json::from_str(&history)?));
            }
        }
        let (id, data) = matches
            .first()
            .context("session not found in this workspace")?;
        ensure!(
            id == prefix || matches.len() == 1,
            "ambiguous session prefix"
        );
        Ok((id.clone(), serde_json::from_str(data)?))
    }
    pub fn list(&self, cwd: &Path) -> Result<Vec<String>> {
        let mut stmt = self.db.prepare(
            "SELECT id FROM sessions WHERE workspace=? ORDER BY updated DESC,rowid DESC LIMIT 100",
        )?;
        Ok(stmt
            .query_map([workspace(cwd)?], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?)
    }
    pub fn sessions(&self, cwd: &Path) -> Result<Vec<Value>> {
        self.summaries(cwd, false, 100)
    }
    pub fn runs(&self, cwd: &Path, limit: usize) -> Result<Vec<Value>> {
        ensure!(
            (1..=100).contains(&limit),
            "use /runs with a limit from 1 to 100"
        );
        self.summaries(cwd, true, limit)
    }
    fn summaries(&self, cwd: &Path, runs_only: bool, limit: usize) -> Result<Vec<Value>> {
        let mut stmt=self.db.prepare(
            "SELECT s.id,s.parent,s.model,s.updated,l.label,json_extract(s.outcome,'$.outcome'),
             json_array_length(s.history), s.original IS NOT NULL,
             CASE WHEN s.original IS NULL THEN substr(coalesce(json_extract(s.outcome,'$.run.task'),json_extract(s.history,'$[0].text')),1,128) END,
             json_extract(s.outcome,'$.verification'),json_extract(s.outcome,'$.run.started_ms'),
             json_extract(s.outcome,'$.run.ended_ms'),json_extract(s.outcome,'$.reason') IS 'unfinished run'
             FROM sessions s LEFT JOIN labels l ON l.id=s.id WHERE workspace=? AND (NOT ? OR (s.original IS NULL AND s.outcome IS NOT NULL)) ORDER BY updated DESC,s.rowid DESC LIMIT ?"
        )?;
        let rows=stmt.query_map(params![workspace(cwd)?,runs_only,limit],|r|{
            let title=r.get::<_,Option<String>>(8)?.map(|s|s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(64).collect::<String>());
            Ok(json!({"id":r.get::<_,String>(0)?,"parent":r.get::<_,Option<String>>(1)?,"model":r.get::<_,Option<String>>(2)?,"updated":r.get::<_,i64>(3)?,"label":r.get::<_,Option<String>>(4)?,"outcome":r.get::<_,Option<String>>(5)?, "messages":r.get::<_,i64>(6)?,"imported":r.get::<_,bool>(7)?,"title":title,"verification":r.get::<_,Option<String>>(9)?,"started_ms":r.get::<_,Option<i64>>(10)?,"ended_ms":r.get::<_,Option<i64>>(11)?,"unfinished":r.get::<_,bool>(12)?}))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
    /// Delete one explicitly named native record. Keep independent descendants
    /// and never discard an outstanding undo journal or an imported original.
    pub fn delete_session(&self, cwd: &Path, id: &str) -> Result<()> {
        let project = workspace(cwd)?;
        let tx = self.db.unchecked_transaction()?;
        let count = tx.execute(
            "DELETE FROM sessions WHERE id=?1 AND workspace=?2 AND original IS NULL
             AND json_extract(outcome,'$.reason') IS NOT 'unfinished run'
             AND NOT EXISTS (SELECT 1 FROM changes WHERE id=?1 AND body!='{}')",
            params![id, project],
        )?;
        ensure!(
            count == 1,
            "use an exact native session ID in this workspace with no unfinished run or outstanding undo data"
        );
        tx.execute("DELETE FROM labels WHERE id=?", [id])?;
        tx.execute(
            "DELETE FROM changes WHERE id=? AND workspace=?",
            params![id, project],
        )?;
        tx.execute(
            "UPDATE sessions SET parent=NULL WHERE parent=? AND workspace=?",
            params![id, project],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// Aggregate completed runs in this branch, including pre-compaction
    /// ancestors. A snapshot carries history, but never incurs a second bill.
    pub fn run_stats(&self, cwd: &Path, id: &str) -> Result<Vec<fixo_core::RunStats>> {
        let mut statement=self.db.prepare(
            "WITH RECURSIVE chain(id,parent) AS (
                SELECT id,parent FROM sessions WHERE workspace=?1 AND id=?2
                UNION
                SELECT s.id,s.parent FROM sessions s JOIN chain c ON c.parent=s.id WHERE s.workspace=?1
            )
            SELECT json_extract(s.outcome,'$.stats'),json_extract(s.outcome,'$.usage'),s.model
            FROM sessions s JOIN chain c ON c.id=s.id WHERE s.workspace=?1 AND s.outcome IS NOT NULL
            AND s.original IS NULL AND json_extract(s.outcome,'$.reason') IS NOT 'unfinished run'
            ORDER BY s.rowid DESC")?;
        let mut rows = statement.query(params![workspace(cwd)?, id])?;
        let mut runs = Vec::new();
        while let Some(row) = rows.next()? {
            if let Some(json) = row.get::<_, Option<String>>(0)? {
                runs.push(serde_json::from_str(&json)?);
            } else if let Some(json) = row.get::<_, Option<String>>(1)? {
                let mut stats = fixo_core::RunStats::default();
                let model = row.get::<_, Option<String>>(2)?.unwrap_or_default();
                stats
                    .routes
                    .insert(format!("unknown/{model}"), serde_json::from_str(&json)?);
                runs.push(stats);
            }
        }
        Ok(runs)
    }

    pub fn report(&self, cwd: &Path, prefix: &str) -> Result<RunResult> {
        let (id, _) = self.session(cwd, prefix)?;
        let text: Option<String> = self.db.query_row(
            "SELECT outcome FROM sessions WHERE id=? AND workspace=?",
            params![id, workspace(cwd)?],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(
            &text.context("this snapshot has no run report")?,
        )?)
    }
    pub fn label(&self, cwd: &Path, prefix: &str, label: &str) -> Result<()> {
        ensure!(
            valid_label(label),
            "use 1 to 64 letters, numbers, spaces, dots, dashes or underscores"
        );
        let (id, _) = self.session(cwd, prefix)?;
        self.db.execute(
            "INSERT OR REPLACE INTO labels VALUES(?,?)",
            params![id, label.trim()],
        )?;
        Ok(())
    }
    pub fn snapshot(
        &self,
        cwd: &Path,
        prefix: &str,
        turns: Option<usize>,
        label: &str,
    ) -> Result<String> {
        let (parent, mut history) = self.session(cwd, prefix)?;
        if let Some(n) = turns {
            ensure!(n > 0, "specify a positive turn number");
            let end = history
                .iter()
                .enumerate()
                .filter(|(_, m)| matches!(m, Message::User { .. }))
                .nth(n)
                .context("no later turns to drop")?
                .0;
            history.truncate(end);
        }
        self.fork(cwd, &parent, &history, label)
    }
    pub fn fork(
        &self,
        cwd: &Path,
        parent: &str,
        history: &[Message],
        label: &str,
    ) -> Result<String> {
        ensure!(
            label.is_empty() || valid_label(label),
            "invalid snapshot label"
        );
        let tx = self.db.unchecked_transaction()?;
        let id = new_id();
        let count=tx.execute("INSERT INTO sessions(id,workspace,parent,model,history) SELECT ?,workspace,id,model,? FROM sessions WHERE id=? AND workspace=?",params![id,serde_json::to_string(history)?,parent,workspace(cwd)?])?;
        ensure!(count == 1, "unknown parent");
        if !label.trim().is_empty() {
            tx.execute("INSERT INTO labels VALUES(?,?)", params![id, label.trim()])?;
        }
        tx.commit()?;
        Ok(id)
    }
    pub fn save_plan(
        &self,
        cwd: &Path,
        content: &str,
        files: &std::collections::BTreeMap<PathBuf, String>,
    ) -> Result<i64> {
        ensure!(
            !files.is_empty() && !content.trim().is_empty(),
            "source inspection required"
        );
        let tx = self.db.unchecked_transaction()?;
        let n=tx.query_row("INSERT INTO plans VALUES(?,1,?,?) ON CONFLICT(workspace) DO UPDATE SET revision=revision+1,content=excluded.content,files=excluded.files RETURNING revision",params![workspace(cwd)?,content,serde_json::to_string(files)?],|r|r.get(0))?;
        self.plan_todos(cwd, content, n, false)?;
        tx.commit()?;
        Ok(n)
    }
    pub fn plan_inputs(
        &self,
        cwd: &Path,
        revision: i64,
    ) -> Result<std::collections::BTreeMap<PathBuf, String>> {
        let s: String = self.db.query_row(
            "SELECT files FROM plans WHERE workspace=? AND revision=?",
            params![workspace(cwd)?, revision],
            |r| r.get(0),
        )?;
        serde_json::from_str(&s)
            .context("plan has no inspection hashes, regenerate it before execution")
    }
    pub fn plan(&self, cwd: &Path) -> Result<(i64, String)> {
        Ok(self.db.query_row(
            "SELECT revision,content FROM plans WHERE workspace=?",
            [workspace(cwd)?],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }
    pub fn import_once(&mut self, home: &Path) -> Result<()> {
        let state: i64 =
            self.db
                .query_row("SELECT count(*) FROM migrations WHERE name='v1'", [], |r| {
                    r.get(0)
                })?;
        if state == 0 {
            self.import(home)?;
        }
        Ok(())
    }
    pub fn imported(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT count(*) FROM sessions WHERE original IS NOT NULL",
            [],
            |r| r.get(0),
        )?)
    }
    pub fn rollback(&self) -> Result<usize> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM labels WHERE id IN (SELECT id FROM sessions WHERE original IS NOT NULL)",
            [],
        )?;
        let count = tx.execute("DELETE FROM sessions WHERE original IS NOT NULL", [])?
            + tx.execute("DELETE FROM legacy_data", [])?;
        tx.execute(
            "INSERT OR REPLACE INTO migrations VALUES('v1','rolled_back')",
            [],
        )?;
        tx.commit()?;
        Ok(count)
    }
    pub fn import(&mut self, home: &Path) -> Result<Value> {
        let candidates = discover(home)?;
        let data = memory::collect_data(home)?;
        let tx = self.db.transaction()?;
        for ((project, kind), body) in &data {
            let serialized = body.to_string();
            let changed = tx.execute(
                "INSERT OR IGNORE INTO legacy_data VALUES(?,?,?)",
                params![project, kind, serialized],
            )?;
            if changed == 0 {
                let previous: String = tx.query_row(
                    "SELECT body FROM legacy_data WHERE workspace=? AND kind=?",
                    params![project, kind],
                    |r| r.get(0),
                )?;
                ensure!(
                    previous == serialized,
                    "v1 workspace records changed, rollback imported data before reimporting"
                );
            }
        }
        let mut added = 0;
        for row in &candidates {
            let inserted=tx.execute("INSERT INTO sessions(id,workspace,model,history,original) VALUES(?,?,?,?,?) ON CONFLICT(id) DO NOTHING",params![row.id,row.workspace,row.original["model"].as_str(),serde_json::to_string(&row.messages)?,row.original.to_string()])?;
            if inserted == 0 {
                let prior: Option<String> =
                    tx.query_row("SELECT original FROM sessions WHERE id=?", [&row.id], |r| {
                        r.get(0)
                    })?;
                ensure!(
                    prior.as_deref() == Some(row.original.to_string().as_str()),
                    "conflicting session id, import rolled back"
                );
            }
            if inserted == 1
                && let Some(label) = row.original["label"]
                    .as_str()
                    .or_else(|| row.original["snapshot"]["label"].as_str())
                    .filter(|s| valid_label(s))
            {
                tx.execute(
                    "INSERT INTO labels VALUES(?,?)",
                    params![row.id, label.trim()],
                )?;
            }
            added += inserted;
        }
        tx.execute(
            "INSERT OR REPLACE INTO migrations VALUES('v1','imported')",
            [],
        )?;
        tx.commit()?;
        Ok(
            json!({"workspace_records":data.len(),"imported":added,"discovered":candidates.len(),"source_modified":false}),
        )
    }
}
struct Legacy {
    id: String,
    workspace: String,
    original: Value,
    messages: Vec<Message>,
}
fn discover(home: &Path) -> Result<Vec<Legacy>> {
    let base = home.join("sessions");
    let mut out = std::collections::BTreeMap::<String, Legacy>::new();
    if !base.try_exists()? {
        return Ok(Vec::new());
    }
    ensure!(!base.is_symlink(), "unexpected session directory link");
    let mut files = vec![];
    for entry in fs::read_dir(&base)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            for nested in fs::read_dir(entry.path())? {
                files.push(nested?.path());
            }
        } else {
            files.push(entry.path());
        }
    }
    files.sort();
    for path in files {
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        ensure!(
            path.symlink_metadata()?.is_file() && path.metadata()?.len() <= 32 * 1024 * 1024,
            "invalid session artifact"
        );
        let original: Value = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("invalid session {}", path.display()))?;
        let snapshot = original["kind"] == "fixo-cli-session";
        ensure!(
            original.get("kind").is_none() || snapshot,
            "wrong legacy snapshot kind"
        );
        ensure!(
            !snapshot || original.get("version").is_none_or(|v| v == 1),
            "unsupported snapshot version"
        );
        let id = original[if snapshot { "id" } else { "sessionId" }]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("missing session id")?
            .to_owned();
        let cwd = original["cwd"].as_str().unwrap_or("");
        let root = if Path::new(cwd).is_absolute() {
            Path::new(cwd)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(cwd))
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        };
        let mut messages = vec![];
        for m in original[if snapshot { "conversation" } else { "history" }]
            .as_array()
            .context("invalid legacy history")?
        {
            let text = match &m["content"] {
                Value::String(t) => t.clone(),
                Value::Array(blocks) => blocks
                    .iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            if text.is_empty() {
                continue;
            }
            match m["role"].as_str() {
                Some("user") => messages.push(Message::User { text }),
                Some("assistant") => messages.push(Message::Assistant {
                    reply: Reply {
                        text,
                        ..Reply::default()
                    },
                }),
                _ => {} // Archive tool/system content but never replay old instructions or actions.
            }
        }
        let mut row = Legacy {
            id: id.clone(),
            workspace: root,
            original,
            messages,
        };
        if let Some(existing) = out.remove(&id) {
            let (mut session, snap) = if snapshot {
                (existing, row)
            } else {
                (row, existing)
            };
            ensure!(
                session.original.get("sessionId").is_some()
                    && snap.original["kind"] == "fixo-cli-session"
                    && session.original.get("snapshot").is_none(),
                "duplicate legacy records"
            );
            ensure!(
                session.workspace == snap.workspace || session.workspace.is_empty(),
                "session and snapshot belong to different workspaces"
            );
            if session.workspace.is_empty() {
                session.workspace = snap.workspace;
            }
            session.original["snapshot"] = snap.original;
            row = session;
        }
        out.insert(id, row);
    }
    Ok(out.into_values().collect())
}
pub fn preview(home: &Path) -> Result<Value> {
    let candidates = discover(home)?;
    Ok(
        json!({"discovered":candidates.len(),"unscoped":candidates.iter().filter(|s|s.workspace.is_empty()).count(),"source_modified":false,"workspace_records":memory::collect_data(home)?.len(),"scope":"sessions, snapshots, memory and todos"}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_session_keeps_both_records_and_rollback_is_sticky() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let sessions = root.join("sessions");
        fs::create_dir_all(sessions.join("hash"))?;
        fs::write(
            sessions.join("session_abc.json"),
            json!({"sessionId":"abc","cwd":root,"history":[{"role":"user","content":"prompt"}]})
                .to_string(),
        )?;
        fs::write(sessions.join("hash/abc.json"),json!({"kind":"fixo-cli-session","id":"abc","cwd":root,"conversation":[],"label":"paired"}).to_string())?;
        let mut store = Store::open(root)?;
        store.import_once(root)?;
        assert_eq!(store.imported()?, 1);
        let archived: String =
            store
                .db
                .query_row("SELECT original FROM sessions WHERE id='abc'", [], |r| {
                    r.get(0)
                })?;
        assert_eq!(
            serde_json::from_str::<Value>(&archived)?["snapshot"]["label"],
            "paired"
        );
        assert_eq!(store.session(root, "abc")?.1.len(), 1);
        assert_eq!(store.session(root, "PAIRED")?.0, "abc");
        assert!(store.delete_session(root, "abc").is_err());
        store.rollback()?;
        store.import_once(root)?;
        assert_eq!(store.imported()?, 0);
        Ok(())
    }
    #[test]
    fn reversible_import_is_scoped_and_idempotent() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path();
        let old = home.join("sessions");
        fs::create_dir_all(old.join("hash"))?;
        let src = json!({"sessionId":"abc","cwd":home,"history":[{"role":"user","content":"hi"}]});
        fs::write(old.join("session_abc.json"), src.to_string())?;
        fs::write(
            old.join("hash/snap.json"),
            json!({"id":"snap","kind":"fixo-cli-session","cwd":home,"conversation":[]}).to_string(),
        )?;
        assert_eq!(preview(home)?["discovered"], 2);
        assert!(!home.join("v2").exists());
        let mut store = Store::open(home)?;
        assert_eq!(store.import(home)?["imported"], 2);
        assert_eq!(store.import(home)?["imported"], 0);
        assert_eq!(store.session(home, "ab")?.1.len(), 1);
        assert!(store.session(&old, "abc").is_err());
        fs::write(old.join("broken.json"), "{")?;
        assert!(store.import(home).is_err());
        assert_eq!(store.imported()?, 2);
        assert_eq!(store.rollback()?, 2);
        assert_eq!(
            fs::read_to_string(old.join("session_abc.json"))?,
            src.to_string()
        );
        Ok(())
    }
}
#[cfg(test)]
#[test]
fn interrupted_session_keeps_last_complete_group() -> Result<()> {
    let t = tempfile::tempdir()?;
    let root = t.path();
    let id = new_id();
    let mut messages = vec![Message::User {
        text: "start".into(),
    }];
    {
        let db = Store::open(root)?;
        db.begin_run(root, &id, None, "model", &messages)?;
        messages.push(Message::Assistant {
            reply: Reply {
                text: "working".into(),
                ..Default::default()
            },
        });
        db.checkpoint(root, &id, &messages)?;
        db.save_changes(
            root,
            &id,
            &json!({"src":{"before":"before","after_hash":"after"}}),
        )?;
    }
    let db = Store::open(root)?;
    assert_eq!(db.session(root, &id)?.1.len(), 2);
    assert_eq!(db.report(root, &id)?.exit_code(), 1);
    assert_eq!(db.changes(root, &id)?["src"]["before"], "before");
    assert!(db.checkpoint(&root.join("v2"), &id, &messages).is_err());
    let result = RunResult::new(fixo_core::TaskOutcome::Cancelled, "cancelled");
    db.finish(root, &id, &messages, &result)?;
    assert!(db.checkpoint(root, &id, &messages).is_err());
    assert!(db.finish(root, &id, &messages, &result).is_err());
    assert_eq!(db.report(root, &id)?.exit_code(), 130);
    Ok(())
}

#[cfg(test)]
#[test]
fn labels_and_snapshot_removal_are_confined_to_the_exact_workspace() -> Result<()> {
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let dir = root.path();
    let store = Store::open(dir)?;
    let messages = vec![Message::User {
        text: "First topic".into(),
    }];
    store.begin_run(dir, "parent", None, "model", &messages)?;
    let a = store.snapshot(dir, "parent", None, "One")?;
    let b = store.snapshot(dir, &a, None, "Two")?;
    assert_eq!(store.sessions(dir)?[0]["id"], b);
    assert_eq!(store.sessions(dir)?[0]["messages"], 1);
    assert_eq!(store.sessions(dir)?[0]["title"], "First topic");
    assert!(store.session(other.path(), "one").is_err());
    for name in [
        "",
        "x/y",
        "x\\y",
        "x; command",
        "x$y",
        "name\nhint",
        "x\u{1b}",
        "x@y",
        &"z".repeat(65),
    ] {
        assert!(store.label(dir, &a, name).is_err());
    }
    store.label(dir, &a, "  Résumé 事务-1.2_a  ")?;
    assert_eq!(store.session(dir, "résumé 事务-1.2_a")?.0, a);
    store.label(dir, &b, "résumé 事务-1.2_a")?;
    assert!(store.session(dir, "RÉSUMÉ 事务-1.2_a").is_err());
    assert!(store.delete_session(other.path(), &a).is_err());
    assert!(store.delete_session(dir, &a[..8]).is_err());
    assert!(store.delete_session(dir, "parent").is_err());
    store.save_changes(dir, &a, &json!({"file":"undo data"}))?;
    assert!(store.delete_session(dir, &a).is_err());
    store.save_changes(dir, &a, &json!({}))?;
    store.delete_session(dir, &a)?;
    assert!(store.session(dir, &a).is_err());
    assert_eq!(store.session(dir, "résumé 事务-1.2_a")?.0, b);
    assert!(store.sessions(dir)?[0]["parent"].is_null());
    assert_eq!(store.session(dir, &b)?.1.len(), 1);
    Ok(())
}

#[cfg(test)]
#[test]
fn invalid_snapshot_version_or_kind_cannot_enter_native_history() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    fs::create_dir(root.join("sessions"))?;
    let file = root.join("sessions/saved.json");
    let mut store = Store::open(root)?;
    for (kind, version) in [
        ("different", 1),
        ("fixo-cli-session", 2),
        ("fixo-cli-session", 1),
    ] {
        fs::write(&file,json!({"kind":kind,"version":version,"id":"example","cwd":root,"conversation":[{"role":"user","content":"test"}],"label":"Label"}).to_string())?;
        let ok = kind == "fixo-cli-session" && version == 1;
        assert_eq!(store.import(root).is_ok(), ok);
        assert_eq!(store.session(root, "Label").is_ok(), ok);
    }
    Ok(())
}
