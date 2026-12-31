//! DEC 2026 is a switch. An inner reset would publish a partially drawn outer frame.
use std::cell::Cell;
use std::io;
use std::io::Write;

use crossterm::ExecutableCommand;
use crossterm::QueueableCommand;
use crossterm::terminal::BeginSynchronizedUpdate;
use crossterm::terminal::EndSynchronizedUpdate;

thread_local! {
    static IN_FRAME: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn synchronized_update<T>(draw: impl FnOnce() -> T) -> io::Result<T> {
    // The terminal backend can acquire the reentrant stdout lock again while drawing.
    with_writer(io::stdout().lock(), draw)
}

fn with_writer<T>(mut writer: impl Write, draw: impl FnOnce() -> T) -> io::Result<T> {
    if IN_FRAME.get() {
        return Ok(draw());
    }
    writer.queue(BeginSynchronizedUpdate)?;
    IN_FRAME.set(true);
    let mut frame = Frame(writer);
    let result = draw();
    frame.finish()?;
    Ok(result)
}

struct Frame<W: Write>(W);

impl<W: Write> Frame<W> {
    fn finish(&mut self) -> io::Result<()> {
        if IN_FRAME.replace(false) {
            self.0.execute(EndSynchronizedUpdate)?;
        }
        Ok(())
    }
}

impl<W: Write> Drop for Frame<W> {
    fn drop(&mut self) {
        // Release the terminal on unwind as well as on normal drawing errors.
        let _ = self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::with_writer;
    use std::io;

    #[test]
    fn nested_draws_share_one_pair_even_on_error() {
        let mut outer = Vec::new();
        let mut nested = Vec::new();
        let result = with_writer(&mut outer, || {
            with_writer(&mut nested, || Err::<(), _>(io::ErrorKind::Interrupted)).unwrap()
        });
        assert_eq!(result.unwrap(), Err(io::ErrorKind::Interrupted));
        assert!(nested.is_empty());
        assert_eq!(outer, b"\x1b[?2026h\x1b[?2026l");
    }

    #[test]
    fn unwinding_ends_the_frame_and_allows_the_next_draw() {
        let mut bytes = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = with_writer(&mut bytes, || panic!("interrupted draw"));
        }));
        assert!(result.is_err());
        with_writer(&mut bytes, || ()).unwrap();
        assert_eq!(bytes, b"\x1b[?2026h\x1b[?2026l\x1b[?2026h\x1b[?2026l");
    }
}
