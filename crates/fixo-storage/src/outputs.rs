//! Bounded overflow for redacted parent tool results, scoped to the run's workspace.
use super::*;

impl Store {
    pub fn save_tool_output(&self, cwd: &Path, id: &str, ordinal: usize, text: &str) -> Result<()> {
        ensure!(
            ordinal > 0 && text.len() <= 1_000_000,
            "output exceeds retention limit"
        );
        let project = workspace(cwd)?;
        let tx = self.db.unchecked_transaction()?;
        let changed = tx.execute(
            "INSERT INTO tool_outputs(session,ordinal,body)
             SELECT id,?3,?4 FROM sessions WHERE id=?1 AND workspace=?2 AND original IS NULL
             AND json_extract(outcome,'$.reason')='unfinished run'",
            params![id, project, ordinal, text],
        )?;
        ensure!(changed == 1, "no active run in this workspace");
        tx.execute(
            "DELETE FROM tool_outputs WHERE rowid IN (
            SELECT o.rowid FROM tool_outputs o JOIN sessions s ON s.id=o.session
            WHERE s.workspace=? ORDER BY o.rowid DESC LIMIT -1 OFFSET 32)",
            [project],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn tool_output(&self, cwd: &Path, id: &str, ordinal: usize) -> Result<String> {
        self.db
            .query_row(
                "SELECT o.body FROM tool_outputs o JOIN sessions s ON o.session=s.id
          WHERE s.id=? AND s.workspace=? AND o.ordinal=? AND o.created>unixepoch()-604800",
                params![id, workspace(cwd)?, ordinal],
                |r| r.get(0),
            )
            .context("no retained output with this run ID and number in this workspace")
    }
}

#[test]
fn retained_output_is_scoped_bounded_expires_and_follows_session_deletion() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = tempfile::tempdir()?;
    let other = tempfile::tempdir()?;
    let db = Store::open(home.path())?;
    let id = new_id();
    db.begin_run(root.path(), &id, None, "test", &[])?;
    assert!(db.save_tool_output(other.path(), &id, 1, "other").is_err());
    assert!(
        db.save_tool_output(root.path(), &id, 1, &"a".repeat(1_000_001))
            .is_err()
    );
    for n in 1..=33 {
        db.save_tool_output(root.path(), &id, n, "kept")?;
    }
    assert!(db.tool_output(root.path(), &id, 1).is_err());
    assert_eq!(db.tool_output(root.path(), &id, 2)?, "kept");
    assert!(db.tool_output(other.path(), &id, 2).is_err());
    db.db.execute(
        "UPDATE tool_outputs SET created=unixepoch()-604801 WHERE ordinal=2",
        [],
    )?;
    assert!(db.tool_output(root.path(), &id, 2).is_err());
    drop(db);
    let db = Store::open(home.path())?;
    let count = || {
        db.db
            .query_row("SELECT COUNT(*) FROM tool_outputs", [], |r| {
                r.get::<_, usize>(0)
            })
    };
    assert_eq!(count()?, 31);
    db.finish(
        root.path(),
        &id,
        &[],
        &RunResult::new(fixo_core::TaskOutcome::Answered, "ok"),
    )?;
    assert!(
        db.save_tool_output(root.path(), &id, 34, "too late")
            .is_err()
    );
    db.delete_session(root.path(), &id)?;
    assert_eq!(count()?, 0);
    Ok(())
}
