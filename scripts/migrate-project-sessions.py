#!/usr/bin/env python3
"""Copy a Codex home's conversations into verified, private project stores."""

import argparse
import collections
import contextlib
import ctypes
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import uuid


LEGACY_STATE_DIR = ".codex-state"
STATE_DIR = ".codex/state"
MARKER = "project-sessions-v1"
COLLECTIONS = ("sessions", "archived_sessions")
ID_PATTERN = re.compile(r"([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\.jsonl(?:\.zst)?$")
FILTERS = {
    "state_5.sqlite": {
        "threads": "id",
        "session_model_ids": "session_id",
        "thread_dynamic_tools": "thread_id",
        "thread_attachments": "thread_id",
        "thread_read_receipts": "thread_id",
        "thread_spawn_edges": "child_thread_id",
        "thread_sections": "id IN (SELECT thread_section_id FROM src.threads WHERE id IN chosen)",
        "projects": "id IN (SELECT project_id FROM src.threads WHERE id IN chosen)",
        "project_roots": "project_id IN (SELECT project_id FROM src.threads WHERE id IN chosen)",
        "guardian_review_feedback": "thread_id",
    },
    "thread_history_1.sqlite": {
        "thread_turns": "thread_id",
        "thread_items": "thread_id",
        "thread_realtime_items": "thread_id",
        "thread_history_projection_state": "thread_id",
    },
    "queue_1.sqlite": {"queued_items": "thread_id", "queued_thread_revisions": "thread_id"},
    "goals_1.sqlite": {
        "thread_goals": "thread_id",
        "thread_goal_continuation_deferrals": "thread_id",
    },
    "memories_1.sqlite": {"stage1_outputs": "thread_id"},
}
GOAL_FILE_PREFIX = "Read the Codex goal objective file at "
GOAL_FILE_SUFFIX = "/goal-objective.md before continuing."


def readonly(path):
    return sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=15)


def has_private_store(path):
    try:
        directory = path.lstat()
        marker = (path / MARKER).lstat()
    except (FileNotFoundError, NotADirectoryError):
        return False
    return (
        stat.S_ISDIR(directory.st_mode) and stat.S_ISREG(marker.st_mode)
        and directory.st_uid == marker.st_uid == os.geteuid()
        and not (directory.st_mode | marker.st_mode) & 0o077
    )


def config_parent_is_safe(path, *, create=False):
    try:
        info = path.lstat()
    except FileNotFoundError:
        if not create:
            return False
        path.mkdir(mode=0o700, exist_ok=True)
        info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.geteuid() or info.st_mode & 0o022:
        raise RuntimeError(f"{path} is not an owner-controlled directory")
    return True


def rename_without_replacing(source, target):
    # Linux renameat2 preserves the store directory's identity while refusing to
    # clobber even an empty target directory created after our last check.
    renameat2 = ctypes.CDLL(None, use_errno=True).renameat2
    renameat2.argtypes = (
        ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint,
    )
    if renameat2(-100, os.fsencode(source), -100, os.fsencode(target), 1) != 0:
        errno = ctypes.get_errno()
        raise OSError(errno, os.strerror(errno), str(target))


def owning_project(cwd, base):
    if not cwd:
        return None
    candidate = Path(cwd)
    if not candidate.is_absolute():
        return None
    path = candidate.resolve()
    if path == base or not path.is_relative_to(base):
        return None
    # A store in a container would capture unrelated projects below it.
    containers = {base / name for name in ("Dev", "repos", "tasks")}
    if path in containers:
        return None
    for ancestor in (path, *path.parents):
        if ancestor == base or ancestor in containers:
            break
        config_dir = ancestor / ".codex"
        if (
            (ancestor / ".git").exists()
            or has_private_store(ancestor / LEGACY_STATE_DIR)
            or (
                not config_dir.is_symlink()
                and has_private_store(ancestor / STATE_DIR)
            )
        ):
            return ancestor if ancestor.stat().st_uid == os.geteuid() else None
    return path if path.is_dir() and path.stat().st_uid == os.geteuid() else None


def rollout_inventory(home):
    by_id = collections.defaultdict(list)
    for collection in COLLECTIONS:
        for path in (home / collection).rglob("rollout-*.jsonl*"):
            if path.is_symlink() or not path.is_file():
                continue
            if match := ID_PATTERN.search(path.name):
                by_id[match[1]].append(path)
    return by_id


