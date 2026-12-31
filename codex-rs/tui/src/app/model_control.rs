//! Local, session-only model control. No terminal input, prompts or config edits.

use super::App;
use crate::app_event::AppEvent;
use crate::app_server_session::AppServerSession;
use crate::app_server_session::ThreadParamsMode;
use codex_protocol::openai_models::MODEL_SPECIALTY_CYBER;
use codex_protocol::openai_models::ModelPreset;
use codex_protocol::openai_models::ReasoningEffort;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::SocketAddr;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::net::UnixStream;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Catalog,
    Set {
        thread: String,
        model: String,
        effort: ReasoningEffort,
    },
}

#[derive(Debug)]
pub(crate) struct Call {
    request: Request,
    reply: oneshot::Sender<Value>,
}

pub(super) fn listen(tx: UnboundedSender<AppEvent>) -> Option<AbortOnDropHandle<()>> {
    // Abstract sockets disappear with the listener, including after an abrupt exit.
    let name = format!("codex-model-v1-{}", std::process::id());
    let addr = SocketAddr::from_abstract_name(name).ok()?;
    let socket = std::os::unix::net::UnixListener::bind_addr(&addr)
        .inspect_err(|err| tracing::warn!("Model control unavailable: {err}"))
        .ok()?;
    socket.set_nonblocking(true).ok()?;
    let listener = UnixListener::from_std(socket).ok()?;
    Some(AbortOnDropHandle::new(tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = timeout(Duration::from_secs(6), serve(stream, &tx)).await;
        }
    })))
}

async fn serve(mut stream: UnixStream, tx: &UnboundedSender<AppEvent>) -> io::Result<()> {
    // SAFETY: geteuid has no preconditions.
    if stream.peer_cred()?.uid() != unsafe { libc::geteuid() } {
        return Ok(());
    }
    let mut data = Vec::new();
    timeout(
        Duration::from_secs(1),
        (&mut stream).take(4097).read_to_end(&mut data),
    )
    .await??;
    if data.len() > 4096 {
        return Ok(());
    }
    let request = serde_json::from_slice(&data)?;
    let (reply, response) = oneshot::channel();
    if tx
        .send(AppEvent::ModelControl(Call { request, reply }))
        .is_ok()
        && let Ok(value) = response.await
    {
        stream.write_all(&serde_json::to_vec(&value)?).await?;
    }
    Ok(())
}

fn efforts(model: &ModelPreset) -> Vec<&ReasoningEffort> {
    if model.supported_reasoning_efforts.is_empty() {
        vec![&model.default_reasoning_effort]
    } else {
        model
            .supported_reasoning_efforts
            .iter()
            .map(|item| &item.effort)
            .collect()
    }
}

impl App {
    pub(super) async fn handle_model_control(&mut self, server: &mut AppServerSession, call: Call) {
        // Do not process a queued request after the listener timed out.
        if call.reply.is_closed() {
            return;
        }
        let value = self
            .model_control(server, call.request)
            .await
            .unwrap_or_else(|error| json!({"error": error}));
        let _ = call.reply.send(value);
    }

    async fn model_control(
        &mut self,
        server: &mut AppServerSession,
        request: Request,
    ) -> Result<Value, &'static str> {
        let thread = self
            .active_thread_id()
            .filter(|id| Some(*id) == self.chat_widget.thread_id())
            .ok_or("No active conversation")?
            .to_string();
        if self.reconnect.offline
            || server.thread_params_mode() == ThreadParamsMode::Cloud
            || self.chat_widget.model_picker_unavailable().is_some()
            || self.chat_widget.restrict_model_picker_to_luna_reserve()
        {
            return Err("Session model selection is unavailable");
        }
        // Only regular picker choices: switching must never change permissions.
        let mut available = self.model_catalog.models().iter().filter(|preset| {
            preset.show_in_picker
                && preset.model != crate::model_catalog::LUNA_RESERVE_MODEL
                && preset.model_specialty.as_deref() != Some(MODEL_SPECIALTY_CYBER)
        });
        let Request::Set {
            thread: expected,
            model,
            effort,
        } = request
        else {
            let models = available
                .map(|preset| {
                    json!({
                        "id": preset.model, "label": preset.display_name, "efforts": efforts(preset)
                    })
                })
                .collect::<Vec<_>>();
            return Ok(json!({
                "thread": thread, "models": models, "model": self.chat_widget.current_model(),
                "effort": self.chat_widget.current_reasoning_effort(),
                "running": self.chat_widget.is_user_turn_pending_or_running()
            }));
        };
        if thread != expected {
            return Err("Conversation changed since preview");
        }
        if !available.any(|preset| preset.model == model && efforts(preset).contains(&&effort)) {
            return Err("Model or reasoning level is no longer available");
        }
        if self.chat_widget.current_model() == model
            && self.chat_widget.current_reasoning_effort().as_ref() == Some(&effort)
        {
            return Ok(json!({"status":"unchanged"}));
        }
        // Same future-turn settings path as /model. Do not touch the input queue.
        self.select_session_model(server, model.clone(), Some(effort.clone()), None)
            .await;
        if self.chat_widget.current_model() != model
            || self.chat_widget.current_reasoning_effort() != Some(effort)
        {
            return Err("Codex did not accept the selection");
        }
        Ok(json!({"status":"changed"}))
    }
}
