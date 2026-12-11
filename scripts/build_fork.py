#!/usr/bin/env python3
"""Build and verify a native release before publishing build/runtime/codex."""

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from fork_version import ROOT, reserve


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, usage="%(prog)s [-- CARGO_OPTIONS]"
    )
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
    output = ROOT / "build"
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
    with tempfile.TemporaryDirectory(prefix=".publish.", dir=runtime) as temporary:
        link = Path(temporary) / binary.name
        link.symlink_to(published)
        link.replace(destination)
    print(f"Verified {version}: {published}; runtime: {destination}.")
    print("Running Codex sessions were not restarted.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