def source_catalog(home):
    with contextlib.closing(readonly(home / "state_5.sqlite")) as db:
        threads = {
            thread: (Path(rollout), cwd, history)
            for thread, rollout, cwd, history in db.execute(
                "SELECT id, rollout_path, cwd, history_mode FROM threads"
            )
        }
        parents = dict(db.execute("SELECT child_thread_id, parent_thread_id FROM thread_spawn_edges"))
    return threads, parents


def active_projects(home, base, threads):
    projects = set()
    ids = set()
    for process in Path("/proc").glob("[0-9]*"):
        try:
            if process.stat().st_uid != os.geteuid():
                continue
            executable = (process / "exe").readlink().name.removesuffix(" (deleted)")
            if executable not in {"codex", "codex-exec", "codex-app-server"}:
                continue
            cwd = (process / "cwd").readlink()
            if project := owning_project(str(cwd), base):
                projects.add(project)
            for fd in (process / "fd").iterdir():
                try:
                    opened = fd.readlink()
                except FileNotFoundError:
                    continue
                if opened.is_relative_to(home):
                    if match := ID_PATTERN.search(opened.name):
                        ids.add(match[1])
                    elif opened.parent == home / "thread-writer-locks" and opened.stem in threads:
                        ids.add(opened.stem)
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
    return projects, ids


def is_writer_open(home, thread):
    try:
        with (home / "thread-writer-locks" / f"{thread}.lock").open("rb") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
    except FileNotFoundError:
        pass
    return False


def active_project_stores(base):
    """Snapshot the projects and actual storage paths held by local Codex processes."""
    projects = set()
    stores = set()
    for process in Path("/proc").glob("[0-9]*"):
        try:
            if process.stat().st_uid != os.geteuid():
                continue
            executable = (process / "exe").readlink().name.removesuffix(" (deleted)")
            if executable not in {"codex", "codex-exec", "codex-app-server"}:
                continue
            if project := owning_project(str((process / "cwd").readlink()), base):
                projects.add(project)
            for fd in (process / "fd").iterdir():
                try:
                    path = fd.readlink()
                except FileNotFoundError:
                    continue
                stores.update(parent for parent in path.parents if parent.name == LEGACY_STATE_DIR)
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
    return projects, stores


def locked_store(home):
    directory = home / "thread-writer-locks"
    return any(is_writer_open(home, path.stem) for path in directory.glob("*.lock")
               if path.name != ".coordination.lock")


def is_untracked_empty_config_placeholder(root):
    path = root / ".codex"
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    if not (
        stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
        and info.st_size == 0 and info.st_nlink == 1
    ):
        return False
    git = ["git", "-C", str(root)]
    inside = subprocess.run(
        [*git, "rev-parse", "--is-inside-work-tree"], capture_output=True, check=False,
    )
    if inside.returncode != 0:
        # Don't classify an uninspectable Git repository as untracked.
        return not any((parent / ".git").exists() for parent in (root, *root.parents))
    if inside.stdout.strip() != b"true":
        return False
    if subprocess.check_output([*git, "ls-files", "-z", "--", ".codex"]):
        return False
    head = subprocess.run(
        [*git, "rev-parse", "--verify", "HEAD"], capture_output=True, check=False,
    )
    return head.returncode != 0 or not subprocess.check_output(
        [*git, "ls-tree", "-z", "HEAD", "--", ".codex"]
    )


