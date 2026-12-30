//! Thread synchronization primitives for non-blocking PTY ingestion and
//! tear-free synchronized-output (`?2026`) UI handoffs.
//!
//! Verified by `formal/tla/SyncHandoff.tla`, `formal/tla/PtyPipe.tla`, and
//! `crates/tron/tests/sync_loom.rs`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

/// Coordinates a tear-free snapshot boundary between a parser thread and a UI
/// thread while the parser is inside a continuous `?2026h ... ?2026l` stream.
#[derive(Default)]
pub struct SyncHandoff {
    want_boundary: AtomicBool,
    state: Mutex<SyncHandoffState>,
    boundary_ready: Condvar,
    snapshot_done: Condvar,
}

#[derive(Default)]
struct SyncHandoffState {
    paused: bool,
    ui_waiting: bool,
}

impl SyncHandoff {
    /// Lock-free check for the parser thread: returns true when the UI wants
    /// to snapshot at the next synchronized-output boundary.
    #[inline]
    pub fn want_boundary(&self) -> bool {
        self.want_boundary.load(Ordering::Acquire)
    }

    /// Signals from the UI thread that it is waiting for a clean boundary.
    pub fn begin_wait(&self) {
        let mut state = self.state.lock();
        state.ui_waiting = true;
        self.want_boundary.store(true, Ordering::Release);
    }

    /// Waits on the UI thread until the parser pauses at a boundary or `timeout` elapses.
    pub fn wait_for_boundary(&self, timeout: Duration) {
        let mut state = self.state.lock();
        if !state.paused {
            let _ = self.boundary_ready.wait_for(&mut state, timeout);
        }
    }

    /// Releases the parser thread after the UI thread finishes snapshotting.
    pub fn finish_wait(&self) {
        let mut state = self.state.lock();
        state.ui_waiting = false;
        state.paused = false;
        self.want_boundary.store(false, Ordering::Release);
        self.snapshot_done.notify_one();
    }

    /// Called by the parser thread at a clean `?2026l` boundary to yield to a
    /// waiting UI thread. Returns `false` if waiting for the UI timed out.
    pub fn yield_at_boundary(&self, timeout: Duration) -> bool {
        let mut state = self.state.lock();
        if state.ui_waiting {
            state.paused = true;
            self.boundary_ready.notify_one();
            let result = self.snapshot_done.wait_for(&mut state, timeout);
            state.paused = false;
            return !result.timed_out();
        }
        true
    }
}

/// Transition-only condvar byte pipe between a `pty-reader` producer and a
/// `pty-parser` consumer.
///
/// The kernel holds only a small PTY buffer, so separating reading from parsing
/// drains the kernel immediately while batching bytes for the parser.
#[derive(Default)]
pub struct PtyPipe {
    inbox: Mutex<Inbox>,
    /// Signalled when bytes arrive or the PTY closes while the parser is waiting.
    filled: Condvar,
    /// Signalled when the parser drains bytes while the reader is waiting.
    drained: Condvar,
}

#[derive(Default)]
struct Inbox {
    bytes: Vec<u8>,
    closed: bool,
    /// True while the parser is blocked in `filled.wait*`, avoiding redundant futex wakes.
    parser_waiting: bool,
    /// True while the reader is blocked in `drained.wait`, avoiding redundant futex wakes.
    reader_waiting: bool,
}

impl PtyPipe {
    /// Appends `data` into the pipe, applying backpressure while buffered bytes
    /// are at or above `limit`.
    pub fn push(&self, data: &[u8], limit: usize) {
        let wake_parser = {
            let mut inbox = self.inbox.lock();
            while inbox.bytes.len() >= limit {
                inbox.reader_waiting = true;
                self.drained.wait(&mut inbox);
                inbox.reader_waiting = false;
            }
            inbox.bytes.extend_from_slice(data);
            let wake = inbox.parser_waiting;
            inbox.parser_waiting = false;
            wake
        };
        if wake_parser {
            self.filled.notify_one();
        }
    }

    /// Marks the PTY stream closed so a blocked parser wakes and drains any
    /// remaining bytes before exiting.
    pub fn close(&self) {
        let wake_parser = {
            let mut inbox = self.inbox.lock();
            inbox.closed = true;
            let wake = inbox.parser_waiting;
            inbox.parser_waiting = false;
            wake
        };
        if wake_parser {
            self.filled.notify_one();
        }
    }

    /// Waits for bytes and swaps them into `batch`. Returns `false` once the
    /// pipe is closed and empty.
    pub fn take(&self, batch: &mut Vec<u8>) -> bool {
        let (has_bytes, wake_reader) = {
            let mut inbox = self.inbox.lock();
            while inbox.bytes.is_empty() && !inbox.closed {
                inbox.parser_waiting = true;
                self.filled.wait(&mut inbox);
                inbox.parser_waiting = false;
            }
            if inbox.bytes.is_empty() {
                return false;
            }
            std::mem::swap(batch, &mut inbox.bytes);
            let wake = inbox.reader_waiting;
            inbox.reader_waiting = false;
            (true, wake)
        };
        if wake_reader {
            self.drained.notify_one();
        }
        has_bytes
    }

    /// Waits up to `timeout` for additional bytes (coalescing path) and swaps
    /// them into `batch`. Returns `false` on timeout or when closed and empty.
    pub fn take_timeout(&self, batch: &mut Vec<u8>, timeout: Duration) -> bool {
        let wake_reader = {
            let mut inbox = self.inbox.lock();
            if inbox.bytes.is_empty() && !inbox.closed {
                inbox.parser_waiting = true;
                let timed_out = self.filled.wait_for(&mut inbox, timeout).timed_out();
                inbox.parser_waiting = false;
                if timed_out || inbox.bytes.is_empty() {
                    return false;
                }
            } else if inbox.bytes.is_empty() {
                return false;
            }
            std::mem::swap(batch, &mut inbox.bytes);
            let wake = inbox.reader_waiting;
            inbox.reader_waiting = false;
            wake
        };
        if wake_reader {
            self.drained.notify_one();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::*;

    #[test]
    fn sync_handoff_delivers_clean_boundary_without_stalling() -> Result<(), Box<dyn std::error::Error>> {
        let handoff = Arc::new(SyncHandoff::default());
        handoff.begin_wait();
        let worker = handoff.clone();
        let handle = thread::spawn(move || worker.yield_at_boundary(Duration::from_millis(100)));
        handoff.wait_for_boundary(Duration::from_millis(100));
        handoff.finish_wait();
        let yielded = handle.join().map_err(|_| "worker panicked")?;
        assert!(yielded);
        assert!(!handoff.want_boundary());
        Ok(())
    }

    #[test]
    fn pty_pipe_conserves_bytes_across_backpressure_and_close() -> Result<(), Box<dyn std::error::Error>> {
        let pipe = Arc::new(PtyPipe::default());
        let producer_pipe = pipe.clone();
        let chunks: Vec<Vec<u8>> = (0u8..32).map(|i| vec![i; 64]).collect();
        let expected: Vec<u8> = chunks.iter().flatten().copied().collect();

        let producer = thread::spawn(move || {
            for chunk in chunks {
                producer_pipe.push(&chunk, 128);
            }
            producer_pipe.close();
        });

        let mut received = Vec::new();
        let mut batch = Vec::new();
        while pipe.take(&mut batch) {
            received.extend_from_slice(&batch);
            batch.clear();
        }
        producer.join().map_err(|_| "producer panicked")?;
        assert_eq!(received, expected);
        assert!(!pipe.take_timeout(&mut batch, Duration::from_millis(1)));
        Ok(())
    }
}
