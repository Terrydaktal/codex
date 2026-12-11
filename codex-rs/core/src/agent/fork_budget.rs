//! Bounds the history a spawned child can read and copy from a local parent.

use codex_history::RolloutItem;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result as CodexResult;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadHistoryMode;
use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;

#[cfg(test)]
#[path = "fork_budget_tests.rs"]
mod tests;

const MAX_FORK_BYTES: usize = 8 * 1024 * 1024;

fn reject_context(reason: &str) -> CodexErr {
    CodexErr::InvalidRequest(format!(
        "{reason}. Start a fresh subagent with a short brief instead."
    ))
}

pub(super) async fn check_full_fork_source(path: &Path) -> CodexResult<()> {
    let size = tokio::fs::metadata(path)
        .await
        .map_err(|err| reject_context(&format!("Could not check parent history size: {err}")))?
        .len();
    if size > MAX_FORK_BYTES as u64 {
        return Err(CodexErr::InvalidRequest(
            "Parent history exceeds the 8 MiB subagent fork limit. Request recent context or start a fresh subagent with a short brief."
                .to_string(),
        ));
    }
    Ok(())
}

pub(super) async fn load_recent_fork(
    path: Option<&Path>,
    history_mode: ThreadHistoryMode,
) -> CodexResult<Vec<RolloutItem>> {
    let path = path
        .ok_or_else(|| reject_context("There is no local parent history to read"))?
        .to_path_buf();
    tokio::task::spawn_blocking(move || read_recent_fork(&path, history_mode, MAX_FORK_BYTES))
        .await?
}

fn read_recent_fork(
    path: &Path,
    history_mode: ThreadHistoryMode,
    max_bytes: usize,
) -> CodexResult<Vec<RolloutItem>> {
    // Read only the suffix of the live, uncompressed rollout. The extra byte detects
    // whether the first record in the budget starts exactly on a line boundary.
    let io_error = |err| reject_context(&format!("Could not read recent parent context: {err}"));
    let mut file = File::open(path).map_err(io_error)?;
    let end = file.metadata().map_err(io_error)?.len();
    let start = end.saturating_sub(max_bytes as u64);
    let read_start = start.saturating_sub(1);
    file.seek(SeekFrom::Start(read_start)).map_err(io_error)?;
    let mut tail = vec![0; (end - read_start) as usize];
    file.read_exact(&mut tail).map_err(io_error)?;
    if tail.last() != Some(&b'\n') {
        return Err(reject_context(
            "Parent history has no complete recent snapshot",
        ));
    }
    let mut lines = tail.split(|byte| *byte == b'\n');
    if start != 0 {
        lines.next();
    }
    let mut items = Vec::new();
    for line in lines.rev().filter(|line| !line.is_empty()) {
        let item = codex_rollout::parse_rollout_line_bytes(line)
            .map_err(|_| reject_context("Recent parent history contains an unreadable record"))?
            .item;
        match &item {
            RolloutItem::Compacted(checkpoint) => {
                // Match the resume replay boundary. An incomplete newer checkpoint or a
                // rollback can invalidate the suffix; do not reach back to an older one.
                if checkpoint.replacement_history.is_none()
                    || checkpoint.window_number.is_none()
                    || (history_mode == ThreadHistoryMode::Legacy
                        && checkpoint.resume_metadata.is_none())
                {
                    break;
                }
                items.push(item);
                items.reverse();
                return Ok(items);
            }
            RolloutItem::EventMsg {
                event: EventMsg::ThreadRolledBack(_),
                ..
            } => break,
            _ => items.push(item),
        }
    }
    Err(reject_context(
        "No usable compaction checkpoint fits in the recent parent history budget",
    ))
}

/// Check the prepared snapshot before a child is created. Count without building a
/// second copy in memory, and reserve room for each record's JSONL wrapper.
pub(super) fn check_inherited_fork_size(items: &[RolloutItem]) -> CodexResult<()> {
    check_inherited_fork_size_with_limit(items, MAX_FORK_BYTES)
}

fn check_inherited_fork_size_with_limit(
    items: &[RolloutItem],
    max_bytes: usize,
) -> CodexResult<()> {
    struct Budget(usize);
    impl io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or_else(|| io::Error::other("inherited history is outside the byte budget"))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let over_budget = || reject_context("Inherited history exceeds the 8 MiB subagent fork limit");
    let mut budget = Budget(max_bytes);
    for item in items {
        budget.0 = budget.0.checked_sub(128).ok_or_else(over_budget)?;
        if let Err(err) = serde_json::to_writer(&mut budget, item) {
            return Err(if err.is_io() {
                over_budget()
            } else {
                reject_context(&format!("Could not encode inherited context: {err}"))
            });
        }
    }
    Ok(())
}
