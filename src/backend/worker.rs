//! Worker loop: owns the encrypted archive and the WhatsApp protocol client.
//!
//! The worker runs on a Tokio runtime inside its own OS thread. It receives
//! commands from the UI, protocol events from whatsapp-rust, and completion
//! notices from short-lived send tasks. Every state change is written to the
//! archive first and then announced to the UI as a fresh snapshot.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use whatsapp_rust::bot::{Bot, BotHandle};
use whatsapp_rust::pair::NATIVE_CAMERA_DEEP_LINK_PREFIX;
use whatsapp_rust::prelude::{
    Client, Jid, MessageBuilderExt as _, MessageExt as _, MessageId, SendOptions, SendRequest, wa,
};
use whatsapp_rust::store::SqliteStore;
use whatsapp_rust::types::events as wa_events;
use whatsapp_rust::types::message::MessageSource;
use whatsapp_rust::types::presence::ReceiptType;
use whatsapp_rust::wacore::history_sync::{HistorySyncStream, MAX_DECOMPRESSED};
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::wacore_binary::jid::JidExt;

use crate::archive::{Archive, ChatRecord, HistoryChatMeta, NewMessage};
use crate::backend::Waker;
use crate::model::{ChatSummary, Event, LinkState, Me, MessageStatus, MessageView};
use crate::paths::AppPaths;
use crate::util;

/// How many messages of one conversation are sent to the UI.
const CONVERSATION_LIMIT: u32 = 300;
/// How long an unlink request waits for WhatsApp before clearing locally.
const LOGOUT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a graceful bot shutdown may take.
const BOT_STOP_TIMEOUT: Duration = Duration::from_secs(4);

/// Commands the UI sends to the worker.
pub(crate) enum Command {
    OpenChat(String),
    SendText {
        chat_id: String,
        text: String,
    },
    Resend {
        chat_id: String,
        message_id: String,
    },
    Logout,
    Reconnect,
    Shutdown,
}

/// A protocol event tagged with the connection generation that produced it.
struct RawDelivery {
    generation: u64,
    event: Arc<wa_events::Event>,
}

/// Forwards the few protocol events the worker cares about into its channel.
struct RawEvents {
    sender: mpsc::UnboundedSender<RawDelivery>,
    generation: u64,
}

impl wa_events::EventHandler for RawEvents {
    fn handle_event(&self, event: Arc<wa_events::Event>) {
        if relevant(&event) {
            let _ = self.sender.send(RawDelivery {
                generation: self.generation,
                event,
            });
        }
    }
}

/// Only these protocol events can change what the Phase 1 UI shows.
fn relevant(event: &wa_events::Event) -> bool {
    use wa_events::Event as E;
    matches!(
        event,
        E::Connected(_)
            | E::Disconnected(_)
            | E::PairingQrCode(_)
            | E::PairSuccess(_)
            | E::PairError(_)
            | E::PairingQrCodesExhausted(_)
            | E::QrScannedWithoutMultidevice(_)
            | E::LoggedOut(_)
            | E::ConnectFailure(_)
            | E::StreamReplaced(_)
            | E::TemporaryBan(_)
            | E::ClientOutdated(_)
            | E::Messages(_)
            | E::UndecryptableMessage(_)
            | E::Receipt(_)
            | E::ServerAck(_)
            | E::SelfPushNameUpdated(_)
            | E::HistorySync(_)
            | E::ContactUpdate(_)
    )
}

/// Notices from tasks the worker spawned itself.
enum InternalEvent {
    SendFinished {
        generation: u64,
        chat_id: String,
        message_id: String,
        /// `Err(())` means the send failed; details are not kept to avoid
        /// carrying peer identifiers around in logs or UI state.
        result: std::result::Result<(), ()>,
    },
}

/// Queues events for the UI and wakes its event loop.
#[derive(Clone)]
struct Emitter {
    events: mpsc::UnboundedSender<Event>,
    waker: Waker,
}

impl Emitter {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
        self.waker.wake();
    }
}

struct Worker {
    paths: AppPaths,
    archive: Archive,
    emitter: Emitter,
    raw_tx: mpsc::UnboundedSender<RawDelivery>,
    internal_tx: mpsc::UnboundedSender<InternalEvent>,
    bot: Option<BotHandle>,
    client: Option<Arc<Client>>,
    /// Bumped whenever the running connection is discarded for good
    /// (logout or a bot restart). Callbacks and send tasks from an older
    /// generation are ignored when their events arrive late.
    generation: u64,
    link: LinkState,
    me: Me,
    active_chat: Option<String>,
    /// Display names by canonical id (phone-number JIDs).
    contacts: HashMap<String, String>,
    /// LID user part -> phone-number user part.
    lid_to_pn: HashMap<String, String>,
}

/// Entry point of the backend thread: runs the worker future on the runtime.
pub(crate) async fn run(
    paths: AppPaths,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Event>,
    waker: Waker,
) {
    let emitter = Emitter { events, waker };
    let (raw_tx, mut raw_rx) = mpsc::unbounded_channel();
    let (internal_tx, mut internal_rx) = mpsc::unbounded_channel();

    let archive = match Archive::open(&paths.archive_path()) {
        Ok(archive) => archive,
        Err(error) => {
            log::warn!("arsip lokal tidak dapat dibuka: {error}");
            emitter.emit(Event::Error(format!(
                "Arsip lokal tidak dapat dibuka: {error}"
            )));
            emitter.emit(Event::Status(LinkState::Failed {
                message: "Arsip lokal tidak dapat dibuka. Periksa Windows Credential Manager lalu jalankan ulang Niwami2.".to_owned(),
            }));
            // Stay responsive to Shutdown so the window can still close.
            wait_for_shutdown(&mut commands).await;
            return;
        }
    };

    let contacts = match archive.contacts() {
        Ok(contacts) => contacts,
        Err(error) => {
            log::warn!("daftar kontak tidak dapat dibaca: {error}");
            HashMap::new()
        }
    };
    let lid_to_pn = match archive.lids() {
        Ok(lids) => lids,
        Err(error) => {
            log::warn!("pemetaan LID tidak dapat dibaca: {error}");
            HashMap::new()
        }
    };

    let mut worker = Worker {
        paths,
        archive,
        emitter,
        raw_tx,
        internal_tx,
        bot: None,
        client: None,
        generation: 0,
        link: LinkState::Starting,
        me: Me::default(),
        active_chat: None,
        contacts,
        lid_to_pn,
    };

    worker.set_link(LinkState::Starting);
    worker.start_bot().await;
    worker
        .event_loop(&mut commands, &mut raw_rx, &mut internal_rx)
        .await;
}

