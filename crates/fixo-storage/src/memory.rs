//! Import v1 workspace data by its legacy directory digest. Never follow links.
use super::*;
use rusqlite::OpenFlags;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn legacy_id(cwd: &Path) -> Result<String> {
    // v1 uses Node path.resolve rather than a canonical path with a Windows \\?\ prefix.
    let path = std::path::absolute(cwd)?;
    let name = path
        .to_str()
        .context("workspace is not UTF-8")?
        .trim_start_matches(r"\\?\");
    Ok(format!("{:x}", Sha256::digest(name.as_bytes()))[..32].into())
}
pub(super) type Archive = BTreeMap<(String, String), Value>;
pub(super) fn collect_data(home: &Path) -> Result<Archive> {
    let mut rows = Archive::new();
    let root = home.join("workspaces");
    if !root.try_exists()? {
        return Ok(rows);
    }
    ensure!(!root.is_symlink(), "linked workspace storage");
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type()?.is_dir()
            || id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        for (key, folder, name) in [
            ("facts", "memory", "memory.db"),
            ("markdown", "memory", "memory.md"),
            ("file", "memory", "memory.file.json"),
            ("todos", "todo", "todo_list.json"),
        ] {
            let dir = entry.path().join(folder);
            let path = dir.join(name);
            if !path.try_exists()? {
                continue;
            }
            ensure!(
                !dir.is_symlink()
                    && path.symlink_metadata()?.is_file()
                    && path.metadata()?.len() <= 128 * 1024 * 1024,
                "invalid legacy data file"
            );
            let value = if key == "markdown" {
                let original = fs::read_to_string(&path)?;
                let facts = original
                    .lines()
                    .map(str::trim)
                    .filter_map(|line| line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")))
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && *line != "FixO Project Memory")
                    .map(|content| json!({"content":content}))
                    .collect::<Vec<_>>();
                json!({"original":original,"facts":facts,"sessions":[]})
            } else if key == "facts" {
                let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN")?;
                let read = |query: &str, label: &str| -> Result<Vec<Value>> {
                    let mut stmt = conn.prepare(query)?;
                    let values=stmt.query_map([],|r|Ok(json!({"id":r.get::<_,i64>(0)?,(label):r.get::<_,String>(1)?,"embedding":r.get::<_,Option<String>>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(values)
                };
                json!({"facts":read("SELECT id,content,embedding FROM facts ORDER BY id","content")?,"sessions":read("SELECT id,summary,embedding FROM session_history ORDER BY id","summary")?})
            } else {
                serde_json::from_slice(&fs::read(path)?)?
            };
            if key == "todos" {
                ensure!(
                    value["version"] == 1 && value["items"].is_array(),
                    "unsupported todo format"
                );
            } else {
                ensure!(
                    value["facts"].is_array() && value["sessions"].is_array(),
                    "invalid workspace memory"
                )
            }
            rows.insert((id.clone(), key.to_string()), value);
        }
    }
    Ok(rows)
}
impl Store {
    pub fn memory(&self, cwd: &Path) -> Result<Vec<String>> {
        let id = legacy_id(cwd)?;
        let mut facts = std::collections::BTreeSet::new();
        let mut stmt=self.db.prepare("SELECT body FROM legacy_data WHERE workspace=? AND kind IN ('facts','file','markdown') AND workspace NOT IN (SELECT workspace FROM forgotten)")?;
        for row in stmt.query_map([&id], |r| r.get::<_, String>(0))? {
            let raw: Value = serde_json::from_str(&row?)?;
            for fact in raw["facts"].as_array().context("bad facts")? {
                if let Some(text) = fact["content"].as_str() {
                    facts.insert(text.to_owned());
                }
            }
        }
        let mut stmt = self
            .db
            .prepare("SELECT body FROM notes WHERE workspace=?")?;
        for row in stmt.query_map([&id], |r| r.get::<_, String>(0))? {
            facts.insert(row?);
        }
        Ok(facts.into_iter().collect())
    }
    /// Rank workspace facts using the v1 log(1 + N/df) weights and cosine
    /// similarity. Use deterministic ordering for ties, with no network calls.
    pub fn relevant_facts(&self, cwd: &Path, query: &str, limit: usize) -> Result<Vec<String>> {
        fn counts(text: &str) -> BTreeMap<String, usize> {
            let mut counts = BTreeMap::new();
            for word in text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
            {
                *counts.entry(word.to_lowercase()).or_default() += 1;
            }
            counts
        }
        let terms = counts(query);
        if terms.is_empty() || limit == 0 {
            return Ok(vec![]);
        }
        let facts = self.memory(cwd)?;
        ensure!(
            facts.len() <= 10_000 && facts.iter().map(String::len).sum::<usize>() <= 8_000_000,
            "too many workspace notes for local ranking"
        );
        let mut df = BTreeMap::<String, usize>::new();
        for fact in &facts {
            for word in counts(fact).into_keys() {
                *df.entry(word).or_default() += 1;
            }
        }
        let weight = |word: &str, frequency: usize| {
            let n = df.get(word).copied().unwrap_or(1);
            frequency as f64 * (facts.len() as f64 / n as f64).ln_1p()
        };
        let query = terms
            .into_iter()
            .map(|(word, n)| {
                let value = weight(&word, n);
                (word, value)
            })
            .collect::<BTreeMap<_, _>>();
        let length = query.values().map(|v| v * v).sum::<f64>().sqrt();
        let mut ranked = Vec::new();
        for fact in &facts {
            let (mut dot, mut square) = (0.0, 0.0);
            for (word, n) in counts(fact) {
                let w = weight(&word, n);
                square += w * w;
                if let Some(q) = query.get(&word) {
                    dot += w * q;
                }
            }
            if dot > 0.0 {
                ranked.push((dot / (length * square.sqrt()), fact));
            }
        }
        ranked.sort_by(|(a, _), (b, _)| b.total_cmp(a));
        Ok(ranked
            .into_iter()
            .take(limit)
            .map(|(_, fact)| fact.clone())
            .collect())
    }
    /// Link completed runs by ID so forgetting memory never rewrites a saved conversation.
    /// Exclude tool results and response bodies from this local overview and from recall.
    pub fn memory_history(&self, cwd: &Path) -> Result<Vec<String>> {
        let mut query=self.db.prepare("SELECT json_extract(s.outcome,'$.run.task'), json_extract(s.outcome,'$.outcome'),
        json_array_length(s.outcome,'$.modified'), json_array_length(s.outcome,'$.checks')
        FROM sessions s JOIN memory_runs m ON s.id=m.session WHERE s.workspace=? AND s.original IS NULL
        ORDER BY json_extract(s.outcome,'$.run.ended_ms') DESC,s.rowid DESC LIMIT 50")?;
        let mut items = query
            .query_map([workspace(cwd)?], |row| {
                let task = row
                    .get::<_, String>(0)?
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let outcome = row.get::<_, String>(1)?;
                let files = row.get::<_, i64>(2)?;
                let checks = row.get::<_, i64>(3)?;
                Ok(format!(
                    "[{outcome}] {task} · {files} files · {checks} checks"
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        items.extend(self.imported_summaries(cwd)?);
        Ok(items)
    }
    pub fn imported_summaries(&self, cwd: &Path) -> Result<Vec<String>> {
        let mut stmt=self.db.prepare("SELECT body FROM legacy_data WHERE workspace=? AND kind IN ('facts','file') AND workspace NOT IN (SELECT workspace FROM forgotten) ORDER BY kind")?;
        let mut items = Vec::new();
        for row in stmt.query_map([legacy_id(cwd)?], |r| r.get::<_, String>(0))? {
            let data: Value = serde_json::from_str(&row?)?;
            for session in data["sessions"]
                .as_array()
                .context("invalid session memory")?
            {
                if let Some(text) = session["summary"].as_str() {
                    items.push((session["id"].as_u64().unwrap_or_default(), text.to_owned()));
                }
            }
        }
        items.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
        Ok(items.into_iter().map(|(_, text)| text).collect())
    }
    pub fn remember(&self, cwd: &Path, note: &str) -> Result<()> {
        ensure!(
            !note.trim().is_empty() && note.len() <= 4096,
            "provide a note up to 4096 bytes"
        );
        self.db.execute(
            "INSERT OR IGNORE INTO notes VALUES(?,?)",
            params![legacy_id(cwd)?, note.trim()],
        )?;
        Ok(())
    }
    pub fn forget(&self, cwd: &Path) -> Result<()> {
        let id = legacy_id(cwd)?;
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM notes WHERE workspace=?", [&id])?;
        tx.execute(
            "DELETE FROM memory_runs WHERE session IN (SELECT id FROM sessions WHERE workspace=?)",
            [workspace(cwd)?],
        )?;
        tx.execute("INSERT OR IGNORE INTO forgotten VALUES(?)", [&id])?;
        tx.commit()?;
        Ok(())
    }
    pub fn start_plan(&self, cwd: &Path, revision: i64) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let (current, body) = self.plan(cwd)?;
        ensure!(
            current == revision,
            "plan revision changed before execution"
        );
        self.plan_todos(cwd, &body, revision, true)?;
        tx.commit()?;
        Ok(())
    }
    pub(super) fn plan_todos(
        &self,
        cwd: &Path,
        body: &str,
        revision: i64,
        activate: bool,
    ) -> Result<()> {
        let mut list = self.todos(cwd)?;
        let items = list["items"].as_array_mut().context("invalid todo list")?;
        items.retain(|v| !v["id"].as_str().is_some_and(|s| s.starts_with("plan:")));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        if activate {
            for item in items.iter_mut().filter(|t| t["status"] == "in_progress") {
                item["status"] = json!("pending");
                item["updatedAt"] = json!(now);
            }
        }
        for (i, title) in body
            .lines()
            .map(str::trim)
            .filter(|s| s.starts_with('#'))
            .map(|s| s.trim_start_matches('#').trim())
            .filter(|s| s.to_lowercase().starts_with("phase "))
            .enumerate()
        {
            ensure!(
                items.len() < 1000 && title.len() <= 4096,
                "plan exceeds todo capacity"
            );
            let status = if activate && i == 0 {
                "in_progress"
            } else {
                "pending"
            };
            items.push(json!({"id":format!("plan:{revision}:{}",i+1),"content":title,"createdAt":now,"updatedAt":now,"status":status}));
        }
        list["updatedAt"] = json!(now);
        self.db.execute(
            "INSERT OR REPLACE INTO todos VALUES(?,?)",
            params![legacy_id(cwd)?, list.to_string()],
        )?;
        Ok(())
    }
    pub fn update_todos(&self, cwd: &Path, args: &Value) -> Result<Value> {
        let id = legacy_id(cwd)?;
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let mut list = self.todos(cwd)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as u64;
        let items = list["items"].as_array_mut().context("invalid list")?;
        let arg = |key: &str| -> Result<&str> {
            args[key]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty() && v.len() <= 4096)
                .with_context(|| format!("invalid {key}"))
        };
        match arg("op")? {
            "add" => {
                ensure!(
                    items.len() < 1000 && args.get("id").is_none(),
                    "todo limit reached or unexpected id"
                );
                let mut item = json!({"id":new_id(),"content":arg("content")?,"createdAt":now,"updatedAt":now,"status":"pending"});
                if args.get("blockedBy").is_some() {
                    item["blockedBy"] = json!(arg("blockedBy")?);
                }
                items.push(item);
            }
            "set_status" | "remove" => {
                let id = arg("id")?;
                let i = items
                    .iter()
                    .position(|t| t["id"] == id)
                    .context("unknown item id")?;
                if args["op"] == "remove" {
                    items.remove(i);
                } else {
                    let status = arg("status")?;
                    ensure!(
                        matches!(status, "pending" | "in_progress" | "done" | "cancelled"),
                        "invalid status"
                    );
                    if status == "in_progress" {
                        for item in items.iter_mut().filter(|v| v["status"] == "in_progress") {
                            item["status"] = json!("pending");
                            item["updatedAt"] = json!(now);
                        }
                    }
                    items[i]["status"] = json!(status);
                    items[i]["updatedAt"] = json!(now);
                }
            }
            "clear_done" => {
                items.retain(|item| item["status"] != "done" && item["status"] != "cancelled")
            }
            _ => anyhow::bail!("invalid todo operation"),
        }
        list["updatedAt"] = json!(now);
        tx.execute(
            "INSERT OR REPLACE INTO todos VALUES(?,?)",
            params![id, list.to_string()],
        )?;
        tx.commit()?;
        Ok(list)
    }
    pub fn todos(&self, cwd: &Path) -> Result<Value> {
        use rusqlite::OptionalExtension;
        let value:Option<String>=self.db.query_row("SELECT body FROM todos WHERE workspace=?1 UNION ALL SELECT body FROM legacy_data WHERE workspace=?1 AND kind='todos' LIMIT 1",[legacy_id(cwd)?],|r|r.get(0)).optional()?;
        Ok(if let Some(s) = value {
            serde_json::from_str(&s)?
        } else {
            json!({"version":1,"items":[]})
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn todo_operations_are_atomic_persistent_and_scoped() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cwd = t.path();
        let store = Store::open(cwd)?;
        let add = |s: &str| {
            store.update_todos(cwd, &json!({"op":"add","content":s,"blockedBy":"review"}))
        };
        let first = add("  a  ")?["items"][0].clone();
        assert_eq!(first["content"], "a");
        let second = add("b")?["items"][1].clone();
        let status = |id: &Value, status: &str| {
            store.update_todos(cwd, &json!({"op":"set_status","status":status,"id":id}))
        };
        status(&first["id"], "in_progress")?;
        let list = status(&second["id"], "in_progress")?;
        assert_eq!(list["items"][0]["status"], "pending");
        assert!(status(&json!("missing"), "done").is_err());
        assert!(status(&first["id"], "bad").is_err());
        assert!(add(" ").is_err());
        assert_eq!(Store::open(cwd)?.todos(cwd)?, list);
        assert_eq!(store.todos(&cwd.join("v2"))?["items"], json!([]));
        status(&first["id"], "cancelled")?;
        let kept = store.update_todos(cwd, &json!({"op":"clear_done"}))?;
        assert_eq!(kept["items"][0]["id"], second["id"]);
        assert_eq!(
            store.update_todos(cwd, &json!({"op":"remove","id":second["id"]}))?["items"],
            json!([])
        );
        Ok(())
    }
    #[test]
    fn approved_revision_activates_the_first_phase_and_retains_manual_tasks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let db = Store::open(root)?;
        let list = db.update_todos(root, &json!({"op":"add","content":"manual"}))?;
        let id = &list["items"][0]["id"];
        db.update_todos(
            root,
            &json!({"op":"set_status","id":id,"status":"in_progress"}),
        )?;
        let sources = std::collections::BTreeMap::from([(PathBuf::from("x"), "digest".into())]);
        let rev = db.save_plan(
            root,
            "## Phase 1 — Read\n- [ ] inspect\n## Phase 2 — Write\n- [ ] edit",
            &sources,
        )?;
        let before = db.todos(root)?;
        assert_eq!(before["items"][0]["status"], "in_progress");
        assert_eq!(before["items"][1]["status"], "pending");
        assert!(db.start_plan(root, rev + 1).is_err());
        assert_eq!(db.todos(root)?, before);
        db.start_plan(root, rev)?;
        let after = db.todos(root)?;
        assert_eq!(after["items"][0]["id"], *id);
        assert_eq!(after["items"][0]["status"], "pending");
        assert_eq!(after["items"][1]["status"], "in_progress");
        assert_eq!(after["items"][2]["status"], "pending");
        Ok(())
    }
    #[test]
    fn markdown_facts_are_imported_once_ranked_locally_and_never_renamed() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let root = home.join("project");
        fs::create_dir(&root)?;
        let folder = home
            .join("workspaces")
            .join(legacy_id(&root)?)
            .join("memory");
        fs::create_dir_all(&folder)?;
        let source = "# Notes\n- FixO Project Memory\n* Use SQLite for persistent storage\n- Styles use CSS\nnot a note\n";
        fs::write(folder.join("memory.md"), source)?;
        fs::write(folder.join("memory.file.json"),json!({"facts":[{"content":"Styles use CSS"}],"sessions":[{"id":1,"summary":"first"},{"id":2,"summary":"second"}]}).to_string())?;
        let mut db = Store::open(home)?;
        db.import(home)?;
        db.import(home)?;
        db.remember(&root, "Node uses SQLite database storage")?;
        assert_eq!(db.memory(&root)?.len(), 3);
        assert_eq!(
            db.relevant_facts(&root, "node SQLITE database", 1)?,
            ["Node uses SQLite database storage"]
        );
        assert_eq!(db.relevant_facts(&root, "sqlite", 10)?.len(), 2);
        assert!(db.relevant_facts(&root, "unrelated", 10)?.is_empty());
        assert!(db.relevant_facts(home, "sqlite", 5)?.is_empty());
        assert_eq!(db.imported_summaries(&root)?, ["second", "first"]);
        db.forget(&root)?;
        assert!(db.imported_summaries(&root)?.is_empty());
        assert!(db.relevant_facts(&root, "sqlite", 5)?.is_empty());
        assert_eq!(fs::read_to_string(folder.join("memory.md"))?, source);
        Ok(())
    }
    #[test]
    fn import_both_backends_without_changing_sources() -> Result<()> {
        let t = tempfile::tempdir()?;
        let home = t.path();
        let cwd = home.join("repo");
        fs::create_dir(&cwd)?;
        let state = home.join("workspaces").join(legacy_id(&cwd)?);
        let mem = state.join("memory");
        fs::create_dir_all(&mem)?;
        let old = Connection::open(mem.join("memory.db"))?;
        old.execute_batch("CREATE TABLE facts(id INTEGER,content TEXT,embedding TEXT); CREATE TABLE session_history(id INTEGER,summary TEXT,embedding TEXT);INSERT INTO facts VALUES(1,'one',NULL)")?;
        drop(old);
        fs::write(
            mem.join("memory.file.json"),
            r#"{"facts":[{"content":"two"}],"sessions":[]}"#,
        )?;
        fs::create_dir(state.join("todo"))?;
        fs::write(
            state.join("todo/todo_list.json"),
            r#"{"version":1,"items":[{"content":"test"}]}"#,
        )?;
        let mut s = Store::open(home)?;
        s.import(home)?;
        s.import(home)?;
        assert_eq!(s.memory(&cwd)?, ["one", "two"]);
        assert!(s.memory(home)?.is_empty());
        assert_eq!(s.todos(&cwd)?["items"][0]["content"], "test");
        s.forget(&cwd)?;
        assert!(s.memory(&cwd)?.is_empty());
        s.remember(&cwd, "native")?;
        s.rollback()?;
        assert_eq!(s.memory(&cwd)?, ["native"]);
        assert!(mem.join("memory.db").exists());
        Ok(())
    }
}
