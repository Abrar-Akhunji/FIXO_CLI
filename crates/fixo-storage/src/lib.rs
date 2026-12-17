//! Imported records are immutable. Resuming creates a new session linked to its parent.
pub mod credentials;
mod memory;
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
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(version <= 1, "state schema newer than this binary");
        db.execute_batch("BEGIN IMMEDIATE;
 CREATE TABLE IF NOT EXISTS migrations(name TEXT PRIMARY KEY, state TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS legacy_data(workspace TEXT,kind TEXT,body TEXT NOT NULL,PRIMARY KEY(workspace,kind));
 CREATE TABLE IF NOT EXISTS notes(workspace TEXT,body TEXT NOT NULL,PRIMARY KEY(workspace,body));
 CREATE TABLE IF NOT EXISTS sessions(id TEXT PRIMARY KEY, workspace TEXT NOT NULL, parent TEXT, model TEXT, history TEXT NOT NULL, original TEXT, outcome TEXT, updated INTEGER DEFAULT (unixepoch()));
 CREATE INDEX IF NOT EXISTS session_workspace ON sessions(workspace,updated);
 CREATE TABLE IF NOT EXISTS plans(workspace TEXT PRIMARY KEY, revision INTEGER NOT NULL, content TEXT NOT NULL, files TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS changes(id TEXT PRIMARY KEY,workspace TEXT NOT NULL,body TEXT NOT NULL);
 PRAGMA user_version=1; COMMIT;")?;
        Ok(Self { db })
    }
    pub fn save(
        &self,
        cwd: &Path,
        id: &str,
        parent: Option<&str>,
        model: &str,
        history: &[Message],
        result: &RunResult,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO sessions(id,workspace,parent,model,history,outcome) VALUES(?,?,?,?,?,?)",
            params![
                id,
                workspace(cwd)?,
                parent,
                model,
                serde_json::to_string(history)?,
                serde_json::to_string(result)?
            ],
        )?;
        Ok(())
    }
    pub fn save_changes(&self, cwd: &Path, id: &str, changes: &Value) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO changes VALUES(?,?,?)",
            params![id, workspace(cwd)?, changes.to_string()],
        )?;
        Ok(())
    }
    pub fn changes(&self, cwd: &Path, id: &str) -> Result<Value> {
        let data: String = self.db.query_row(
            "SELECT body FROM changes WHERE id=? AND workspace=?",
            params![id, workspace(cwd)?],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(&data)?)
    }
    pub fn session(&self, cwd: &Path, prefix: &str) -> Result<(String, Vec<Message>)> {
        ensure!(!prefix.is_empty(), "empty session id");
        let mut stmt=self.db.prepare("SELECT id,history FROM sessions WHERE workspace=? AND instr(id,?)=1 ORDER BY id=? DESC LIMIT 2")?;
        let matches = stmt
            .query_map(params![workspace(cwd)?, prefix, prefix], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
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
    pub fn save_plan(&self, cwd: &Path, content: &str, files: &[PathBuf]) -> Result<i64> {
        ensure!(
            !files.is_empty() && !content.trim().is_empty(),
            "source inspection required"
        );
        let n=self.db.query_row("INSERT INTO plans VALUES(?,1,?,?) ON CONFLICT(workspace) DO UPDATE SET revision=revision+1,content=excluded.content,files=excluded.files RETURNING revision",params![workspace(cwd)?,content,serde_json::to_string(files)?],|r|r.get(0))?;
        Ok(n)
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
                        calls: vec![],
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