async fn wait_for_shutdown(commands: &mut mpsc::UnboundedReceiver<Command>) {
    while let Some(command) = commands.recv().await {
        if matches!(command, Command::Shutdown) {
            break;
        }
    }
}

impl Worker {
    async fn event_loop(
        &mut self,
        commands: &mut mpsc::UnboundedReceiver<Command>,
        raw_rx: &mut mpsc::UnboundedReceiver<RawDelivery>,
        internal_rx: &mut mpsc::UnboundedReceiver<InternalEvent>,
    ) {
        loop {
            tokio::select! {
                biased;
                command = commands.recv() => {
                    match command {
                        Some(Command::Shutdown) | None => {
                            self.shutdown().await;
                            break;
                        }
                        Some(command) => {
                            self.handle_command(command).await;
                        }
                    }
                }
                Some(delivery) = raw_rx.recv() => {
                    if delivery.generation == self.generation {
                        self.handle_raw(delivery.event).await;
                    }
                }
                Some(internal) = internal_rx.recv() => {
                    self.handle_internal(internal);
                }
            }
        }
    }

    async fn shutdown(&mut self) {
        self.stop_bot().await;
    }

    // ---- status and identity ------------------------------------------------

    fn set_link(&mut self, state: LinkState) {
        if self.link != state {
            self.link = state.clone();
            self.emitter.emit(Event::Status(state));
        }
    }

    fn emit_error(&self, message: impl Into<String>) {
        self.emitter.emit(Event::Error(message.into()));
    }

    fn remember_me(&mut self, pn: Option<String>, name: Option<String>) {
        let mut changed = false;
        if let Some(pn) = pn {
            if self.me.id.as_deref() != Some(pn.as_str()) {
                self.me.id = Some(pn);
                changed = true;
            }
        }
        if let Some(name) = name {
            if self.me.name.as_deref() != Some(name.as_str()) {
                self.me.name = Some(name);
                changed = true;
            }
        }
        if changed {
            self.emitter.emit(Event::Me(self.me.clone()));
        }
    }

    // ---- bot lifecycle ------------------------------------------------------

    async fn start_bot(&mut self) {
        if let Err(error) = self.paths.ensure() {
            log::warn!("folder data tidak dapat dibuat: {error}");
            self.set_link(LinkState::Failed {
                message: "Folder data Niwami2 tidak dapat dibuat".to_owned(),
            });
            return;
        }
        let path = self.paths.device_store_path();
        let store = match SqliteStore::open(&path.to_string_lossy()).await {
            Ok(store) => store,
            Err(error) => {
                log::warn!("penyimpanan sesi perangkat tidak dapat dibuka: {error}");
                self.set_link(LinkState::Failed {
                    message: "Penyimpanan sesi perangkat tidak dapat dibuka".to_owned(),
                });
                return;
            }
        };

        let generation = self.generation;
        let handler = RawEvents {
            sender: self.raw_tx.clone(),
            generation,
        };
        let props = DevicePropsOverride::new()
            .with_os(device_name())
            .with_version(app_version())
            .with_platform_type(wa::device_props::PlatformType::DESKTOP);
        let built = Bot::builder()
            .with_backend(store)
            .with_device_props(props)
            .with_event_handler(handler)
            .build()
            .await;
        let bot = match built {
            Ok(bot) => bot,
            Err(error) => {
                log::warn!("klien WhatsApp tidak dapat dibuat: {error}");
                self.set_link(LinkState::Failed {
                    message: "Klien WhatsApp tidak dapat dimulai".to_owned(),
                });
                return;
            }
        };

        let handle = bot.spawn();
        let client = handle.client();
        let linked = client.pn().is_some();
        let pn = client.pn().map(|jid| canonical_jid_string(&jid));
        let name = non_empty(client.push_name().as_str());
        self.bot = Some(handle);
        self.client = Some(client);
        if linked {
            self.remember_me(pn, name);
            self.set_link(LinkState::Connecting);
        } else {
            self.set_link(LinkState::Unlinked);
        }
    }

    async fn stop_bot(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.client = None;
        if let Some(handle) = self.bot.take() {
            if tokio::time::timeout(BOT_STOP_TIMEOUT, handle.shutdown())
                .await
                .is_err()
            {
                log::warn!("bot WhatsApp tidak berhenti tepat waktu");
            }
        }
    }

    async fn restart_bot(&mut self) {
        self.stop_bot().await;
        self.start_bot().await;
    }

    // ---- commands -----------------------------------------------------------

    async fn handle_command(&mut self, command: Command) {
        match command {
            Command::OpenChat(chat_id) => self.open_chat(chat_id),
            Command::SendText { chat_id, text } => self.send_text(chat_id, text).await,
            Command::Resend {
                chat_id,
                message_id,
            } => self.resend(chat_id, message_id).await,
            Command::Logout => self.logout().await,
            Command::Reconnect => self.reconnect().await,
            Command::Shutdown => {}
        }
    }

    fn open_chat(&mut self, chat_id: String) {
        self.active_chat = Some(chat_id.clone());
        match self.archive.mark_read(&chat_id) {
            Ok(true) => self.emit_chats(),
            Ok(false) => {}
            Err(error) => log::warn!("chat tidak dapat ditandai dibaca: {error}"),
        }
        self.emit_conversation(&chat_id);
    }

    async fn send_text(&mut self, chat_id: String, text: String) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if !self.link.can_send() {
            self.emit_error("Belum terhubung ke WhatsApp. Tunggu hingga koneksi pulih.");
            return;
        }
        let Some(client) = self.client.clone() else {
            self.emit_error("Klien WhatsApp belum siap");
            return;
        };
        let Ok(jid) = Jid::from_str(&chat_id) else {
            self.emit_error("Tujuan chat tidak valid");
            return;
        };

        let message_id = client.generate_message_id();
        let id = message_id.as_str().to_owned();
        let message = NewMessage {
            id: id.clone(),
            chat_id: chat_id.clone(),
            sender: String::new(),
            sender_name: String::new(),
            from_me: true,
            timestamp: util::now_secs(),
            kind: "text".to_owned(),
            body: text.to_owned(),
            status: MessageStatus::Pending,
        };
        let is_group = jid.is_group();
        let stored = self.archive.in_transaction(|tx| {
            tx.ensure_chat(&chat_id, is_group)?;
            tx.insert_message(&message, false)?;
            Ok(())
        });
        if let Err(error) = stored {
            log::warn!("pesan keluar tidak dapat disimpan: {error}");
            self.emit_error("Pesan tidak dapat disimpan ke arsip");
            return;
        }

