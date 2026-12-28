//! Thread boundary between the UI and the networking worker.
//!
//! The UI thread renders state and pushes [`Action`]s. [`Backend`] forwards
//! those to the worker as [`worker::Command`]s, and collects the worker's
//! [`Event`]s on the next frame. The worker lives on its own OS thread with a
//! dedicated Tokio runtime, so no network or SQLite work ever runs on the
//! render thread.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use crate::model::{Action, Event, LinkState};
use crate::paths::AppPaths;

pub(crate) mod worker;

/// How long the UI waits for the worker to wind down on exit.
const EXIT_WAIT: Duration = Duration::from_secs(8);

/// Wakes the egui event loop when the worker has news for the UI.
///
/// The worker runs on another thread, so it cannot repaint the window itself.
/// It stores the [`egui::Context`] once the window exists and calls
/// `request_repaint` whenever an event is queued.
#[derive(Clone, Default)]
pub struct Waker {
    ctx: Arc<Mutex<Option<egui::Context>>>,
}

impl Waker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Remembers the UI context to wake. Called once after the window opens.
    pub fn attach(&self, ctx: &egui::Context) {
        let mut guard = self.ctx.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ctx.clone());
    }

    /// Asks the UI to draw another frame. Safe to call from any thread.
    pub fn wake(&self) {
        let ctx = {
            let guard = self.ctx.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

/// Handle to the background worker owned by the UI thread.
pub struct Backend {
    commands: mpsc::UnboundedSender<worker::Command>,
    events: mpsc::UnboundedReceiver<Event>,
    done: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Backend {
    /// Starts the worker thread and its Tokio runtime.
    pub fn spawn(paths: AppPaths, waker: Waker) -> Result<Self> {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let done = Arc::new((Mutex::new(false), Condvar::new()));

        let thread_done = Arc::clone(&done);
        let thread_waker = waker.clone();
        let thread = std::thread::Builder::new()
            .name("niwami2-backend".to_owned())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("niwami2-net")
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => {
                        runtime.block_on(worker::run(
                            paths,
                            command_rx,
                            event_tx.clone(),
                            thread_waker.clone(),
                        ));
                        // Detached protocol tasks get a brief chance to finish;
                        // the worker has already stopped the bot by now.
                        runtime.shutdown_timeout(Duration::from_secs(2));
                    }
                    Err(error) => {
                        log::error!("runtime jaringan tidak dapat dibuat: {error}");
                        let _ = event_tx.send(Event::Error(
                            "Runtime jaringan tidak dapat dimulai".to_owned(),
                        ));
                        let _ = event_tx.send(Event::Status(LinkState::Failed {
                            message: "Runtime jaringan tidak dapat dimulai".to_owned(),
                        }));
                    }
                }
                let (lock, cvar) = &*thread_done;
                *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                cvar.notify_all();
                thread_waker.wake();
            })
            .context("Tidak dapat memulai thread backend")?;

        Ok(Self {
            commands: command_tx,
            events: event_rx,
            done,
            thread: Some(thread),
        })
    }

    /// Takes every event the worker has produced since the last call.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }

    /// Forwards a UI action to the worker. Actions that only touch local UI
    /// state are ignored here.
    pub fn dispatch(&self, action: &Action) {
        let command = match action {
            Action::OpenChat(chat_id) => worker::Command::OpenChat(chat_id.clone()),
            Action::SendText { chat_id, text } => worker::Command::SendText {
                chat_id: chat_id.clone(),
                text: text.clone(),
            },
            Action::Resend {
                chat_id,
                message_id,
            } => worker::Command::Resend {
                chat_id: chat_id.clone(),
                message_id: message_id.clone(),
            },
            Action::DownloadMedia {
                chat_id,
                message_id,
            } => worker::Command::DownloadMedia {
                chat_id: chat_id.clone(),
                message_id: message_id.clone(),
            },
            Action::SendMedia {
                chat_id,
                path,
                caption,
            } => worker::Command::SendMedia {
                chat_id: chat_id.clone(),
                path: path.clone(),
                caption: caption.clone(),
            },
            Action::Logout => worker::Command::Logout,
            Action::Reconnect => worker::Command::Reconnect,
            Action::Copy(_)
            | Action::OpenPath(_)
            | Action::AskLogout
            | Action::CancelLogout
            | Action::DismissError
            | Action::Quit => return,
        };
        let _ = self.commands.send(command);
    }

    /// Asks the worker to stop the bot and exit. Non-blocking.
    pub fn request_shutdown(&self) {
        let _ = self.commands.send(worker::Command::Shutdown);
    }

    /// Waits up to `timeout` for the worker thread to finish.
    pub fn wait_for_shutdown(&self, timeout: Duration) -> bool {
        let (lock, cvar) = &*self.done;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = cvar
            .wait_timeout_while(guard, timeout, |done| !*done)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.request_shutdown();
        if !self.wait_for_shutdown(EXIT_WAIT) {
            log::warn!("backend belum selesai dalam batas waktu keluar");
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
