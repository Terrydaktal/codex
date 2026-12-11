use super::*;
use codex_history::RolloutLine;
use codex_protocol::protocol::ThreadRolledBackEvent;
use std::io::Write;

fn checkpoint(is_usable: bool) -> RolloutItem {
    RolloutItem::Compacted(Box::new(codex_history::CompactedItem {
        message: String::new(),
        replacement_history: is_usable.then(Vec::new),
        guardian_history: None,
        retained_context: None,
        mcp_resource_origins: None,
        window_number: Some(1),
        first_window_id: None,
        previous_window_id: None,
        window_id: None,
        compaction_response_id: None,
        latest_token_usage_record: None,
        resume_metadata: Some(codex_history::CompactionResumeMetadata {
            next_item_ordinal: None,
            rejected_audio_file_ids: Default::default(),
            spawn_environment_grant: None,
            observation_clock_floor_ms: None,
            dynamic_tools: None,
            multi_agent_version: None,
            last_started_turn_id: None,
            turn_attribution: None,
            previous_turn_settings: None,
        }),
    }))
}

fn encoded(item: RolloutItem) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&RolloutLine {
        timestamp: "2026-12-02T00:00:00.000Z".to_string(),
        ordinal: None,
        item,
    })
    .expect("encode fixture");
    bytes.push(b'\n');
    bytes
}

#[test]
fn recent_fork_reads_from_checkpoint_at_byte_budget_boundary() {
    let mut file = tempfile::NamedTempFile::new().expect("temp rollout");
    // Deliberately unreadable older data verifies the reader does not scan the old log.
    writeln!(file, "{}", "old data ".repeat(1024)).expect("write old data");
    let suffix = encoded(checkpoint(true));
    file.write_all(&suffix).expect("write checkpoint");

    let items = read_recent_fork(file.path(), ThreadHistoryMode::Legacy, suffix.len())
        .expect("checkpoint at the exact boundary should be accepted");
    assert!(matches!(
        items.as_slice(),
        [RolloutItem::Compacted(checkpoint)] if checkpoint.replacement_history.is_some()
    ));
    assert!(
        read_recent_fork(file.path(), ThreadHistoryMode::Legacy, suffix.len() - 1).is_err(),
        "a budget that cuts through the checkpoint must not reach behind it"
    );
}

#[test_case::test_case(checkpoint(false); "incomplete newer compaction")]
#[test_case::test_case(RolloutItem::EventMsg(EventMsg::ThreadRolledBack(ThreadRolledBackEvent { num_turns: 1 })); "rollback")]
fn recent_fork_does_not_fall_back_to_an_older_checkpoint(invalidation: RolloutItem) {
    let mut file = tempfile::NamedTempFile::new().expect("temp rollout");
    file.write_all(&encoded(checkpoint(true)))
        .expect("write earlier checkpoint");
    file.write_all(&encoded(invalidation))
        .expect("write newer record");

    let error = read_recent_fork(file.path(), ThreadHistoryMode::Legacy, 8192)
        .expect_err("cannot safely bound replay");
    assert!(error.to_string().contains("short brief"));
}

#[test]
fn budget_rejects_the_sum_of_individually_small_records() {
    let items = [checkpoint(true), checkpoint(true)];
    let one_item = 128 + serde_json::to_vec(&items[0]).expect("encode fixture").len();
    assert!(check_inherited_fork_size_with_limit(&items, 2 * one_item).is_ok());
    assert!(check_inherited_fork_size_with_limit(&items, 2 * one_item - 1).is_err());
}