def relocate_project(root, base, allow_placeholder):
    old = root / LEGACY_STATE_DIR
    new = root / STATE_DIR
    if not has_private_store(old):
        raise RuntimeError(f"{old} is not a private opted-in store")
    if new.exists() or new.is_symlink():
        raise RuntimeError(f"{new} already exists; the old store was not touched")
    lock_dir = old / "thread-writer-locks"
    lock_dir.mkdir(mode=0o700, exist_ok=True)
    if lock_dir.is_symlink():
        raise RuntimeError(f"refusing a symlinked writer-lock directory: {lock_dir}")
    flags = os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW
    with os.fdopen(os.open(lock_dir / ".coordination.lock", flags, 0o600), "r+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        projects, stores = active_project_stores(base)
        if root in projects or old in stores or locked_store(old):
            raise BlockingIOError("a Codex instance still has this store open")
        identity = (old.stat().st_dev, old.stat().st_ino)
        placeholder = old / ".migration-original-dot-codex"
        archived_placeholder = allow_placeholder and is_untracked_empty_config_placeholder(root)
        if archived_placeholder:
            rename_without_replacing(new.parent, placeholder)
        try:
            config_parent_is_safe(new.parent, create=True)
            rename_without_replacing(old, new)
        except (OSError, RuntimeError):
            if archived_placeholder:
                # Restore the original empty file if the replacement directory
                # is still empty; never remove another process's new settings.
                with contextlib.suppress(OSError):
                    new.parent.rmdir()
                if not new.parent.exists() and not new.parent.is_symlink():
                    rename_without_replacing(placeholder, new.parent)
            raise
        if (new.stat().st_dev, new.stat().st_ino) != identity:
            raise RuntimeError("the published store is not the original directory")
        sync_directory(new.parent)
        sync_directory(root)


def relocate_stores(roots, base, apply, allow_placeholder):
    active_roots, active_stores = active_project_stores(base)
    counts = collections.Counter()
    for root in sorted(roots):
        old = root / LEGACY_STATE_DIR
        new = root / STATE_DIR
        try:
            if not has_private_store(old):
                if not config_parent_is_safe(new.parent) or not has_private_store(new):
                    continue
                outcome = "already moved"
            elif new.exists() or new.is_symlink():
                raise RuntimeError(f"{new} already exists; the old store was not touched")
            elif root in active_roots or old in active_stores or locked_store(old):
                outcome = "open, deferred"
            else:
                placeholder = allow_placeholder and is_untracked_empty_config_placeholder(root)
                if not placeholder:
                    config_parent_is_safe(new.parent)
                if apply:
                    relocate_project(root, base, allow_placeholder)
                    outcome = "moved"
                else:
                    outcome = "ready"
        except BlockingIOError:
            outcome = "open, deferred"
        except (OSError, RuntimeError) as error:
            outcome = "failed"
            print(f"{root}: {error}", file=sys.stderr, flush=True)
        counts[outcome] += 1
        print(f"{outcome:14} {root}", flush=True)
    print("Stores: " + ", ".join(f"{count} {status}" for status, count in sorted(counts.items())))
    return int(bool(counts["failed"]))


def signature(path):
    info = path.stat()
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def verified_copy(source, dest):
    before = signature(source)
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, dest)
    first = digest(source)
    if first != digest(dest) or before != signature(source):
        raise RuntimeError(f"source changed during copy: {source}")
    shutil.copystat(source, dest)
    with dest.open("rb") as file:
        os.fsync(file.fileno())
    return before, first


def session_meta(path):
    def read(stream):
        # Only inspect the leading metadata record; never walk message or tool text.
        line = stream.readline(32 * 2**20)
        record = json.loads(line)
        if record.get("type") != "session_meta":
            raise ValueError("first record is not session metadata")
        return record["payload"]

    if path.suffix == ".zst":
        with subprocess.Popen(
            ["zstd", "-dc", "--", path], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ) as decoder:
            try:
                return read(decoder.stdout)
            finally:
                decoder.stdout.close()
    with path.open("rb") as stream:
        return read(stream)


def quote(identifier):
    return '"' + identifier.replace('"', '""') + '"'


