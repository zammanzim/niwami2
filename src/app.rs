//! Application layer: owns the window state, applies worker events and UI actions.

use std::time::{Duration, Instant};

use crate::backend::{Backend, Waker};
use crate::model::{Action, ChatSummary, Event, LinkState, Me, MessageView};
use crate::ui::media::MediaCache;
use crate::ui::theme;

/// How long the "history synced" note stays visible after reaching 100%.
const SYNC_DONE_LINGER: Duration = Duration::from_secs(4);
/// How long closing the window waits for the worker thread.
const EXIT_WAIT: Duration = Duration::from_secs(8);

pub struct App {
    backend: Backend,
    /// Connection and pairing state reported by the worker.
    pub link: LinkState,
    /// The linked account shown in the sidebar.
    pub me: Me,
    /// Chat list snapshot, already ordered by the worker.
    pub chats: Vec<ChatSummary>,
    /// Currently open chat, if any.
    pub active_chat: Option<String>,
    /// Latest messages of the open chat in chronological order.
    pub messages: Vec<MessageView>,
    /// Chat list filter typed by the user.
    pub search: String,
    /// Text in the composer of the open chat.
    pub draft: String,
    /// History sync percentage while syncing, then 100 for a short while.
    pub sync_progress: Option<u8>,
    sync_clear_at: Option<Instant>,
    /// Transient error shown in the top banner.
    pub error: Option<String>,
    /// Whether the logout confirmation dialog is open.
    pub confirm_logout: bool,
    /// A logout request is in flight.
    pub logging_out: bool,
    /// Scroll the open conversation to the newest message on the next frame.
    pub scroll_to_bottom: bool,
    /// Focus the composer on the next frame.
    pub focus_composer: bool,
    /// Decoded thumbnails and full images for the open conversation.
    pub media_cache: MediaCache,
    actions: Vec<Action>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, waker: &Waker, backend: Backend) -> Self {
        waker.attach(&cc.egui_ctx);
        theme::install(&cc.egui_ctx);
        Self {
            backend,
            link: LinkState::Starting,
            me: Me::default(),
            chats: Vec::new(),
            active_chat: None,
            messages: Vec::new(),
            search: String::new(),
            draft: String::new(),
            sync_progress: None,
            sync_clear_at: None,
            error: None,
            confirm_logout: false,
            logging_out: false,
            scroll_to_bottom: false,
            focus_composer: false,
            media_cache: MediaCache::default(),
            actions: Vec::new(),
        }
    }

    /// Queues a user intent; it is applied after the current frame is drawn.
    pub fn act(&mut self, action: Action) {
        self.actions.push(action);
    }

    fn pump_events(&mut self) {
        for event in self.backend.poll() {
            self.handle_event(event);
        }
        if let Some(deadline) = self.sync_clear_at
            && Instant::now() >= deadline
        {
            self.sync_progress = None;
            self.sync_clear_at = None;
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Status(link) => {
                if matches!(link, LinkState::Unlinked) {
                    self.logging_out = false;
                }
                self.link = link;
            }
            Event::Me(me) => self.me = me,
            Event::Chats(chats) => self.chats = chats,
            Event::Conversation { chat_id, messages } => {
                if self.active_chat.as_deref() != Some(chat_id.as_str()) {
                    return;
                }
                let changed = self.messages.len() != messages.len()
                    || self.messages.last().map(|m| (&m.id, m.status))
                        != messages.last().map(|m| (&m.id, m.status));
                self.messages = messages;
                if changed && !self.messages.is_empty() {
                    self.scroll_to_bottom = true;
                }
            }
            Event::ChatClosed => {
                self.active_chat = None;
                self.messages.clear();
                self.media_cache.clear();
                self.draft.clear();
                self.search.clear();
                self.confirm_logout = false;
                self.logging_out = false;
                self.scroll_to_bottom = false;
                self.focus_composer = false;
                self.sync_progress = None;
                self.sync_clear_at = None;
            }
            Event::MessageStatus {
                chat_id,
                message_id,
                status,
            } => {
                if self.active_chat.as_deref() == Some(chat_id.as_str())
                    && let Some(message) = self.messages.iter_mut().find(|m| m.id == message_id)
                {
                    message.status = status;
                }
            }
            Event::SyncProgress(progress) => {
                self.sync_progress = Some(progress);
                if progress >= 100 {
                    self.sync_clear_at = Some(Instant::now() + SYNC_DONE_LINGER);
                } else {
                    self.sync_clear_at = None;
                }
            }
            Event::Error(message) => self.error = Some(message),
        }
    }

    fn apply_action(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::OpenChat(chat_id) => {
                if self.active_chat.as_deref() == Some(chat_id.as_str()) {
                    return;
                }
                self.active_chat = Some(chat_id.clone());
                self.messages.clear();
                self.media_cache.clear();
                self.draft.clear();
                self.scroll_to_bottom = true;
                self.focus_composer = true;
                self.backend.dispatch(&Action::OpenChat(chat_id));
            }
            Action::SendText { chat_id, text } => {
                let text = text.trim().to_owned();
                if text.is_empty() {
                    return;
                }
                if self.active_chat.as_deref() == Some(chat_id.as_str()) {
                    self.draft.clear();
                    self.scroll_to_bottom = true;
                }
                self.backend.dispatch(&Action::SendText { chat_id, text });
            }
            Action::Resend {
                chat_id,
                message_id,
            } => {
                self.backend.dispatch(&Action::Resend {
                    chat_id,
                    message_id,
                });
            }
            Action::DownloadMedia {
                chat_id,
                message_id,
            } => {
                // The worker emits a fresh conversation snapshot as soon as
                // the download starts, which flips the button to a spinner.
                self.backend.dispatch(&Action::DownloadMedia {
                    chat_id,
                    message_id,
                });
            }
            Action::SendMedia {
                chat_id,
                path,
                caption,
            } => {
                // Catch empty or oversized files before clearing the draft so
                // the caption is not lost when the worker rejects the upload.
                if let Err(message) = crate::media::prepare_upload(&path) {
                    self.error = Some(message.to_owned());
                    return;
                }
                let caption = caption.trim().to_owned();
                if self.active_chat.as_deref() == Some(chat_id.as_str()) {
                    self.draft.clear();
                    self.scroll_to_bottom = true;
                }
                self.backend.dispatch(&Action::SendMedia {
                    chat_id,
                    path,
                    caption,
                });
            }
            Action::OpenPath(path) => {
                if let Err(error) = crate::util::open_path(&path) {
                    log::warn!("berkas media tidak dapat dibuka: {error}");
                    self.error = Some("Berkas tidak dapat dibuka".to_owned());
                }
            }
            Action::Copy(text) => ctx.copy_text(text),
            Action::AskLogout => self.confirm_logout = true,
            Action::CancelLogout => self.confirm_logout = false,
            Action::Logout => {
                self.confirm_logout = false;
                self.logging_out = true;
                self.backend.dispatch(&Action::Logout);
            }
            Action::Reconnect => self.backend.dispatch(&Action::Reconnect),
            Action::DismissError => self.error = None,
            Action::Quit => {
                self.backend.request_shutdown();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn flush_actions(&mut self, ctx: &egui::Context) {
        if self.actions.is_empty() {
            return;
        }
        let actions = std::mem::take(&mut self.actions);
        for action in actions {
            self.apply_action(action, ctx);
        }
        ctx.request_repaint();
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.pump_events();
        crate::ui::show(self, ui);
        let ctx = ui.ctx().clone();
        self.flush_actions(&ctx);
        if let Some(deadline) = self.sync_clear_at {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.backend.request_shutdown();
        if !self.backend.wait_for_shutdown(EXIT_WAIT) {
            log::warn!("backend belum selesai saat jendela ditutup");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MessageStatus;

    #[test]
    fn status_events_follow_the_worker() {
        // A tiny state-only check: LinkState::can_send gates sending.
        assert!(LinkState::Connected.can_send());
        assert!(!LinkState::Connecting.can_send());
        let offline = LinkState::Disconnected {
            reason: "putus".to_owned(),
        };
        assert!(!offline.can_send());
        assert_eq!(MessageStatus::Pending.rank(), 0);
    }
}
