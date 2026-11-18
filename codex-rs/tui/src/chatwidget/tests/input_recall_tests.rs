use super::*;
use pretty_assertions::assert_eq;
use std::collections::VecDeque;

#[tokio::test]
async fn shift_left_recalls_latest_enter_only_after_server_confirmation() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let thread_id = ThreadId::new();
    chat.thread_id = Some(thread_id);
    handle_turn_started(&mut chat, "running-turn");
    for text in ["keep pending", "accidental Enter"] {
        chat.bottom_pane
            .set_composer_text(text.to_string(), Vec::new(), Vec::new());
        chat.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(next_submit_op(&mut op_rx), Op::UserTurn { .. }));
    }
    let client_id = chat
        .input_queue
        .pending_steers
        .back()
        .unwrap()
        .client_id
        .clone();
    while rx.try_recv().is_ok() {}
    chat.bottom_pane
        .set_composer_text("current draft".to_string(), Vec::new(), Vec::new());
    chat.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    let event = rx.try_recv().expect("recall request");
    assert!(matches!(event, AppEvent::RecallPendingInput {
        thread_id: id, turn_id, client_id: client
    } if id == thread_id && turn_id == "running-turn" && client == client_id));
    assert_eq!(chat.input_queue.pending_steers.len(), 2);
    assert_eq!(chat.bottom_pane.composer_text(), "current draft");
    // A repeated press must not race a second recall against the first.
    chat.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    assert!(rx.try_recv().is_err());

    chat.finish_pending_input_recall(&client_id, Ok(true));

    assert_eq!(
        chat.bottom_pane.composer_text(),
        "accidental Enter\ncurrent draft"
    );
    assert_eq!(chat.input_queue.pending_steers.len(), 1);
    assert_eq!(
        chat.input_queue.pending_steers[0].user_message.text,
        "keep pending"
    );
    assert!(chat.turn_lifecycle.agent_turn_running);
    assert_no_submit_op(&mut op_rx);
    assert_snapshot!(
        "recalled_enter_message_draft",
        render_bottom_popup(&chat, /*width*/ 80)
    );
}

#[tokio::test]
async fn failed_recall_keeps_input_and_draft_and_allows_retry() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "running-turn");
    let steer = pending_steer("pending");
    let client_id = steer.client_id.clone();
    chat.input_queue.pending_steers.push_back(steer.clone());
    chat.bottom_pane
        .set_composer_text("draft".to_string(), Vec::new(), Vec::new());
    for result in [Err("connection lost".to_string()), Ok(false)] {
        assert!(chat.recall_pending_input());
        chat.finish_pending_input_recall(&client_id, result);
        assert_eq!(
            chat.input_queue.pending_steers,
            VecDeque::from([steer.clone()])
        );
        assert_eq!(chat.bottom_pane.composer_text(), "draft");
        assert!(chat.input_queue.recall_in_flight.is_none());
    }
    assert_no_submit_op(&mut op_rx);
}

#[tokio::test]
async fn recall_preserves_images_and_can_be_deleted_or_queued_again() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "running-turn");
    let mut steer = pending_steer("[Image #1] look here");
    steer.user_message.remote_image_urls = vec!["data:image/png;base64,test".to_string()];
    let client_id = steer.client_id.clone();
    chat.input_queue.pending_steers.push_back(steer);
    assert!(chat.recall_pending_input());
    chat.finish_pending_input_recall(&client_id, Ok(true));
    assert_eq!(
        chat.bottom_pane.composer_draft_snapshot().remote_image_urls,
        vec!["data:image/png;base64,test".to_string()]
    );
    chat.handle_key_event(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(chat.input_queue.queued_user_messages.len(), 1);
    assert!(chat.input_queue.pending_steers.is_empty());
    assert_no_submit_op(&mut op_rx);
}

#[tokio::test]
async fn recalled_enter_text_can_be_deleted_without_sending_another_message() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "running-turn");
    let steer = pending_steer("accidental message");
    let client_id = steer.client_id.clone();
    chat.input_queue.pending_steers.push_back(steer);
    assert!(chat.recall_pending_input());
    chat.finish_pending_input_recall(&client_id, Ok(true));
    chat.handle_key_event(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert!(chat.bottom_pane.composer_is_empty());
    assert!(chat.input_queue.pending_steers.is_empty());
    assert_no_submit_op(&mut op_rx);
}

#[tokio::test]
async fn recalled_input_follows_its_thread_and_merges_the_saved_draft() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.input_queue.recovered_queue = true;
    chat.input_queue
        .pending_steers
        .push_back(pending_steer("pending"));
    chat.bottom_pane
        .set_composer_text("saved draft".to_string(), Vec::new(), Vec::new());
    let mut input = chat.capture_thread_input_state().unwrap();
    let client_id = input.pending_steers[0].client_id.clone();
    input.finish_pending_input_recall(&client_id, /*recalled*/ true);
    assert!(input.pending_steers.is_empty());
    assert!(!input.recovered_queue);
    assert_eq!(
        input.composer.as_ref().unwrap().text,
        "pending\nsaved draft"
    );
    let restored = input.clone();
    input.finish_pending_input_recall(&client_id, /*recalled*/ true);
    assert_eq!(input, restored);
}

#[tokio::test]
async fn outstanding_recall_is_not_resubmitted_when_restoring_a_completed_thread() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "running-turn");
    let steer = pending_steer("do not resend");
    let client_id = steer.client_id.clone();
    chat.input_queue.pending_steers.push_back(steer);
    chat.input_queue.recovered_queue = true;
    assert!(chat.recall_pending_input());
    let input = chat.capture_thread_input_state();
    chat.restore_thread_input_state(
        input,
        ThreadInputStateRestoreMode {
            preserve_in_flight_turn: false,
        },
    );
    assert!(chat.input_queue.queued_user_messages.is_empty());
    chat.finish_pending_input_recall(&client_id, Ok(true));
    assert_eq!(chat.bottom_pane.composer_text(), "do not resend");
    assert!(chat.input_queue.pending_steers.is_empty());
    assert!(!chat.input_queue.recovered_queue);
    assert_no_submit_op(&mut op_rx);
}

#[tokio::test]
async fn queue_edit_precedes_enter_recall_and_question_answers_are_not_recalled() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "running-turn");
    let mut answer = pending_steer("question answer");
    answer.source = UserMessageSource::QuestionAnswer;
    chat.input_queue.pending_steers.push_back(answer);
    chat.input_queue
        .queued_user_messages
        .push_back(UserMessage::from("Tab queue".to_string()).into());
    chat.handle_key_event(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    assert_eq!(chat.bottom_pane.composer_text(), "Tab queue");
    assert!(!chat.recall_pending_input());
    assert!(
        std::iter::from_fn(|| rx.try_recv().ok())
            .all(|event| !matches!(event, AppEvent::RecallPendingInput { .. }))
    );
}