def subset_db(name, source, dest, paths, project, final_home, original_home, old_roots=()):
    if not source.is_file():
        return
    with contextlib.closing(sqlite3.connect(dest, uri=True)) as db, db:
        db.execute("ATTACH DATABASE ? AS src", (source.as_uri() + "?mode=ro",))
        db.execute("CREATE TEMP TABLE chosen (id TEXT PRIMARY KEY) WITHOUT ROWID")
        db.executemany("INSERT INTO chosen VALUES (?)", ((thread,) for thread in paths))
        schema = list(db.execute(
            "SELECT type, name, tbl_name, sql FROM src.sqlite_master "
            "WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY rowid"
        ))
        # Copy the schema, not other projects' rows. Install triggers only after bulk inserts.
        for kind, _, _, ddl in schema:
            if kind == "table":
                db.execute(ddl)
        for kind, table, _, _ in schema:
            if kind != "table":
                continue
            if table == "_sqlx_migrations":
                pred = "1"
            elif table in FILTERS[name]:
                field = FILTERS[name][table]
                pred = field if " IN " in field else f"{quote(field)} IN chosen"
                if table == "thread_spawn_edges":
                    pred += " AND parent_thread_id IN chosen"
                if table == "project_roots":
                    # The enclosing project's catalog must not publish unrelated paths.
                    pred += " AND (path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/')"
            else:
                continue
            params = (str(project),) if table == "project_roots" else ()
            db.execute(f"INSERT INTO {quote(table)} SELECT * FROM src.{quote(table)} WHERE {pred}", params)
        for kind, _, _, ddl in schema:
            if kind != "table":
                db.execute(ddl)
        if name == "state_5.sqlite":
            for thread, path in paths.items():
                (cwd,) = db.execute("SELECT cwd FROM threads WHERE id = ?", (thread,)).fetchone()
                resolved_cwd = Path(cwd).resolve() if cwd and Path(cwd).is_absolute() else None
                if resolved_cwd is not None:
                    for old_root in old_roots:
                        if resolved_cwd.is_relative_to(old_root):
                            resolved_cwd = project / resolved_cwd.relative_to(old_root)
                            break
                if resolved_cwd is not None and resolved_cwd.is_relative_to(project):
                    cwd = str(resolved_cwd)
                db.execute(
                    "UPDATE threads SET rollout_path = ?, archived = ?, cwd = ? WHERE id = ?",
                    (str(final_home / path.relative_to(original_home)),
                     int(path.relative_to(original_home).parts[0] == "archived_sessions"), cwd, thread),
                )
            db.execute(
                "UPDATE threads SET attached_thread_parent_id = NULL "
                "WHERE attached_thread_parent_id NOT IN chosen"
            )
            db.execute(
                "INSERT INTO backfill_state (id, status, updated_at) VALUES (1, 'complete', unixepoch())"
            )
            db.execute(
                "CREATE TABLE _codex_project_location (id INTEGER PRIMARY KEY CHECK(id = 1), "
                "home TEXT NOT NULL)"
            )
            db.execute("INSERT INTO _codex_project_location VALUES (1, ?)", (str(final_home),))
            if old_roots:
                db.execute("CREATE TABLE _codex_project_previous_roots (root TEXT PRIMARY KEY)")
                db.executemany(
                    "INSERT INTO _codex_project_previous_roots VALUES (?)",
                    ((str(old_root),) for old_root in old_roots),
                )
            indexed = {row[0] for row in db.execute("SELECT id FROM threads")}
            if indexed != paths.keys():
                raise RuntimeError("verified rollout IDs do not match copied metadata")
        if name == "goals_1.sqlite":
            old = GOAL_FILE_PREFIX + str(original_home / "attachments") + "/"
            new = GOAL_FILE_PREFIX + str(final_home / "attachments") + "/"
            db.execute(
                "UPDATE thread_goals SET objective = ?2 || substr(objective, length(?1) + 1) "
                "WHERE substr(objective, 1, length(?1)) = ?1 "
                "AND substr(objective, -length(?3)) = ?3",
                (old, new, GOAL_FILE_SUFFIX),
            )
        if db.execute("PRAGMA quick_check").fetchone() != ("ok",):
            raise RuntimeError(f"{name}: migrated SQLite file failed integrity check")
        if db.execute("PRAGMA foreign_key_check").fetchone() is not None:
            raise RuntimeError(f"{name}: unexpected cross-project database reference")


def copy_goal_attachments(original, stage, paths):
    db_path = stage / "goals_1.sqlite"
    if not db_path.is_file():
        return
    with contextlib.closing(readonly(db_path)) as db:
        objectives = db.execute("SELECT objective FROM thread_goals").fetchall()
    for (objective,) in objectives:
        if not objective.startswith(GOAL_FILE_PREFIX) or not objective.endswith(GOAL_FILE_SUFFIX):
            continue
        link = Path(objective.removeprefix(GOAL_FILE_PREFIX).removesuffix(" before continuing."))
        try:
            attachment = str(uuid.UUID(link.parent.name))
        except ValueError:
            continue
        for source in (original / "attachments" / attachment).rglob("*"):
            if source.is_symlink():
                raise RuntimeError(f"symlink in goal attachment: {source}")
            if source.is_file():
                path = source.relative_to(original)
                paths[source] = verified_copy(source, stage / path)


def verify_paginated_index(stage):
    with contextlib.closing(readonly(stage / "state_5.sqlite")) as db:
        threads = {
            row[0] for row in db.execute("SELECT id FROM threads WHERE history_mode = 'paginated'")
        }
    if not threads:
        return
    with contextlib.closing(readonly(stage / "thread_history_1.sqlite")) as db:
        projected = {row[0] for row in db.execute("SELECT thread_id FROM thread_history_projection_state")}
    if not threads.issubset(projected):
        raise RuntimeError("paginated history is missing an index checkpoint")


