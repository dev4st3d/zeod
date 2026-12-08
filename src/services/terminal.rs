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

// Reader backpressure bounds queued terminal output to 2 MiB.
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
    Started {
        shell: String,
        process_id: Option<u32>,
    },
    Output(Vec<u8>),
    Exited {
        code: u32,
    },
    Error {
        summary: String,
    },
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
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let worker_events = event_tx.clone();
        let wait_commands = commands.clone();
        if thread::Builder::new()
            .name("zeod-terminal".to_owned())
            .spawn({
                let shutdown_requested = Arc::clone(&shutdown_requested);
                move || {
                    run_terminal(
                        working_directory,
                        size,
                        shell,
                        command_rx,
                        Some(wait_commands),
                        shutdown_requested,
                        worker_events,
                    )
                }
            })
            .is_err()
        {
            send_event(
                &event_tx,
                TerminalEvent::Error {
                    summary: "The terminal worker could not be started.".to_owned(),
                },
            );
        }
        Self {
            commands,
            events,
            shutdown_requested,
        }
    }

    pub fn events(&self) -> Receiver<TerminalEvent> {
        self.events.clone()
    }

    /// Distinguishes transient backpressure (`Full`) from a closed PTY (`Disconnected`).
    pub(crate) fn try_write_bytes(&self, bytes: Vec<u8>) -> Result<(), mpsc::TrySendError<()>> {
        self.commands
            .try_send(TerminalCommand::Write(bytes))
            .map_err(|error| match error {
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

fn run_terminal(
    working_directory: PathBuf,
    size: TerminalSize,
    shell_program: Option<PathBuf>,
    commands: mpsc::Receiver<TerminalCommand>,
    wait_shutdown: Option<mpsc::SyncSender<TerminalCommand>>,
    shutdown_requested: Arc<AtomicBool>,
    events: Sender<TerminalEvent>,
) {
    if !working_directory.is_dir() {
        send_event(
            &events,
            TerminalEvent::Error {
                summary: "The workspace folder is unavailable.".to_owned(),
            },
        );
        return;
    }

    let (shell, mut command) = match shell_program {
        Some(program) => {
            if !program.is_file() {
                send_event(
                    &events,
                    TerminalEvent::Error {
                        summary: "The selected shell is no longer available. Choose another shell in Settings.".to_owned(),
                    },
                );
                return;
            }
            let label = program
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("Shell")
                .to_owned();
            let mut command = CommandBuilder::new(&program);
            command.args(super::terminal_shell::shell_args(&program));
            (label, command)
        }
        None => (default_shell_label(), CommandBuilder::new_default_prog()),
    };

    let pty_system = native_pty_system();
    let Ok(pair) = pty_system.openpty(size.as_pty()) else {
        send_event(
            &events,
            TerminalEvent::Error {
                summary: "The operating system could not create a pseudo-terminal.".to_owned(),
            },
        );
        return;
    };

    command.cwd(&working_directory);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");

    let Ok(mut child) = pair.slave.spawn_command(command) else {
        send_event(
            &events,
            TerminalEvent::Error {
                summary: format!("{shell} could not be started in this workspace."),
            },
        );
        return;
    };
    drop(pair.slave);

    let process_id = child.process_id();
    let mut killer = child.clone_killer();
    let Ok(mut reader) = pair.master.try_clone_reader() else {
        let _ = killer.kill();
        send_event(
            &events,
            TerminalEvent::Error {
                summary: "The terminal output stream could not be opened.".to_owned(),
            },
        );
        return;
    };
    let Ok(mut writer) = pair.master.take_writer() else {
        let _ = killer.kill();
        send_event(
            &events,
            TerminalEvent::Error {
                summary: "The terminal input stream could not be opened.".to_owned(),
            },
        );
        return;
    };

    send_event(&events, TerminalEvent::Started { shell, process_id });

    let reader_events = events.clone();
    let reader_shutdown = Arc::clone(&shutdown_requested);
    let _ = thread::Builder::new()
        .name("zeod-terminal-output".to_owned())
        .spawn(move || {
            let mut buffer = vec![0_u8; READ_BUFFER_BYTES];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        send_event(
                            &reader_events,
                            TerminalEvent::Output(buffer[..count].to_vec()),
                        );
                    }
                    Err(_) => {
                        if !reader_shutdown.load(Ordering::Acquire) {
                            send_event(
                                &reader_events,
                                TerminalEvent::Error {
                                    summary: "The terminal output stream closed unexpectedly."
                                        .to_owned(),
                                },
                            );
                        }
                        break;
                    }
                }
            }
        });

    let wait_events = events.clone();
    let wait_flag = Arc::clone(&shutdown_requested);
    let _ = thread::Builder::new()
        .name("zeod-terminal-wait".to_owned())
        .spawn(move || {
            let event = match child.wait() {
                Ok(status) => TerminalEvent::Exited {
                    code: status.exit_code(),
                },
                Err(_) => TerminalEvent::Error {
                    summary: "The terminal process status could not be read.".to_owned(),
                },
            };
            wait_flag.store(true, Ordering::Release);
            send_event(&wait_events, event);
            if let Some(sender) = wait_shutdown {
                let _ = sender.try_send(TerminalCommand::Shutdown);
            }
        });

    // Block on commands rather than polling: Drop and child exit both send Shutdown.
    let mut deferred: Option<TerminalCommand> = None;
    while !shutdown_requested.load(Ordering::Acquire) {
        let command = match deferred.take() {
            Some(command) => command,
            None => match commands.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        match command {
            TerminalCommand::Write(bytes) => {
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    send_event(
                        &events,
                        TerminalEvent::Error {
                            summary: "Input could not be sent to the terminal.".to_owned(),
                        },
                    );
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
                    send_event(
                        &events,
                        TerminalEvent::Error {
                            summary: "The terminal could not be resized.".to_owned(),
                        },
                    );
                }
            }
            TerminalCommand::Shutdown => break,
        }
    }

    drop(writer);
    let _ = killer.kill();
}

fn send_event(events: &Sender<TerminalEvent>, event: TerminalEvent) {
    let _ = events.send_blocking(event);
}

fn default_shell_label() -> String {
    super::terminal_shell::system_default_detail()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_workspace_and_shell_report_recoverable_errors() {
        let (commands, command_rx) = mpsc::sync_channel(1);
        let (event_tx, events) = async_channel::bounded(2);
        drop(commands);
        run_terminal(
            PathBuf::from("definitely-missing-terminal-workspace"),
            TerminalSize::default(),
            None,
            command_rx,
            None,
            Arc::new(AtomicBool::new(false)),
            event_tx,
        );
        assert_eq!(
            events.recv_blocking().unwrap(),
            TerminalEvent::Error {
                summary: "The workspace folder is unavailable.".to_owned(),
            }
        );

        let (commands, command_rx) = mpsc::sync_channel(1);
        let (event_tx, events) = async_channel::bounded(2);
        drop(commands);
        run_terminal(
            std::env::temp_dir(),
            TerminalSize::default(),
            Some(PathBuf::from("definitely-missing-shell.exe")),
            command_rx,
            None,
            Arc::new(AtomicBool::new(false)),
            event_tx,
        );
        assert_eq!(
            events.recv_blocking().unwrap(),
            TerminalEvent::Error {
                summary:
                    "The selected shell is no longer available. Choose another shell in Settings."
                        .to_owned(),
            }
        );
    }
}
