//! An SSH-started pane can outlive its original client. Use the display restored
//! by tmux for this paste only, without mutating the multithreaded TUI's environment.

use super::MAX_CLIPBOARD_IMAGE_DATA_URL_BYTES;
use super::PasteImageError;
use crate::terminal_capabilities::clipboard_display_variable;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub(super) fn read(
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, PasteImageError> {
    read_with(deadline, cancel, codex_utils_path::system_executable)
}

fn read_with(
    deadline: Instant,
    cancel: &CancellationToken,
    executable: impl Fn(&str) -> Option<PathBuf>,
) -> Result<Vec<u8>, PasteImageError> {
    let command = image_command(
        |name| clipboard_display_variable(name, deadline),
        executable,
    )
    .ok_or_else(|| {
        PasteImageError::ClipboardUnavailable(
            "no local tmux display with wl-paste or xclip available".into(),
        )
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let png = runtime
        .block_on(super::wsl_image::read_command(
            command,
            deadline,
            cancel,
            MAX_CLIPBOARD_IMAGE_DATA_URL_BYTES as u64,
        ))?
        .ok_or_else(|| {
            PasteImageError::NoImage("could not read image/png from tmux display".into())
        })?;
    image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png)
        .into_dimensions()
        .map_err(|err| PasteImageError::ImageReadFailed(err.to_string()))?;
    Ok(png)
}

fn image_command(
    variable: impl Fn(&str) -> Option<String>,
    executable: impl Fn(&str) -> Option<PathBuf>,
) -> Option<Command> {
    if let Some(socket) = variable("WAYLAND_DISPLAY")
        && Path::new(&socket).file_name() == Some(socket.as_ref())
        && let Some(path) = executable("wl-paste")
    {
        let mut command = Command::new(path);
        command
            .env_remove("WAYLAND_SOCKET")
            .env("WAYLAND_DISPLAY", socket)
            .args(["--no-newline", "--type", "image/png"]);
        return Some(command);
    }
    // Never follow an SSH-forwarded or network X display from a different client.
    let display = variable("DISPLAY")?;
    let mut parts = display.strip_prefix(':')?.split('.');
    parts.next()?.parse::<u32>().ok()?;
    if let Some(screen) = parts.next() {
        screen.parse::<u32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
    }
    let mut command = Command::new(executable("xclip")?);
    command
        .env("DISPLAY", display)
        .env_remove("XAUTHORITY")
        .args(["-selection", "clipboard", "-out", "-target", "image/png"]);
    if let Some(auth) = variable("XAUTHORITY") {
        if !Path::new(&auth).is_absolute() {
            return None;
        }
        command.env("XAUTHORITY", auth);
    }
    Some(command)
}

#[cfg(test)]
#[path = "tmux_image_tests.rs"]
mod tests;
