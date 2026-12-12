//! Relaunch through the same installation path after the TUI and runtime shut down.

use anyhow::Context;
use clap::ValueEnum;
use codex_tui::Cli;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

const REMOTE_CONTROL_DISABLED: &str = "CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED";

pub(crate) struct Launcher {
    pub(crate) executable: Option<PathBuf>,
    path: Option<OsString>,
    terminal_resume_token: Option<OsString>,
    remote_control_disabled: bool,
}

impl Launcher {
    pub(crate) fn capture(
        terminal_resume_token: Option<&str>,
        remote_control_disabled: bool,
    ) -> Self {
        let path = std::env::var_os("PATH");
        let executable = std::env::current_exe().ok().map(|running| {
            match (std::env::args_os().next(), std::env::current_dir()) {
                (Some(argv0), Ok(cwd)) => launch_path(&running, &argv0, path.as_deref(), &cwd),
                _ => running,
            }
        });
        Self {
            executable,
            path,
            terminal_resume_token: terminal_resume_token.map(OsString::from),
            remote_control_disabled,
        }
    }

    pub(crate) fn run(self, restart: Relaunch) -> anyhow::Result<()> {
        let hint = || {
            restart.thread_id.as_deref().map_or_else(
                || "Could not restart Codex".to_owned(),
                |id| {
                    format!(
                        "Could not restart Codex; resume the saved chat with `codex resume {id}`"
                    )
                },
            )
        };
        let executable = self.executable.with_context(hint)?;
        let mut command = Command::new(executable);
        command.args(&restart.args);
        // arg0 dispatch may have prepended temporary aliases. Start with the original PATH.
        match self.path {
            Some(path) => command.env("PATH", path),
            None => command.env_remove("PATH"),
        };
        if let Some(token) = self.terminal_resume_token {
            command.env(codex_arg0::TERMINAL_RESUME_TOKEN_ENV, token);
        }
        if self.remote_control_disabled {
            command.env(REMOTE_CONTROL_DISABLED, "1");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            Err(command.exec()).with_context(hint)
        }
        #[cfg(not(unix))]
        {
            let status = command.status().with_context(hint)?;
            if !status.success() {
                crate::exit_status::handle_exit_status(status);
            }
            Ok(())
        }
    }
}

fn launch_path(running: &Path, argv0: &OsStr, path: Option<&OsStr>, cwd: &Path) -> PathBuf {
    // Resolve using startup PATH and cwd; never let a later workspace influence executable lookup.
    // Compare the targets, but keep the original path so an installed symlink can be retargeted.
    let running = running
        .canonicalize()
        .unwrap_or_else(|_| running.to_path_buf());
    [argv0, OsStr::new("codex")]
        .into_iter()
        .filter_map(|name| which::which_in(name, path, cwd).ok())
        .filter(|candidate| {
            candidate
                .canonicalize()
                .is_ok_and(|target| target == running)
        })
        .find(|candidate| candidate != &running)
        .unwrap_or(running)
}

pub(crate) struct Relaunch {
    pub(crate) thread_id: Option<String>,
    pub(crate) args: Vec<OsString>,
}

pub(crate) struct LaunchOptions {
    flags: Vec<OsString>,
    fresh_model: Option<String>,
}

impl LaunchOptions {
    pub(crate) fn from_cli(cli: &Cli) -> Self {
        // Retain explicit launch flags, without copying an initial prompt, attachments,
        // one-time fork/worktree selection, or the model override of a saved conversation.
        let mut flags = Vec::new();
        for (enabled, flag) in [
            (true, "--no-daemon"),
            (cli.strict_config, "--strict-config"),
            (cli.web_search, "--search"),
            (cli.no_alt_screen, "--no-alt-screen"),
            (cli.oss, "--oss"),
            (cli.auto_review, "--approve-for-me"),
            (
                cli.dangerously_bypass_approvals_and_sandbox,
                "--dangerously-bypass-approvals-and-sandbox",
            ),
            (cli.bypass_hook_trust, "--dangerously-bypass-hook-trust"),
        ] {
            if enabled {
                flags.push(flag.into());
            }
        }
        let mut add = |name: &str, value: &OsStr| {
            flags.extend([OsString::from(name), value.to_os_string()]);
        };
        if let Some(provider) = &cli.oss_provider {
            add("--local-provider", OsStr::new(provider));
        }
        if let Some(profile) = &cli.config_profile_v2 {
            add("--profile", OsStr::new(profile.as_str()));
        }
        if let Some(mode) = cli.sandbox_mode.and_then(|mode| mode.to_possible_value()) {
            add("--sandbox", OsStr::new(mode.get_name()));
        }
        if let Some(mode) = cli
            .approval_policy
            .and_then(|mode| mode.to_possible_value())
        {
            add("--ask-for-approval", OsStr::new(mode.get_name()));
        }
        for dir in &cli.add_dir {
            add("--add-dir", dir.as_os_str());
        }
        for value in &cli.config_overrides.raw_overrides {
            add("--config", OsStr::new(value));
        }
        Self {
            flags,
            fresh_model: cli.model.clone(),
        }
    }

    pub(crate) fn with_target(self, thread_id: Option<String>, cwd: PathBuf) -> Relaunch {
        let mut args = self.flags;
        args.extend([OsString::from("--cd"), cwd.into_os_string()]);
        if let Some(id) = thread_id.as_deref() {
            args.extend(["resume".into(), id.into()]);
        } else if let Some(model) = self.fresh_model {
            args.extend(["--model".into(), model.into()]);
        }
        Relaunch { thread_id, args }
    }
}

#[cfg(test)]
#[path = "restart_tests.rs"]
mod tests;
