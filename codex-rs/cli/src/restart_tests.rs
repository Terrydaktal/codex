use super::*;
use crate::Subcommand;
use clap::Parser;

#[test]
fn restart_reparses_without_an_initial_prompt_or_a_new_fork() {
    let mut cli = Cli::try_parse_from([
        "codex",
        "--dangerously-bypass-approvals-and-sandbox",
        "--no-alt-screen",
        "--model",
        "old-model",
        "old prompt",
    ])
    .unwrap();
    cli.images.push(PathBuf::from("old-image.png"));
    cli.fork_last = true;
    cli.config_overrides
        .raw_overrides
        .push("tui.animations=false".into());
    let cwd = std::env::current_dir().unwrap().join("path with spaces");
    let id = "019ce4a3-185e-70b1-abdd-4dec5f3e4b54";
    let restart = LaunchOptions::from_cli(&cli).with_target(Some(id.to_owned()), cwd.clone());
    let parsed = crate::config_override_args::try_parse_from(
        std::iter::once(OsString::from("codex")).chain(restart.args),
    )
    .unwrap();

    let Some(Subcommand::Resume(resume)) = parsed.subcommand else {
        panic!("restart must resume the exact saved conversation");
    };
    assert_eq!(resume.session_id.as_deref(), Some(id));
    assert!(!resume.last);
    assert_eq!(parsed.interactive.cwd.as_ref(), Some(&cwd));
    assert!(parsed.interactive.no_daemon);
    assert!(parsed.interactive.no_alt_screen);
    assert!(parsed.interactive.dangerously_bypass_approvals_and_sandbox);
    assert!(parsed.interactive.prompt.is_none());
    assert!(parsed.interactive.images.is_empty());
    assert!(parsed.interactive.model.is_none());
    assert_eq!(
        parsed.config_overrides.raw_overrides,
        ["tui.animations=false"]
    );
}

#[cfg(unix)]
#[test]
fn restart_follows_the_retargeted_launcher() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("previous-build");
    let new = dir.path().join("new-build");
    for (file, output) in [(&old, "old"), (&new, "new")] {
        std::fs::write(file, format!("#!/bin/sh\nprintf '%s' {output}\n")).unwrap();
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let symlink_path = dir.path().join("codex");
    symlink(&old, &symlink_path).unwrap();
    let captured = launch_path(
        &old,
        OsStr::new("codex"),
        Some(dir.path().as_os_str()),
        dir.path(),
    );
    assert_eq!(captured, symlink_path);

    let replacement = dir.path().join("replacement");
    symlink(&new, &replacement).unwrap();
    std::fs::rename(replacement, symlink_path).unwrap();
    assert_eq!(Command::new(captured).output().unwrap().stdout, b"new");
    // An unrelated PATH entry must not hijack a direct binary launch.
    assert_eq!(
        launch_path(
            &old,
            old.as_os_str(),
            Some(dir.path().as_os_str()),
            dir.path()
        ),
        old.canonicalize().unwrap(),
    );
}
