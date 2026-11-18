//! Embed the compilation target and optional native-fork build identity.

use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target = env::var("TARGET")?;
    println!("cargo:rustc-env=CODEX_BUILD_TARGET={target}");
    println!("cargo:rerun-if-changed=build.rs");
    for name in [
        "CODEX_BUILD_VERSION_FILE",
        "BUILD_COUNTER_FILE",
        "CODEX_PYTHON",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let manifest = env::var("CARGO_MANIFEST_DIR")?;
    let root = Path::new(&manifest)
        .parent()
        .and_then(Path::parent)
        .ok_or("build-info must be located inside codex-rs")?;
    // Hermetic upstream/Bazel builds retain their existing package stamping.
    if !root.join("FORK-VERSION").is_file() {
        return Ok(());
    }
    for name in [
        "FORK-BASE",
        "FORK-VERSION",
        "SOURCE-VERSION.json",
        "scripts",
    ] {
        let path = root.join(name);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    for entry in fs::read_dir(root.join("codex-rs"))? {
        let path = entry?.path();
        if path.file_name().is_some_and(|name| name != "target") {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    if let Ok(stamp) = env::var("CODEX_BUILD_VERSION_FILE") {
        println!("cargo:rerun-if-changed={stamp}");
    }
    if root.join(".git").exists() {
        for name in ["HEAD", "refs", "packed-refs", "index"] {
            let output = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["rev-parse", "--path-format=absolute", "--git-path", name])
                .output()?;
            if !output.status.success() {
                return Err("cannot locate Git metadata for fork versioning".into());
            }
            let path = String::from_utf8(output.stdout)?;
            if Path::new(path.trim()).exists() {
                println!("cargo:rerun-if-changed={}", path.trim());
            }
        }
    }
    let python = env::var("CODEX_PYTHON")
        .unwrap_or_else(|_| if cfg!(windows) { "python" } else { "python3" }.to_owned());
    let output = Command::new(python)
        .arg(root.join("scripts/fork_version.py"))
        .args(["cargo", "--root"])
        .arg(root)
        .arg("--output")
        .arg(env::var("OUT_DIR")?)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    print!("{}", String::from_utf8(output.stdout)?);
    Ok(())
}
