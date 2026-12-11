//! File attachments must own their bytes before an accepted message waits in a queue.

use super::*;
use crate::chatwidget::clipboard::ClipboardPasteContext;
use crate::clipboard_paste::MAX_CLIPBOARD_IMAGE_DATA_URL_BYTES;
use crate::image_attachment::snapshot_image_file;
use base64::Engine;
use codex_app_server_protocol::ImageReference;
use pretty_assertions::assert_eq;
use std::path::Path;

fn png_bytes(pixel: [u8; 4]) -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(/*width*/ 2, /*height*/ 1, image::Rgba(pixel))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    png.into_inner()
}

fn image_url(bytes: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("data:image/png;base64,{encoded}")
}

fn paste_file(chat: &mut ChatWidget, path: &Path) {
    chat.clipboard_image_paster = Some(|| {
        Err(PasteImageError::NoImage(
            "test has no clipboard image".into(),
        ))
    });
    chat.handle_paste(path.to_string_lossy().into_owned());
}

fn expected_inputs(urls: Vec<String>, text: &str) -> Vec<UserInput> {
    let mut items: Vec<_> = urls
        .into_iter()
        .map(|url| UserInput::Image {
            image: ImageReference::Inline { url },
            detail: None,
        })
        .collect();
    let elements: Vec<_> = text
        .match_indices("[Image #")
        .map(|(start, _)| {
            let end = start + text[start..].find(']').unwrap() + 1;
            TextElement::new((start..end).into(), Some(text[start..end].into()))
        })
        .collect();
    items.push(UserInput::Text {
        text: text.into(),
        text_elements: app_server_text_elements(&elements),
    });
    items
}

#[tokio::test]
async fn file_image_queued_before_session_survives_source_deletion() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("queued.png");
    let bytes = png_bytes([10, 20, 30, 255]);
    std::fs::write(&path, &bytes).unwrap();
    chat.set_queue_submissions_until_session_configured(/*queue*/ true);
    paste_file(&mut chat, &path);
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    assert_no_submit_op(&mut op_rx);
    std::fs::remove_file(&path).unwrap();

    chat.thread_id = Some(ThreadId::new());
    chat.maybe_send_next_queued_input();

    let Op::UserTurn { items, .. } = next_submit_op(&mut op_rx) else {
        panic!("expected the queued file image");
    };
    assert_eq!(
        items,
        expected_inputs(vec![image_url(&bytes)], "[Image #1]")
    );
}

#[tokio::test]
async fn file_image_snapshots_keep_distinct_bytes_when_the_same_path_is_replaced() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reused.png");
    let first = png_bytes([255, 0, 0, 255]);
    let second = png_bytes([0, 0, 255, 255]);
    std::fs::write(&path, &first).unwrap();
    paste_file(&mut chat, &path);
    std::fs::write(&path, &second).unwrap();
    paste_file(&mut chat, &path);
    std::fs::remove_file(&path).unwrap();
    chat.thread_id = Some(ThreadId::new());
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));

    let Op::UserTurn { items, .. } = next_submit_op(&mut op_rx) else {
        panic!("expected both captured file images");
    };
    assert_eq!(
        items,
        expected_inputs(
            vec![image_url(&first), image_url(&second)],
            "[Image #1] [Image #2]"
        )
    );
}

#[tokio::test]
async fn file_image_snapshot_survives_draft_handoff_and_stays_inline() {
    let (mut source, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("draft.png");
    let bytes = png_bytes([10, 20, 30, 255]);
    std::fs::write(&path, &bytes).unwrap();
    source.insert_str("before ");
    paste_file(&mut source, &path);
    source.insert_str("after");
    let draft = source.bottom_pane.composer_draft_snapshot();
    std::fs::remove_file(&path).unwrap();

    let (mut restored, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let mut draft = Some(draft);
    let mut confirmed = false;
    restored.restore_startup_input_when_ready(&mut draft, &mut confirmed);
    assert_eq!(restored.remote_image_urls(), vec![image_url(&bytes)]);
    assert_chatwidget_snapshot!(
        "file_image_inline_draft",
        normalize_snapshot_paths(render_bottom_popup(&restored, /*width*/ 80))
    );
    restored.thread_id = Some(ThreadId::new());
    restored.handle_key_event(KeyEvent::from(KeyCode::Enter));

    let Op::UserTurn { items, .. } = next_submit_op(&mut op_rx) else {
        panic!("expected the restored file image");
    };
    assert_eq!(
        items,
        expected_inputs(vec![image_url(&bytes)], "before [Image #1] after")
    );
}

#[tokio::test]
async fn file_image_queued_during_turn_survives_source_deletion() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("during-turn.png");
    let bytes = png_bytes([10, 20, 30, 255]);
    std::fs::write(&path, &bytes).unwrap();
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "original-turn");
    paste_file(&mut chat, &path);
    chat.handle_key_event(KeyEvent::from(KeyCode::Tab));
    assert_no_submit_op(&mut op_rx);
    std::fs::remove_file(&path).unwrap();

    handle_turn_completed(&mut chat, "original-turn", /*duration_ms*/ None);

    let Op::UserTurn { items, .. } = next_submit_op(&mut op_rx) else {
        panic!("expected the queued follow-up image");
    };
    assert_eq!(
        items,
        expected_inputs(vec![image_url(&bytes)], "[Image #1]")
    );
}