        if self.active_chat.as_deref() == Some(chat_id.as_str()) {
            self.emit_conversation(&chat_id);
        }
        self.emit_chats();
        self.spawn_send(client, jid, chat_id, message_id, text.to_owned());
    }

    async fn resend(&mut self, chat_id: String, message_id: String) {
        if !self.link.can_send() {
            self.emit_error("Belum terhubung ke WhatsApp. Tunggu hingga koneksi pulih.");
            return;
        }
        let Some(client) = self.client.clone() else {
            self.emit_error("Klien WhatsApp belum siap");
            return;
        };
        let Ok(jid) = Jid::from_str(&chat_id) else {
            return;
        };
        let (body, status) = match self.archive.message_body_status(&chat_id, &message_id) {
            Ok(Some(found)) => found,
            Ok(None) => return,
            Err(error) => {
                log::warn!("pesan gagal dibaca ulang: {error}");
                return;
            }
        };
        if status != MessageStatus::Failed {
            return;
        }
        let Ok(parsed_id) = MessageId::new(&message_id) else {
            return;
        };
        if let Err(error) =
            self.archive
                .set_message_status(&chat_id, &message_id, MessageStatus::Pending)
        {
            log::warn!("status pesan tidak dapat diubah: {error}");
            return;
        }
        self.emitter.emit(Event::MessageStatus {
            chat_id: chat_id.clone(),
            message_id: message_id.clone(),
            status: MessageStatus::Pending,
        });
        self.spawn_send(client, jid, chat_id, parsed_id, body);
    }

    fn spawn_send(
        &self,
        client: Arc<Client>,
        jid: Jid,
        chat_id: String,
        message_id: MessageId,
        text: String,
    ) {
        let generation = self.generation;
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            let request = SendRequest::new(&jid, wa::Message::text(text))
                .with_options(SendOptions::default().with_message_id(message_id.clone()));
            let result = match client.send(request).await {
                Ok(_) => Ok(()),
                Err(_) => {
                    log::warn!("pesan keluar gagal dikirim");
                    Err(())
                }
            };
            let _ = internal.send(InternalEvent::SendFinished {
                generation,
                chat_id,
                message_id: message_id.into_string(),
                result,
            });
        });
    }

    fn handle_internal(&mut self, event: InternalEvent) {
        match event {
            InternalEvent::SendFinished {
                generation,
                chat_id,
                message_id,
                result,
            } => {
                if generation != self.generation {
                    return;
                }
                let changed = match result {
                    Ok(()) => {
                        self.archive
                            .upgrade_status(&chat_id, &message_id, MessageStatus::Sent)
                    }
                    Err(()) => self.archive.fail_message(&chat_id, &message_id),
                };
                match changed {
                    Ok(true) => {
                        let status = match result {
                            Ok(()) => MessageStatus::Sent,
                            Err(()) => MessageStatus::Failed,
                        };
                        self.emitter.emit(Event::MessageStatus {
                            chat_id,
                            message_id,
                            status,
                        });
                        if status == MessageStatus::Failed {
                            self.emit_error(
                                "Pesan gagal dikirim. Periksa koneksi lalu coba lagi.",
                            );
                        }
                    }
                    Ok(false) => {}
                    Err(error) => log::warn!("status pesan tidak dapat diperbarui: {error}"),
                }
            }
        }
    }

    async fn reconnect(&mut self) {
        match self.client.clone() {
            Some(client) => {
                if self.me.id.is_some() {
                    self.set_link(LinkState::Connecting);
                }
                tokio::spawn(async move {
                    client.reconnect_immediately().await;
                });
            }
            None => self.start_bot().await,
        }
    }

    async fn logout(&mut self) {
        if self.me.id.is_none() {
            return;
        }
        if let Some(client) = self.client.clone() {
            if tokio::time::timeout(LOGOUT_TIMEOUT, client.logout())
                .await
                .is_err()
            {
                log::warn!("permintaan keluar ke WhatsApp melewati batas waktu");
            }
        }
        self.on_logged_out().await;
    }

    /// Clears the local account after it was unlinked (here or on the phone).
    async fn on_logged_out(&mut self) {
        self.stop_bot().await;
        if let Err(error) = self.archive.clear() {
            log::warn!("arsip tidak dapat dikosongkan saat keluar: {error}");
        }
        self.contacts.clear();
        self.lid_to_pn.clear();
        self.active_chat = None;
        self.me = Me::default();
        self.emitter.emit(Event::Me(Me::default()));
        self.emitter.emit(Event::ChatClosed);
        self.emitter.emit(Event::Chats(Vec::new()));
        remove_device_files(&self.paths);
        self.set_link(LinkState::Unlinked);
        // A fresh store, so the QR screen can offer a new link right away.
        self.start_bot().await;
    }

    // ---- protocol events ----------------------------------------------------

    async fn handle_raw(&mut self, event: Arc<wa_events::Event>) {
        use wa_events::Event as E;
        match event.as_ref() {
            E::PairingQrCode(qr) => {
                log::info!("kode QR penautan baru tersedia");
                self.set_link(LinkState::Qr {
                    code: format!("{NATIVE_CAMERA_DEEP_LINK_PREFIX}{}", qr.code),
                });
            }
            E::PairSuccess(pair) => {
                self.learn_pair(&pair.lid, &pair.id);
                self.set_link(LinkState::Connecting);
                let pn = Some(canonical_jid_string(&pair.id));
                let name = self
                    .client
                    .as_ref()
                    .map(|client| client.push_name().to_string())
                    .and_then(|name| non_empty(&name));
                self.remember_me(pn, name);
            }
            E::Connected(_) => {
                let (pn, lid, name) = match &self.client {
                    Some(client) => (
                        client.pn(),
                        client.lid(),
                        Some(client.push_name().to_string()),
                    ),
                    None => (None, None, None),
                };
                if let (Some(pn), Some(lid)) = (&pn, &lid) {
                    self.learn_pair(lid, pn);
                }
                let pn = pn.map(|jid| canonical_jid_string(&jid));
                let name = name.as_deref().and_then(non_empty);
                self.remember_me(pn, name);
                log::info!("terhubung ke WhatsApp");
                self.set_link(LinkState::Connected);
                self.emit_chats();
                if let Some(chat_id) = self.active_chat.clone() {
                    self.emit_conversation(&chat_id);
                }
            }
            E::Disconnected(disconnected) => {
                if matches!(self.link, LinkState::Connected | LinkState::Connecting) {
                    self.set_link(LinkState::Disconnected {
                        reason: disconnected.reason.to_string(),
                    });
                }
            }
            E::LoggedOut(_) => {
                log::info!("akun dikeluarkan dari perangkat tertaut");
                self.on_logged_out().await;
            }
            E::ConnectFailure(failure) => {
                if !failure.reason.is_logged_out() {
                    log::warn!("percobaan koneksi WhatsApp gagal");
                    self.emit_error("Koneksi ke WhatsApp gagal. Mencoba lagi…");
                }
            }
            E::StreamReplaced(_) => {
                self.emit_error("Sesi WhatsApp diganti oleh perangkat lain");
            }
            E::TemporaryBan(_) => {
                self.set_link(LinkState::Failed {
                    message: "Akun sementara diblokir oleh WhatsApp".to_owned(),
                });
            }
            E::ClientOutdated(_) => {
                self.set_link(LinkState::Failed {
                    message: "Versi Niwami2 ditolak oleh WhatsApp. Perbarui aplikasi."
                        .to_owned(),
                });
            }
            E::PairError(_) => {
                log::warn!("penautan perangkat gagal");
                self.emit_error("Penautan perangkat gagal. Coba pindai kode QR terbaru.");
            }
            E::QrScannedWithoutMultidevice(_) => {
                self.emit_error(
                    "Aktifkan fitur perangkat tertaut di ponsel Anda terlebih dahulu",
                );
            }
            E::PairingQrCodesExhausted(exhausted) => {
                if matches!(self.link, LinkState::Qr { .. }) {
                    self.set_link(LinkState::Unlinked);
                }
                if exhausted.disconnected {
                    // A QR-only client that ran out of codes is shut down for
                    // good; a new client over the same store asks for fresh ones.
                    self.restart_bot().await;
                }
            }
            E::Messages(batch) => self.handle_messages(batch).await,
            E::UndecryptableMessage(message) => self.handle_undecryptable(message).await,
            E::Receipt(receipt) => self.handle_receipt(receipt),
            E::ServerAck(ack) => self.handle_server_ack(ack),
            E::SelfPushNameUpdated(update) => {
                if let Some(name) = non_empty(&update.new_name) {
                    self.remember_me(self.me.id.clone(), Some(name));
                }
            }
            E::ContactUpdate(update) => self.handle_contact_update(update),
            E::HistorySync(lazy) => self.handle_history_sync(lazy).await,
            _ => {}
        }
    }

    // ---- identities and names -----------------------------------------------

    fn learn_pair(&mut self, a: &Jid, b: &Jid) {
        let a = account_jid(a);
        let b = account_jid(b);
        if a.is_lid() && b.is_pn() {
            self.learn_lid(a.user_base(), b.user_base());
        } else if a.is_pn() && b.is_lid() {
            self.learn_lid(b.user_base(), a.user_base());
        }
    }

    fn learn_lid(&mut self, lid: &str, pn: &str) {
        if lid.is_empty() || pn.is_empty() {
            return;
        }
        if self.lid_to_pn.get(lid).map(String::as_str) == Some(pn) {
            return;
        }
        self.lid_to_pn.insert(lid.to_owned(), pn.to_owned());
        if let Err(error) = self.archive.learn_lid(lid, pn) {
            log::warn!("pemetaan LID tidak dapat disimpan: {error}");
        }
    }

    fn learn_source(&mut self, source: &MessageSource) {
        if let Some(alt) = &source.sender_alt {
            self.learn_pair(&source.sender, alt);
        }
        if let Some(alt) = &source.recipient_alt {
            let target = source.recipient.as_ref().unwrap_or(&source.chat);
            self.learn_pair(target, alt);
        }
    }

    /// Archive id for a JID: privacy ids with a known phone number are filed
    /// under the phone number so both spellings land in one chat.
    fn canonical(&self, jid: &Jid) -> String {
        let jid = account_jid(jid);
        if jid.is_lid()
            && let Some(pn) = self.lid_to_pn.get(jid.user_base())
        {
            return format!("{pn}@s.whatsapp.net");
        }
        jid.to_non_ad_string()
    }

    fn canonical_str(&self, id: &str) -> String {
        match Jid::from_str(id) {
            Ok(jid) => self.canonical(&jid),
            Err(_) => id.to_owned(),
        }
    }

    async fn resolve_lid_chat(&mut self, chat: &Jid) {
        let chat = account_jid(chat);
        if !chat.is_lid() || self.lid_to_pn.contains_key(chat.user_base()) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        match client.get_lid_pn_entry(&chat).await {
            Ok(Some(entry)) => self.learn_lid(&entry.lid, &entry.phone_number),
            Ok(None) => {}
            Err(_) => log::debug!("pemetaan privasi belum tersedia"),
        }
    }

    /// Stores a display name learned from a message or contact sync.
    /// Returns whether the name was new or changed.
    fn remember_push_name(&mut self, id: &str, name: &str) -> bool {
        if id.is_empty() || util::is_group_id(id) {
            return false;
        }
        let Some(name) = non_empty(name) else {
            return false;
        };
        if self.contacts.get(id).map(String::as_str) == Some(name.as_str()) {
            return false;
        }
        self.contacts.insert(id.to_owned(), name.clone());
        if let Err(error) = self.archive.upsert_contact(id, &name) {
            log::warn!("nama kontak tidak dapat disimpan: {error}");
        }
        true
    }

    fn handle_contact_update(&mut self, update: &wa_events::ContactUpdate) {
        let action = &update.action;
        if let (Some(lid), Some(pn)) = (&action.lid_jid, &action.pn_jid)
            && let (Ok(lid), Ok(pn)) = (Jid::from_str(lid), Jid::from_str(pn))
        {
            self.learn_pair(&lid, &pn);
        }
        let name = action
            .full_name
            .as_deref()
            .and_then(non_empty)
            .or_else(|| action.first_name.as_deref().and_then(non_empty));
        let Some(name) = name else {
            return;
        };
        let id = self.canonical(&update.jid);
        if self.remember_push_name(&id, &name) {
            self.emit_chats();
            if self.active_chat.as_deref() == Some(id.as_str()) {
                self.emit_conversation(&id);
            }
        }
    }

    // ---- live messages ------------------------------------------------------

    async fn handle_messages(&mut self, batch: &wa_events::MessageBatch) {
        let mut touched: HashSet<String> = HashSet::new();
        for inbound in batch.messages.iter() {
            let info = inbound.info.as_ref();
            if info.is_status_stanza {
                continue;
            }
            let source = &info.source;
            if chat_excluded(&source.chat) {
                continue;
            }
            self.learn_source(source);
            self.resolve_lid_chat(&source.chat).await;

            let Some((kind, body)) = classify_message(inbound.message.as_ref()) else {
                continue;
            };
            let chat_id = self.canonical(&source.chat);
            if chat_id.is_empty() {
                continue;
            }
            let is_group = source.is_group || util::is_group_id(&chat_id);
            let from_me = source.is_from_me;
            let push_name = non_empty(info.push_name.as_str());
            let (sender, sender_name) = if !is_group || from_me {
                (String::new(), String::new())
            } else {
                let sender = self.canonical(&source.sender);
                let sender_name = push_name.clone().unwrap_or_default();
                if let Some(name) = &push_name {
                    self.remember_push_name(&sender, name);
                }
                (sender, sender_name)
            };
            if !is_group
                && !from_me
                && let Some(name) = &push_name
            {
                self.remember_push_name(&chat_id, name);
            }

            let message = NewMessage {
                id: info.id.as_str().to_owned(),
                chat_id: chat_id.clone(),
                sender,
                sender_name,
                from_me,
                timestamp: info.timestamp.as_secs(),
                kind,
                body,
                status: MessageStatus::Sent,
            };
            let bump_unread = !from_me && self.active_chat.as_deref() != Some(chat_id.as_str());
            if self.store_live_message(&chat_id, is_group, &message, bump_unread) {
                touched.insert(chat_id);
            }
        }
        if touched.is_empty() {
            return;
        }
        self.emit_chats();
        if let Some(active) = self.active_chat.clone()
            && touched.contains(&active)
        {
            self.emit_conversation(&active);
        }
    }

    fn store_live_message(
        &mut self,
        chat_id: &str,
        is_group: bool,
        message: &NewMessage,
        bump_unread: bool,
    ) -> bool {
        let stored = self.archive.in_transaction(|tx| {
            tx.ensure_chat(chat_id, is_group)?;
            tx.insert_message(message, bump_unread)
        });
        match stored {
            Ok(inserted) => inserted,
            Err(error) => {
                log::warn!("pesan tidak dapat disimpan: {error}");
                false
            }
        }
    }

    async fn handle_undecryptable(&mut self, event: &wa_events::UndecryptableMessage) {
        let info = event.info.as_ref();
        if info.is_status_stanza {
            return;
        }
        let source = &info.source;
        if chat_excluded(&source.chat) {
            return;
        }
        self.learn_source(source);
        self.resolve_lid_chat(&source.chat).await;

        let chat_id = self.canonical(&source.chat);
        if chat_id.is_empty() {
            return;
        }
        let is_group = source.is_group || util::is_group_id(&chat_id);
        let from_me = source.is_from_me;
        let sender = if is_group && !from_me {
            self.canonical(&source.sender)
        } else {
            String::new()
        };
        let body = if event.is_unavailable {
            "[Pesan tidak tersedia]"
        } else {
            "[Pesan tidak dapat didekripsi]"
        };
        let message = NewMessage {
            id: info.id.as_str().to_owned(),
            chat_id: chat_id.clone(),
            sender,
            sender_name: String::new(),
            from_me,
            timestamp: info.timestamp.as_secs(),
            kind: "unsupported".to_owned(),
            body: body.to_owned(),
            status: MessageStatus::Sent,
        };
        let bump_unread = !from_me && self.active_chat.as_deref() != Some(chat_id.as_str());
        if self.store_live_message(&chat_id, is_group, &message, bump_unread) {
            self.emit_chats();
            if self.active_chat.as_deref() == Some(chat_id.as_str()) {
                self.emit_conversation(&chat_id);
            }
        }
    }

    // ---- receipts -----------------------------------------------------------

    fn handle_receipt(&mut self, receipt: &wa_events::Receipt) {
        self.learn_source(&receipt.source);
        if receipt.source.chat.is_status_broadcast() || receipt.source.chat.is_newsletter() {
            return;
        }
        let status = match receipt.r#type {
            ReceiptType::Delivered | ReceiptType::Inactive => MessageStatus::Delivered,
            ReceiptType::Read
            | ReceiptType::Played
            | ReceiptType::ReadSelf
            | ReceiptType::PlayedSelf => MessageStatus::Read,
            ReceiptType::Sent | ReceiptType::Sender => MessageStatus::Sent,
            _ => return,
        };
        let chat_id = self.canonical(&receipt.source.chat);
        for id in &receipt.message_ids {
            let message_id = id.as_str().to_owned();
            match self.archive.upgrade_status(&chat_id, &message_id, status) {
                Ok(true) => {
                    self.emitter.emit(Event::MessageStatus {
                        chat_id: chat_id.clone(),
                        message_id,
                        status,
                    });
                }
                Ok(false) => {}
                Err(error) => log::warn!("status pesan tidak dapat diperbarui: {error}"),
            }
        }
    }

    fn handle_server_ack(&mut self, ack: &wa_events::ServerAck) {
        let Some(from) = &ack.from else {
            return;
        };
        if ack
            .class
            .as_deref()
            .is_some_and(|class| class != "message")
        {
            return;
        }
        let chat_id = self.canonical(from);
        let message_id = ack.id.clone();
        if message_id.is_empty() {
            return;
        }
        let (status, changed) = if ack.error.is_some() {
            (
                MessageStatus::Failed,
                self.archive.fail_message(&chat_id, &message_id),
            )
        } else {
            (
                MessageStatus::Sent,
                self.archive
                    .upgrade_status(&chat_id, &message_id, MessageStatus::Sent),
            )
        };
        match changed {
            Ok(true) => {
                self.emitter.emit(Event::MessageStatus {
                    chat_id,
                    message_id,
                    status,
                });
            }
            Ok(false) => {}
            Err(error) => log::warn!("status pengiriman tidak dapat diperbarui: {error}"),
        }
    }

    // ---- history sync -------------------------------------------------------

    async fn handle_history_sync(&mut self, lazy: &wa_events::LazyHistorySync) {
        if let Some(progress) = lazy.progress() {
            self.emitter
                .emit(Event::SyncProgress(progress.min(100) as u8));
        }
        log::info!(
            "riwayat WhatsApp diterima: tipe={} ukuran={} byte",
            lazy.sync_type(),
            lazy.decompressed_size()
        );
        // Hand only the compressed blob to the blocking pool; the stream
        // inflates and decodes there so the worker stays responsive.
        let compressed = lazy.compressed_bytes().to_vec();
        let parsed =
            tokio::task::spawn_blocking(move || parse_history_chunk(&compressed)).await;
        match parsed {
            Ok(Ok(chunk)) => {
                log::info!(
                    "riwayat dibaca: {} chat, {} nama, {} pemetaan",
                    chunk.chats.len(),
                    chunk.push_names.len(),
                    chunk.lids.len()
                );
                self.apply_history(chunk);
            }
            Ok(Err(error)) => {
                log::warn!("sebagian riwayat tidak dapat dibaca: {error}");
                self.emit_error("Sebagian riwayat chat tidak dapat dibaca");
            }
            Err(_) => log::warn!("tugas pembaca riwayat gagal"),
        }
    }

    fn apply_history(&mut self, chunk: HistoryChunk) {
        // 1. Learn every identity pair first so canonicalization below sees them.
        for (lid, pn) in &chunk.lids {
            if let (Ok(lid), Ok(pn)) = (Jid::from_str(lid), Jid::from_str(pn)) {
                self.learn_pair(&lid, &pn);
            }
        }
        for chat in &chunk.chats {
            if let (Some(lid), Some(pn)) = (&chat.lid_jid, &chat.pn_jid)
                && let (Ok(lid), Ok(pn)) = (Jid::from_str(lid), Jid::from_str(pn))
            {
                self.learn_pair(&lid, &pn);
            }
        }

        // 2. Display names from the sync's push-name table.
        let mut push_names: Vec<(String, String)> = Vec::new();
        for (raw_id, name) in &chunk.push_names {
            let Some(name) = non_empty(name) else {
                continue;
            };
            let id = self.canonical_str(raw_id);
            if id.is_empty() || !is_direct_id(&id) {
                continue;
            }
            push_names.push((id, name));
        }

        // 3. Canonicalize chats and their messages.
        let mut chats_to_store: Vec<(HistoryChatMeta, u32, Vec<NewMessage>)> =
            Vec::with_capacity(chunk.chats.len());
        let mut sender_names: Vec<(String, String)> = Vec::new();
        for chat in &chunk.chats {
            let chat_id = self.canonical_str(&chat.raw_id);
            let is_group = util::is_group_id(&chat_id);
            if chat_id.is_empty() || (!is_group && !is_direct_id(&chat_id)) {
                continue;
            }
            let meta = HistoryChatMeta {
                id: chat_id.clone(),
                name: chat.name.clone(),
                is_group,
                archived: chat.archived,
                pinned: chat.pinned,
            };
            let mut messages = Vec::with_capacity(chat.messages.len());
            for raw in &chat.messages {
                let sender = if is_group && !raw.from_me {
                    raw.raw_sender
                        .as_deref()
                        .map(|raw| self.canonical_str(raw))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let push_name = raw.push_name.as_deref().and_then(non_empty);
                let sender_name = if sender.is_empty() {
                    String::new()
                } else {
                    push_name
                        .clone()
                        .or_else(|| self.contacts.get(&sender).cloned())
                        .unwrap_or_default()
                };
                if let Some(name) = &push_name
                    && !sender.is_empty()
                {
                    sender_names.push((sender.clone(), name.clone()));
                }
                messages.push(NewMessage {
                    id: raw.id.clone(),
                    chat_id: chat_id.clone(),
                    sender,
                    sender_name,
                    from_me: raw.from_me,
                    timestamp: raw.timestamp,
                    kind: raw.kind.clone(),
                    body: raw.body.clone(),
                    status: raw.status,
                });
            }
            chats_to_store.push((meta, chat.unread, messages));
        }

        // 4. Update the in-memory name table before emitting snapshots.
        for (id, name) in push_names.iter().chain(sender_names.iter()) {
            self.contacts
                .entry(id.clone())
                .or_insert_with(|| name.clone());
        }

        // 5. Persist the whole chunk in one archive transaction.
        let stored = self.archive.in_transaction(|tx| {
            for (id, name) in &push_names {
                tx.upsert_contact(id, name)?;
            }
            for (id, name) in &sender_names {
                tx.upsert_contact(id, name)?;
            }
            let mut touched = Vec::with_capacity(chats_to_store.len());
            for (meta, unread, messages) in &chats_to_store {
                tx.upsert_history_chat(meta, *unread)?;
                for message in messages {
                    tx.insert_message(message, false)?;
                }
                touched.push(meta.id.clone());
            }
            Ok(touched)
        });
        match stored {
            Ok(touched) => {
                self.emit_chats();
                if let Some(active) = self.active_chat.clone()
                    && touched.iter().any(|id| id == &active)
                {
                    self.emit_conversation(&active);
                }
            }
            Err(error) => {
                log::warn!("riwayat chat tidak dapat disimpan: {error}");
                self.emit_error("Sebagian riwayat chat gagal disimpan");
            }
        }
    }

    // ---- UI snapshots -------------------------------------------------------

    fn emit_chats(&self) {
        let records = match self.archive.chat_records() {
            Ok(records) => records,
            Err(error) => {
                log::warn!("daftar chat tidak dapat dibaca: {error}");
                return;
            }
        };
        let summaries = records
            .into_iter()
            .map(|record| self.summarize_chat(record))
            .collect();
        self.emitter.emit(Event::Chats(summaries));
    }

    fn summarize_chat(&self, record: ChatRecord) -> ChatSummary {
        let title = if record.is_group {
            if record.name.is_empty() {
                util::fallback_title(&record.id, true)
            } else {
                record.name.clone()
            }
        } else if let Some(name) = self.contacts.get(&record.id) {
            name.clone()
        } else if !record.name.is_empty() {
            record.name.clone()
        } else {
            util::fallback_title(&record.id, false)
        };
        let mut preview = String::new();
        if record.last_from_me {
            preview.push_str("Anda: ");
        } else if record.is_group && !record.last_sender_name.is_empty() {
            preview.push_str(&record.last_sender_name);
            preview.push_str(": ");
        }
        preview.push_str(&record.last_body);
        ChatSummary {
            id: record.id,
            title,
            preview: util::preview_line(&preview),
            timestamp: record.last_timestamp,
            unread: record.unread,
            is_group: record.is_group,
            pinned: record.pinned,
        }
    }

    fn emit_conversation(&self, chat_id: &str) {
        let messages = match self.archive.messages_for_chat(chat_id, CONVERSATION_LIMIT) {
            Ok(messages) => messages,
            Err(error) => {
                log::warn!("percakapan tidak dapat dibaca: {error}");
                return;
            }
        };
        let is_group = util::is_group_id(chat_id);
        let messages: Vec<MessageView> = messages
            .into_iter()
            .map(|mut message| {
                if message.from_me || !is_group {
                    message.sender_name.clear();
                } else if message.sender_name.is_empty() {
                    message.sender_name = self
                        .contacts
                        .get(&message.sender)
                        .cloned()
                        .unwrap_or_else(|| util::fallback_title(&message.sender, false));
                }
                message
            })
            .collect();
        self.emitter.emit(Event::Conversation {
            chat_id: chat_id.to_owned(),
            messages,
        });
    }
}

