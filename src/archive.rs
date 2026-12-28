//! SQLCipher-encrypted local chat archive.
//!
//! Only the worker opens this archive. Everything is stored in one SQLite
//! database encrypted with the key from [`encryption`]: chats, messages,
//! media descriptors, contact names, LID mappings, and a key/value metadata
//! table.

pub mod encryption;

use std::{
    collections::HashMap,
    fs,
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};

use crate::media::MediaSource;
use crate::model::{MediaView, MessageStatus, MessageView};

/// Schema history: v1 (Phase 1) messages/chats/contacts, v2 (Phase 2) media.
const SCHEMA_VERSION: i64 = 2;

/// The encrypted archive connection. Every method takes `&self`; callers use
/// [`Archive::in_transaction`] to group writes.
pub struct Archive {
    conn: Connection,
}

/// A chat row joined with its latest message, before display names are applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRecord {
    pub id: String,
    pub name: String,
    pub is_group: bool,
    pub unread: u32,
    pub pinned: bool,
    pub last_timestamp: i64,
    pub last_body: String,
    pub last_from_me: bool,
    pub last_sender_name: String,
}

/// A message about to be inserted.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub id: String,
    pub chat_id: String,
    pub sender: String,
    pub sender_name: String,
    pub from_me: bool,
    pub timestamp: i64,
    pub kind: String,
    pub body: String,
    pub status: MessageStatus,
    /// Serialized [`MediaSource`] descriptor for media messages.
    pub media: Option<String>,
}

/// Chat-level metadata recovered from a history sync conversation.
/// `archived` and `pinned` stay optional so a history chunk that omits them
/// keeps whatever the chat already had.
#[derive(Debug, Clone)]
pub struct HistoryChatMeta {
    pub id: String,
    pub name: Option<String>,
    pub is_group: bool,
    pub archived: Option<bool>,
    pub pinned: Option<bool>,
}

impl Archive {
    /// Opens (or creates) the archive, obtaining its key from Windows
    /// Credential Manager.
    pub fn open(path: &Path) -> Result<Self> {
        let key = encryption::key_for(path)?;
        Self::open_with_key(path, &key)
    }

