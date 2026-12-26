//! Real pseudo-terminal process boundary for the workspace terminal panel.
//!
//! The worker owns the PTY, shell process, and blocking I/O threads. GPUI only
//! exchanges bounded events and non-blocking control messages with it.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use async_channel::{Receiver, Sender};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const EVENT_CAPACITY: usize = 64;
const READ_BUFFER_BYTES: usize = 32 * 1024;
const COMMAND_CAPACITY: usize = 1_024;
pub const DEFAULT_ROWS: u16 = 16;
pub const DEFAULT_COLS: u16 = 120;
pub const MIN_ROWS: u16 = 4;
pub const MIN_COLS: u16 = 24;
pub const MAX_ROWS: u16 = 300;
pub const MAX_COLS: u16 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub rows: u16,
    pub cols: u16,
}

impl TerminalSize {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows: rows.clamp(MIN_ROWS, MAX_ROWS),
            cols: cols.clamp(MIN_COLS, MAX_COLS),
        }
    }

    fn as_pty(self) -> PtySize {
        PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self::new(DEFAULT_ROWS, DEFAULT_COLS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    Started { shell: String },
    Output(Vec<u8>),
    Exited { code: u32 },
    Error { summary: String },
}

#[derive(Debug)]
enum TerminalCommand {
    Write(Vec<u8>),
    Resize(TerminalSize),
    Shutdown,
}

/// Send-only handle for a shell running inside the operating system PTY.
pub struct TerminalWorker {
    commands: mpsc::SyncSender<TerminalCommand>,
    events: Receiver<TerminalEvent>,
    recycle: mpsc::SyncSender<Vec<u8>>,
    shutdown_requested: Arc<AtomicBool>,
}

impl TerminalWorker {
    /// Starts a worker using an explicit shell executable, or the OS default when `None`.
    pub fn spawn_with_shell(
        working_directory: PathBuf,
        size: TerminalSize,
        shell: Option<PathBuf>,
    ) -> Self {
        let (commands, command_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (event_tx, events) = async_channel::bounded(EVENT_CAPACITY);
        let (recycle, recycle_rx) = mpsc::sync_channel(EVENT_CAPACITY);
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let (worker_events, wait_commands, shutdown) = (
            event_tx.clone(),
            commands.clone(),
            Arc::clone(&shutdown_requested),
        );
        if thread::Builder::new()
            .name("zeod-terminal".into())
            .spawn(move || {
                run_terminal(
                    working_directory,
                    size,
                    shell,
                    command_rx,
                    Some(wait_commands),
                    recycle_rx,
                    shutdown,
                    worker_events,
                )
            })
            .is_err()
        {
            send_error(&event_tx, "The terminal worker could not be started.");
        }
        Self {
            commands,
            events,
            recycle,
            shutdown_requested,
        }
    }

    pub fn events(&self) -> Receiver<TerminalEvent> {
        self.events.clone()
    }

    /// Return a consumed output buffer to the PTY reader to eliminate 32 KiB malloc/free churn.
    pub(crate) fn recycle_buffer(&self, mut buffer: Vec<u8>) {
        if buffer.capacity() >= READ_BUFFER_BYTES {
            buffer.clear();
            let _ = self.recycle.try_send(buffer);
        }
    }

    /// Distinguishes transient backpressure (`Full`) from a closed PTY (`Disconnected`).
    pub(crate) fn try_write_bytes(&self, bytes: Vec<u8>) -> Result<(), mpsc::TrySendError<()>> {
        self.commands
            .try_send(TerminalCommand::Write(bytes))
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => mpsc::TrySendError::Full(()),
                mpsc::TrySendError::Disconnected(_) => mpsc::TrySendError::Disconnected(()),
            })
    }

    pub fn resize(&self, size: TerminalSize) -> bool {
        self.commands
            .try_send(TerminalCommand::Resize(size))
            .is_ok()
    }
}