// ---- helpers ----------------------------------------------------------------

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Normalizes hosted/business device JIDs to the ordinary account JID.
fn account_jid(jid: &Jid) -> Cow<'_, Jid> {
    if jid.server.user_server() == jid.server {
        Cow::Borrowed(jid)
    } else {
        Cow::Owned(jid.to_user_jid())
    }
}

fn canonical_jid_string(jid: &Jid) -> String {
    account_jid(jid).to_non_ad_string()
}

fn is_direct_id(id: &str) -> bool {
    id.ends_with("@s.whatsapp.net") || id.ends_with("@lid")
}

/// Conversations this phase does not display (status, channels, broadcast lists).
fn chat_excluded(jid: &Jid) -> bool {
    jid.is_status_broadcast() || jid.is_newsletter() || jid.is_broadcast_list()
}

fn device_name() -> String {
    match std::env::var("COMPUTERNAME").ok().and_then(|name| non_empty(&name)) {
        Some(host) => format!("Niwami2 ({host})"),
        None => "Niwami2".to_owned(),
    }
}

fn app_version() -> wa::device_props::AppVersion {
    let mut version = wa::device_props::AppVersion::default();
    let mut parts = env!("CARGO_PKG_VERSION")
        .split('.')
        .map(|part| part.parse::<u32>().ok());
    version.primary = parts.next().flatten().or(Some(0));
    version.secondary = parts.next().flatten().or(Some(1));
    version.tertiary = parts.next().flatten().or(Some(0));
    version
}

