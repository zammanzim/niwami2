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
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use whatsapp_rust::bot::{Bot, BotHandle};
use whatsapp_rust::download::{DownloadLimits, DownloadParams, MediaType};
use whatsapp_rust::media::{self as wa_media, DocumentOptions, ImageOptions};
use whatsapp_rust::pair::NATIVE_CAMERA_DEEP_LINK_PREFIX;
use whatsapp_rust::prelude::{
    Client, Jid, MessageBuilderExt as _, MessageExt as _, MessageId, SendOptions, SendRequest, wa,
};
use whatsapp_rust::store::SqliteStore;
use whatsapp_rust::types::events as wa_events;
use whatsapp_rust::types::message::MessageSource;
use whatsapp_rust::types::presence::ReceiptType;
use whatsapp_rust::upload::{UploadOptions, UploadResponse};
use whatsapp_rust::wacore::history_sync::{HistorySyncStream, MAX_DECOMPRESSED};
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::wacore_binary::jid::JidExt;

use crate::archive::{Archive, ChatRecord, HistoryChatMeta, NewMessage};
use crate::backend::Waker;
use crate::media::{self, MediaKind, MediaSource};
use crate::model::{
    ChatSummary, Event, LinkState, Me, MediaState, MessageStatus, MessageView,
};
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
    DownloadMedia {
        chat_id: String,
        message_id: String,
    },
    SendMedia {
        chat_id: String,
        path: PathBuf,
        caption: String,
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

/// Plaintext and preview produced by a media download task.
struct DownloadedMedia {
    bytes: Vec<u8>,
    thumbnail: Option<Vec<u8>>,
}

/// CDN reference and preview of an outgoing media message. The local copy of
/// the file is written by the upload task before it reports back.
struct UploadedMedia {
    source: MediaSource,
    thumbnail: Option<Vec<u8>>,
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
    MediaDownloaded {
        generation: u64,
        chat_id: String,
        message_id: String,
        result: std::result::Result<DownloadedMedia, ()>,
    },
    MediaUploaded {
        generation: u64,
        chat_id: String,
        message_id: String,
        result: std::result::Result<UploadedMedia, ()>,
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
    /// Mirror of `generation` readable by spawned tasks so they can avoid
    /// writing cache files after the account was unlinked.
    epoch: Arc<AtomicU64>,
    link: LinkState,
    me: Me,
    active_chat: Option<String>,
    /// Display names by canonical id (phone-number JIDs).
    contacts: HashMap<String, String>,
    /// LID user part -> phone-number user part.
    lid_to_pn: HashMap<String, String>,
    /// `(chat_id, message_id)` pairs of downloads currently running.
    downloading: HashSet<(String, String)>,
    /// `(chat_id, message_id)` pairs of uploads currently running.
    uploading: HashSet<(String, String)>,
    /// Downloads that failed since the last retry.
    failed_downloads: HashSet<(String, String)>,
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
        epoch: Arc::new(AtomicU64::new(0)),
        link: LinkState::Starting,
        me: Me::default(),
        active_chat: None,
        contacts,
        lid_to_pn,
        downloading: HashSet::new(),
        uploading: HashSet::new(),
        failed_downloads: HashSet::new(),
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
        self.epoch.store(self.generation, Ordering::Release);
        self.client = None;
        // In-flight transfers belong to the old generation and will be dropped
        // when their completion notices arrive.
        self.downloading.clear();
        self.uploading.clear();
        self.failed_downloads.clear();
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
            Command::DownloadMedia {
                chat_id,
                message_id,
            } => self.download_media(chat_id, message_id).await,
            Command::SendMedia {
                chat_id,
                path,
                caption,
            } => self.send_media(chat_id, path, caption).await,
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
            media: None,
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

    async fn download_media(&mut self, chat_id: String, message_id: String) {
        let key = (chat_id.clone(), message_id.clone());
        if self.downloading.contains(&key) {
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
        let descriptor = match self.archive.media_descriptor(&chat_id, &message_id) {
            Ok(Some(descriptor)) => descriptor,
            Ok(None) => return,
            Err(error) => {
                log::warn!("deskriptor media tidak dapat dibaca: {error}");
                return;
            }
        };
        let Some(source) = MediaSource::from_json(&descriptor) else {
            return;
        };
        if !source.has_download_source() {
            self.emit_error("Media ini tidak tersedia untuk diunduh");
            return;
        }
        if !source.downloadable() {
            self.emit_error("Ukuran media melebihi batas 64 MB");
            return;
        }
        let path = media::download_path(&self.paths.media_dir(), &chat_id, &message_id, &source);
        if path.is_file() {
            self.failed_downloads.remove(&key);
            if self.active_chat.as_deref() == Some(chat_id.as_str()) {
                self.emit_conversation(&chat_id);
            }
            return;
        }
        self.downloading.insert(key.clone());
        self.failed_downloads.remove(&key);
        if self.active_chat.as_deref() == Some(chat_id.as_str()) {
            self.emit_conversation(&chat_id);
        }

        let generation = self.generation;
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            let make_thumbnail = matches!(source.kind, MediaKind::Image | MediaKind::Sticker);
            let result = match DownloadParams::encrypted(
                source.direct_path.clone(),
                &source.media_key,
                &source.file_sha256,
                &source.file_enc_sha256,
                source.file_length,
                download_media_type(source.kind),
            ) {
                Ok(params) => {
                    let limits = DownloadLimits::new(
                        media::MAX_DOWNLOAD_WIRE_BYTES,
                        media::MAX_DOWNLOAD_BYTES,
                    );
                    match client.download(&params, limits).await {
                        Ok(bytes) => {
                            let thumbnail = if make_thumbnail {
                                let copy = bytes.clone();
                                tokio::task::spawn_blocking(move || {
                                    media::image_thumbnail_from_bytes(&copy).map(|thumb| thumb.jpeg)
                                })
                                .await
                                .ok()
                                .flatten()
                            } else {
                                None
                            };
                            Ok(DownloadedMedia { bytes, thumbnail })
                        }
                        Err(error) => {
                            log::debug!("unduhan media gagal: {error}");
                            Err(())
                        }
                    }
                }
                Err(_) => Err(()),
            };
            let _ = internal.send(InternalEvent::MediaDownloaded {
                generation,
                chat_id,
                message_id,
                result,
            });
        });
    }

    fn store_downloaded_media(
        &self,
        chat_id: &str,
        message_id: &str,
        downloaded: DownloadedMedia,
    ) -> std::result::Result<(), ()> {
        let descriptor = match self.archive.media_descriptor(chat_id, message_id) {
            Ok(Some(descriptor)) => descriptor,
            Ok(None) => return Err(()),
            Err(error) => {
                log::warn!("deskriptor media tidak dapat dibaca: {error}");
                return Err(());
            }
        };
        let Some(source) = MediaSource::from_json(&descriptor) else {
            return Err(());
        };
        let media_dir = self.paths.media_dir();
        let path = media::download_path(&media_dir, chat_id, message_id, &source);
        if let Err(error) = media::write_atomic(&path, &downloaded.bytes) {
            log::warn!("berkas media tidak dapat disimpan: {error}");
            return Err(());
        }
        if let Some(thumbnail) = downloaded.thumbnail {
            let thumb_path = media::thumbnail_path(&media_dir, chat_id, message_id);
            if let Err(error) = media::write_atomic(&thumb_path, &thumbnail) {
                log::warn!("pratinjau media tidak dapat disimpan: {error}");
            }
        }
        Ok(())
    }

    fn store_embedded_thumbnail(&self, chat_id: &str, message_id: &str, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let path = media::thumbnail_path(&self.paths.media_dir(), chat_id, message_id);
        if path.is_file() {
            return;
        }
        if let Err(error) = media::write_atomic(&path, bytes) {
            log::debug!("pratinjau media tidak dapat disimpan: {error}");
        }
    }

    async fn send_media(&mut self, chat_id: String, path: PathBuf, caption: String) {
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
        let prepared = match media::prepare_upload(&path) {
            Ok(prepared) => prepared,
            Err(message) => {
                self.emit_error(message);
                return;
            }
        };
        let caption = caption.trim().to_owned();
        let message_id = client.generate_message_id();
        let id = message_id.as_str().to_owned();
        // Provisional descriptor until the upload returns CDN references.
        let provisional = MediaSource {
            kind: prepared.kind,
            direct_path: String::new(),
            media_key: Vec::new(),
            file_sha256: Vec::new(),
            file_enc_sha256: Vec::new(),
            file_length: prepared.size,
            mimetype: prepared.mimetype.clone(),
            file_name: prepared.file_name.clone(),
            caption: caption.clone(),
            width: 0,
            height: 0,
            duration_secs: 0,
        };
        let message = NewMessage {
            id: id.clone(),
            chat_id: chat_id.clone(),
            sender: String::new(),
            sender_name: String::new(),
            from_me: true,
            timestamp: util::now_secs(),
            kind: prepared.kind.message_kind().to_owned(),
            body: media_placeholder(prepared.kind, &caption, &prepared.file_name),
            status: MessageStatus::Pending,
            media: Some(provisional.to_json()),
        };
        let is_group = jid.is_group();
        let stored = self.archive.in_transaction(|tx| {
            tx.ensure_chat(&chat_id, is_group)?;
            tx.insert_message(&message, false)?;
            Ok(())
        });
        if let Err(error) = stored {
            log::warn!("pesan media keluar tidak dapat disimpan: {error}");
            self.emit_error("Pesan tidak dapat disimpan ke arsip");
            return;
        }
        self.uploading.insert((chat_id.clone(), id.clone()));
        if self.active_chat.as_deref() == Some(chat_id.as_str()) {
            self.emit_conversation(&chat_id);
        }
        self.emit_chats();

        let generation = self.generation;
        let internal = self.internal_tx.clone();
        let epoch = Arc::clone(&self.epoch);
        let kind = prepared.kind;
        let mimetype = prepared.mimetype;
        let file_name = prepared.file_name;
        let media_dir = self.paths.media_dir();
        let cache_path = media::download_path_for(
            &media_dir,
            &chat_id,
            &id,
            &mimetype,
            kind,
            &file_name,
        );
        tokio::spawn(async move {
            let read = tokio::task::spawn_blocking(move || {
                // Do not recreate cache files after a logout cleared them.
                if epoch.load(Ordering::Acquire) != generation {
                    return Err(());
                }
                let bytes = std::fs::read(&path).map_err(|_| ())?;
                let thumbnail = if kind == MediaKind::Image {
                    media::image_thumbnail_from_bytes(&bytes)
                } else {
                    None
                };
                // Keep a local copy right away so the sent photo/document
                // stays viewable without downloading our own upload.
                if let Err(error) = media::write_atomic(&cache_path, &bytes) {
                    log::warn!("salinan media keluar tidak dapat disimpan: {error}");
                }
                Ok::<_, ()>((bytes, thumbnail))
            })
            .await;
            let Ok(Ok((bytes, thumbnail))) = read else {
                let _ = internal.send(InternalEvent::MediaUploaded {
                    generation,
                    chat_id,
                    message_id: id,
                    result: Err(()),
                });
                return;
            };
            let jpeg_thumbnail = thumbnail.as_ref().map(|thumb| thumb.jpeg.clone());
            let upload = match client
                .upload(bytes, upload_media_type(kind), UploadOptions::new())
                .await
            {
                Ok(upload) => upload,
                Err(error) => {
                    log::debug!("unggahan media gagal: {error}");
                    let _ = internal.send(InternalEvent::MediaUploaded {
                        generation,
                        chat_id,
                        message_id: id,
                        result: Err(()),
                    });
                    return;
                }
            };
            let source = MediaSource {
                kind,
                direct_path: upload.direct_path.clone(),
                media_key: upload.media_key.to_vec(),
                file_sha256: upload.file_sha256.to_vec(),
                file_enc_sha256: upload.file_enc_sha256.to_vec(),
                file_length: upload.file_length,
                mimetype: mimetype.clone(),
                file_name: file_name.clone(),
                caption: caption.clone(),
                width: thumbnail.as_ref().map(|thumb| thumb.width).unwrap_or(0),
                height: thumbnail.as_ref().map(|thumb| thumb.height).unwrap_or(0),
                duration_secs: 0,
            };
            let message =
                build_outgoing_media_message(&source, upload, jpeg_thumbnail.as_deref());
            let _ = internal.send(InternalEvent::MediaUploaded {
                generation,
                chat_id: chat_id.clone(),
                message_id: id.clone(),
                result: Ok(UploadedMedia {
                    source,
                    thumbnail: jpeg_thumbnail,
                }),
            });
            let request = SendRequest::new(&jid, message)
                .with_options(SendOptions::default().with_message_id(message_id));
            let result = match client.send(request).await {
                Ok(_) => Ok(()),
                Err(_) => {
                    log::warn!("pesan media gagal dikirim");
                    Err(())
                }
            };
            let _ = internal.send(InternalEvent::SendFinished {
                generation,
                chat_id,
                message_id: id,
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
            InternalEvent::MediaDownloaded {
                generation,
                chat_id,
                message_id,
                result,
            } => {
                if generation != self.generation {
                    return;
                }
                let key = (chat_id.clone(), message_id.clone());
                self.downloading.remove(&key);
                let stored = match result {
                    Ok(downloaded) => {
                        self.store_downloaded_media(&chat_id, &message_id, downloaded)
                    }
                    Err(()) => Err(()),
                };
                match stored {
                    Ok(()) => {
                        self.failed_downloads.remove(&key);
                    }
                    Err(()) => {
                        self.failed_downloads.insert(key);
                        self.emit_error(
                            "Media gagal diunduh. Periksa koneksi lalu coba lagi.",
                        );
                    }
                }
                if self.active_chat.as_deref() == Some(chat_id.as_str()) {
                    self.emit_conversation(&chat_id);
                }
            }
            InternalEvent::MediaUploaded {
                generation,
                chat_id,
                message_id,
                result,
            } => {
                if generation != self.generation {
                    return;
                }
                let key = (chat_id.clone(), message_id.clone());
                self.uploading.remove(&key);
                match result {
                    Ok(uploaded) => {
                        if let Err(error) = self.archive.insert_media(
                            &chat_id,
                            &message_id,
                            &uploaded.source.to_json(),
                        ) {
                            log::warn!("media keluar tidak dapat disimpan: {error}");
                            self.emit_error("Media tidak dapat disimpan ke arsip");
                        }
                        let media_dir = self.paths.media_dir();
                        if let Some(thumbnail) = uploaded.thumbnail {
                            let thumb_path =
                                media::thumbnail_path(&media_dir, &chat_id, &message_id);
                            if let Err(error) = media::write_atomic(&thumb_path, &thumbnail) {
                                log::warn!("pratinjau media keluar tidak dapat disimpan: {error}");
                            }
                        }
                    }
                    Err(()) => {
                        if let Err(error) = self.archive.fail_message(&chat_id, &message_id) {
                            log::warn!("status media gagal tidak dapat disimpan: {error}");
                        }
                        self.emitter.emit(Event::MessageStatus {
                            chat_id: chat_id.clone(),
                            message_id: message_id.clone(),
                            status: MessageStatus::Failed,
                        });
                        self.emit_error(
                            "Media gagal dikirim. Periksa koneksi lalu coba lagi.",
                        );
                    }
                }
                if self.active_chat.as_deref() == Some(chat_id.as_str()) {
                    self.emit_conversation(&chat_id);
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
        remove_media_files(&self.paths);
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

            let Some(classified) = classify_message(inbound.message.as_ref()) else {
                continue;
            };
            let ClassifiedMessage {
                kind,
                body,
                media,
                thumbnail,
            } = classified;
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
                kind: kind.to_owned(),
                body,
                status: MessageStatus::Sent,
                media: media.as_ref().map(|source| source.to_json()),
            };
            let bump_unread = !from_me && self.active_chat.as_deref() != Some(chat_id.as_str());
            if self.store_live_message(&chat_id, is_group, &message, bump_unread) {
                if let Some(thumb) = &thumbnail {
                    self.store_embedded_thumbnail(&chat_id, &message.id, thumb);
                }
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
            media: None,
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
        let mut history_thumbnails: Vec<(String, String, Vec<u8>)> = Vec::new();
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
            let mut thumbnails: Vec<(String, Vec<u8>)> = Vec::new();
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
                if let Some(thumbnail) = &raw.thumbnail {
                    thumbnails.push((raw.id.clone(), thumbnail.clone()));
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
                    media: raw.media.clone(),
                });
            }
            chats_to_store.push((meta, chat.unread, messages));
            // Preview files are written after the archive transaction so the
            // blocking parser never touches the disks of a failed chunk.
            history_thumbnails.extend(
                thumbnails
                    .into_iter()
                    .map(|(message_id, bytes)| (chat_id.clone(), message_id, bytes)),
            );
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
                for (chat_id, message_id, bytes) in &history_thumbnails {
                    self.store_embedded_thumbnail(chat_id, message_id, bytes);
                }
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
                self.attach_media_state(&mut message);
                message
            })
            .collect();
        self.emitter.emit(Event::Conversation {
            chat_id: chat_id.to_owned(),
            messages,
        });
    }

    /// Resolves cache paths and transfer state for one media message right
    /// before it is sent to the UI.
    fn attach_media_state(&self, message: &mut MessageView) {
        let Some(media) = message.media.as_mut() else {
            return;
        };
        let media_dir = self.paths.media_dir();
        let thumbnail = media::thumbnail_path(&media_dir, &message.chat_id, &message.id);
        if thumbnail.is_file() {
            media.thumbnail = Some(thumbnail);
        }
        let key = (message.chat_id.clone(), message.id.clone());
        let path = media::download_path_for(
            &media_dir,
            &message.chat_id,
            &message.id,
            &media.mimetype,
            media.kind,
            &media.file_name,
        );
        if self.uploading.contains(&key) {
            media.state = MediaState::Uploading;
        } else if self.downloading.contains(&key) {
            media.state = MediaState::Downloading;
        } else if path.is_file() {
            media.state = MediaState::Downloaded;
            media.local_path = Some(path);
        } else if self.failed_downloads.contains(&key) {
            media.state = MediaState::Failed;
        } else if media.downloadable {
            media.state = MediaState::Remote;
        } else {
            media.state = MediaState::Unavailable;
        }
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

/// Removes cached thumbnails and downloaded files after the account is unlinked.
fn remove_media_files(paths: &AppPaths) {
    match std::fs::remove_dir_all(paths.media_dir()) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => log::warn!("folder media lokal tidak dapat dihapus: {error}"),
    }
}

/// Maps a message's media kind to the CDN media type used for downloads.
fn download_media_type(kind: MediaKind) -> MediaType {
    match kind {
        MediaKind::Image => MediaType::Image,
        MediaKind::Video => MediaType::Video,
        MediaKind::Audio => MediaType::Audio,
        MediaKind::Voice => MediaType::Ptt,
        MediaKind::Document => MediaType::Document,
        MediaKind::Sticker => MediaType::Sticker,
    }
}

/// Maps an outgoing upload kind to the CDN media type.
fn upload_media_type(kind: MediaKind) -> MediaType {
    match kind {
        MediaKind::Image => MediaType::Image,
        _ => MediaType::Document,
    }
}

/// Chat-list/bubble placeholder stored in `messages.body` for media messages.
fn media_placeholder(kind: MediaKind, caption: &str, file_name: &str) -> String {
    let caption = caption.trim();
    match kind {
        MediaKind::Image => with_caption("[Foto]", Some(caption)),
        MediaKind::Video => with_caption("[Video]", Some(caption)),
        MediaKind::Audio => "[Audio]".to_owned(),
        MediaKind::Voice => "[Pesan suara]".to_owned(),
        MediaKind::Document => {
            if !caption.is_empty() {
                format!("[Dokumen] {caption}")
            } else if !file_name.is_empty() {
                format!("[Dokumen] {file_name}")
            } else {
                "[Dokumen]".to_owned()
            }
        }
        MediaKind::Sticker => "[Stiker]".to_owned(),
    }
}

/// Builds the protobuf message for an uploaded photo or document.
fn build_outgoing_media_message(
    source: &MediaSource,
    upload: UploadResponse,
    jpeg_thumbnail: Option<&[u8]>,
) -> wa::Message {
    match source.kind {
        MediaKind::Image => {
            let mut options = ImageOptions::default().with_mimetype(source.mimetype.as_str());
            if !source.caption.is_empty() {
                options = options.with_caption(source.caption.as_str());
            }
            if let Some(thumbnail) = jpeg_thumbnail {
                options = options.with_jpeg_thumbnail(thumbnail.to_vec());
            }
            let mut message = wa_media::image_message(upload, options);
            if source.width > 0
                && source.height > 0
                && let Some(image) = message.image_message.as_option_mut()
            {
                image.width = Some(source.width);
                image.height = Some(source.height);
            }
            message
        }
        _ => {
            let mut options = DocumentOptions::default()
                .with_mimetype(source.mimetype.as_str())
                .with_file_name(source.file_name.as_str());
            if !source.caption.is_empty() {
                options = options.with_caption(source.caption.as_str());
            }
            if let Some(thumbnail) = jpeg_thumbnail {
                options = options.with_jpeg_thumbnail(thumbnail.to_vec());
            }
            wa_media::document_message(upload, options)
        }
    }
}

// ---- message content --------------------------------------------------------

/// Result of turning a protocol message into archive-ready display data.
#[derive(Debug, PartialEq, Eq)]
struct ClassifiedMessage {
    kind: &'static str,
    body: String,
    /// Downloadable descriptor for supported media messages.
    media: Option<MediaSource>,
    /// Small preview embedded by the sender (JPEG for photos/videos/documents,
    /// WebP/PNG for stickers), ready to be written to the preview cache.
    thumbnail: Option<Vec<u8>>,
}

fn plain_message(kind: &'static str, body: &str) -> ClassifiedMessage {
    ClassifiedMessage {
        kind,
        body: body.to_owned(),
        media: None,
        thumbnail: None,
    }
}

fn classified_media(source: MediaSource, thumbnail: Option<Vec<u8>>) -> ClassifiedMessage {
    let body = media_placeholder(source.kind, &source.caption, &source.file_name);
    ClassifiedMessage {
        kind: source.kind.message_kind(),
        body,
        media: Some(source),
        thumbnail,
    }
}

fn text_field(value: &Option<String>) -> String {
    value.as_deref().map(str::trim).unwrap_or("").to_owned()
}

fn bytes_field(value: &Option<Vec<u8>>) -> Vec<u8> {
    value.clone().unwrap_or_default()
}

fn preview_field(value: &Option<Vec<u8>>) -> Option<Vec<u8>> {
    value.as_ref().filter(|bytes| !bytes.is_empty()).cloned()
}

/// Turns a protocol message into the kind, display body and optional media
/// descriptor stored in the archive.
///
/// Text is kept in full; supported media becomes a short placeholder plus a
/// caption and a [`MediaSource`]. View-once media keeps only a placeholder so
/// it can never be downloaded or previewed here. Messages that only update
/// another message (protocol, edits, reactions, pins, poll votes) or whose
/// body is encrypted with a secret this client does not track return `None`
/// and are not stored.
fn classify_message(message: &wa::Message) -> Option<ClassifiedMessage> {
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
    let view_once = message.is_view_once();
    if let Some(text) = base.text_content()
        && !text.is_empty()
    {
        if view_once {
            return Some(plain_message("text", "[Pesan sekali lihat]"));
        }
        return Some(plain_message("text", text));
    }
    if let Some(image) = base.image_message.as_option() {
        if view_once {
            return Some(plain_message("image", "[Foto sekali lihat]"));
        }
        let source = MediaSource {
            kind: MediaKind::Image,
            direct_path: text_field(&image.direct_path),
            media_key: bytes_field(&image.media_key),
            file_sha256: bytes_field(&image.file_sha256),
            file_enc_sha256: bytes_field(&image.file_enc_sha256),
            file_length: image.file_length.unwrap_or(0),
            mimetype: text_field(&image.mimetype),
            file_name: String::new(),
            caption: text_field(&image.caption),
            width: image.width.unwrap_or(0),
            height: image.height.unwrap_or(0),
            duration_secs: 0,
        };
        return Some(classified_media(source, preview_field(&image.jpeg_thumbnail)));
    }
    if let Some(video) = base
        .video_message
        .as_option()
        .or_else(|| base.ptv_message.as_option())
    {
        if view_once {
            return Some(plain_message("video", "[Video sekali lihat]"));
        }
        let source = MediaSource {
            kind: MediaKind::Video,
            direct_path: text_field(&video.direct_path),
            media_key: bytes_field(&video.media_key),
            file_sha256: bytes_field(&video.file_sha256),
            file_enc_sha256: bytes_field(&video.file_enc_sha256),
            file_length: video.file_length.unwrap_or(0),
            mimetype: text_field(&video.mimetype),
            file_name: String::new(),
            caption: text_field(&video.caption),
            width: video.width.unwrap_or(0),
            height: video.height.unwrap_or(0),
            duration_secs: video.seconds.unwrap_or(0),
        };
        return Some(classified_media(source, preview_field(&video.jpeg_thumbnail)));
    }
    if let Some(audio) = base.audio_message.as_option() {
        let voice = audio.ptt.unwrap_or(false);
        if view_once {
            return Some(plain_message(
                "audio",
                if voice {
                    "[Pesan suara sekali lihat]"
                } else {
                    "[Audio sekali lihat]"
                },
            ));
        }
        let source = MediaSource {
            kind: if voice {
                MediaKind::Voice
            } else {
                MediaKind::Audio
            },
            direct_path: text_field(&audio.direct_path),
            media_key: bytes_field(&audio.media_key),
            file_sha256: bytes_field(&audio.file_sha256),
            file_enc_sha256: bytes_field(&audio.file_enc_sha256),
            file_length: audio.file_length.unwrap_or(0),
            mimetype: text_field(&audio.mimetype),
            file_name: String::new(),
            caption: String::new(),
            width: 0,
            height: 0,
            duration_secs: audio.seconds.unwrap_or(0),
        };
        return Some(classified_media(source, None));
    }
    if let Some(document) = base.document_message.as_option() {
        let file_name = non_empty(document.file_name.as_deref().unwrap_or(""))
            .or_else(|| non_empty(document.title.as_deref().unwrap_or("")))
            .unwrap_or_default();
        let source = MediaSource {
            kind: MediaKind::Document,
            direct_path: text_field(&document.direct_path),
            media_key: bytes_field(&document.media_key),
            file_sha256: bytes_field(&document.file_sha256),
            file_enc_sha256: bytes_field(&document.file_enc_sha256),
            file_length: document.file_length.unwrap_or(0),
            mimetype: text_field(&document.mimetype),
            file_name,
            caption: text_field(&document.caption),
            width: 0,
            height: 0,
            duration_secs: 0,
        };
        return Some(classified_media(
            source,
            preview_field(&document.jpeg_thumbnail),
        ));
    }
    if let Some(sticker) = base.sticker_message.as_option() {
        let mut source = MediaSource {
            kind: MediaKind::Sticker,
            direct_path: text_field(&sticker.direct_path),
            media_key: bytes_field(&sticker.media_key),
            file_sha256: bytes_field(&sticker.file_sha256),
            file_enc_sha256: bytes_field(&sticker.file_enc_sha256),
            file_length: sticker.file_length.unwrap_or(0),
            mimetype: text_field(&sticker.mimetype),
            file_name: String::new(),
            caption: String::new(),
            width: sticker.width.unwrap_or(0),
            height: sticker.height.unwrap_or(0),
            duration_secs: 0,
        };
        if source.mimetype.is_empty() {
            source.mimetype = "image/webp".to_owned();
        }
        // Sticker bytes arrive as WebP/PNG previews in most clients; the UI
        // sniffs the format, so store them as-is.
        return Some(classified_media(source, preview_field(&sticker.png_thumbnail)));
    }
    if let Some(location) = base.location_message.as_option() {
        let label = if location.is_live == Some(true) {
            "[Lokasi langsung]"
        } else {
            "[Lokasi]"
        };
        return Some(plain_message("location", label));
    }
    if let Some(contact) = base.contact_message.as_option() {
        let body = match contact.display_name.as_deref().and_then(non_empty) {
            Some(name) => format!("[Kontak] {name}"),
            None => "[Kontak]".to_owned(),
        };
        return Some(plain_message("contact", &body));
    }
    if base.poll_creation_message.is_set() {
        return Some(plain_message("poll", "[Jajak pendapat]"));
    }
    Some(plain_message("unsupported", "[Pesan tidak didukung]"))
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
    /// Serialized media descriptor carried by the history blob.
    media: Option<String>,
    /// Small JPEG/PNG preview embedded in the history message.
    thumbnail: Option<Vec<u8>>,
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
        let Some(classified) = classify_message(body) else {
            continue;
        };
        let ClassifiedMessage {
            kind,
            body: text,
            media,
            thumbnail,
        } = classified;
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
            kind: kind.to_owned(),
            body: text,
            status: parse_history_status(info.status, from_me),
            media: media.map(|source| source.to_json()),
            thumbnail,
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

    fn fill_download_fields(
        direct_path: &mut Option<String>,
        media_key: &mut Option<Vec<u8>>,
        file_sha256: &mut Option<Vec<u8>>,
        file_enc_sha256: &mut Option<Vec<u8>>,
        file_length: &mut Option<u64>,
        mimetype: &mut Option<String>,
    ) {
        *direct_path = Some("/v/t62.7118-24/contoh".to_owned());
        *media_key = Some(vec![1; 32]);
        *file_sha256 = Some(vec![2; 32]);
        *file_enc_sha256 = Some(vec![3; 32]);
        *file_length = Some(4_096);
        *mimetype = Some("image/jpeg".to_owned());
    }

    fn full_image() -> wa::message::ImageMessage {
        let mut image = wa::message::ImageMessage::default();
        fill_download_fields(
            &mut image.direct_path,
            &mut image.media_key,
            &mut image.file_sha256,
            &mut image.file_enc_sha256,
            &mut image.file_length,
            &mut image.mimetype,
        );
        image.width = Some(1280);
        image.height = Some(960);
        image.caption = Some("pantai".to_owned());
        image.jpeg_thumbnail = Some(vec![0xff, 0xd8, 0xff]);
        image
    }

    #[test]
    fn text_message_is_classified_as_text() {
        let message = wa::Message::text("halo dunia");
        assert_eq!(
            classify_message(&message),
            Some(plain_message("text", "halo dunia"))
        );
    }

    #[test]
    fn photo_message_keeps_placeholder_caption_and_descriptor() {
        let mut message = wa::Message::default();
        message.image_message = full_image().into();
        let classified = classify_message(&message).expect("classified");
        assert_eq!(classified.kind, "image");
        assert_eq!(classified.body, "[Foto] pantai");
        assert_eq!(classified.thumbnail, Some(vec![0xff, 0xd8, 0xff]));
        let media = classified.media.expect("media descriptor");
        assert_eq!(media.kind, MediaKind::Image);
        assert_eq!(media.direct_path, "/v/t62.7118-24/contoh");
        assert_eq!(media.media_key.len(), 32);
        assert_eq!(media.file_length, 4_096);
        assert_eq!(media.caption, "pantai");
        assert_eq!((media.width, media.height), (1280, 960));
        assert!(media.downloadable());
    }

    #[test]
    fn view_once_media_is_not_described() {
        let mut image = full_image();
        image.view_once = Some(true);
        let mut message = wa::Message::default();
        message.image_message = image.into();
        assert_eq!(
            classify_message(&message),
            Some(plain_message("image", "[Foto sekali lihat]"))
        );

        let mut video = wa::message::VideoMessage::default();
        video.view_once = Some(true);
        video.caption = Some("rahasia".to_owned());
        let mut message = wa::Message::default();
        message.video_message = video.into();
        assert_eq!(
            classify_message(&message),
            Some(plain_message("video", "[Video sekali lihat]"))
        );
    }

    #[test]
    fn video_messages_become_placeholders_with_duration() {
        let mut video = wa::message::VideoMessage::default();
        fill_download_fields(
            &mut video.direct_path,
            &mut video.media_key,
            &mut video.file_sha256,
            &mut video.file_enc_sha256,
            &mut video.file_length,
            &mut video.mimetype,
        );
        video.mimetype = Some("video/mp4".to_owned());
        video.seconds = Some(12);
        let mut message = wa::Message::default();
        message.video_message = video.into();
        let classified = classify_message(&message).expect("classified");
        assert_eq!(classified.kind, "video");
        assert_eq!(classified.body, "[Video]");
        let media = classified.media.expect("media descriptor");
        assert_eq!(media.kind, MediaKind::Video);
        assert_eq!(media.duration_secs, 12);
        assert!(media.downloadable());
    }

    #[test]
    fn audio_voice_note_is_labelled() {
        let mut audio = wa::message::AudioMessage::default();
        fill_download_fields(
            &mut audio.direct_path,
            &mut audio.media_key,
            &mut audio.file_sha256,
            &mut audio.file_enc_sha256,
            &mut audio.file_length,
            &mut audio.mimetype,
        );
        audio.mimetype = Some("audio/ogg; codecs=opus".to_owned());
        audio.ptt = Some(true);
        audio.seconds = Some(7);
        let mut message = wa::Message::default();
        message.audio_message = audio.clone().into();
        let classified = classify_message(&message).expect("classified");
        assert_eq!(classified.kind, "audio");
        assert_eq!(classified.body, "[Pesan suara]");
        let media = classified.media.expect("media descriptor");
        assert_eq!(media.kind, MediaKind::Voice);
        assert_eq!(media.duration_secs, 7);
        assert_eq!(media.cache_extension(), "ogg");

        audio.ptt = None;
        let mut message = wa::Message::default();
        message.audio_message = audio.into();
        let classified = classify_message(&message).expect("classified");
        assert_eq!(classified.body, "[Audio]");
        assert_eq!(
            classified.media.expect("media descriptor").kind,
            MediaKind::Audio
        );
    }

    #[test]
    fn document_and_sticker_descriptors_are_kept() {
        let mut document = wa::message::DocumentMessage::default();
        fill_download_fields(
            &mut document.direct_path,
            &mut document.media_key,
            &mut document.file_sha256,
            &mut document.file_enc_sha256,
            &mut document.file_length,
            &mut document.mimetype,
        );
        document.mimetype = Some("application/pdf".to_owned());
        document.file_name = Some("laporan.pdf".to_owned());
        let mut message = wa::Message::default();
        message.document_message = document.into();
        let classified = classify_message(&message).expect("classified");
        assert_eq!(classified.kind, "document");
        assert_eq!(classified.body, "[Dokumen] laporan.pdf");
        let media = classified.media.expect("media descriptor");
        assert_eq!(media.kind, MediaKind::Document);
        assert_eq!(media.file_name, "laporan.pdf");

        let mut sticker = wa::message::StickerMessage::default();
        fill_download_fields(
            &mut sticker.direct_path,
            &mut sticker.media_key,
            &mut sticker.file_sha256,
            &mut sticker.file_enc_sha256,
            &mut sticker.file_length,
            &mut sticker.mimetype,
        );
        sticker.mimetype = Some("image/webp".to_owned());
        sticker.png_thumbnail = Some(vec![0x52, 0x49, 0x46, 0x46]);
        let mut message = wa::Message::default();
        message.sticker_message = sticker.into();
        let classified = classify_message(&message).expect("classified");
        assert_eq!(classified.kind, "sticker");
        assert_eq!(classified.body, "[Stiker]");
        assert_eq!(classified.thumbnail, Some(vec![0x52, 0x49, 0x46, 0x46]));
        assert_eq!(
            classified.media.expect("media descriptor").kind,
            MediaKind::Sticker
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
            Some(plain_message("unsupported", "[Pesan tidak didukung]"))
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
