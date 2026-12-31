"""Behavioral regression coverage for native Codex fork versioning."""

import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "fork_version", ROOT / "scripts/fork_version.py"
)
versioning = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(versioning)


class ForkVersionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="codex-version-test.")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        (self.root / "scripts").mkdir()
        for script in ("fork_version.py", "build_fork.py"):
            shutil.copyfile(ROOT / "scripts" / script, self.root / "scripts" / script)
        shutil.copytree(
            ROOT / "scripts/codex_package",
            self.root / "scripts/codex_package",
            ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
        )
        (self.root / "FORK-VERSION").write_text("0.159.1-fork0.0.0\n")
        (self.root / ".gitignore").write_text("build/\n__pycache__/\n")
        self.git("init", "--initial-branch=main")
        self.git("config", "user.name", "Terrydaktal")
        self.git("config", "user.email", "9lewis9@gmail.com")
        self.git("add", ".")
        self.git("commit", "-m", "Fixture upstream")
        anchor = self.git("rev-parse", "HEAD")
        (self.root / "FORK-BASE").write_text(anchor + "\n")
        self.git("add", ".")
        self.git("commit", "-m", "Fixture fork")
        self.counter = self.root / "build/build-number"

    def git(self, *arguments):
        return versioning.git(self.root, *arguments)

    def command(self, operation, *arguments, extra_env=None, check=True):
        env = {
            key: value
            for key, value in os.environ.items()
            if key not in {"BUILD_COUNTER_FILE", "CODEX_BUILD_VERSION_FILE"}
        }
        env.update(extra_env or {})
        return subprocess.run(
            [
                sys.executable,
                str(self.root / "scripts/fork_version.py"),
                operation,
                "--root",
                str(self.root),
                *map(str, arguments),
            ],
            env=env,
            text=True,
            capture_output=True,
            check=check,
        )

    def reserve(self, directory="stamp"):
        return json.loads(
            self.command("reserve", "--output", self.root / "build" / directory).stdout
        )

    def test_queries_are_read_only_and_dirty_changes_do_not_change_revision(self):
        index = self.root / ".git/index"
        before = index.stat().st_mtime_ns
        clean = json.loads(self.command("source").stdout)
        self.assertEqual(clean["source_version"], "0.159.1-fork0.0.1")
        (self.root / "FORK-VERSION").write_text("0.159.1-fork0.0.0\n\n")
        dirty = json.loads(self.command("source").stdout)
        self.assertTrue(dirty["dirty"])
        self.assertFalse(clean["dirty"])
        self.assertEqual(dirty["source_version"], clean["source_version"])
        self.assertEqual(index.stat().st_mtime_ns, before)
        self.assertFalse(self.counter.exists())

    def test_commits_increment_revision_with_decimal_carry(self):
        for _ in range(9):
            self.git("commit", "--allow-empty", "-m", "New fixture source revision")
        self.assertEqual(
            versioning.source(self.root)["source_version"], "0.159.1-fork0.0.10"
        )

    def test_parallel_reservations_start_at_zero_and_never_collide(self):
        with ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(lambda i: self.reserve(str(i)), range(16)))
        self.assertEqual(
            sorted(stamp["build_number"] for stamp in results), list(range(16))
        )
        self.assertEqual(self.counter.read_text(), "16\n")
        for stamp in results:
            self.assertEqual(
                stamp["build_version"], f"0.159.1-fork0.0.1-{stamp['build_number']}"
            )

    def test_preallocated_stamp_is_reused_and_stale_commit_is_rejected(self):
        stamp = self.reserve()
        environment = {
            "CODEX_BUILD_VERSION_FILE": str(
                self.root / "build/stamp/BUILD-VERSION.json"
            )
        }
        reused = self.command(
            "cargo", "--output", self.root / "build/cargo", extra_env=environment
        )
        self.assertIn(
            f"CODEX_FORK_BUILD_VERSION={stamp['build_version']}", reused.stdout
        )
        self.assertEqual(self.counter.read_text(), "1\n")
        self.git("commit", "--allow-empty", "-m", "Another fixture source revision")
        self.assertNotEqual(
            self.command(
                "cargo",
                "--output",
                self.root / "build/cargo",
                extra_env=environment,
                check=False,
            ).returncode,
            0,
        )

    def test_invalid_counters_do_not_publish_metadata(self):
        self.counter.parent.mkdir()
        for value in ("-1", "01", "garbage", "999999999999"):
            self.counter.write_text(value)
            result = self.command(
                "reserve", "--output", self.root / "build/stamp", check=False
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((self.root / "build/stamp/BUILD-VERSION.json").exists())

    def test_git_free_source_provenance_and_rejection(self):
        info = versioning.source(self.root)
        exported = self.root / "build/export"
        exported.mkdir(parents=True)
        shutil.copyfile(self.root / "FORK-VERSION", exported / "FORK-VERSION")
        provenance = exported / "SOURCE-VERSION.json"
        provenance.write_text(json.dumps(info))
        self.assertEqual(versioning.source(exported), info)
        info["source_commit"] = "not-a-commit"
        provenance.write_text(json.dumps(info))
        with self.assertRaises(ValueError):
            versioning.source(exported)

    @unittest.skipIf(os.name == "nt", "fake Cargo executable uses a POSIX shell")
    def test_failed_build_consumes_one_id_without_installing(self):
        (self.root / "codex-rs").mkdir()
        cargo_dir = self.root / "build/bin"
        cargo_dir.mkdir(parents=True)
        cargo = cargo_dir / "cargo"
        cargo.write_text("#!/bin/sh\nexit 42\n")
        cargo.chmod(0o755)
        env = {
            **os.environ,
            "PATH": f"{cargo_dir}{os.pathsep}{os.environ['PATH']}",
            "RUSTY_V8_ARCHIVE": "unused-test-archive",
            "RUSTY_V8_SRC_BINDING_PATH": "unused-test-bindings",
        }
        env.pop("BUILD_COUNTER_FILE", None)
        result = subprocess.run(
            [sys.executable, str(self.root / "scripts/build_fork.py")],
            env=env,
            capture_output=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.counter.read_text(), "1\n")
        self.assertEqual(
            len(list((self.root / "build").glob("release.*/BUILD-VERSION.json"))), 1
        )
        self.assertFalse((self.root / "build/fork-target/release/codex").exists())

    def test_real_cargo_cache_and_branch_advance(self):
        crate = self.root / "codex-rs/build-info"
        (crate / "src").mkdir(parents=True)
        shutil.copyfile(ROOT / "codex-rs/build-info/build.rs", crate / "build.rs")
        (crate / "Cargo.toml").write_text(
            '[package]\nname="fork-version-probe"\nversion="0.1.0"\nedition="2024"\n'
        )
        (crate / "src/main.rs").write_text(
            'fn main() { println!("{}", env!("CODEX_FORK_BUILD_VERSION")); }\n'
        )
        self.git("add", ".")
        self.git("commit", "-m", "Add real Cargo fixture")
        env = {**os.environ, "CARGO_TARGET_DIR": str(self.root / "build/target")}
        for key in ("BUILD_COUNTER_FILE", "CODEX_BUILD_VERSION_FILE"):
            env.pop(key, None)
        command = [
            "cargo",
            "build",
            "--offline",
            "--manifest-path",
            str(crate / "Cargo.toml"),
        ]
        subprocess.run(
            command, cwd=ROOT / "codex-rs", env=env, check=True, capture_output=True
        )
        binary = (
            self.root
            / "build/target/debug"
            / ("fork-version-probe.exe" if os.name == "nt" else "fork-version-probe")
        )
        self.assertEqual(
            subprocess.check_output([binary], text=True).strip(), "0.159.1-fork0.0.2-0"
        )
        subprocess.run(
            command, cwd=ROOT / "codex-rs", env=env, check=True, capture_output=True
        )
        self.assertEqual(self.counter.read_text(), "1\n")
        self.git("add", ".")
        self.git("commit", "-m", "Record Cargo lockfile")
        subprocess.run(
            command, cwd=ROOT / "codex-rs", env=env, check=True, capture_output=True
        )
        self.assertEqual(
            subprocess.check_output([binary], text=True).strip(), "0.159.1-fork0.0.3-0"
        )
        subprocess.run(
            command, cwd=ROOT / "codex-rs", env=env, check=True, capture_output=True
        )
        self.assertEqual(self.counter.read_text(), "1\n")

    def fake_builder(self):
        (self.root / "codex-rs").mkdir()
        cargo_dir = self.root / "build/bin"
        cargo_dir.mkdir(parents=True)
        cargo = cargo_dir / "cargo"
        cargo.write_text(
            f"#!{sys.executable}\n"
            "import json, os, sys\nfrom pathlib import Path\n"
            "stamp=json.loads(Path(os.environ['CODEX_BUILD_VERSION_FILE']).read_text())\n"
            "binary=Path(os.environ['CARGO_TARGET_DIR'])/'release/codex'\n"
            "binary.parent.mkdir(parents=True,exist_ok=True)\n"
            "binary.write_text('#!/bin/sh\\necho codex-cli '+stamp['build_version']+'\\n')\n"
            "binary.chmod(0o755)\n"
            "for index, argument in enumerate(sys.argv):\n"
            "    if argument != '--bin' or sys.argv[index+1] == 'codex': continue\n"
            "    name=sys.argv[index+1]\n"
            "    helper=binary.with_name(name)\n"
            "    helper.write_text('#!/bin/sh\\nexit 0\\n')\n"
            "    helper.chmod(0o755)\n"
        )
        cargo.chmod(0o755)
        env = {
            **os.environ,
            "PATH": f"{cargo_dir}{os.pathsep}{os.environ['PATH']}",
            "RUSTY_V8_ARCHIVE": "unused-test-archive",
            "RUSTY_V8_SRC_BINDING_PATH": "unused-test-bindings",
        }
        for key in ("BUILD_COUNTER_FILE", "CARGO_TARGET_DIR"):
            env.pop(key, None)
        command = [sys.executable, str(self.root / "scripts/build_fork.py")]
        return cargo, command, env

    @unittest.skipIf(os.name == "nt", "fake native executable uses a POSIX shell")
    def test_verified_runtime_is_frozen_and_failed_attempt_keeps_it(self):
        cargo, command, env = self.fake_builder()
        subprocess.run(command, env=env, check=True, capture_output=True)
        runtime = self.root / "build/runtime/codex"
        self.assertTrue(runtime.is_symlink())
        published = runtime.resolve()
        original = published.read_bytes()
        self.assertEqual(
            published.with_name("codex-code-mode-host").read_text(),
            "#!/bin/sh\nexit 0\n",
        )
        self.assertEqual(
            published.with_name("codex-exec-server").read_text(),
            "#!/bin/sh\nexit 0\n",
        )
        self.assertEqual(
            subprocess.check_output([runtime], text=True).strip(),
            "codex-cli 0.159.1-fork0.0.1-0",
        )
        (self.root / "build/fork-target/release/codex").write_text("unverified output")
        cargo.write_text("#!/bin/sh\nexit 42\n")
        result = subprocess.run(command, env=env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(runtime.resolve(), published)
        self.assertEqual(published.read_bytes(), original)
        self.assertEqual(self.counter.read_text(), "2\n")

    @unittest.skipUnless(sys.platform.startswith("linux"), "requires Linux /proc")
    def test_publish_keeps_previous_and_live_helpers_and_prunes_only_bundles(self):
        _, command, env = self.fake_builder()
        output = self.root / "build"

        def run(*args):
            return subprocess.check_output([*command, *args], env=env, text=True)

        runtime = output / "runtime/codex"
        run()
        first = runtime.resolve().parent
        # A native helper, unlike a shell script, is the executable in /proc.
        helper = first / "codex-exec-server"
        shutil.copy2("/bin/sleep", helper)
        extra = output / "release.unrelated"
        shutil.copytree(first, extra)
        (extra / "notes").write_text("keep")
        link = output / "release.symlink"
        link.symlink_to(extra)
        with subprocess.Popen([helper, "60"]) as child:
            try:
                run()
                second = runtime.resolve().parent
                run()
                third = runtime.resolve().parent
                self.assertTrue(first.is_dir())
                self.assertTrue(second.is_dir())
                run()
                self.assertTrue(first.is_dir())
                self.assertFalse(second.exists())
                self.assertTrue(third.is_dir())
                self.assertTrue(runtime.is_file())
            finally:
                child.terminate()
        self.assertIn(str(first), run("--prune-only", "--dry-run"))
        self.assertTrue(first.is_dir())
        run("--prune-only")
        self.assertFalse(first.exists())
        self.assertTrue(third.is_dir())
        self.assertTrue(runtime.is_file())
        self.assertTrue(link.is_symlink())
        self.assertEqual((extra / "notes").read_text(), "keep")


_history_spec = importlib.util.spec_from_file_location(
    "history_contracts", Path(__file__).with_name("test_history_versioning.py")
)
_history_contracts = importlib.util.module_from_spec(_history_spec)
_history_spec.loader.exec_module(_history_contracts)
HistoryVersionTests = _history_contracts.HistoryVersionTests

if __name__ == "__main__":
    unittest.main()
