# Project-local Codex conversations

In the Codex fork on Unix, an opted-in project keeps its conversation state in
a private `.codex/state/` directory, separate from `.codex/config.toml` and
other project configuration. Start Codex in the project root or any
subdirectory. The closest opted-in ancestor is used, so `codex resume --last`
and the resume picker are scoped to that project. `--all` does not escape the
project store. A separate Codex window in a different opted-in project uses a
different store. Local TUI windows use an embedded app server for these stores;
explicit remote connections still use the remote server's store.
To switch to a different project store, start Codex in that project. Changing
directories within a running conversation does not move it to another store.

The directory holds active and archived JSONL rollouts, thread metadata,
paginated history indexes, queue and goal data, and Codex-managed goal
attachments. Clipboard image data already present in a rollout stays in the
rollout. Codex's login, user config, skills and diagnostic logs remain shared.
Do not put `.codex/state/` in Git or publish it: it contains private conversations
and possibly tool results and images. Treat the entire directory as one unit
for backups. The paginated SQLite files are part of the store, not disposable
caches.

## Migrate existing projects

From the fork repository, with the new binary installed:

```sh
uv run --no-project scripts/migrate-project-sessions.py
uv run --no-project scripts/migrate-project-sessions.py --apply
```

Without `--apply`, this is a read-only inventory. To limit either command,
pass `--project /absolute/project/root` (repeatable). Select a different source
with `--codex-home`. Use `--exclude-root` for a directory that contains projects
but is not a project itself; it does not exclude its descendants.
Existing directories are grouped by their Git worktree
root, or by recorded working directory if they aren't in Git. Subagents follow
their parents. Missing paths, loose home-directory chats, ambiguously located
logs and workspaces outside the user's home are not assigned automatically.
If you know where an old project moved, pass `--map /old/path /new/project/root`
on the first migration of that project. The script does not guess.
It records SHA-256 checksums for the migrated rollouts and checks the
copied databases before enabling the store. The source is retained, not moved
or deleted. Cleanup is a separate operation.

### Rename an existing project-local store

After installing a fork build that recognizes both layouts, close Codex in
the project and run:

```sh
uv run --no-project scripts/migrate-project-sessions.py --relocate --apply --project /path/to/project
```

This moves the whole `.codex-state/` directory into `.codex/state/`, without
recopying chats or modifying project configuration files. Omit `--apply`
for an inventory and omit `--project` to find the existing stores from the
global catalog. Open stores are deferred; the fork can still use the legacy
path until they are moved. Existing destinations and symlinked configuration
directories are not overwritten. If an untracked zero-byte file occupies
`.codex`, `--preserve-empty-placeholder` archives it in the migrated private
store rather than deleting it. Do not use an older build after the move.

Exit Codex in a project before migrating it. Open projects are reported and
deferred. Re-run the command after exiting those windows; previously migrated
stores are not overwritten. After migration reopen with the new binary. Do
not continue the same chats with an older global-only binary, since it can
append to the retained original instead of the project copy.

## Start an empty project store

From its intended root, before starting Codex:

```sh
(umask 077; mkdir -p .codex && mkdir .codex/state &&
  printf '*\n' > .codex/state/.gitignore &&
  touch .codex/state/project-sessions-v1)
```

The private directory and private marker opt in; a symlink is not an opt-in.
If the project already has conversations, use the migration instead of
creating an empty store. A managed SQLite-home requirement takes precedence.
Set `CODEX_PROJECT_SESSIONS=0` for one invocation to access the old global
store for recovery. This is not a two-way sync.

## Move a project

Close its Codex processes, move the project including `.codex/state/`, and
start Codex in the new location. Codex updates structured paths in the local
databases at startup. Chat IDs, content, and pagination offsets are unchanged.
Absolute paths quoted in messages or tool logs, external workspaces, and
permissions configured for old absolute paths are not rewritten. If you
copied rather than moved the project, the two copies are independent; they do
not merge later.