fn remove_device_files(paths: &AppPaths) {
    let base: PathBuf = paths.device_store_path();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = base.clone().into_os_string();
        file.push(suffix);
        match std::fs::remove_file(PathBuf::from(file)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log::warn!("berkas sesi perangkat tidak dapat dihapus: {error}"),
        }
    }
}

// ---- message content --------------------------------------------------------

/// Turns a protocol message into `(kind, display body)` for the archive.
///
/// Phase 1 shows text in full and every other supported kind as a short
/// placeholder, keeping a caption when one is present. Messages that only
/// update another message (protocol, edits, reactions, pins, poll votes) or
/// whose body is encrypted with a secret this phase does not track return
/// `None` and are not stored.
fn classify_message(message: &wa::Message) -> Option<(String, String)> {
    let base = message.get_base_message();
    let hidden = [message, base].iter().any(|part| {
        part.protocol_message.is_set()
            || part.edited_message.is_set()
            || part.reaction_message.is_set()
            || part.enc_reaction_message.is_set()
            || part.pin_in_chat_message.is_set()
            || part.poll_update_message.is_set()
            || part.secret_encrypted_message.is_set()
    });
    if hidden {
        return None;
    }
    if let Some(text) = base.text_content()
        && !text.is_empty()
    {
        return Some(("text".to_owned(), text.to_owned()));
    }
    if let Some(image) = base.image_message.as_option() {
        return Some((
            "image".to_owned(),
            with_caption("[Foto]", image.caption.as_deref()),
        ));
    }
    if let Some(video) = base
        .video_message
        .as_option()
        .or_else(|| base.ptv_message.as_option())
    {
        return Some((
            "video".to_owned(),
            with_caption("[Video]", video.caption.as_deref()),
        ));
    }
    if let Some(audio) = base.audio_message.as_option() {
        let label = if audio.ptt.unwrap_or(false) {
            "[Pesan suara]"
        } else {
            "[Audio]"
        };
        return Some(("audio".to_owned(), label.to_owned()));
    }
    if let Some(document) = base.document_message.as_option() {
        return Some((
            "document".to_owned(),
            with_caption("[Dokumen]", document.caption.as_deref()),
        ));
    }
    if base.sticker_message.is_set() {
        return Some(("sticker".to_owned(), "[Stiker]".to_owned()));
    }
    if let Some(location) = base.location_message.as_option() {
        let label = if location.is_live == Some(true) {
            "[Lokasi langsung]"
        } else {
            "[Lokasi]"
        };
        return Some(("location".to_owned(), label.to_owned()));
    }
    if let Some(contact) = base.contact_message.as_option() {
        let body = match contact.display_name.as_deref().and_then(non_empty) {
            Some(name) => format!("[Kontak] {name}"),
            None => "[Kontak]".to_owned(),
        };
        return Some(("contact".to_owned(), body));
    }
    if base.poll_creation_message.is_set() {
        return Some(("poll".to_owned(), "[Jajak pendapat]".to_owned()));
    }
    Some(("unsupported".to_owned(), "[Pesan tidak didukung]".to_owned()))
}

