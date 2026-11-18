//! Recall is narrower than interruption: it cannot undo input already taken by a turn.

use super::*;
use codex_app_server_protocol::TurnRecallInputParams;
use codex_app_server_protocol::TurnRecallInputResponse;

impl TurnRequestProcessor {
    pub(crate) async fn turn_recall_input(
        &self,
        request_id: &ConnectionRequestId,
        params: TurnRecallInputParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        if params.expected_turn_id.trim().is_empty()
            || params.client_user_message_id.trim().is_empty()
        {
            return Err(invalid_request(
                "expectedTurnId and clientUserMessageId must not be empty",
            ));
        }
        let (_, thread) = self.load_thread(&params.thread_id).await?;
        self.ensure_direct_input_allowed(request_id, thread.as_ref())
            .await?;
        let recalled = thread
            .recall_pending_user_input(&params.expected_turn_id, &params.client_user_message_id)
            .await;
        Ok(Some(TurnRecallInputResponse { recalled }.into()))
    }
}
