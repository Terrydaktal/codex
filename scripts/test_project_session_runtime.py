"""Exercise actual JSON-RPC resume across a project rename using the built Codex."""

import argparse
import contextlib
import hashlib
import json
import os
import pty
from pathlib import Path
import selectors
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time


THREAD = "00000000-0000-4000-8000-000000000001"
TIME = "2026-12-08T01:01:01Z"
NEW_STORE = ".codex/state"


class Server:
    def __init__(self, proc):
        self.proc = proc
        self.count = 0
        self.pending = b""

    def send(self, data):
        self.proc.stdin.write(json.dumps(data).encode() + b"\n")
        self.proc.stdin.flush()

    def request(self, method, params):
        self.count += 1
        self.send({"id": self.count, "method": method, "params": params})
        deadline = time.monotonic() + 45
        with selectors.DefaultSelector() as ready:
            ready.register(self.proc.stdout, selectors.EVENT_READ)
            while True:
                if b"\n" in self.pending:
                    line, self.pending = self.pending.split(b"\n", 1)
                    result = json.loads(line)
                    if result.get("id") == self.count:
                        if "error" in result:
                            raise RuntimeError(f"{method}: {result['error']}")
                        return result["result"]
                    continue
                timeout = deadline - time.monotonic()
                if timeout <= 0 or not ready.select(timeout):
                    raise TimeoutError(method)
                data = os.read(self.proc.stdout.fileno(), 65536)
                if not data:
                    raise RuntimeError(f"{method}: server closed unexpectedly")
                self.pending += data


@contextlib.contextmanager
def server(binary, cwd, env):
    with tempfile.TemporaryFile() as err, subprocess.Popen(
        [binary, "app-server", "--stdio"],
        cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err,
    ) as proc:
        try:
            rpc = Server(proc)
            rpc.request("initialize", {
                "clientInfo": {"name": "project-local-smoke", "version": "0.1"},
                "capabilities": {"experimentalApi": True},
            })
            rpc.send({"method": "initialized"})
            yield rpc
        except Exception:
            err.seek(0)
            print(err.read().decode(errors="replace"), file=sys.stderr)
            raise
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def write_rollout(home, root):
    rollout = home / f"sessions/2026/12/08/rollout-2026-12-08T01-01-01-{THREAD}.jsonl"
    rollout.parent.mkdir(parents=True)
    items = [
        ("session_meta", {
            "id": THREAD, "session_id": THREAD, "timestamp": TIME, "cwd": str(root),
            "runtime_workspace_roots": [str(root), str(root / "src")], "source": "cli",
            "originator": "codex", "cli_version": "0.0.0", "model_provider": "fixture",
        }),
        ("response_item", {
            "type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "A portable fixture"}],
        }),
        ("event_msg", {"type": "user_message", "message": "A portable fixture", "kind": "plain"}),
    ]
    rollout.write_text("".join(
        json.dumps({"timestamp": TIME, "type": kind, "payload": payload}) + "\n"
        for kind, payload in items
    ))
    return rollout.relative_to(home)


def verify_cli_resume(binary, cwd, env):
    """Use a private controlling terminal; don't send a prompt to a model."""
    pid, terminal = pty.fork()
    if pid == 0:
        try:
            os.chdir(cwd)
            os.execve(binary, [binary, "resume", "--last", "--no-daemon"], {**env, "TERM": "xterm-256color"})
        finally:
            os._exit(127)
    try:
        import termios

        termios.tcsetwinsize(terminal, (32, 120))
        deadline = time.monotonic() + 25
        output = b""
        with selectors.DefaultSelector() as ready:
            ready.register(terminal, selectors.EVENT_READ)
            while (timeout := deadline - time.monotonic()) > 0 and ready.select(timeout):
                try:
                    data = os.read(terminal, 65536)
                except OSError:
                    break
                if not data:
                    break
                output += data
                if b"A portable fixture" in output:
                    return
        raise AssertionError(f"resume --last did not render the resumed fixture: {output[-4000:]!r}")
    finally:
        os.close(terminal)
        with contextlib.suppress(ProcessLookupError):
            os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)