impl Drop for TerminalWorker {
    fn drop(&mut self) {
        self.shutdown_requested.store(true, Ordering::Release);
        let _ = self.commands.try_send(TerminalCommand::Shutdown);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_terminal(
    working_directory: PathBuf,
    size: TerminalSize,
    shell_program: Option<PathBuf>,
    commands: mpsc::Receiver<TerminalCommand>,
    wait_shutdown: Option<mpsc::SyncSender<TerminalCommand>>,
    recycle_rx: mpsc::Receiver<Vec<u8>>,
    shutdown_requested: Arc<AtomicBool>,
    events: Sender<TerminalEvent>,
) {
    if !working_directory.is_dir() {
        return send_error(&events, "The workspace folder is unavailable.");
    }
    let (shell, mut command) = match shell_program {
        Some(program) => {
            if !program.is_file() {
                return send_error(
                    &events,
                    "The selected shell is no longer available. Choose another shell in Settings.",
                );
            }
            let label = program
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("Shell")
                .to_owned();
            let mut cmd = CommandBuilder::new(&program);
            cmd.args(super::terminal_shell::shell_args(&program));
            (label, cmd)
        }
        None => (
            super::terminal_shell::system_default_detail(),
            CommandBuilder::new_default_prog(),
        ),
    };

    let Ok(pair) = native_pty_system().openpty(size.as_pty()) else {
        return send_error(
            &events,
            "The operating system could not create a pseudo-terminal.",
        );
    };
    command.cwd(&working_directory);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");

    let Ok(mut child) = pair.slave.spawn_command(command) else {
        return send_error(
            &events,
            format!("{shell} could not be started in this workspace."),
        );
    };
    drop(pair.slave);

    let mut killer = child.clone_killer();
    let streams = pair
        .master
        .try_clone_reader()
        .map_err(|_| "The terminal output stream could not be opened.")
        .and_then(|r| {
            pair.master
                .take_writer()
                .map(|w| (r, w))
                .map_err(|_| "The terminal input stream could not be opened.")
        });
    let (mut reader, mut writer) = match streams {
        Ok(streams) => streams,
        Err(summary) => {
            let _ = killer.kill();
            return send_error(&events, summary);
        }
    };

    let _ = events.send_blocking(TerminalEvent::Started { shell });

    let (reader_events, reader_shutdown) = (events.clone(), Arc::clone(&shutdown_requested));
    let _ = thread::Builder::new()
        .name("zeod-terminal-output".into())
        .spawn(move || {
            loop {
                let mut buf = recycle_rx
                    .try_recv()
                    .unwrap_or_else(|_| Vec::with_capacity(READ_BUFFER_BYTES));
                buf.resize(READ_BUFFER_BYTES, 0);
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.truncate(n);
                        let _ = reader_events.send_blocking(TerminalEvent::Output(buf));
                    }
                    Err(_) => {
                        if !reader_shutdown.load(Ordering::Acquire) {
                            send_error(
                                &reader_events,
                                "The terminal output stream closed unexpectedly.",
                            );
                        }
                        break;
                    }
                }
            }
        });

    let (wait_events, wait_flag) = (events.clone(), Arc::clone(&shutdown_requested));
    let _ = thread::Builder::new()
        .name("zeod-terminal-wait".into())
        .spawn(move || {
            let event = match child.wait() {
                Ok(status) => TerminalEvent::Exited {
                    code: status.exit_code(),
                },
                Err(_) => TerminalEvent::Error {
                    summary: "The terminal process status could not be read.".into(),
                },
            };
            wait_flag.store(true, Ordering::Release);
            let _ = wait_events.send_blocking(event);
            if let Some(sender) = wait_shutdown {
                let _ = sender.try_send(TerminalCommand::Shutdown);
            }
        });

    // Block on commands rather than polling: Drop and child exit both send Shutdown.
    let mut deferred: Option<TerminalCommand> = None;
    while !shutdown_requested.load(Ordering::Acquire) {
        let command = match deferred.take().or_else(|| commands.recv().ok()) {
            Some(cmd) => cmd,
            None => break,
        };
        match command {
            TerminalCommand::Write(bytes) => {
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    send_error(&events, "Input could not be sent to the terminal.");
                    break;
                }
            }
            TerminalCommand::Resize(mut latest) => {
                // Coalesce rapid consecutive divider/window resizes before resizing ConPTY.
                loop {
                    match commands.try_recv() {
                        Ok(TerminalCommand::Resize(next)) => latest = next,
                        Ok(other) => {
                            deferred = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if pair.master.resize(latest.as_pty()).is_err() {
                    send_error(&events, "The terminal could not be resized.");
                }
            }
            TerminalCommand::Shutdown => break,
        }
    }

    drop(writer);
    let _ = killer.kill();
}

fn send_error(events: &Sender<TerminalEvent>, summary: impl Into<String>) {
    let _ = events.send_blocking(TerminalEvent::Error {
        summary: summary.into(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_workspace_and_shell_report_recoverable_errors() {
        let run = |dir: PathBuf, shell: Option<PathBuf>| {
            let (commands, command_rx) = mpsc::sync_channel(1);
            let (_recycle_tx, recycle_rx) = mpsc::sync_channel(1);
            let (event_tx, events) = async_channel::bounded(2);
            drop(commands);
            run_terminal(
                dir,
                TerminalSize::default(),
                shell,
                command_rx,
                None,
                recycle_rx,
                Arc::new(AtomicBool::new(false)),
                event_tx,
            );
            events.recv_blocking().unwrap()
        };
        assert_eq!(
            run(PathBuf::from("definitely-missing-terminal-workspace"), None),
            TerminalEvent::Error {
                summary: "The workspace folder is unavailable.".into()
            }
        );
        assert_eq!(
            run(
                std::env::temp_dir(),
                Some(PathBuf::from("definitely-missing-shell.exe"))
            ),
            TerminalEvent::Error {
                summary:
                    "The selected shell is no longer available. Choose another shell in Settings."
                        .into()
            }
        );
    }
}