#[tokio::test]
async fn file_image_initial_prompt_captures_bytes_before_startup_queueing() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("initial.png");
    let bytes = png_bytes([10, 20, 30, 255]);
    std::fs::write(&path, &bytes).unwrap();
    chat.initial_user_message =
        create_initial_user_message(Some("inspect".into()), vec![path.clone()], Vec::new())
            .unwrap();
    std::fs::remove_file(&path).unwrap();
    chat.thread_id = Some(ThreadId::new());

    chat.submit_initial_user_message_if_pending();

    let Op::UserTurn { items, .. } = next_submit_op(&mut op_rx) else {
        panic!("expected the captured CLI image");
    };
    assert_eq!(items, expected_inputs(vec![image_url(&bytes)], "inspect"));
}

#[tokio::test]
async fn file_image_snapshot_mixes_with_clipboard_bytes_in_a_queued_message() {
    let (mut chat, _rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("mixed.png");
    let file_bytes = png_bytes([255, 0, 0, 255]);
    let clipboard_bytes = png_bytes([0, 255, 0, 255]);
    std::fs::write(&path, &file_bytes).unwrap();
    chat.thread_id = Some(ThreadId::new());
    handle_turn_started(&mut chat, "original-turn");
    paste_file(&mut chat, &path);
    chat.clipboard_image_paster = Some(|| {
        Ok((
            image_url(&png_bytes([0, 255, 0, 255])),
            PastedImageInfo {
                width: 2,
                height: 1,
                encoded_format: crate::clipboard_paste::EncodedImageFormat::Png,
            },
        ))
    });
    chat.paste_image(ClipboardPasteContext::Composer, /*text_fallback*/ None)
        .expect("clipboard image");
    chat.handle_key_event(KeyEvent::from(KeyCode::Tab));
    std::fs::remove_file(&path).unwrap();

    handle_turn_completed(&mut chat, "original-turn", /*duration_ms*/ None);

    let Op::UserTurn { items, .. } = next_submit_op(&mut op_rx) else {
        panic!("expected the mixed queued attachments");
    };
    assert_eq!(
        items,
        expected_inputs(
            vec![image_url(&file_bytes), image_url(&clipboard_bytes)],
            "[Image #1] [Image #2]"
        )
    );
}

#[tokio::test]
async fn file_image_over_transport_limit_preserves_the_draft_and_reports_failure() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("oversized.png");
    std::fs::write(&path, png_bytes([10, 20, 30, 255])).unwrap();
    std::fs::OpenOptions::new()
        .write(/*write*/ true)
        .open(&path)
        .unwrap()
        .set_len(MAX_CLIPBOARD_IMAGE_DATA_URL_BYTES as u64)
        .unwrap();
    chat.insert_str("keep this draft");
    drain_insert_history(&mut rx);

    paste_file(&mut chat, &path);

    assert_eq!(chat.bottom_pane.composer_text(), "keep this draft");
    assert!(chat.remote_image_urls().is_empty());
    assert!(chat.bottom_pane.composer_local_images().is_empty());
    assert!(
        drain_insert_history(&mut rx)
            .into_iter()
            .flatten()
            .any(|line| line.to_string().contains("32 MiB transport limit"))
    );
}

#[test]
fn file_image_snapshot_budget_counts_the_data_url_prefix_and_padding() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("budget.png");
    let bytes = png_bytes([10, 20, 30, 255]);
    std::fs::write(&path, &bytes).unwrap();
    let expected = image_url(&bytes);

    assert_eq!(
        snapshot_image_file(&path, expected.len()).unwrap(),
        expected
    );
    assert!(snapshot_image_file(&path, expected.len() - 1).is_err());
}
