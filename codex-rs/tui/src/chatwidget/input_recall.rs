//! Pending Enter messages remain visible until the server confirms atomic recall.
//! This never interrupts a turn or rewrites messages already accepted into history.

use super::*;
use std::collections::VecDeque;

fn take_recalled_message(
    steers: &mut VecDeque<PendingSteer>,
    client_id: &str,
) -> Option<UserMessage> {
    let index = steers
        .iter()
        .position(|steer| steer.client_id == client_id)?;
    let steer = steers.remove(index)?;
    Some(user_message_for_restore(
        steer.user_message,
        &steer.history_record,
    ))
}

impl ChatWidget {
    pub(super) fn recall_pending_input(&mut self) -> bool {
        if self.blocks_direct_input {
            return false;
        }
        if self.input_queue.recall_in_flight.is_some() {
            return true;
        }
        let Some(steer) = self
            .input_queue
            .pending_steers
            .iter()
            .rev()
            .find(|steer| steer.source == UserMessageSource::Prompt)
        else {
            return false;
        };
        let (Some(thread_id), Some(turn_id)) =
            (self.thread_id, self.turn_lifecycle.last_turn_id.clone())
        else {
            return false;
        };
        self.input_queue.recall_in_flight = Some(steer.client_id.clone());
        self.app_event_tx.send(AppEvent::RecallPendingInput {
            thread_id,
            turn_id,
            client_id: steer.client_id.clone(),
        });
        true
    }

    pub(crate) fn finish_pending_input_recall(
        &mut self,
        client_id: &str,
        result: Result<bool, String>,
    ) {
        let requested_here = self.input_queue.recall_in_flight.as_deref() == Some(client_id);
        if requested_here {
            self.input_queue.recall_in_flight = None;
        }
        match result {
            Ok(true) => {
                if let Some(message) = take_recalled_message(
                    &mut self.input_queue.pending_steers,
                    client_id,
                ) {
                    self.input_queue.recovered_queue &= self.input_queue.has_queued_follow_up_messages()
                        || !self.input_queue.pending_steers.is_empty();
                    self.restore_user_message_to_composer(message);
                    self.refresh_startup_recovery();
                    self.refresh_pending_input_preview();
                    self.request_redraw();
                }
            }
            Ok(false) if requested_here => self.add_info_message(
                "That message is no longer pending and cannot be recalled.".to_string(),
                /*hint*/ None,
            ),
            Err(error) if requested_here => self.add_error_message(format!(
                "Could not confirm message recall: {error}. The pending message was not removed locally."
            )),
            Ok(false) | Err(_) => {}
        }
    }
}

impl ThreadInputState {
    /// A background confirmation belongs to its original thread, even after navigation.
    pub(crate) fn finish_pending_input_recall(&mut self, client_id: &str, recalled: bool) {
        if self.recall_in_flight.as_deref() == Some(client_id) {
            self.recall_in_flight = None;
        }
        if !recalled {
            return;
        }
        let Some(message) = take_recalled_message(&mut self.pending_steers, client_id) else {
            return;
        };
        self.recovered_queue &= !self.queued_user_messages.is_empty()
            || !self.rejected_steers_queue.is_empty()
            || !self.pending_steers.is_empty();
        let draft = self.composer.take().unwrap_or_default();
        let mut messages = vec![message];
        if draft.has_content() {
            messages.push(UserMessage {
                text: draft.text,
                text_elements: draft.text_elements,
                local_images: draft.local_images,
                remote_image_urls: draft.remote_image_urls,
                mention_bindings: draft.mention_bindings,
            });
        }
        self.composer = Some(ThreadComposerState {
            pending_pastes: draft.pending_pastes,
            ..ChatWidget::composer_state_from_user_message(
                merge_user_messages(messages),
                Vec::new(),
            )
        });
    }
}
