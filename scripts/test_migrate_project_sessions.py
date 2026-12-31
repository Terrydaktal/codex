"""Isolated checks for the project-session cutover."""

import contextlib
import fcntl
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("migrate-project-sessions.py")
FIRST = "00000000-0000-4000-8000-000000000001"
SECOND = "00000000-0000-4000-8000-000000000002"
CHILD = "00000000-0000-4000-8000-000000000003"
NEW_STORE = ".codex/state"


class Migration(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name)
        self.source = self.root / "shared"
        self.a = self.root / "project a"
        self.b = self.root / "project b"
        self.src = self.a / "src"
        self.src.mkdir(parents=True)
        (self.a / ".git").mkdir()
        self.b.mkdir()
        (self.source / "sessions").mkdir(parents=True)
        self.locks = self.source / "thread-writer-locks"
        self.locks.mkdir()
        self.rows = {}
        for thread, project in ((FIRST, self.src), (SECOND, self.b), (CHILD, self.b)):
            path = self.source / f"sessions/rollout-2026-12-08T01-01-01-{thread}.jsonl"
            path.write_text(json.dumps({
                "type": "session_meta", "payload": {"id": thread, "cwd": str(project)},
            }) + "\n")
            self.rows[thread] = (path, project)
        with self.database(self.source / "state_5.sqlite") as db:
            db.executescript("""
                CREATE TABLE threads (
                    id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, history_mode TEXT,
                    archived INTEGER, attached_thread_parent_id TEXT
                );
                CREATE TABLE thread_spawn_edges (child_thread_id TEXT, parent_thread_id TEXT);
                CREATE TABLE backfill_state (id INTEGER PRIMARY KEY, status TEXT, updated_at INTEGER);
            """)
            db.executemany(
                "INSERT INTO threads VALUES (?, ?, ?, 'legacy', 0, NULL)",
                ((thread, str(path), str(cwd)) for thread, (path, cwd) in self.rows.items()),
            )
            db.execute("INSERT INTO thread_spawn_edges VALUES (?, ?)", (CHILD, FIRST))
        with self.database(self.source / "thread_history_1.sqlite") as db:
            db.execute("CREATE TABLE thread_turns (thread_id TEXT PRIMARY KEY, marker TEXT)")
            db.executemany("INSERT INTO thread_turns VALUES (?, 'test')", ((i,) for i in self.rows))

    @contextlib.contextmanager
    def database(self, path):
        with contextlib.closing(sqlite3.connect(path)) as conn, conn:
            yield conn

    def run_migration(self, *args, project=None):
        return subprocess.run(
            [sys.executable, SCRIPT, "--codex-home", self.source, "--project-base",
             self.root, "--project", project or self.a, *args],
            check=True, text=True, capture_output=True,
        )

    def test_container_does_not_capture_children_or_get_its_own_store(self):
        for name in ("Dev", "repos", "tasks"):
            container = self.root / name
            project = container / "nested"
            project.mkdir(parents=True)
            (container / ".git").mkdir()
            with self.database(self.source / "state_5.sqlite") as db:
                db.execute("UPDATE threads SET cwd = ? WHERE id = ?", (str(container), FIRST))
                db.execute("UPDATE threads SET cwd = ? WHERE id = ?", (str(project), SECOND))
            with self.assertRaises(subprocess.CalledProcessError) as rejected:
                self.run_migration("--apply", project=container)
            self.assertIn("missing or unscoped project directory", rejected.exception.stdout)
            self.assertFalse((container / NEW_STORE).exists())
            self.assertIn("1 ready", self.run_migration(project=project).stdout)

    def test_dry_run_has_no_effects_and_apply_keeps_only_owned_threads(self):
        home = self.a / NEW_STORE
        self.assertIn("1 ready", self.run_migration().stdout)
        self.assertFalse(home.exists())
        baseline = {p: p.read_bytes() for p, _ in self.rows.values()}
        self.assertIn("1 migrated", self.run_migration("--apply").stdout)
        self.assertEqual(home.stat().st_mode & 0o777, 0o700)
        self.assertTrue((home / "project-sessions-v1").is_file())
        self.assertFalse((self.b / NEW_STORE).exists())
        self.assertEqual({p: p.read_bytes() for p in baseline}, baseline)
        self.assertEqual(
            sorted(path.name for path in (home / "sessions").iterdir()),
            sorted(self.rows[i][0].name for i in [FIRST, CHILD]),
        )
        with self.database(home / "state_5.sqlite") as db:
            self.assertEqual(
                db.execute("SELECT id, rollout_path FROM threads ORDER BY id").fetchall(),
                [(i, str(home / "sessions" / self.rows[i][0].name)) for i in (FIRST, CHILD)],
            )
        with self.database(home / "thread_history_1.sqlite") as db:
            self.assertEqual(db.execute("SELECT thread_id FROM thread_turns ORDER BY 1").fetchall(),
                             [(FIRST,), (CHILD,)])
        self.assertIn("1 already local", self.run_migration("--apply").stdout)

    def test_open_writer_prevents_project_publication(self):
        with (self.locks / f"{CHILD}.lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            self.assertIn("1 open, deferred", self.run_migration("--apply").stdout)
        self.assertFalse((self.a / NEW_STORE).exists())

    def test_repo_does_not_put_private_state_in_git_status(self):
        (self.a / ".git").rmdir()
        git_env = {**os.environ, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}
        subprocess.run(["git", "-C", self.a, "init", "-q"], env=git_env, check=True)
        config = self.a / ".codex" / "config.toml"
        config.parent.mkdir()
        config.write_text("# versionable settings\n")
        self.run_migration("--apply")
        status = subprocess.check_output(
            ["git", "-C", self.a, "status", "--porcelain", "--untracked-files=all"], env=git_env,
        )
        self.assertEqual(status, b"?? .codex/config.toml\n")

    def test_explicit_mapping_recovers_missing_root_without_editing_rollouts(self):
        old = self.root / "old workspace"
        with self.database(self.source / "state_5.sqlite") as db:
            db.execute("UPDATE threads SET cwd = ? WHERE id = ?", (str(old / "src"), FIRST))
        self.run_migration("--apply", "--map", old, self.a)
        home = self.a / NEW_STORE
        with self.database(home / "state_5.sqlite") as db:
            self.assertEqual(db.execute("SELECT cwd FROM threads WHERE id = ?", (FIRST,)).fetchone(),
                             (str(self.src),))
            self.assertEqual(db.execute("SELECT root FROM _codex_project_previous_roots").fetchone(),
                             (str(old),))
        source = self.rows[FIRST][0]
        self.assertEqual((home / "sessions" / source.name).read_bytes(), source.read_bytes())

    def test_shared_history_from_another_project_is_not_published_incomplete(self):
        path, _ = self.rows[FIRST]
        entry = json.loads(path.read_bytes())
        entry["payload"]["history_base"] = {"thread_id": SECOND}
        path.write_text(json.dumps(entry) + "\n")
        run = subprocess.run(
            [sys.executable, SCRIPT, "--codex-home", self.source, "--project-base",
             self.root, "--project", self.a, "--apply"],
            check=False, text=True, capture_output=True,
        )
        self.assertEqual(run.returncode, 1)
        self.assertIn("1 unresolved history", run.stdout)
        self.assertFalse((self.a / NEW_STORE).exists())

    def make_legacy_store(self):
        old = self.a / ".codex-state"
        old.mkdir(mode=0o700)
        (old / "project-sessions-v1").touch(mode=0o600)
        (old / ".gitignore").write_text("*\n")
        (old / "untouched-transcript.jsonl").write_bytes(b"fixture\n")
        return old

    def test_relocation_leaves_configuration_and_store_bytes_intact(self):
        old = self.make_legacy_store()
        config = self.a / ".codex" / "config.toml"
        config.parent.mkdir(mode=0o755)
        config.write_bytes(b'model = "fixture"\n')
        identity = old.stat().st_ino
        self.assertIn("1 ready", self.run_migration("--relocate").stdout)
        self.assertFalse((self.a / NEW_STORE).exists())
        self.assertIn("1 moved", self.run_migration("--relocate", "--apply").stdout)
        new = self.a / NEW_STORE
        self.assertEqual(new.stat().st_ino, identity)
        self.assertFalse(old.exists())
        self.assertEqual((new / "untouched-transcript.jsonl").read_bytes(), b"fixture\n")
        self.assertEqual(config.read_bytes(), b'model = "fixture"\n')
        self.assertIn("1 already moved", self.run_migration("--relocate", "--apply").stdout)

    def test_open_local_writer_defers_relocation(self):
        old = self.make_legacy_store()
        locks = old / "thread-writer-locks"
        locks.mkdir()
        with (locks / f"{FIRST}.lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            self.assertIn("1 open, deferred", self.run_migration("--relocate", "--apply").stdout)
        self.assertTrue(old.exists())
        self.assertFalse((self.a / ".codex").exists())

    def test_relocation_refuses_an_existing_destination_even_if_empty(self):
        old = self.make_legacy_store()
        destination = self.a / NEW_STORE
        destination.mkdir(parents=True)
        with self.assertRaises(subprocess.CalledProcessError) as caught:
            self.run_migration("--relocate", "--apply")
        self.assertIn("already exists", caught.exception.stderr)
        self.assertTrue(old.exists())
        self.assertEqual(list(destination.iterdir()), [])

    def test_relocation_does_not_follow_a_symlinked_config_directory(self):
        old = self.make_legacy_store()
        target = self.root / "other config"
        target.mkdir()
        (self.a / ".codex").symlink_to(target)
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_migration("--relocate", "--apply", "--preserve-empty-placeholder")
        self.assertTrue(old.exists())
        self.assertEqual(list(target.iterdir()), [])

    def test_explicitly_preserves_an_empty_untracked_config_placeholder(self):
        old = self.make_legacy_store()
        (self.a / ".git").rmdir()
        subprocess.run(["git", "-C", self.a, "init", "-q"], check=True)
        placeholder = self.a / ".codex"
        placeholder.touch(mode=0o444)
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_migration("--relocate", "--apply")
        subprocess.run(["git", "-C", self.a, "add", ".codex"], check=True)
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_migration("--relocate", "--apply", "--preserve-empty-placeholder")
        # A separate checkout proves the positive case without touching a staged file.
        self.assertTrue(old.exists())
        project = self.root / "untracked placeholder"
        project.mkdir()
        subprocess.run(["git", "-C", project, "init", "-q"], check=True)
        old = project / ".codex-state"
        old.mkdir(mode=0o700)
        (old / "project-sessions-v1").touch(mode=0o600)
        (project / ".codex").touch(mode=0o444)
        old_inode = (project / ".codex").stat().st_ino
        result = self.run_migration("--relocate", "--apply", "--preserve-empty-placeholder",
                                    project=project)
        self.assertIn("1 moved", result.stdout)
        saved = project / NEW_STORE / ".migration-original-dot-codex"
        self.assertEqual(saved.stat().st_ino, old_inode)
        self.assertEqual(saved.read_bytes(), b"")


if __name__ == "__main__":
    unittest.main()
