//! Cover shared probing, session targeting, and conservative behavior for unknown mouse settings.

use super::*;
use pretty_assertions::assert_eq;

fn options_for_installation(
    pane: Option<&str>,
    home: Option<&Path>,
    system: impl FnOnce() -> Option<PathBuf>,
) -> Options {
    let Some(mut command) = command_for_installation(home, system) else {
        return Options::default();
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    read_options(pane, |args| {
        command_stdout_before_deadline(command.args(args), deadline)
    })
}

#[cfg(unix)]
#[test]
fn completed_probe_returns_stdout() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "printf 'csi-u\\t0\\n'"]);

    assert_eq!(
        command_stdout_before_deadline(
            &mut command,
            Instant::now() + Duration::from_secs(/*secs*/ 5)
        ),
        Some(b"csi-u\t0\n".to_vec())
    );
}

#[cfg(unix)]
#[test]
fn hanging_probe_times_out_and_reaps_child() {
    let pid_file = tempfile::NamedTempFile::new().unwrap();
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "echo $$ > \"$1\"; exec /bin/sleep 30", "sh"])
        .arg(pid_file.path());
    let started = Instant::now();

    assert_eq!(
        command_stdout_before_deadline(
            &mut command,
            Instant::now() + Duration::from_secs(/*secs*/ 1)
        ),
        None
    );
    assert!(started.elapsed() < Duration::from_secs(/*secs*/ 3));
    let pid = std::fs::read_to_string(pid_file.path())
        .unwrap()
        .trim()
        .parse::<libc::pid_t>()
        .unwrap();
    assert_eq!(
        // SAFETY: signal 0 only checks whether this process still exists.
        unsafe {
            libc::kill(pid, /*sig*/ 0)
        },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[cfg(unix)]
#[test]
fn completed_probe_does_not_wait_for_descendant_holding_stdout() {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "sleep 30 & printf '%s\\tcsi-u\\t0\\n' \"$!\""]);
    let started = Instant::now();

    let output = command_stdout_before_deadline(
        &mut command,
        Instant::now() + Duration::from_secs(/*secs*/ 5),
    )
    .unwrap();
    let output = String::from_utf8(output).unwrap();
    let (pid, settings) = output.split_once('\t').unwrap();
    let pid = pid.parse::<libc::pid_t>().unwrap();
    // SAFETY: the child PID came directly from the test shell.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }

    assert_eq!(settings, "csi-u\t0\n");
    assert!(started.elapsed() < Duration::from_secs(/*secs*/ 2));
}

#[cfg(unix)]
fn write_tmux_probe(executable: &Path) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(
        executable,
        "#!/bin/sh\n[ \"$1\" = display-message ] && [ \"$3\" = -t ] && [ \"$4\" = %42 ] || exit 1\nprintf 'csi-u\\toff\\n'\n",
    )
    .expect("write installed tmux probe");
    std::fs::set_permissions(executable, std::fs::Permissions::from_mode(/*mode*/ 0o755))
        .expect("make tmux probe executable");
}

#[cfg(unix)]
#[test]
fn user_installed_tmux_symlink_probes_the_containing_pane_before_system_fallback() {
    let home = tempfile::tempdir().expect("user home");
    let build = tempfile::tempdir().expect("build outside user installation directory");
    let executable = build.path().join("tmux");
    write_tmux_probe(&executable);
    let local_bin = home.path().join(".local/bin");
    std::fs::create_dir_all(&local_bin).expect("user installation directory");
    std::os::unix::fs::symlink(&executable, local_bin.join("tmux")).expect("install tmux symlink");

    assert_eq!(
        options_for_installation(Some("%42"), Some(home.path()), || {
            panic!("a working user installation must take precedence over system tmux")
        }),
        Options {
            extended_keys_format: Some("csi-u".to_owned()),
            mouse_capture: MouseCapture::Disabled,
            kitty_image_base: None,
        },
    );
}

