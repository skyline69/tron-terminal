//! Managed PTY + background reader/parser/writer session built on [`tron_pty`]
//! and [`tron_core`].
//!
//! Uses Tron's verified [`PtyPipe`] and [`SyncHandoff`] synchronization
//! primitives so embedding applications get non-blocking PTY ingestion and
//! tear-free synchronized-output (`?2026`) snapshots without re-implementing
//! thread handoff logic.

use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use parking_lot::{Mutex, MutexGuard};
use tron_core::{Parser, Snapshot, TermEvent, Terminal};
use tron_pty::{Pty, PtyError, PtyPipe, ReadWaiter, SpawnOptions, SyncHandoff, WindowSize};

const INBOX_LIMIT: usize = 4 * 1024 * 1024;
const PARSE_SLICE: usize = 64 * 1024;
const PTY_DRAIN_TARGET: usize = 64 * 1024;
const SYNC_WAIT: Duration = Duration::from_millis(3);
const SYNC_HANDOFF_CAP: Duration = Duration::from_millis(4);

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("failed to start PTY session: {0}")]
    Pty(#[from] PtyError),
    #[error("I/O error while managing session: {0}")]
    Io(#[from] io::Error),
    #[error("session input channel is closed")]
    Closed,
}

struct Shared {
    term: Mutex<Terminal>,
    exited: AtomicBool,
    ui_waiting: AtomicBool,
    sync: SyncHandoff,
}

/// Callback invoked whenever new terminal output arrives or the child process exits.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// A running terminal session combining a [`Pty`], [`Terminal`], and background
/// reader/parser/writer threads.
pub struct Session {
    pty: Pty,
    shared: Arc<Shared>,
    input: mpsc::Sender<Vec<u8>>,
}

impl Session {
    /// Spawns a child process attached to a new `cols × rows` terminal.
    pub fn spawn(
        cols: usize,
        rows: usize,
        max_scrollback: usize,
        cell_size: (u16, u16),
        options: &SpawnOptions,
        on_wake: WakeCallback,
    ) -> Result<Self, SessionError> {
        let size = WindowSize {
            cols: cols.min(usize::from(u16::MAX)) as u16,
            rows: rows.min(usize::from(u16::MAX)) as u16,
            cell_width: cell_size.0,
            cell_height: cell_size.1,
        };
        let pty = Pty::spawn(options, size)?;
        let reader = pty.reader()?;
        let mut writer = pty.writer()?;

        let mut term = Terminal::new(cols.max(1), rows.max(1), max_scrollback);
        term.set_cell_pixels(u32::from(cell_size.0), u32::from(cell_size.1));
        let shared = Arc::new(Shared {
            term: Mutex::new(term),
            exited: AtomicBool::new(false),
            ui_waiting: AtomicBool::new(false),
            sync: SyncHandoff::default(),
        });

        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
        thread::Builder::new().name("libtron-pty-writer".into()).spawn(move || {
            for bytes in input_rx {
                if let Err(error) = tron_pty::write_all_nonblocking(&mut writer, &bytes) {
                    log::warn!("libtron pty write failed: {error}");
                    break;
                }
            }
        })?;

        let pipe = Arc::new(PtyPipe::default());
        let parser_pipe = pipe.clone();
        let parser_shared = shared.clone();
        let parser_wake = on_wake.clone();
        let responses = input_tx.clone();
        thread::Builder::new().name("libtron-pty-parser".into()).spawn(move || {
            let mut parser = Parser::new();
            let mut batch = Vec::new();
            while parser_pipe.take(&mut batch) {
                for mut slice in batch.chunks(PARSE_SLICE) {
                    let mut yielded_before_parse = false;
                    while !slice.is_empty() {
                        let mut pause_for_ui = false;
                        let reply = {
                            let mut term = parser_shared.term.lock();
                            let was_sync = term.sync_blocked();
                            if parser_shared.sync.want_boundary() {
                                if !was_sync && !yielded_before_parse {
                                    pause_for_ui = true;
                                } else if was_sync {
                                    let mut off = 0;
                                    while off < slice.len() {
                                        let end = match slice[off..].iter().position(|&b| b == b'l') {
                                            Some(pos) => off + pos + 1,
                                            None => slice.len(),
                                        };
                                        parser.advance(&mut *term, &slice[off..end]);
                                        off = end;
                                        if !term.sync_blocked() {
                                            pause_for_ui = true;
                                            break;
                                        }
                                    }
                                    slice = &slice[off..];
                                } else {
                                    parser.advance(&mut *term, slice);
                                    slice = &[];
                                }
                            } else {
                                parser.advance(&mut *term, slice);
                                slice = &[];
                            }
                            let reply = term.take_responses();
                            if parser_shared.ui_waiting.load(Ordering::Acquire) {
                                MutexGuard::unlock_fair(term);
                            }
                            reply
                        };
                        if let Some(reply) = reply {
                            let _ = responses.send(reply);
                        }
                        if pause_for_ui && !parser_shared.sync.yield_at_boundary(SYNC_HANDOFF_CAP) {
                            yielded_before_parse = true;
                        } else if parser_shared.ui_waiting.load(Ordering::Acquire) {
                            thread::yield_now();
                        }
                    }
                }
                batch.clear();
                parser_wake();
            }
            parser_shared.exited.store(true, Ordering::Release);
            parser_wake();
        })?;

        thread::Builder::new().name("libtron-pty-reader".into()).spawn(move || {
            let mut source = ReadWaiter::new(reader);
            let mut buffer = vec![0u8; 1 << 16];
            loop {
                let mut len = 0usize;
                let mut eof = false;
                let mut blocked = false;
                match &mut source {
                    Ok(waiter) => {
                        while len < PTY_DRAIN_TARGET {
                            match waiter.read(&mut buffer[len..]) {
                                Ok(0) => {
                                    eof = true;
                                    break;
                                }
                                Ok(n) => len += n,
                                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                    blocked = true;
                                    break;
                                }
                                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                                Err(error) => {
                                    if !tron_pty::is_closed_error(&error) {
                                        log::error!("libtron pty read failed: {error}");
                                    }
                                    eof = true;
                                    break;
                                }
                            }
                        }
                    }
                    Err((file, _)) => match file.read(&mut buffer) {
                        Ok(0) => eof = true,
                        Ok(n) => len = n,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => {
                            if !tron_pty::is_closed_error(&error) {
                                log::error!("libtron pty read failed: {error}");
                            }
                            eof = true;
                        }
                    },
                }
                if len > 0 {
                    pipe.push(&buffer[..len], INBOX_LIMIT);
                }
                if eof {
                    break;
                }
                if blocked
                    && let Ok(waiter) = &source
                    && let Err(error) = waiter.wait_readable()
                {
                    log::error!("libtron pty wait failed: {error}");
                    break;
                }
            }
            pipe.close();
        })?;

        Ok(Self { pty, shared, input: input_tx })
    }

    /// Sends input bytes (e.g. from [`crate::input::encode`]) to the child PTY.
    pub fn write(&self, bytes: Vec<u8>) -> Result<(), SessionError> {
        self.input.send(bytes).map_err(|_| SessionError::Closed)
    }

    /// Resizes both the terminal grid and the underlying PTY.
    pub fn resize(&self, cols: usize, rows: usize, cell_width: u16, cell_height: u16) -> Result<(), SessionError> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        {
            let mut term = self.shared.term.lock();
            term.resize(cols, rows);
            term.set_cell_pixels(u32::from(cell_width), u32::from(cell_height));
        }
        self.pty.resize(WindowSize {
            cols: cols.min(usize::from(u16::MAX)) as u16,
            rows: rows.min(usize::from(u16::MAX)) as u16,
            cell_width,
            cell_height,
        })?;
        Ok(())
    }

    /// Captures a tear-free [`Snapshot`] of the terminal state, coordinating
    /// with the parser thread if synchronized output (`?2026`) is active.
    pub fn snapshot(&self, snapshot: &mut Snapshot) {
        self.shared.ui_waiting.store(true, Ordering::Release);
        let mut waited_sync = false;
        let mut term = self.shared.term.lock();
        if term.sync_blocked() {
            self.shared.sync.begin_wait();
            waited_sync = true;
            drop(term);
            self.shared.sync.wait_for_boundary(SYNC_WAIT);
            term = self.shared.term.lock();
        }
        term.snapshot(snapshot);
        drop(term);
        self.shared.ui_waiting.store(false, Ordering::Release);
        if waited_sync {
            self.shared.sync.finish_wait();
        }
    }

    /// Drains pending [`TermEvent`]s emitted by the terminal.
    pub fn take_events(&self) -> Vec<TermEvent> {
        self.shared.term.lock().take_events()
    }

    /// Locks the underlying [`Terminal`] directly for search, links, or selection.
    pub fn terminal(&self) -> MutexGuard<'_, Terminal> {
        self.shared.term.lock()
    }

    /// True once the PTY reader has reached EOF and the parser has drained all output.
    pub fn exited(&self) -> bool {
        self.shared.exited.load(Ordering::Acquire)
    }

    /// Direct handle to the underlying [`Pty`].
    pub fn pty(&self) -> &Pty {
        &self.pty
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use parking_lot::{Condvar, Mutex};

    use super::*;

    #[test]
    fn managed_session_captures_command_output() -> Result<(), Box<dyn std::error::Error>> {
        let woke = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = woke.clone();
        let on_wake: WakeCallback = Arc::new(move || {
            let mut ready = signal.0.lock();
            *ready = true;
            signal.1.notify_all();
        });
        let options = SpawnOptions {
            program: Some("/bin/sh".into()),
            args: vec!["-c".into(), "printf 'libtron-session-ok'".into()],
            term: "xterm-256color".into(),
            ..SpawnOptions::default()
        };
        let session = Session::spawn(40, 8, 100, (8, 16), &options, on_wake)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.exited() && Instant::now() < deadline {
            let mut ready = woke.0.lock();
            if !*ready {
                let remaining = deadline.saturating_duration_since(Instant::now());
                woke.1.wait_for(&mut ready, remaining.min(Duration::from_millis(50)));
            }
            *ready = false;
        }
        assert!(session.exited(), "child command should exit promptly");
        let mut snapshot = Snapshot::default();
        session.snapshot(&mut snapshot);
        let row0: String = snapshot.rows[0].cells.iter().map(|c| c.ch).collect();
        assert!(row0.contains("libtron-session-ok"), "unexpected row 0: {row0:?}");
        Ok(())
    }
}