def catalog_project(source, root, base, paths, all_threads, old_roots):
    final_home = root / STATE_DIR
    if final_home.exists() or final_home.is_symlink():
        raise RuntimeError(f"{final_home} already exists; refusing to merge into a possibly live store")
    config_parent_is_safe(final_home.parent, create=True)
    # Stage under the project, then publish by renaming it once.
    with tempfile.TemporaryDirectory(prefix=".codex-migrate-", dir=root) as temp:
        stage = Path(temp) / "state"
        stage.mkdir(mode=0o700)
        (stage / ".gitignore").write_text("*\n")
        snapshots = {}
        checksums = {}
        for thread, path in sorted(paths.items()):
            rel = path.relative_to(source)
            snapshots[path] = verified_copy(path, stage / rel)
            checksums[str(rel)] = snapshots[path][1]
        for name in FILTERS:
            subset_db(name, source / name, stage / name, paths, root, final_home, source, old_roots)
        verify_paginated_index(stage)
        copy_goal_attachments(source, stage, snapshots)
        session_index = source / "session_index.jsonl"
        if session_index.is_file():
            with session_index.open("rb") as index, (stage / "session_index.jsonl").open("wb") as out:
                for line in index:
                    with contextlib.suppress(json.JSONDecodeError, UnicodeDecodeError, AttributeError):
                        if json.loads(line).get("id") in paths:
                            out.write(line)
        (stage / "migration-checksums.json").write_text(json.dumps(checksums, sort_keys=True) + "\n")
        (stage / MARKER).touch(mode=0o600, exist_ok=False)
        for relative in (".gitignore", MARKER, "migration-checksums.json", "session_index.jsonl"):
            path = stage / relative
            if path.is_file():
                with path.open("rb") as file:
                    os.fsync(file.fileno())
        for directory, _, _ in os.walk(stage, topdown=False):
            sync_directory(directory)
        # Hold the origin writer coordinator only across the final verification and rename;
        # the 21 GiB copy must never hold up open windows in other projects.
        lock_path = source / "thread-writer-locks" / ".coordination.lock"
        with lock_path.open("a+b") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            current = active_projects(source, base, all_threads)
            if root in current[0] or current[1].intersection(paths):
                raise RuntimeError("a Codex process has the project open")
            if any(is_writer_open(source, thread) for thread in paths):
                raise RuntimeError("a writer opened a conversation during migration")
            if any(signature(path) != snapshot[0] for path, snapshot in snapshots.items()):
                raise RuntimeError("origin data changed before publication; retry after closing Codex")
            if final_home.exists() or final_home.is_symlink():
                raise RuntimeError("project store appeared during migration")
            rename_without_replacing(stage, final_home)
        sync_directory(final_home.parent)
        sync_directory(root)
        return sum(snapshots[path][0][2] for path in paths.values())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex-home", type=Path, default=Path.home() / ".codex")
    parser.add_argument("--project-base", type=Path, default=Path.home())
    parser.add_argument("--project", type=Path, action="append", help="exact project root to include")
    parser.add_argument(
        "--exclude-root", type=Path, action="append",
        help="exclude this exact directory, while still migrating its projects (repeatable)",
    )
    parser.add_argument(
        "--map", type=Path, nargs=2, action="append", metavar=("OLD", "NEW"),
        help="assign a missing old project path to its known current root (repeatable)",
    )
    parser.add_argument("--apply", action="store_true", help="publish verified copies; default is read-only")
    parser.add_argument(
        "--relocate", action="store_true",
        help="move existing private .codex-state stores to .codex/state without recopying chats",
    )
    parser.add_argument(
        "--preserve-empty-placeholder", action="store_true",
        help="with --relocate, archive an untracked zero-byte .codex file inside the private store",
    )
    args = parser.parse_args()
    if args.preserve_empty_placeholder and not args.relocate:
        parser.error("--preserve-empty-placeholder requires --relocate")
    source = args.codex_home.resolve(strict=True)
    base = args.project_base.resolve(strict=True)
    selected = {p.resolve(strict=True) for p in args.project or ()}
    excluded = {p.resolve(strict=True) for p in args.exclude_root or ()}
    mappings = {}
    for old, new in args.map or ():
        if not old.is_absolute() or not new.is_absolute():
            parser.error("--map paths must be absolute")
        old = old.resolve()
        new = new.resolve(strict=True)
        if old.exists() or not old.is_relative_to(base) or owning_project(str(new), base) != new:
            parser.error("--map requires a missing project under the base and a valid current root")
        if old in mappings and mappings[old] != new:
            parser.error(f"multiple destinations for {old}")
        mappings[old] = new
    ordered_mappings = sorted(mappings.items(), key=lambda item: len(item[0].parts), reverse=True)
    if args.relocate and selected:
        if any(root == base or not root.is_relative_to(base) for root in selected):
            parser.error("relocation project roots must be below --project-base")
        return relocate_stores(selected - excluded, base, args.apply, args.preserve_empty_placeholder)
    threads, parents = source_catalog(source)
    if args.relocate:
        roots = {
            root for _, cwd, _ in threads.values() if (root := owning_project(cwd, base))
        } | set(mappings.values())
        if any(root == base or not root.is_relative_to(base) for root in roots):
            parser.error("relocation project roots must be below --project-base")
        return relocate_stores(roots - excluded, base, args.apply, args.preserve_empty_placeholder)
    inventory = rollout_inventory(source)
    active_roots, active_ids = active_projects(source, base, threads)
    groups = collections.defaultdict(dict)
    held = collections.Counter()

    for thread_id in sorted(threads.keys() | inventory.keys()):
        if thread_id not in threads:
            held["rollout without indexed metadata"] += 1
            continue
        path, _, _ = threads[thread_id]
        choices = inventory.get(thread_id, [])
        if path not in choices:
            if len(choices) != 1:
                held["missing or ambiguous rollout"] += 1
                continue
            path = choices[0]
        try:
            meta = session_meta(path)
            if meta.get("id") != thread_id:
                raise ValueError("thread identity does not match indexed rollout")
            history_base = meta.get("history_base")
            if history_base is not None and (
                not isinstance(history_base, dict)
                or not isinstance(history_base.get("thread_id"), str)
            ):
                raise ValueError("invalid history base")
        except (OSError, ValueError, KeyError, AttributeError, TypeError):
            held["empty or invalid rollout metadata"] += 1
            continue
        owner = thread_id
        visited = set()
        while owner in parents and parents[owner] in threads and owner not in visited:
            visited.add(owner)
            owner = parents[owner]
        cwd = threads[owner][1]
        root = owning_project(cwd, base)
        if root is None and cwd:
            root = next((new for old, new in ordered_mappings if Path(cwd).is_relative_to(old)), None)
        if root is None or root in excluded:
            held["missing or unscoped project directory"] += 1
        elif not selected or root in selected:
            groups[root][thread_id] = (path, history_base)

    counts = collections.Counter()
    for root, records in sorted(groups.items()):
        paths = {thread: path for thread, (path, _) in records.items()}
        rollout_ids = {ID_PATTERN.search(path.name)[1] for path in paths.values()}
        label = str(root)
        size = sum(path.stat().st_size for path in paths.values())
        if has_private_store(root / LEGACY_STATE_DIR) or (
            not (root / ".codex").is_symlink() and has_private_store(root / STATE_DIR)
        ):
            result = "already local"
        elif any(base and base.get("thread_id") not in rollout_ids for _, base in records.values()):
            result = "unresolved history"
        elif root in active_roots or active_ids.intersection(paths) or any(
            is_writer_open(source, thread) for thread in paths
        ):
            result = "open, deferred"
        elif args.apply:
            try:
                old_roots = tuple(old for old, new in ordered_mappings if new == root)
                size = catalog_project(source, root, base, paths, threads, old_roots)
                result = "migrated"
            except (OSError, RuntimeError, sqlite3.Error) as error:
                result = "failed"
                print(f"{label}: {error}", file=sys.stderr)
        else:
            result = "ready"
        counts[result] += 1
        print(f"{result:14} {len(paths):4} chats {size / 2**20:9.1f} MiB  {label}", flush=True)
    print("Projects: " + ", ".join(f"{v} {k}" for k, v in sorted(counts.items())))
    if held:
        print("Outside migration: " + ", ".join(f"{v} {k}" for k, v in sorted(held.items())))
    print("Global originals were not changed or deleted.")
    return int(bool(
        counts["failed"] or counts["unresolved history"] or (selected and selected.difference(groups))
    ))


if __name__ == "__main__":
    sys.exit(main())