fn with_caption(label: &str, caption: Option<&str>) -> String {
    match caption.map(str::trim).filter(|text| !text.is_empty()) {
        Some(caption) => format!("{label} {caption}"),
        None => label.to_owned(),
    }
}

fn parse_history_status(
    status: Option<wa::web_message_info::Status>,
    from_me: bool,
) -> MessageStatus {
    if !from_me {
        return MessageStatus::Sent;
    }
    use wa::web_message_info::Status as S;
    match status {
        Some(S::READ) | Some(S::PLAYED) => MessageStatus::Read,
        Some(S::DELIVERY_ACK) => MessageStatus::Delivered,
        Some(S::ERROR) => MessageStatus::Failed,
        _ => MessageStatus::Sent,
    }
}

// ---- history parsing (runs on the blocking pool) ----------------------------

struct HistoryChunk {
    chats: Vec<HistoryChat>,
    push_names: Vec<(String, String)>,
    lids: Vec<(String, String)>,
}

struct HistoryChat {
    raw_id: String,
    name: Option<String>,
    archived: Option<bool>,
    pinned: Option<bool>,
    unread: u32,
    pn_jid: Option<String>,
    lid_jid: Option<String>,
    messages: Vec<HistoryMessage>,
}

struct HistoryMessage {
    id: String,
    raw_sender: Option<String>,
    from_me: bool,
    timestamp: i64,
    push_name: Option<String>,
    kind: String,
    body: String,
    status: MessageStatus,
}

