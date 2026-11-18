//! Atomic recall of user input that a running turn has not consumed yet.

use super::*;

impl InputQueue {
    #[expect(
        clippy::await_holding_invalid_type,
        reason = "turn identity and removal must be atomic with pending-input consumption"
    )]
    pub(crate) async fn recall_user_input(
        &self,
        active_turn: &Mutex<Option<ActiveTurn>>,
        expected_turn_id: &str,
        client_id: &str,
    ) -> bool {
        let active = active_turn.lock().await;
        let Some(active) = active.as_ref().filter(|active| {
            active
                .task
                .as_ref()
                .is_some_and(|task| task.turn_context.sub_id == expected_turn_id)
        }) else {
            return false;
        };
        let mut state = active.turn_state.lock().await;
        let Some(index) = state.pending_input.items.iter().position(|input| {
            matches!(&input.input, TurnInput::UserInput { client_id: Some(id), .. } if id == client_id)
        }) else {
            return false;
        };
        state.pending_input.items.remove(index);
        true
    }
}
