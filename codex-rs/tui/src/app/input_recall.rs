//! Keep pending-input recall off the UI loop and route confirmations to the original thread.

use super::*;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::TurnRecallInputParams;
use codex_app_server_protocol::TurnRecallInputResponse;

impl App {
    pub(super) fn recall_pending_input(
        &mut self,
        app_server: &AppServerSession,
        thread_id: ThreadId,
        turn_id: String,
        client_id: String,
    ) {
        let request_handle = app_server.request_handle();
        let app_event_tx = self.app_event_tx.clone();
        tokio::spawn(async move {
            let request = request_handle.request_typed::<TurnRecallInputResponse>(
                ClientRequest::TurnRecallInput {
                    request_id: RequestId::String(format!("recall-{}", Uuid::new_v4())),
                    params: TurnRecallInputParams {
                        thread_id: thread_id.to_string(),
                        expected_turn_id: turn_id,
                        client_user_message_id: client_id.clone(),
                    },
                },
            );
            let result = match tokio::time::timeout(Duration::from_secs(/*secs*/ 10), request).await
            {
                Ok(result) => result
                    .map(|response| response.recalled)
                    .map_err(|error| error.to_string()),
                Err(_) => Err("the server did not confirm recall within 10 seconds".to_string()),
            };
            app_event_tx.send(AppEvent::PendingInputRecalled {
                thread_id,
                client_id,
                result,
            });
        });
    }

    pub(super) async fn finish_pending_input_recall(
        &mut self,
        thread_id: ThreadId,
        client_id: String,
        result: Result<bool, String>,
    ) {
        if self.chat_widget.thread_id() == Some(thread_id) {
            self.chat_widget
                .finish_pending_input_recall(&client_id, result);
        } else {
            let recalled = matches!(result, Ok(true));
            if let Some(input) = self.agents_overview.input_states.get_mut(&thread_id) {
                input.finish_pending_input_recall(&client_id, recalled);
            }
            if let Some(channel) = self.threads.thread_event_channels.get(&thread_id)
                && let Some(input) = channel.store.lock().await.input_state.as_mut()
            {
                input.finish_pending_input_recall(&client_id, recalled);
            }
        }
    }
}
