//! Own local image bytes before drafts or queued messages outlive their source files.
//! Keep the original encoding; core validates and prepares the image for the selected model.

use base64::Engine;
use std::io;
use std::io::Read;
use std::path::Path;

pub(crate) fn snapshot_image_file(path: &Path, remaining_bytes: usize) -> io::Result<String> {
    let too_large = || io::Error::other("image attachments exceed the 32 MiB transport limit");
    let raw_limit = remaining_bytes / 4 * 3;
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("image attachment is not a regular file"));
    }
    if metadata.len() > raw_limit as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(raw_limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > raw_limit {
        return Err(too_large());
    }
    let format = image::guess_format(&bytes).map_err(io::Error::other)?;
    let prefix = format!("data:{};base64,", format.to_mime_type());
    if prefix.len() + bytes.len().div_ceil(3) * 4 > remaining_bytes {
        return Err(too_large());
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("{prefix}{encoded}"))
}
