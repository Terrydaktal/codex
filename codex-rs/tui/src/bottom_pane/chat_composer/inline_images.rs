//! Clipboard and newly attached file bytes use URL transport, with atomic inline placeholders.
//! The text elements carry their placement through draft/history restoration; no temporary
//! file or additional serialized attachment state is needed. URL images without an atomic
//! placeholder keep the existing remote-row presentation.

use super::*;
use crate::clipboard_paste::MAX_CLIPBOARD_IMAGE_DATA_URL_BYTES;
use crate::image_attachment::snapshot_image_file;
use codex_protocol::models::local_image_label_text;
use std::path::Path;

impl ChatComposer {
    pub(crate) fn finish_inline_image_paste(&mut self, urls: Vec<String>) {
        self.flush_pending_paste_burst();
        let Some(mut target) = self.draft.textarea.pending_image_target() else {
            return;
        };
        let started_edit = self.begin_direct_edit();
        let elements_before = self.draft.textarea.element_payloads();
        for url in urls {
            self.attachments.remote_image_urls.push(url);
            self.attachments
                .relabel_local_images(&mut self.draft.textarea);
            let label = local_image_label_text(self.attachments.remote_image_urls.len());
            target = self.draft.textarea.insert_image_at(target, &label);
        }
        self.reconcile_deleted_elements(elements_before);
        self.attachments.clear_remote_image_selection();
        self.sync_popups();
        if started_edit {
            self.finish_edit();
        }
    }

    pub(super) fn capture_file_image(&self, path: &Path) -> Option<String> {
        let used_bytes: usize = self
            .attachments
            .remote_image_urls
            .iter()
            .map(String::len)
            .sum();
        let remaining_bytes = MAX_CLIPBOARD_IMAGE_DATA_URL_BYTES.saturating_sub(used_bytes);
        match snapshot_image_file(path, remaining_bytes) {
            Ok(url) => Some(url),
            Err(error) => {
                self.app_event_tx.send(AppEvent::InsertHistoryCell(Box::new(
                    history_cell::new_error_event(format!(
                        "Failed to attach image {}: {error}",
                        path.display()
                    )),
                )));
                None
            }
        }
    }

    pub(crate) fn attach_clipboard_image(&mut self, url: String) {
        self.dismiss_sparkle();
        if let Some(pasted) = self.draft.paste_burst.flush_before_modified_input() {
            self.apply_paste(pasted);
        }
        let started_vim_edit = self.begin_direct_edit();
        let elements_before = self.draft.textarea.element_payloads();
        if self.draft.textarea.delete_mouse_selection() {
            self.reconcile_deleted_elements(elements_before);
        }
        self.attachments.remote_image_urls.push(url);
        self.attachments
            .relabel_local_images(&mut self.draft.textarea);
        let label = local_image_label_text(self.attachments.remote_image_urls.len());
        self.draft.textarea.insert_element(&label);
        self.attachments.clear_remote_image_selection();
        self.draft.paste_burst.clear_after_explicit_paste();
        self.sync_popups();
        if started_vim_edit {
            self.finish_edit();
        }
    }
}

impl AttachmentState {
    pub(super) fn inline_image_labels(&self, textarea: &TextArea) -> HashSet<String> {
        let elements: HashSet<_> = textarea.element_payloads().into_iter().collect();
        self.remote_image_urls
            .iter()
            .enumerate()
            .filter_map(|(index, url)| {
                let label = local_image_label_text(index + 1);
                (url.starts_with("data:image/") && elements.contains(&label)).then_some(label)
            })
            .collect()
    }

    pub(super) fn remote_row_indices(&self, textarea: &TextArea) -> Vec<usize> {
        let inline = self.inline_image_labels(textarea);
        (0..self.remote_image_urls.len())
            .filter(|index| !inline.contains(&local_image_label_text(index + 1)))
            .collect()
    }

    pub(super) fn remove_deleted_inline_images(
        &mut self,
        removed: &[String],
        textarea: &mut TextArea,
    ) {
        // Descending indices remain valid as later entries are removed.
        for index in (0..self.remote_image_urls.len()).rev() {
            if self.remote_image_urls[index].starts_with("data:image/")
                && removed.contains(&local_image_label_text(index + 1))
            {
                self.remove_remote_image(index, textarea);
            }
        }
    }

    pub(super) fn remove_remote_image(&mut self, index: usize, textarea: &mut TextArea) {
        self.remote_image_urls.remove(index);
        for next in index..self.remote_image_urls.len() {
            if self.remote_image_urls[next].starts_with("data:image/") {
                textarea.replace_element_payload(
                    &local_image_label_text(next + 2),
                    &local_image_label_text(next + 1),
                );
            }
        }
        self.relabel_local_images(textarea);
    }
}
