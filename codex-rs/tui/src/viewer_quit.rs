//! Keep explicit quits local to their viewer in an opted-in automatic tmux pane.

use crate::app_event::AppEvent;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use std::ffi::OsString;
use std::process::Output;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerOrigin {
    session: u32,
    viewer: u64,
}

pub(crate) enum QuitDecision {
    Detached,
    LastViewer,
    Unavailable,
}

struct Pane {
    socket: OsString,
    pane: String,
    cookie: String,
}

static PANE: OnceLock<Pane> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

tokio::task_local! {
    pub(crate) static QUIT_ORIGIN: Option<ViewerOrigin>;
}

impl Pane {
    async fn command(&self, register: bool, arguments: &[String]) -> Option<Output> {
        let mut command = tokio::process::Command::new("tmux");
        command
            .kill_on_drop(/*kill_on_drop*/ true)
            .arg("-S")
            .arg(&self.socket)
            .arg("-N")
            .arg("pane-viewer-quit");
        if register {
            command.arg("-r");
        }
        command
            .args(["-t", &self.pane, &self.cookie])
            .args(arguments);
        tokio::time::timeout(Duration::from_secs(2), command.output())
            .await
            .ok()?
            .ok()
    }
}

pub(crate) async fn register() {
    if std::env::var_os("CODEX_TMUX_VIEWER_QUIT").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let Some((socket, pane)) = pane_location() else {
        return;
    };
    if PANE
        .set(Pane {
            socket,
            pane,
            cookie: uuid::Uuid::new_v4().simple().to_string(),
        })
        .is_err()
    {
        return;
    }
    // Only an older, incompatible server can restore the original global quit.
    // A missing or delayed reply from a capable server cannot authorize a quit.
    ACTIVE.store(true, Ordering::Relaxed);
    if let Some(pane) = PANE.get() {
        match pane.command(true, &[std::process::id().to_string()]).await {
            Some(reply) if reply.status.success() && reply.stdout == b"ready\n" => {}
            Some(reply)
                if !reply.status.success()
                    && String::from_utf8_lossy(&reply.stderr)
                        .contains("unknown command: pane-viewer-quit") =>
            {
                ACTIVE.store(false, Ordering::Relaxed);
            }
            _ => tracing::warn!("tmux viewer quit registration did not complete"),
        }
    }
}

#[cfg(unix)]
fn pane_location() -> Option<(OsString, String)> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::ffi::OsStringExt;

    let tmux = std::env::var_os("TMUX")?;
    let socket = tmux.as_bytes().rsplitn(3, |byte| *byte == b',').nth(2)?;
    let pane = std::env::var("TMUX_PANE").ok()?;
    pane.strip_prefix('%')?.parse::<u32>().ok()?;
    if socket.is_empty() {
        return None;
    }
    Some((OsString::from_vec(socket.to_vec()), pane))
}

#[cfg(not(unix))]
fn pane_location() -> Option<(OsString, String)> {
    None
}

fn decode_frame(text: &str, cookie: &str) -> Option<(KeyEvent, ViewerOrigin)> {
    let mut fields = text.strip_prefix("tmux-quit:")?.split(':');
    if fields.next()? != cookie {
        return None;
    }
    let session = fields.next()?.parse().ok()?;
    let viewer = fields.next()?.parse().ok()?;
    let key = match fields.next()? {
        "e" => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        "c" => KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        _ => return None,
    };
    (viewer != 0 && fields.next().is_none()).then_some((key, ViewerOrigin { session, viewer }))
}

pub(crate) fn decode(text: &str) -> Option<(KeyEvent, ViewerOrigin)> {
    decode_frame(text, &PANE.get()?.cookie)
}

pub(crate) fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub(crate) fn input_origin() -> Option<ViewerOrigin> {
    QUIT_ORIGIN.try_with(|origin| *origin).ok().flatten()
}

pub(crate) fn route(on_last: AppEvent) -> AppEvent {
    if !is_active() {
        return on_last;
    }
    AppEvent::ViewerQuit {
        origin: input_origin(),
        on_last: Box::new(on_last),
    }
}

pub(crate) async fn decide(origin: Option<ViewerOrigin>) -> QuitDecision {
    let (Some(pane), Some(origin)) = (PANE.get(), origin) else {
        return QuitDecision::Unavailable;
    };
    match pane
        .command(
            false,
            &[origin.session.to_string(), origin.viewer.to_string()],
        )
        .await
    {
        Some(reply) if reply.status.success() && reply.stdout == b"detached\n" => {
            QuitDecision::Detached
        }
        Some(reply) if reply.status.success() && reply.stdout == b"last\n" => {
            QuitDecision::LastViewer
        }
        _ => QuitDecision::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_registered_frames_supply_viewer_identity() {
        let origin = ViewerOrigin {
            session: 3,
            viewer: 7,
        };
        assert_eq!(
            decode_frame("tmux-quit:abc:3:7:e", "abc"),
            Some((KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), origin))
        );
        assert_eq!(
            decode_frame("tmux-quit:abc:3:7:c", "abc"),
            Some((
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                origin
            ))
        );
        for text in [
            "/exit",
            "tmux-quit:wrong:3:7:e",
            "tmux-quit:abc:3:0:c",
            "tmux-quit:abc:3:7:c:extra",
        ] {
            assert_eq!(decode_frame(text, "abc"), None);
        }
    }
}