def verify(binary, paginated, adopt_legacy):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        shared = root / "shared-home"
        shared.mkdir()
        (shared / "config.toml").write_text(
            'model_provider = "fixture"\n'
            '[model_providers.fixture]\nname = "Offline fixture"\n'
            'base_url = "http://127.0.0.1:1/v1"\n'
        )
        env = {
            "HOME": str(root),
            "PATH": os.environ["PATH"],
            "CODEX_HOME": str(shared),
            "XDG_CONFIG_HOME": str(root / "config"),
            "XDG_CACHE_HOME": str(root / "cache"),
            "XDG_DATA_HOME": str(root / "data"),
        }
        original = root / "original"
        (original / "src").mkdir(parents=True)
        (original / ".codex").mkdir(mode=0o755)
        project_config = original / ".codex" / "config.toml"
        project_config.write_text("# Kept during cutover.\n")
        home = original / (".codex-state" if adopt_legacy else NEW_STORE)
        home.mkdir(mode=0o700)
        (home / "project-sessions-v1").touch(mode=0o600)
        rel = write_rollout(home, original)
        with server(binary, original, env) as rpc:
            listed = rpc.request("thread/list", {"useStateDbOnly": True})
            assert [item["id"] for item in listed["data"]] == [THREAD], listed
        if paginated:
            subprocess.run(
                [binary, "migrate-rollouts", "--apply", "--thread", THREAD],
                cwd=original, env=env, check=True, capture_output=True, timeout=30,
            )
            with contextlib.closing(sqlite3.connect(home / "state_5.sqlite")) as db:
                row = db.execute("SELECT history_mode FROM threads WHERE id = ?", (THREAD,)).fetchone()
                assert row == ("paginated",), row
        assert not (shared / "sessions").exists()
        assert not (shared / "state_5.sqlite").exists()
        snapshot = hashlib.sha256((home / rel).read_bytes()).hexdigest()
        if adopt_legacy:
            result = subprocess.run(
                [sys.executable, Path(__file__).with_name("migrate-project-sessions.py"),
                 "--codex-home", shared, "--project-base", root, "--project", original,
                 "--relocate", "--apply"],
                env=env, check=True, capture_output=True, timeout=20, text=True,
            )
            assert "1 moved" in result.stdout, result.stdout
            assert not home.exists()
            home = original / NEW_STORE
            assert project_config.read_text() == "# Kept during cutover.\n"
            with server(binary, original, env) as rpc:
                listed = rpc.request("thread/list", {"useStateDbOnly": True})["data"]
                assert [item["id"] for item in listed] == [THREAD], listed
                assert listed[0]["cwd"] == str(original), listed
                assert listed[0]["path"] == str(home / rel), listed
                assert hashlib.sha256((home / rel).read_bytes()).hexdigest() == snapshot
        moved = root / "moved project"
        original.rename(moved)
        target = moved / NEW_STORE / rel
        with server(binary, moved / "src", env) as rpc:
            listed = rpc.request("thread/list", {"useStateDbOnly": True})
            assert [item["id"] for item in listed["data"]] == [THREAD], listed
            item = listed["data"][0]
            assert item["cwd"] == str(moved) and item["path"] == str(target), item
            assert hashlib.sha256(target.read_bytes()).hexdigest() == snapshot
            resumed = rpc.request("thread/resume", {"threadId": THREAD, "excludeTurns": True})
            assert resumed["thread"]["id"] == THREAD, resumed
            assert resumed["thread"]["cwd"] == str(moved), resumed
        if not paginated:
            with (shared / "config.toml").open("a") as config:
                config.write(f'\n[projects.{json.dumps(str(moved))}]\ntrust_level = "trusted"\n')
                config.write(f'\n[projects.{json.dumps(str(moved / "src"))}]\ntrust_level = "trusted"\n')
            verify_cli_resume(binary, moved / "src", env)
        with server(binary, root, env) as rpc:
            assert rpc.request("thread/list", {"useStateDbOnly": True})["data"] == []


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    executable = parser.parse_args().binary.resolve(strict=True)
    verify(executable, paginated=False, adopt_legacy=False)
    verify(executable, paginated=False, adopt_legacy=True)
    verify(executable, paginated=True, adopt_legacy=True)
    print("Verified the new path, same-project cutover, project relocation and resume for both history formats.")