#[cfg(unix)]
#[test]
fn unavailable_user_installations_preserve_the_system_probe() {
    use std::os::unix::fs::PermissionsExt;

    #[derive(Debug)]
    enum Installation {
        Missing,
        Directory,
        NonExecutable,
        BrokenLink,
    }

    let installations = tempfile::tempdir().expect("installations");
    let system_tmux = installations.path().join("system-tmux");
    write_tmux_probe(&system_tmux);
    for installation in [
        Installation::Missing,
        Installation::Directory,
        Installation::NonExecutable,
        Installation::BrokenLink,
    ] {
        let home = installations.path().join(format!("{installation:?}"));
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).expect("user installation directory");
        let executable = local_bin.join("tmux");
        match installation {
            Installation::Directory => {
                std::fs::create_dir(&executable).expect("not an executable");
            }
            Installation::NonExecutable => {
                write_tmux_probe(&executable);
                std::fs::set_permissions(
                    &executable,
                    std::fs::Permissions::from_mode(/*mode*/ 0o644),
                )
                .expect("remove execute permission");
            }
            Installation::BrokenLink => {
                std::os::unix::fs::symlink(local_bin.join("absent"), &executable)
                    .expect("broken tmux symlink");
            }
            Installation::Missing => {}
        }
        let mut fallback_called = false;
        let options = options_for_installation(Some("%42"), Some(&home), || {
            fallback_called = true;
            Some(system_tmux.clone())
        });
        assert_eq!(
            (fallback_called, options),
            (
                true,
                Options {
                    extended_keys_format: Some("csi-u".to_owned()),
                    mouse_capture: MouseCapture::Disabled,
                    kitty_image_base: None,
                },
            ),
            "invalid user installation: {installation:?}",
        );
    }
}

#[test]
fn absent_or_relative_home_does_not_discover_a_workspace_helper() {
    for home in [None, Some(Path::new("relative-home"))] {
        let mut fallback_called = false;
        let options = options_for_installation(Some("%42"), home, || {
            fallback_called = true;
            None
        });
        assert_eq!((fallback_called, options), (true, Options::default()));
    }
}

#[test]
fn input_probe_targets_the_containing_pane_and_only_disables_confirmed_mouse_off() {
    for (mouse, mouse_capture) in [
        ("0", MouseCapture::Disabled),
        ("off", MouseCapture::Disabled),
        ("1", MouseCapture::Enabled),
        ("on", MouseCapture::Enabled),
        ("", MouseCapture::Enabled),
        ("unknown", MouseCapture::Enabled),
    ] {
        let mut calls = Vec::new();
        let options = read_options(Some("%42"), |args| {
            calls.push(args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
            Some(
                format!("csi-u\t{mouse}\tall\txterm-ghostty\tghostty 1.4.0\tRGB,title\n")
                    .into_bytes(),
            )
        });
        assert_eq!(
            options,
            Options {
                extended_keys_format: Some("csi-u".to_owned()),
                mouse_capture,
                kitty_image_base: Some(0x80_2a00),
            }
        );
        assert_eq!(
            calls,
            vec![vec!["display-message", "-p", "-t", "%42", OPTIONS_FORMAT,]]
        );
    }
}

#[test]
fn visible_only_passthrough_disables_kitty_previews() {
    let options = read_options(Some("%42"), |_| {
        Some(b"csi-u\ton\ton\txterm-ghostty\tghostty 1.4.0\tRGB,title\n".to_vec())
    });
    assert_eq!(options.kitty_image_base, None);
}

#[test]
fn keyboard_fallback_preserves_confirmed_mouse_policy_without_guessing_on_failure() {
    for (output, mouse_capture) in [
        (Some(b"\t0\n".to_vec()), MouseCapture::Disabled),
        (Some(b"\t\n".to_vec()), MouseCapture::Enabled),
        (Some(vec![0xff]), MouseCapture::Enabled),
        (None, MouseCapture::Enabled),
    ] {
        let mut calls = Vec::new();
        let options = read_options(/*pane*/ None, |args| {
            calls.push(args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
            if args[0] == "display-message" {
                output.clone()
            } else {
                Some(b"xterm\n".to_vec())
            }
        });
        assert_eq!(
            options,
            Options {
                extended_keys_format: Some("xterm".to_owned()),
                mouse_capture,
                ..Options::default()
            }
        );
        assert_eq!(
            calls,
            vec![
                vec!["display-message", "-p", OPTIONS_FORMAT],
                vec!["show-options", "-gqv", "extended-keys-format"],
            ]
        );
    }
    assert_eq!(read_options(Some("%42"), |_| None), Options::default());
}
