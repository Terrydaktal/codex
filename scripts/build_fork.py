#!/usr/bin/env python3
"""Build and verify a native release before publishing build/runtime/codex."""

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from fork_version import RELEASE, ROOT, counter_lock, reserve


LINUX_BINARIES = {"codex", "codex-code-mode-host", "codex-exec-server", "bwrap"}
RELEASE_FILES = LINUX_BINARIES | {
    "BUILD-ID",
    "BUILD-VERSION",
    "BUILD-VERSION.json",
    "SOURCE-COMMIT",
    "SOURCE-VERSION",
    "SOURCE-VERSION.json",
}


def managed_release(directory: Path) -> bool:
    """Only touch complete, private bundles produced by this Linux builder."""
    if directory.is_symlink() or not directory.is_dir():
        return False
    info = directory.stat()
    if info.st_uid != os.getuid() or info.st_mode & 0o077:
        return False
    files = list(directory.iterdir())
    if {p.name for p in files} != RELEASE_FILES or any(
        p.is_symlink() or not p.is_file() for p in files
    ):
        return False
    version = (directory / "BUILD-VERSION").read_text().strip()
    source, _, number = version.rpartition("-")
    return bool(
        RELEASE.fullmatch(source)
        and number.isdecimal()
        and number == (directory / "BUILD-ID").read_text().strip()
        and all(os.access(directory / name, os.X_OK) for name in LINUX_BINARIES)
    )


def running_bundles() -> set[Path]:
    # Include helper-only sessions. The private release directories are accessible
    # only to this account; unrelated desktop processes may forbid exe inspection.
    running = set()
    for process in Path("/proc").iterdir():
        if not process.name.isdecimal():
            continue
        try:
            if process.stat().st_uid != os.getuid():
                continue
            try:
                running.add((process / "exe").readlink().parent)
            except PermissionError:
                name = (process / "comm").read_text(errors="replace").strip()
                if name.startswith("codex") or name == "bwrap":
                    raise
        except (FileNotFoundError, ProcessLookupError):
            continue  # The process exited during the scan.
    return running


def prune_releases(output: Path, previous: Path | None = None, *, dry_run=False):
    """Called under the publication lock, never before a successful switch."""
    if not sys.platform.startswith("linux"):
        return
    runtime = output / "runtime/codex"
    current = runtime.resolve(strict=True)
    bundles = {p for p in output.glob("release.*") if managed_release(p)}
    if (
        not runtime.is_symlink()
        or current.name != "codex"
        or current.parent not in bundles
    ):
        raise ValueError("cannot identify the active release; skipping cleanup")
    bundles.remove(current.parent)
    if not bundles:
        return
    # Build counters restart with each source version. For a standalone cleanup
    # of older installations, use bundle completion order, not the counter.
    rollback = (
        previous
        if previous in bundles
        else max(bundles, key=lambda p: p.stat().st_mtime_ns)
    )
    for directory in sorted(bundles - {rollback} - running_bundles()):
        if dry_run:
            print(f"Would remove {directory}")
            continue
        if runtime.resolve(strict=True) != current:
            raise ValueError("runtime changed during cleanup")
        if not managed_release(directory) or directory in running_bundles():
            continue
        for name in RELEASE_FILES:
            (directory / name).unlink()
        directory.rmdir()
        print(f"Removed unused release {directory}")


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__,
        usage="%(prog)s [-- CARGO_OPTIONS | --prune-only [--dry-run]]",
    )
    output = ROOT / "build"
    if sys.argv[1:2] == ["--prune-only"]:
        parser.add_argument("--prune-only", action="store_true")
        parser.add_argument("--dry-run", action="store_true")
        options = parser.parse_args()
        with counter_lock(output / ".publish.lock"):
            prune_releases(output, dry_run=options.dry_run)
        return 0
    if any(argument in {"--help", "-h"} for argument in sys.argv[1:]):
        parser.print_help()
        return 0
    # Package tooling also needs an explicit root when invoked without just.
    os.environ["CODEX_REPO_ROOT"] = str(ROOT)
    from codex_package.targets import TARGET_SPECS, default_target
    from codex_package.v8 import resolve_codex_v8_cargo_env

    arguments = sys.argv[1:]
    if arguments[:1] == ["--"]:
        arguments = arguments[1:]
    if any(
        argument.split("=")[0]
        in {
            "--profile",
            "--target",
            "--target-dir",
            "--manifest-path",
            "--bin",
            "--bins",
            "--workspace",
            "-p",
            "--package",
        }
        for argument in arguments
    ):
        sys.exit(
            "This wrapper builds the native release codex; pass only compilation options such as --offline or --jobs."
        )
    output.mkdir(exist_ok=True)
    stamp_dir = Path(tempfile.mkdtemp(prefix="release.", dir=output))
    stamp = reserve(ROOT, stamp_dir)
    target = Path(os.environ.get("CARGO_TARGET_DIR", output / "fork-target")).resolve()
    environment = {
        **os.environ,
        "CARGO_TARGET_DIR": str(target),
        "CODEX_BUILD_VERSION_FILE": str(stamp_dir / "BUILD-VERSION.json"),
    }
    environment.update(resolve_codex_v8_cargo_env(TARGET_SPECS[default_target()]))
    print(f"Building {stamp['build_version']}; metadata: {stamp_dir}", flush=True)
    binaries = ["codex", "codex-code-mode-host", "codex-exec-server"]
    if sys.platform.startswith("linux"):
        binaries.append("bwrap")
    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--release",
            *(argument for name in binaries for argument in ("--bin", name)),
            *arguments,
        ],
        cwd=ROOT / "codex-rs",
        env=environment,
        check=True,
    )
    binary = target / "release" / ("codex.exe" if os.name == "nt" else "codex")
    companions = [
        binary.with_name(name + (".exe" if os.name == "nt" else ""))
        for name in binaries[1:]
    ]
    for companion in companions:
        if not companion.is_file():
            raise RuntimeError(f"required native companion is missing: {companion}")
    version = subprocess.check_output([str(binary), "--version"], text=True).strip()
    if version.split()[-1] != stamp["build_version"]:
        raise RuntimeError(
            f"built executable reported an unexpected version: {version}"
        )
    for companion in companions:
        subprocess.run(
            [str(companion), "--version" if companion.name == "bwrap" else "--help"],
            check=True,
            capture_output=True,
        )
    with counter_lock(output / ".publish.lock"):
        publish(output, stamp_dir, binary, companions, version)
    return 0


def publish(output, stamp_dir, binary, companions, version):
    # Freeze the verified file: future Cargo attempts may replace their output.
    published = stamp_dir / binary.name
    shutil.copy2(binary, published)
    for companion in companions:
        shutil.copy2(companion, stamp_dir / companion.name)
    runtime = output / "runtime"
    runtime.mkdir(exist_ok=True)
    destination = runtime / binary.name
    if destination.exists() and not destination.is_symlink():
        raise RuntimeError(f"refusing to replace an unrelated file: {destination}")
    previous = destination.resolve().parent if destination.is_symlink() else None
    with tempfile.TemporaryDirectory(prefix=".publish.", dir=runtime) as temporary:
        link = Path(temporary) / binary.name
        link.symlink_to(published)
        link.replace(destination)
    print(f"Verified {version}: {published}; runtime: {destination}.")
    print("Running Codex sessions were not restarted.")
    try:
        prune_releases(output, previous)
    except (OSError, ValueError) as error:
        print(f"Release cleanup skipped: {error}", file=sys.stderr)


if __name__ == "__main__":
    sys.exit(main())