fn parse_history_chunk(compressed: &[u8]) -> std::result::Result<HistoryChunk, String> {
    let mut stream = HistorySyncStream::new(compressed, MAX_DECOMPRESSED);
    let mut chats = Vec::new();
    loop {
        match stream.next_conversation() {
            Ok(Some(conversation)) => {
                if let Some(chat) = parse_history_conversation(conversation) {
                    chats.push(chat);
                }
            }
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    let remainder = stream.remainder().map_err(|error| error.to_string())?;
    let push_names = remainder
        .pushnames
        .iter()
        .filter_map(|entry| {
            let id = entry.id.as_deref().filter(|id| !id.is_empty())?;
            let name = entry.pushname.as_deref().and_then(non_empty)?;
            Some((id.to_owned(), name))
        })
        .collect();
    let lids = remainder
        .phone_number_to_lid_mappings
        .iter()
        .filter_map(|entry| {
            let lid = entry.lid_jid.as_deref().filter(|jid| !jid.is_empty())?;
            let pn = entry.pn_jid.as_deref().filter(|jid| !jid.is_empty())?;
            Some((lid.to_owned(), pn.to_owned()))
        })
        .collect();
    Ok(HistoryChunk {
        chats,
        push_names,
        lids,
    })
}

fn parse_history_conversation(conversation: wa::Conversation) -> Option<HistoryChat> {
    let raw_id = conversation.id.clone();
    if raw_id.is_empty() {
        return None;
    }
    let mut messages = Vec::with_capacity(conversation.messages.len());
    for entry in &conversation.messages {
        let Some(info) = entry.message.as_option() else {
            continue;
        };
        let key = &info.key;
        let Some(id) = key
            .id
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        let Some(body) = info.message.as_option() else {
            continue;
        };
        let Some((kind, text)) = classify_message(body) else {
            continue;
        };
        let from_me = key.from_me.unwrap_or(false);
        let timestamp = i64::try_from(info.message_timestamp.unwrap_or(0)).unwrap_or(i64::MAX);
        let raw_sender = if from_me {
            None
        } else {
            info.participant
                .clone()
                .or_else(|| key.participant.clone())
                .or_else(|| key.remote_jid.clone())
                .filter(|sender| !sender.is_empty())
        };
        messages.push(HistoryMessage {
            id,
            raw_sender,
            from_me,
            timestamp,
            push_name: info.push_name.as_deref().and_then(non_empty),
            kind,
            body: text,
            status: parse_history_status(info.status, from_me),
        });
    }
    Some(HistoryChat {
        raw_id,
        name: conversation
            .display_name
            .as_deref()
            .and_then(non_empty)
            .or_else(|| conversation.name.as_deref().and_then(non_empty)),
        archived: conversation.archived,
        pinned: conversation.pinned.map(|value| value > 0),
        unread: conversation.unread_count.unwrap_or(0),
        pn_jid: conversation.pn_jid.clone().filter(|jid| !jid.is_empty()),
        lid_jid: conversation.lid_jid.clone().filter(|jid| !jid.is_empty()),
        messages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_message_is_classified_as_text() {
        let message = wa::Message::text("halo dunia");
        assert_eq!(
            classify_message(&message),
            Some(("text".to_owned(), "halo dunia".to_owned()))
        );
    }

    #[test]
    fn media_messages_become_placeholders_with_captions() {
        let mut image = wa::message::ImageMessage::default();
        image.caption = Some("pantai".to_owned());
        let mut message = wa::Message::default();
        message.image_message = image.into();
        assert_eq!(
            classify_message(&message),
            Some(("image".to_owned(), "[Foto] pantai".to_owned()))
        );

        let mut video = wa::message::VideoMessage::default();
        video.caption = None;
        let mut message = wa::Message::default();
        message.video_message = video.into();
        assert_eq!(
            classify_message(&message),
            Some(("video".to_owned(), "[Video]".to_owned()))
        );
    }

    #[test]
    fn audio_voice_note_is_labelled() {
        let mut audio = wa::message::AudioMessage::default();
        audio.ptt = Some(true);
        let mut message = wa::Message::default();
        message.audio_message = audio.into();
        assert_eq!(
            classify_message(&message),
            Some(("audio".to_owned(), "[Pesan suara]".to_owned()))
        );
    }

    #[test]
    fn reactions_protocol_and_edits_are_skipped() {
        let mut reaction = wa::message::ReactionMessage::default();
        reaction.text = Some("👍".to_owned());
        let mut message = wa::Message::default();
        message.reaction_message = reaction.into();
        assert_eq!(classify_message(&message), None);

        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(wa::message::protocol_message::Type::REVOKE);
        let mut message = wa::Message::default();
        message.protocol_message = protocol.into();
        assert_eq!(classify_message(&message), None);
    }

    #[test]
    fn unknown_content_gets_the_unsupported_placeholder() {
        let mut message = wa::Message::default();
        message.live_location_message = wa::message::LiveLocationMessage::default().into();
        assert_eq!(
            classify_message(&message),
            Some(("unsupported".to_owned(), "[Pesan tidak didukung]".to_owned()))
        );
    }

    #[test]
    fn direct_ids_exclude_groups_and_lists() {
        assert!(is_direct_id("628111@s.whatsapp.net"));
        assert!(is_direct_id("12345@lid"));
        assert!(!is_direct_id("1203@g.us"));
        assert!(!is_direct_id("status@broadcast"));
        assert!(!is_direct_id("123@newsletter"));
    }

    #[test]
    fn history_status_maps_delivery_marks() {
        use wa::web_message_info::Status as S;
        assert_eq!(parse_history_status(Some(S::READ), true), MessageStatus::Read);
        assert_eq!(
            parse_history_status(Some(S::DELIVERY_ACK), true),
            MessageStatus::Delivered
        );
        assert_eq!(parse_history_status(Some(S::ERROR), true), MessageStatus::Failed);
        assert_eq!(parse_history_status(None, true), MessageStatus::Sent);
        assert_eq!(parse_history_status(Some(S::READ), false), MessageStatus::Sent);
    }
}
