use super::*;
use pretty_assertions::assert_eq;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

#[test]
fn ssh_pane_reads_png_using_the_reattached_display_only_in_the_helper() {
    const CHILD: &str = "CODEX_TEST_TMUX_PASTE_HOME";
    if let Some(home) = std::env::var_os(CHILD) {
        let home = Path::new(&home);
        assert!(crate::terminal_capabilities::needs_image_paste_worker());
        let png = read_with(
            Instant::now() + Duration::from_secs(3),
            &CancellationToken::new(),
            |name| {
                assert_eq!(name, "wl-paste");
                Some(home.join("wl-paste"))
            },
        )
        .unwrap();
        assert_eq!(png, std::fs::read(home.join("image.png")).unwrap());
        assert_eq!(std::env::var_os("WAYLAND_DISPLAY"), None);
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    image::RgbaImage::new(2, 1)
        .save(home.join("image.png"))
        .unwrap();
    for (name, script) in [
        (
            ".local/bin/tmux",
            r#"#!/bin/sh
[ "$*" = "-N show-environment -t %42 WAYLAND_DISPLAY" ] || exit 1
echo WAYLAND_DISPLAY=wayland-7
"#,
        ),
        (
            "wl-paste",
            r#"#!/bin/sh
[ "$WAYLAND_DISPLAY" = wayland-7 ] && [ "$*" = "--no-newline --type image/png" ] || exit 1
exec /bin/cat "$HOME/image.png"
"#,
        ),
    ] {
        let path = home.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env_clear()
        .env(CHILD, home)
        .env("HOME", home)
        .env("TMUX", "/tmp/test,123,0")
        .env("TMUX_PANE", "%42")
        .env("SSH_CONNECTION", "test")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn x11_uses_session_authority_and_rejects_forwarded_displays() {
    let command = |display: &str| {
        image_command(
            |name| match name {
                "DISPLAY" => Some(display.to_owned()),
                "XAUTHORITY" => Some("/run/user/1000/auth".into()),
                _ => None,
            },
            |name| Some(PathBuf::from(name)),
        )
    };
    assert!(command("localhost:10.0").is_none());
    let xclip = command(":0.1").unwrap();
    let cmd = xclip.as_std();
    assert_eq!(cmd.get_program(), "xclip");
    let env = cmd.get_envs().collect::<std::collections::HashMap<_, _>>();
    assert_eq!(env[std::ffi::OsStr::new("DISPLAY")], Some(":0.1".as_ref()));
    assert_eq!(
        env[std::ffi::OsStr::new("XAUTHORITY")],
        Some("/run/user/1000/auth".as_ref())
    );
}
