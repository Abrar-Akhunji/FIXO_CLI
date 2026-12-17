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
            let value = if key == "facts" {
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
        let mut stmt = self.db.prepare(
            "SELECT body FROM legacy_data WHERE workspace=? AND kind IN ('facts','file')",
        )?;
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
    pub fn todos(&self, cwd: &Path) -> Result<Value> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = self
            .db
            .query_row(
                "SELECT body FROM legacy_data WHERE workspace=? AND kind='todos'",
                [legacy_id(cwd)?],
                |r| r.get(0),
            )
            .optional()?;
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
        s.remember(&cwd, "native")?;
        s.rollback()?;
        assert_eq!(s.memory(&cwd)?, ["native"]);
        assert!(mem.join("memory.db").exists());
        Ok(())
    }
}
