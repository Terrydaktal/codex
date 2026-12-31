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
pub(crate) enum ViewerOrigin {
    Native { session: u32, viewer: u64 },
    Interrupt { pid: u32, created: u64 },
    Submit { pid: u32, created: u64 },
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
static CHECK: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn note_activity() {
    if is_active() {
        CHECK.notify_one();
    }
}

enum Registration {
    Ready,
    Retry,
    Unsupported,
}

tokio::task_local! {
    pub(crate) static QUIT_ORIGIN: Option<ViewerOrigin>;
}

impl Pane {
    async fn tmux(&self, arguments: &[&str]) -> Option<Output> {
        let mut command = tokio::process::Command::new("tmux");
        command
            .kill_on_drop(/*kill_on_drop*/ true)
            .arg("-S")
            .arg(&self.socket)
            .arg("-N")
            .args(arguments);
        tokio::time::timeout(Duration::from_secs(2), command.output())
            .await
            .ok()?
            .ok()
    }

    async fn publish(&self) -> Registration {
        let token = format!("codex-{}", self.cookie);
        // One tmux command group: a failed foreground/PID check must stop
        // both writes, including when this pane has already been respawned.
        let reply = self
            .tmux(&[
                "pane-viewer-quit",
                "-r",
                "-t",
                &self.pane,
                &self.cookie,
                &std::process::id().to_string(),
                ";",
                "set-option",
                "-p",
                "-t",
                &self.pane,
                "@agent-control",
                &token,
                ";",
                "set-option",
                "-p",
                "-t",
                &self.pane,
                "@agent-submit",
                &token,
            ])
            .await;
        match reply {
            Some(reply) if reply.status.success() && reply.stdout == b"ready\n" => {
                Registration::Ready
            }
            Some(reply)
                if !reply.status.success()
                    && String::from_utf8_lossy(&reply.stderr)
                        .contains("unknown command: pane-viewer-quit") =>
            {
                Registration::Unsupported
            }
            _ => Registration::Retry,
        }
    }

    async fn registered(&self) -> bool {
        let expected = format!(
            "{}:codex-{}:codex-{}\n",
            std::process::id(),
            self.cookie,
            self.cookie
        );
        self.tmux(&[
            "display-message",
            "-p",
            "-t",
            &self.pane,
            "#{pane_pid}:#{@agent-control}:#{@agent-submit}",
        ])
        .await
        .is_some_and(|reply| reply.status.success() && reply.stdout == expected.as_bytes())
    }

    async fn maintain(&self, mut state: Registration) {
        let mut delay = Duration::from_millis(250);
        loop {
            match state {
                Registration::Ready => {
                    delay = Duration::from_millis(250);
                    // Coalesce typing and focus events. Idle panes still recover
                    // without a client reattaching or a key reaching the editor.
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let _ = tokio::time::timeout(Duration::from_secs(27), CHECK.notified()).await;
                    if self.registered().await {
                        continue;
                    }
                    tracing::warn!("restoring tmux viewer shortcuts");
                }
                Registration::Retry => {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(5));
                }
                Registration::Unsupported => return,
            }
            state = self.publish().await;
        }
    }

    // Resolve the original terminal, never the most recently active viewer.
    // A stale event must not detach somebody else or fall through to exit.
    async fn detach_viewer(&self, pid: u32, created: u64) -> Option<()> {
        let clients = self
            .tmux(&[
                "list-clients",
                "-F",
                "#{client_pid}:#{client_created}:#{pane_id}:#{client_tty}",
            ])
            .await?;
        if !clients.status.success() {
            return None;
        }
        let prefix = format!("{pid}:{created}:{}:", self.pane);
        let tty = std::str::from_utf8(&clients.stdout)
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))?;
        if !tty.starts_with("/dev/") {
            return None;
        }
        self.tmux(&["detach-client", "-t", tty])
            .await?
            .status
            .success()
            .then_some(())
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
        match pane.publish().await {
            Registration::Unsupported => ACTIVE.store(false, Ordering::Relaxed),
            state => {
                tokio::spawn(pane.maintain(state));
            }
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
    if let Some((kind, frame)) = text.split_once(":codex-") {
        let mut fields = frame.split(':');
        if fields.next()? != cookie {
            return None;
        }
        let pid = fields.next()?.parse().ok()?;
        let created = fields.next()?.parse().ok()?;
        if pid == 0 || created == 0 || fields.next().is_some() {
            return None;
        }
        return match kind {
            "agent-ctrl" => Some((
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                ViewerOrigin::Interrupt { pid, created },
            )),
            "agent-enter" => Some((
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                ViewerOrigin::Submit { pid, created },
            )),
            _ => None,
        };
    }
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
    (viewer != 0 && fields.next().is_none())
        .then_some((key, ViewerOrigin::Native { session, viewer }))
}

pub(crate) fn decode(text: &str) -> Option<(KeyEvent, ViewerOrigin)> {
    decode_frame(text, &PANE.get()?.cookie)
}

pub(crate) fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub(crate) fn is_clear_only(key: KeyEvent) -> bool {
    is_active()
        && crate::key_hint::normalize_key_parts(key.code, key.modifiers)
            == (
                KeyCode::Char('c'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            )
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
    let (session, viewer) = match origin {
        ViewerOrigin::Interrupt { pid, created } | ViewerOrigin::Submit { pid, created } => {
            return match pane.detach_viewer(pid, created).await {
                Some(()) => QuitDecision::Detached,
                None => QuitDecision::Unavailable,
            };
        }
        ViewerOrigin::Native { session, viewer } => (session, viewer),
    };
    match pane
        .tmux(&[
            "pane-viewer-quit",
            "-t",
            &pane.pane,
            &pane.cookie,
            &session.to_string(),
            &viewer.to_string(),
        ])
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
        let origin = ViewerOrigin::Native {
            session: 3,
            viewer: 7,
        };
        assert_eq!(
            decode_frame("agent-ctrl:codex-abc:7:42", "abc"),
            Some((
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
                ViewerOrigin::Interrupt {
                    pid: 7,
                    created: 42
                }
            ))
        );
        assert_eq!(
            decode_frame("agent-enter:codex-abc:7:42", "abc"),
            Some((
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                ViewerOrigin::Submit {
                    pid: 7,
                    created: 42
                }
            ))
        );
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
            "agent-ctrl:codex-wrong:7:42",
            "agent-ctrl:codex-abc:7:42:extra",
            "agent-enter:codex-wrong:7:42",
            "agent-enter:codex-abc:0:42",
            "agent-enter:codex-abc:7:42:extra",
            "agent-other:codex-abc:7:42",
            "tmux-quit:wrong:3:7:e",
            "tmux-quit:abc:3:0:c",
            "tmux-quit:abc:3:7:c:extra",
        ] {
            assert_eq!(decode_frame(text, "abc"), None);
        }
    }
}