    /// Opens the archive with an explicit key. Used by tests so they never
    /// touch the real Credential Manager.
    pub(crate) fn open_with_key(path: &Path, key: &[u8; 32]) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).context("Tidak dapat membuat folder arsip")?;
        }
        let conn = Connection::open(path).context("Tidak dapat membuka arsip")?;
        encryption::unlock(&conn, key)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )
        .context("Tidak dapat mengatur mode arsip")?;

        let archive = Self { conn };
        archive.migrate()?;
        Ok(archive)
    }

    fn migrate(&self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .context("Tidak dapat membaca versi skema arsip")?;
        ensure!(
            version <= SCHEMA_VERSION,
            "Skema arsip dibuat oleh versi Niwami2 yang lebih baru"
        );
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        self.conn
            .execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS meta (
                     key TEXT PRIMARY KEY,
                     value TEXT NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS contacts (
                     id TEXT PRIMARY KEY,
                     name TEXT NOT NULL DEFAULT ''
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS lid_map (
                     lid TEXT PRIMARY KEY,
                     pn TEXT NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS chats (
                     id TEXT PRIMARY KEY,
                     name TEXT NOT NULL DEFAULT '',
                     is_group INTEGER NOT NULL DEFAULT 0,
                     archived INTEGER NOT NULL DEFAULT 0,
                     pinned INTEGER NOT NULL DEFAULT 0,
                     unread INTEGER NOT NULL DEFAULT 0
                 ) WITHOUT ROWID;
                 CREATE TABLE IF NOT EXISTS messages (
                     chat_id TEXT NOT NULL,
                     id TEXT NOT NULL,
                     sender TEXT NOT NULL DEFAULT '',
                     sender_name TEXT NOT NULL DEFAULT '',
                     from_me INTEGER NOT NULL DEFAULT 0,
                     timestamp INTEGER NOT NULL DEFAULT 0,
                     kind TEXT NOT NULL DEFAULT 'text',
                     body TEXT NOT NULL DEFAULT '',
                     status TEXT NOT NULL DEFAULT 'sent',
                     PRIMARY KEY (chat_id, id)
                 );
                 CREATE INDEX IF NOT EXISTS messages_by_chat_time
                     ON messages (chat_id, timestamp DESC);
                 CREATE TABLE IF NOT EXISTS media (
                     chat_id TEXT NOT NULL,
                     message_id TEXT NOT NULL,
                     descriptor TEXT NOT NULL,
                     PRIMARY KEY (chat_id, message_id)
                 ) WITHOUT ROWID;
                 PRAGMA user_version = 2;
                 COMMIT;",
            )
            .context("Tidak dapat menyiapkan skema arsip")?;
        Ok(())
    }

    /// Runs `work` inside one write transaction, committing only on success.
    pub fn in_transaction<T>(&self, work: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        self.conn
            .execute_batch("BEGIN IMMEDIATE")
            .context("Tidak dapat memulai transaksi arsip")?;
        match work(self) {
            Ok(value) => {
                if let Err(error) = self.conn.execute_batch("COMMIT") {
                    let _ = self.conn.execute_batch("ROLLBACK");
                    return Err(error).context("Tidak dapat menyimpan transaksi arsip");
                }
                Ok(value)
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    // ---- metadata ---------------------------------------------------------

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| {
                row.get(0)
            })
            .optional()
            .context("Tidak dapat membaca metadata arsip")
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .context("Tidak dapat menyimpan metadata arsip")?;
        Ok(())
    }

    // ---- contacts and LID mappings ---------------------------------------

    pub fn contacts(&self) -> Result<HashMap<String, String>> {
        let mut statement = self
            .conn
            .prepare("SELECT id, name FROM contacts WHERE name <> ''")
            .context("Tidak dapat membaca kontak")?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .context("Tidak dapat membaca kontak")?;
        let mut contacts = HashMap::new();
        for row in rows {
            let (id, name) = row.context("Tidak dapat membaca kontak")?;
            contacts.insert(id, name);
        }
        Ok(contacts)
    }

    pub fn upsert_contact(&self, id: &str, name: &str) -> Result<()> {
        if id.is_empty() || name.trim().is_empty() {
            return Ok(());
        }
        self.conn
            .execute(
                "INSERT INTO contacts (id, name) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name",
                params![id, name.trim()],
            )
            .context("Tidak dapat menyimpan nama kontak")?;
        Ok(())
    }

    pub fn lids(&self) -> Result<HashMap<String, String>> {
        let mut statement = self
            .conn
            .prepare("SELECT lid, pn FROM lid_map")
            .context("Tidak dapat membaca pemetaan LID")?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .context("Tidak dapat membaca pemetaan LID")?;
        let mut lids = HashMap::new();
        for row in rows {
            let (lid, pn) = row.context("Tidak dapat membaca pemetaan LID")?;
            lids.insert(lid, pn);
        }
        Ok(lids)
    }

    pub fn learn_lid(&self, lid: &str, pn: &str) -> Result<()> {
        if lid.is_empty() || pn.is_empty() {
            return Ok(());
        }
        self.conn
            .execute(
                "INSERT INTO lid_map (lid, pn) VALUES (?1, ?2)
                 ON CONFLICT(lid) DO UPDATE SET pn = excluded.pn",
                params![lid, pn],
            )
            .context("Tidak dapat menyimpan pemetaan LID")?;
        Ok(())
    }

    // ---- chats ------------------------------------------------------------

    /// Makes sure a chat row exists for an incoming or outgoing message.
    pub fn ensure_chat(&self, id: &str, is_group: bool) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO chats (id, is_group) VALUES (?1, ?2)",
                params![id, is_group as i64],
            )
            .context("Tidak dapat membuat chat")?;
        Ok(())
    }

    /// Inserts a history conversation or updates its metadata. An existing
    /// unread counter is preserved so later history chunks do not bring back
    /// counts the user already cleared.
    pub fn upsert_history_chat(&self, meta: &HistoryChatMeta, unread: u32) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO chats (id, name, is_group, archived, pinned, unread)
                 VALUES (?1, ?2, ?3, COALESCE(?4, 0), COALESCE(?5, 0), ?6)
                 ON CONFLICT(id) DO UPDATE SET
                     name = CASE WHEN excluded.name <> '' THEN excluded.name ELSE chats.name END,
                     is_group = excluded.is_group,
                     archived = COALESCE(?4, chats.archived),
                     pinned = COALESCE(?5, chats.pinned)",
                params![
                    meta.id,
                    meta.name.as_deref().unwrap_or(""),
                    meta.is_group as i64,
                    meta.archived.map(i64::from),
                    meta.pinned.map(i64::from),
                    unread as i64,
                ],
            )
            .context("Tidak dapat menyimpan metadata chat")?;
        Ok(())
    }

    pub fn mark_read(&self, chat_id: &str) -> Result<bool> {
        let changed = self
            .conn
            .execute(
                "UPDATE chats SET unread = 0 WHERE id = ?1 AND unread <> 0",
                params![chat_id],
            )
            .context("Tidak dapat menandai chat dibaca")?;
        Ok(changed > 0)
    }

    pub fn chat_records(&self) -> Result<Vec<ChatRecord>> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT c.id, c.name, c.is_group, c.unread, c.pinned,
                        COALESCE(m.timestamp, 0), COALESCE(m.body, ''),
                        COALESCE(m.from_me, 0), COALESCE(m.sender_name, '')
                 FROM chats c
                 LEFT JOIN messages m ON m.rowid = (
                     SELECT m2.rowid FROM messages m2
                     WHERE m2.chat_id = c.id
                     ORDER BY m2.timestamp DESC, m2.rowid DESC
                     LIMIT 1
                 )
                 WHERE c.archived = 0 AND m.rowid IS NOT NULL
                 ORDER BY c.pinned DESC, COALESCE(m.timestamp, 0) DESC, c.id ASC",
            )
            .context("Tidak dapat membaca daftar chat")?;
        let rows = statement
            .query_map([], |row| {
                Ok(ChatRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    is_group: row.get::<_, i64>(2)? != 0,
                    unread: row.get::<_, i64>(3)?.max(0) as u32,
                    pinned: row.get::<_, i64>(4)? != 0,
                    last_timestamp: row.get(5)?,
                    last_body: row.get(6)?,
                    last_from_me: row.get::<_, i64>(7)? != 0,
                    last_sender_name: row.get(8)?,
                })
            })
            .context("Tidak dapat membaca daftar chat")?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("Tidak dapat membaca daftar chat")
    }

    // ---- messages ---------------------------------------------------------

    /// Inserts a message if its `(chat_id, id)` is new. Returns whether a row
    /// was actually inserted. When `bump_unread` is set, an incoming message
    /// increments the chat's unread counter in the same call.
    pub fn insert_message(&self, message: &NewMessage, bump_unread: bool) -> Result<bool> {
        let inserted = self
            .conn
            .execute(
                "INSERT OR IGNORE INTO messages
                     (chat_id, id, sender, sender_name, from_me, timestamp, kind, body, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    message.chat_id,
                    message.id,
                    message.sender,
                    message.sender_name,
                    message.from_me as i64,
                    message.timestamp,
                    message.kind,
                    message.body,
                    message.status.as_str(),
                ],
            )
            .context("Tidak dapat menyimpan pesan")?;
        if inserted > 0 {
            if let Some(descriptor) = &message.media {
                self.insert_media(&message.chat_id, &message.id, descriptor)?;
            }
            if bump_unread && !message.from_me {
                self.conn
                    .execute(
                        "UPDATE chats SET unread = unread + 1 WHERE id = ?1",
                        params![message.chat_id],
                    )
                    .context("Tidak dapat memperbarui jumlah belum dibaca")?;
            }
        }
        Ok(inserted > 0)
    }

    /// Stores (or refreshes) the media descriptor of one message. Outgoing
    /// media starts with a provisional descriptor and is updated after upload.
    pub fn insert_media(&self, chat_id: &str, message_id: &str, descriptor: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO media (chat_id, message_id, descriptor) VALUES (?1, ?2, ?3)
                 ON CONFLICT(chat_id, message_id) DO UPDATE SET descriptor = excluded.descriptor",
                params![chat_id, message_id, descriptor],
            )
            .context("Tidak dapat menyimpan deskriptor media")?;
        Ok(())
    }

    pub fn media_descriptor(&self, chat_id: &str, message_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT descriptor FROM media WHERE chat_id = ?1 AND message_id = ?2",
                params![chat_id, message_id],
                |row| row.get(0),
            )
            .optional()
            .context("Tidak dapat membaca deskriptor media")
    }

    /// The newest `limit` messages of a chat in chronological order.
    pub fn messages_for_chat(&self, chat_id: &str, limit: u32) -> Result<Vec<MessageView>> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT m.id, m.chat_id, m.sender, m.sender_name, m.from_me, m.timestamp,
                        m.kind, m.body, m.status, md.descriptor
                 FROM (
                     SELECT rowid AS rid, id, chat_id, sender, sender_name, from_me,
                            timestamp, kind, body, status
                     FROM messages
                     WHERE chat_id = ?1
                     ORDER BY timestamp DESC, rowid DESC
                     LIMIT ?2
                 ) AS m
                 LEFT JOIN media AS md
                     ON md.chat_id = m.chat_id AND md.message_id = m.id
                 ORDER BY m.timestamp ASC, m.rid ASC",
            )
            .context("Tidak dapat membaca pesan")?;
        let rows = statement
            .query_map(params![chat_id, limit], |row| {
                let descriptor: Option<String> = row.get(9)?;
                let media = descriptor
                    .as_deref()
                    .and_then(MediaSource::from_json)
                    .map(MediaView::from_source);
                Ok(MessageView {
                    id: row.get(0)?,
                    chat_id: row.get(1)?,
                    sender: row.get(2)?,
                    sender_name: row.get(3)?,
                    from_me: row.get::<_, i64>(4)? != 0,
                    timestamp: row.get(5)?,
                    kind: row.get(6)?,
                    body: row.get(7)?,
                    status: MessageStatus::from_db(&row.get::<_, String>(8)?),
                    media,
                })
            })
            .context("Tidak dapat membaca pesan")?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("Tidak dapat membaca pesan")
    }

    pub fn message_status(&self, chat_id: &str, id: &str) -> Result<Option<MessageStatus>> {
        let status: Option<String> = self
            .conn
            .query_row(
                "SELECT status FROM messages WHERE chat_id = ?1 AND id = ?2",
                params![chat_id, id],
                |row| row.get(0),
            )
            .optional()
            .context("Tidak dapat membaca status pesan")?;
        Ok(status.as_deref().map(MessageStatus::from_db))
    }

    pub fn set_message_status(
        &self,
        chat_id: &str,
        id: &str,
        status: MessageStatus,
    ) -> Result<bool> {
        let changed = self
            .conn
            .execute(
                "UPDATE messages SET status = ?3
                 WHERE chat_id = ?1 AND id = ?2 AND status <> ?3",
                params![chat_id, id, status.as_str()],
            )
            .context("Tidak dapat memperbarui status pesan")?;
        Ok(changed > 0)
    }

    /// Upgrades an outgoing message's receipt status, never downgrading it.
    /// Incoming rows are left alone: a receipt names an outgoing message even
    /// when its id collides with something the other side sent us.
    pub fn upgrade_status(
        &self,
        chat_id: &str,
        id: &str,
        status: MessageStatus,
    ) -> Result<bool> {
        let row: Option<(String, i64)> = self
            .conn
            .query_row(
                "SELECT status, from_me FROM messages WHERE chat_id = ?1 AND id = ?2",
                params![chat_id, id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .context("Tidak dapat membaca status pesan")?;
        let Some((current, from_me)) = row else {
            return Ok(false);
        };
        if from_me == 0 {
            return Ok(false);
        }
        if status.rank() <= MessageStatus::from_db(&current).rank() {
            return Ok(false);
        }
        self.set_message_status(chat_id, id, status)
    }

    /// Marks an outgoing message as failed after a send attempt or nack.
    /// Messages that already reached a later state (delivered/read) keep it.
    pub fn fail_message(&self, chat_id: &str, id: &str) -> Result<bool> {
        let changed = self
            .conn
            .execute(
                "UPDATE messages SET status = 'failed'
                 WHERE chat_id = ?1 AND id = ?2 AND status IN ('pending', 'sent')",
                params![chat_id, id],
            )
            .context("Tidak dapat menandai pesan gagal")?;
        Ok(changed > 0)
    }

    /// Body and current status of a message, used when resending a failure.
    pub fn message_body_status(
        &self,
        chat_id: &str,
        id: &str,
    ) -> Result<Option<(String, MessageStatus)>> {
        self.conn
            .query_row(
                "SELECT body, status FROM messages WHERE chat_id = ?1 AND id = ?2",
                params![chat_id, id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        MessageStatus::from_db(&row.get::<_, String>(1)?),
                    ))
                },
            )
            .optional()
            .context("Tidak dapat membaca pesan")
    }

    /// Empties every user table. Used after the account is unlinked.
    pub fn clear(&self) -> Result<()> {
        self.conn
            .execute_batch(
                "BEGIN IMMEDIATE;
                 DELETE FROM media;
                 DELETE FROM messages;
                 DELETE FROM chats;
                 DELETE FROM contacts;
                 DELETE FROM lid_map;
                 DELETE FROM meta;
                 COMMIT;",
            )
            .context("Tidak dapat mengosongkan arsip")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [0x5a; 32];

    fn sample_message(id: &str, from_me: bool, timestamp: i64, body: &str) -> NewMessage {
        NewMessage {
            id: id.to_owned(),
            chat_id: "628111@s.whatsapp.net".to_owned(),
            sender: if from_me {
                String::new()
            } else {
                "628111@s.whatsapp.net".to_owned()
            },
            sender_name: String::new(),
            from_me,
            timestamp,
            kind: "text".to_owned(),
            body: body.to_owned(),
            status: if from_me {
                MessageStatus::Pending
            } else {
                MessageStatus::Sent
            },
            media: None,
        }
    }

    fn sample_source() -> MediaSource {
        MediaSource {
            kind: crate::media::MediaKind::Image,
            direct_path: "/v/t62.7118-24/abc".to_owned(),
            media_key: vec![7; 32],
            file_sha256: vec![8; 32],
            file_enc_sha256: vec![9; 32],
            file_length: 2_048,
            mimetype: "image/jpeg".to_owned(),
            file_name: String::new(),
            caption: "pantai".to_owned(),
            width: 800,
            height: 600,
            duration_secs: 0,
        }
    }

    #[test]
    fn archive_is_encrypted_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let archive = Archive::open_with_key(&path, &KEY).unwrap();

        // File header must not be a plaintext SQLite database.
        let header = fs::read(&path).unwrap();
        assert!(!header.starts_with(b"SQLite format 3\0"));

        archive.ensure_chat("628111@s.whatsapp.net", false).unwrap();
        assert!(
            archive
                .insert_message(&sample_message("in-1", false, 100, "halo"), true)
                .unwrap()
        );
        // Duplicate ids are ignored.
        assert!(
            !archive
                .insert_message(&sample_message("in-1", false, 100, "halo"), true)
                .unwrap()
        );
        assert!(
            archive
                .insert_message(&sample_message("out-1", true, 200, "hai juga"), false)
                .unwrap()
        );
        archive.set_meta("me_pn", "628999@s.whatsapp.net").unwrap();

        let chats = archive.chat_records().unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].unread, 1);
        assert_eq!(chats[0].last_body, "hai juga");
        assert!(chats[0].last_from_me);
        assert_eq!(chats[0].last_timestamp, 200);

        let messages = archive
            .messages_for_chat("628111@s.whatsapp.net", 50)
            .unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].body, "halo");
        assert_eq!(messages[1].body, "hai juga");
        assert_eq!(messages[1].status, MessageStatus::Pending);

        // Receipts upgrade but never downgrade.
        assert!(
            archive
                .upgrade_status("628111@s.whatsapp.net", "out-1", MessageStatus::Delivered)
                .unwrap()
        );
        assert!(
            !archive
                .upgrade_status("628111@s.whatsapp.net", "out-1", MessageStatus::Sent)
                .unwrap()
        );
        assert!(
            archive
                .upgrade_status("628111@s.whatsapp.net", "out-1", MessageStatus::Read)
                .unwrap()
        );
        assert_eq!(
            archive
                .message_status("628111@s.whatsapp.net", "out-1")
                .unwrap(),
            Some(MessageStatus::Read)
        );

        assert!(archive.mark_read("628111@s.whatsapp.net").unwrap());
        assert_eq!(archive.chat_records().unwrap()[0].unread, 0);
        assert_eq!(
            archive.meta("me_pn").unwrap().as_deref(),
            Some("628999@s.whatsapp.net")
        );

        drop(archive);

        // Reopening with the same key works; a different key does not.
        let reopened = Archive::open_with_key(&path, &KEY).unwrap();
        assert_eq!(
            reopened
                .messages_for_chat("628111@s.whatsapp.net", 50)
                .unwrap()
                .len(),
            2
        );
        reopened.clear().unwrap();
        assert!(reopened.chat_records().unwrap().is_empty());
        assert!(reopened.messages_for_chat("628111@s.whatsapp.net", 50).unwrap().is_empty());
        drop(reopened);

        let wrong = [0x11; 32];
        assert!(Archive::open_with_key(&path, &wrong).is_err());
    }

    #[test]
    fn history_metadata_keeps_existing_unread_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let archive = Archive::open_with_key(&path, &KEY).unwrap();
        let meta = HistoryChatMeta {
            id: "1203@g.us".to_owned(),
            name: Some("Keluarga".to_owned()),
            is_group: true,
            archived: Some(false),
            pinned: Some(true),
        };
        archive.upsert_history_chat(&meta, 3).unwrap();
        // Existing chat: unread from a later chunk is not restored, and a
        // chunk that omits archive metadata leaves the flags untouched.
        archive.mark_read("1203@g.us").unwrap();
        let partial = HistoryChatMeta {
            archived: None,
            pinned: None,
            name: None,
            ..meta.clone()
        };
        archive.upsert_history_chat(&partial, 5).unwrap();
        let record = archive.chat_records().unwrap();
        // No messages yet, so the chat is not listed.
        assert!(record.is_empty());

        let mut message = sample_message("m1", false, 10, "tes");
        message.chat_id = "1203@g.us".to_owned();
        archive.insert_message(&message, false).unwrap();
        let record = archive.chat_records().unwrap();
        assert_eq!(record.len(), 1);
        assert_eq!(record[0].name, "Keluarga");
        assert_eq!(record[0].unread, 0);
        assert!(record[0].pinned);
    }

    #[test]
    fn media_descriptors_join_messages_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let archive = Archive::open_with_key(&path, &KEY).unwrap();
        archive.ensure_chat("628111@s.whatsapp.net", false).unwrap();

        let mut image = sample_message("img-1", false, 100, "[Foto] pantai");
        image.kind = "image".to_owned();
        image.media = Some(sample_source().to_json());
        assert!(archive.insert_message(&image, true).unwrap());
        // A text message has no media row.
        assert!(
            archive
                .insert_message(&sample_message("txt-1", false, 200, "halo"), true)
                .unwrap()
        );

        let messages = archive
            .messages_for_chat("628111@s.whatsapp.net", 50)
            .unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].kind, "image");
        let media = messages[0].media.as_ref().expect("media view");
        assert_eq!(media.caption, "pantai");
        assert_eq!(media.size, 2_048);
        assert!(media.downloadable);
        assert!(messages[1].media.is_none());
        assert_eq!(
            archive
                .media_descriptor("628111@s.whatsapp.net", "img-1")
                .unwrap(),
            Some(sample_source().to_json())
        );

        // Outgoing media refreshes its descriptor after upload.
        let mut uploaded = sample_source();
        uploaded.direct_path = "/v/t62.7118-24/uploaded".to_owned();
        archive
            .insert_media("628111@s.whatsapp.net", "img-1", &uploaded.to_json())
            .unwrap();

        drop(archive);
        let reopened = Archive::open_with_key(&path, &KEY).unwrap();
        let messages = reopened
            .messages_for_chat("628111@s.whatsapp.net", 50)
            .unwrap();
        assert_eq!(
            messages[0].media.as_ref().map(|media| media.downloadable),
            Some(true)
        );
        assert_eq!(
            reopened
                .media_descriptor("628111@s.whatsapp.net", "img-1")
                .unwrap(),
            Some(uploaded.to_json())
        );
        reopened.clear().unwrap();
        assert!(
            reopened
                .media_descriptor("628111@s.whatsapp.net", "img-1")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn version_one_archive_gains_the_media_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        {
            let archive = Archive::open_with_key(&path, &KEY).unwrap();
            archive.ensure_chat("628111@s.whatsapp.net", false).unwrap();
            archive
                .insert_message(&sample_message("m1", false, 10, "lama"), false)
                .unwrap();
            // Simulate a Phase 1 archive: no media table, user_version = 1.
            archive.conn.execute_batch("DROP TABLE media; PRAGMA user_version = 1;").unwrap();
        }
        let upgraded = Archive::open_with_key(&path, &KEY).unwrap();
        let version: i64 = upgraded
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        // Old messages remain readable without media rows.
        let messages = upgraded
            .messages_for_chat("628111@s.whatsapp.net", 50)
            .unwrap();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].media.is_none());
        upgraded
            .insert_media("628111@s.whatsapp.net", "m1", &sample_source().to_json())
            .unwrap();
        assert!(
            upgraded
                .media_descriptor("628111@s.whatsapp.net", "m1")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn transaction_rolls_back_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let archive = Archive::open_with_key(&path, &KEY).unwrap();
        let result: Result<()> = archive.in_transaction(|tx| {
            tx.ensure_chat("628111@s.whatsapp.net", false)?;
            tx.insert_message(&sample_message("m1", false, 1, "a"), true)?;
            anyhow::bail!("gagal di tengah")
        });
        assert!(result.is_err());
        assert!(archive.chat_records().unwrap().is_empty());
        assert!(archive.contact_name_for_test_is_missing().unwrap());
    }

    impl Archive {
        fn contact_name_for_test_is_missing(&self) -> Result<bool> {
            let contacts = self.contacts()?;
            Ok(contacts.is_empty())
        }
    }
}
