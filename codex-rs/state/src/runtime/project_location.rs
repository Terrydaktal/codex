//! Rebase structured runtime paths before any reader sees a relocated store.
//! The rollout bytes (including paginated byte offsets) never change.

use std::path::Path;

use anyhow::Context;
use sqlx::SqlitePool;

/// The workspace root, not the configuration directory, for either on-disk layout.
pub fn portable_project_root(home: &Path) -> Option<&Path> {
    if home.ends_with(".codex/state") {
        home.parent()?.parent()
    } else if home.ends_with(".codex-state") {
        home.parent()
    } else {
        None
    }
}

macro_rules! rebase {
    ($table:literal, $column:literal) => {
        concat!(
            "UPDATE ",
            $table,
            " SET ",
            $column,
            " = ?2 || substr(",
            $column,
            ", length(?1) + 1) ",
            "WHERE ",
            $column,
            " = ?1 OR substr(",
            $column,
            ", 1, length(?1) + 1) = ?1 || '/'"
        )
    };
}

pub(super) async fn update(
    home: &Path,
    state: &SqlitePool,
    goals: &SqlitePool,
) -> anyhow::Result<()> {
    let root = portable_project_root(home)
        .and_then(Path::to_str)
        .context("project session location must have a UTF-8 parent path")?;
    let current = home
        .to_str()
        .context("project session path must be UTF-8")?;
    // Avoid taking a writer lock on the ordinary startup path.
    let location_table_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = '_codex_project_location')",
    )
    .fetch_one(state)
    .await?;
    if location_table_exists
        && sqlx::query_scalar::<_, String>("SELECT home FROM _codex_project_location WHERE id = 1")
            .fetch_optional(state)
            .await?
            .as_deref()
            == Some(current)
    {
        return Ok(());
    }

    let mut tx = state.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _codex_project_location (id INTEGER PRIMARY KEY CHECK(id = 1), home TEXT NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;
    let previous: Option<String> =
        sqlx::query_scalar("SELECT home FROM _codex_project_location WHERE id = 1")
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(previous) = previous.filter(|previous| previous != current) {
        let old_root = portable_project_root(Path::new(&previous))
            .and_then(Path::to_str)
            .context("previous project session location has no parent path")?;
        for (statement, old, new) in [
            (
                rebase!("threads", "rollout_path"),
                previous.as_str(),
                current,
            ),
            (rebase!("threads", "cwd"), old_root, root),
            (rebase!("project_roots", "path"), old_root, root),
            (
                rebase!("rollout_migration_skipped_rollouts", "rollout_path"),
                previous.as_str(),
                current,
            ),
        ] {
            sqlx::query(statement)
                .bind(old)
                .bind(new)
                .execute(&mut *tx)
                .await?;
        }
        if old_root != root {
            sqlx::query(
                "CREATE TABLE IF NOT EXISTS _codex_project_previous_roots (root TEXT PRIMARY KEY)",
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query("INSERT OR IGNORE INTO _codex_project_previous_roots VALUES (?)")
                .bind(old_root)
                .execute(&mut *tx)
                .await?;
        }
        // Goal attachment references have a dedicated, exact syntax, unlike regular chat text.
        // This operation is idempotent if a crash occurs before the state transaction commits.
        let old = format!("Read the Codex goal objective file at {previous}/attachments/");
        let new = format!("Read the Codex goal objective file at {current}/attachments/");
        sqlx::query(
            "UPDATE thread_goals SET objective = ?2 || substr(objective, length(?1) + 1)
             WHERE substr(objective, 1, length(?1)) = ?1
               AND substr(objective, -length('/goal-objective.md before continuing.')) =
                   '/goal-objective.md before continuing.'",
        )
        .bind(old)
        .bind(new)
        .execute(goals)
        .await?;
    }
    sqlx::query(
        "INSERT INTO _codex_project_location (id, home) VALUES (1, ?)
         ON CONFLICT(id) DO UPDATE SET home = excluded.home",
    )
    .bind(current)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

impl super::StateRuntime {
    /// Historical roots needed to resolve workspace folders without editing rollout contents.
    pub async fn previous_project_roots(&self) -> anyhow::Result<Vec<std::path::PathBuf>> {
        if !self.sqlite.portable_project_sessions {
            return Ok(Vec::new());
        }
        let table_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = '_codex_project_previous_roots')",
        )
        .fetch_one(self.pool.as_ref())
        .await?;
        if !table_exists {
            return Ok(Vec::new());
        }
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT root FROM _codex_project_previous_roots ORDER BY length(root) DESC, root",
        )
        .fetch_all(self.pool.as_ref())
        .await?
        .into_iter()
        .map(std::path::PathBuf::from)
        .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rebases_project_metadata_only_and_can_move_twice() -> anyhow::Result<()> {
        let state = SqlitePool::connect("sqlite::memory:").await?;
        let goals = SqlitePool::connect("sqlite::memory:").await?;
        sqlx::raw_sql(
            "CREATE TABLE threads (rollout_path TEXT, cwd TEXT, title TEXT);
             CREATE TABLE project_roots (path TEXT);
             CREATE TABLE rollout_migration_skipped_rollouts (rollout_path TEXT);
             INSERT INTO threads VALUES
                ('/old/a/.codex-state/sessions/thread.jsonl', '/old/a/src', '/old/a/source'),
                ('/old/a/.codex-state/sessions/other.jsonl', '/old/also', 'external');",
        )
        .execute(&state)
        .await?;
        sqlx::raw_sql(
            "CREATE TABLE thread_goals (objective TEXT);
             INSERT INTO thread_goals VALUES (
                'Read the Codex goal objective file at /old/a/.codex-state/attachments/test/goal-objective.md before continuing.'
             );",
        )
            .execute(&goals)
            .await?;
        update(Path::new("/old/a/.codex-state"), &state, &goals).await?;
        update(Path::new("/old/a/.codex/state"), &state, &goals).await?;
        let cwd: String =
            sqlx::query_scalar("SELECT cwd FROM threads WHERE title = '/old/a/source'")
                .fetch_one(&state)
                .await?;
        assert_eq!(cwd, "/old/a/src");
        update(Path::new("/new/b/.codex/state"), &state, &goals).await?;
        update(Path::new("/new/b/.codex/state"), &state, &goals).await?;
        update(Path::new("/other/c/.codex/state"), &state, &goals).await?;
        let paths: Vec<(String, String, String)> =
            sqlx::query_as("SELECT rollout_path, cwd, title FROM threads ORDER BY title")
                .fetch_all(&state)
                .await?;
        assert_eq!(
            paths,
            [
                (
                    "/other/c/.codex/state/sessions/thread.jsonl".into(),
                    "/other/c/src".into(),
                    "/old/a/source".into()
                ),
                (
                    "/other/c/.codex/state/sessions/other.jsonl".into(),
                    "/old/also".into(),
                    "external".into()
                ),
            ]
        );
        let goal: String = sqlx::query_scalar("SELECT objective FROM thread_goals")
            .fetch_one(&goals)
            .await?;
        assert_eq!(
            goal,
            "Read the Codex goal objective file at /other/c/.codex/state/attachments/test/goal-objective.md before continuing."
        );
        Ok(())
    }
}
