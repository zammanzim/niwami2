//! Media metadata, cache layout and upload helpers shared by worker and UI.
//!
//! The archive stores a [`MediaSource`] (serialized as JSON) next to each
//! media message. Downloading needs every field of that descriptor because the
//! CDN reference is encrypted and authenticated against the message. Files are
//! cached under `<account>/media/` with hashed names so no chat identifiers
//! appear in file names.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Largest media file this client downloads from WhatsApp's CDN.
pub const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Wire budget leaves room for AES padding and the MAC.
pub const MAX_DOWNLOAD_WIRE_BYTES: u64 = 72 * 1024 * 1024;
/// Largest file this client uploads as a photo or document.
pub const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Longest edge of a JPEG thumbnail generated for outgoing photos.
const OUTGOING_THUMBNAIL_EDGE: u32 = 96;

/// The kind of media a message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Voice,
    Document,
    Sticker,
}

impl MediaKind {
    /// Value stored in `messages.kind`.
    pub fn message_kind(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Audio | Self::Voice => "audio",
            Self::Document => "document",
            Self::Sticker => "sticker",
        }
    }
}

/// Everything needed to describe, download and label one media message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaSource {
    pub kind: MediaKind,
    #[serde(default)]
    pub direct_path: String,
    #[serde(default, with = "b64")]
    pub media_key: Vec<u8>,
    #[serde(default, with = "b64")]
    pub file_sha256: Vec<u8>,
    #[serde(default, with = "b64")]
    pub file_enc_sha256: Vec<u8>,
    #[serde(default)]
    pub file_length: u64,
    #[serde(default)]
    pub mimetype: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub caption: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub duration_secs: u32,
}

impl MediaSource {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }

    /// Whether every field needed for an encrypted CDN download is present.
    pub fn has_download_source(&self) -> bool {
        !self.direct_path.is_empty()
            && self.media_key.len() == 32
            && self.file_sha256.len() == 32
            && self.file_enc_sha256.len() == 32
            && self.file_length > 0
    }

    /// Like [`Self::has_download_source`], with this client's size limit.
    pub fn downloadable(&self) -> bool {
        self.has_download_source() && self.file_length <= MAX_DOWNLOAD_BYTES
    }

    /// File extension used in the local cache.
    pub fn cache_extension(&self) -> String {
        cache_extension(&self.mimetype, self.kind, &self.file_name)
    }
}

/// A file chosen for sending, checked and classified before upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedUpload {
    pub kind: MediaKind,
    pub mimetype: String,
    pub file_name: String,
    pub size: u64,
}

/// A JPEG preview generated for an outgoing photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageThumbnail {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Stable hex digest identifying one message's cached files.
pub fn cache_key(chat_id: &str, message_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(chat_id.as_bytes());
    hasher.update([0u8]);
    hasher.update(message_id.as_bytes());
    let digest = hasher.finalize();
    let mut key = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut key, "{byte:02x}").expect("menulis ke String tidak gagal");
    }
    key
}

/// Path of the small preview image embedded in a message.
pub fn thumbnail_path(media_dir: &Path, chat_id: &str, message_id: &str) -> PathBuf {
    media_dir
        .join("thumbs")
        .join(format!("{}.img", cache_key(chat_id, message_id)))
}

/// File extension for a cached media file, chosen from its MIME type with a
/// safe fallback to the sender's file name for documents.
pub fn cache_extension(mimetype: &str, kind: MediaKind, file_name: &str) -> String {
    let mapped = extension_for_mimetype(mimetype, kind);
    if mapped == "bin"
        && kind == MediaKind::Document
        && let Some(extension) = safe_extension(file_name)
    {
        return extension;
    }
    mapped.to_owned()
}

fn safe_extension(file_name: &str) -> Option<String> {
    let (_, extension) = file_name.rsplit_once('.')?;
    let extension = extension.trim();
    if (1..=8).contains(&extension.len())
        && extension.chars().all(|c| c.is_ascii_alphanumeric())
    {
        Some(extension.to_ascii_lowercase())
    } else {
        None
    }
}

/// Path of the downloaded (or locally kept) full media file.
pub fn download_path(
    media_dir: &Path,
    chat_id: &str,
    message_id: &str,
    source: &MediaSource,
) -> PathBuf {
    download_path_for(
        media_dir,
        chat_id,
        message_id,
        &source.mimetype,
        source.kind,
        &source.file_name,
    )
}

/// Path of a cached media file when only view-level metadata is available.
pub fn download_path_for(
    media_dir: &Path,
    chat_id: &str,
    message_id: &str,
    mimetype: &str,
    kind: MediaKind,
    file_name: &str,
) -> PathBuf {
    media_dir.join("files").join(format!(
        "{}.{}",
        cache_key(chat_id, message_id),
        cache_extension(mimetype, kind, file_name)
    ))
}

/// Writes a cache file through a temporary sibling and renames it into place.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.part", std::process::id()));
    let temp = PathBuf::from(temp);
    std::fs::write(&temp, bytes)?;
    if let Err(error) = std::fs::rename(&temp, path) {
        // Windows refuses to rename over an existing file; replace it.
        if path.is_file()
            && std::fs::remove_file(path).is_ok()
            && std::fs::rename(&temp, path).is_ok()
        {
            return Ok(());
        }
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// Checks a local file and classifies it as a photo or a document.
pub fn prepare_upload(path: &Path) -> Result<PreparedUpload, &'static str> {
    let metadata = std::fs::metadata(path).map_err(|_| "Berkas tidak dapat dibaca")?;
    if !metadata.is_file() {
        return Err("Berkas tidak dapat dibaca");
    }
    let size = metadata.len();
    if size == 0 {
        return Err("Berkas kosong tidak dapat dikirim");
    }
    if size > MAX_UPLOAD_BYTES {
        return Err("Ukuran berkas melebihi batas 64 MB");
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "berkas".to_owned());
    let (kind, mimetype) = classify_upload(&file_name);
    Ok(PreparedUpload {
        kind,
        mimetype,
        file_name,
        size,
    })
}

/// Maps a file name to the message kind and MIME type used when sending.
pub fn classify_upload(file_name: &str) -> (MediaKind, String) {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "jpg" | "jpeg" => (MediaKind::Image, "image/jpeg".to_owned()),
        "png" => (MediaKind::Image, "image/png".to_owned()),
        "webp" => (MediaKind::Image, "image/webp".to_owned()),
        other => (
            MediaKind::Document,
            mimetype_for_extension(other).to_owned(),
        ),
    }
}

/// Builds the small JPEG preview (and original dimensions) for an outgoing photo.
pub fn image_thumbnail_from_path(path: &Path) -> Option<ImageThumbnail> {
    let bytes = std::fs::read(path).ok()?;
    image_thumbnail_from_bytes(&bytes)
}

/// Builds the small JPEG preview (and original dimensions) from encoded image
/// bytes. Used for outgoing photos and as a fallback preview after download.
pub fn image_thumbnail_from_bytes(bytes: &[u8]) -> Option<ImageThumbnail> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }
    let scale = (OUTGOING_THUMBNAIL_EDGE as f32 / width as f32)
        .min(OUTGOING_THUMBNAIL_EDGE as f32 / height as f32)
        .min(1.0);
    let new_width = ((width as f32 * scale).round() as u32).max(1);
    let new_height = ((height as f32 * scale).round() as u32).max(1);
    let resized = if new_width != width || new_height != height {
        decoded.resize_exact(new_width, new_height, image::imageops::FilterType::Triangle)
    } else {
        decoded
    };
    let rgb = resized.to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72)
        .encode_image(&rgb)
        .ok()?;
    Some(ImageThumbnail {
        jpeg,
        width,
        height,
    })
}

fn mimetype_for_extension(extension: &str) -> &'static str {
    match extension {
        "pdf" => "application/pdf",
        "gif" => "image/gif",
        "txt" | "md" | "log" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        "rar" => "application/vnd.rar",
        "7z" => "application/x-7z-compressed",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "apk" => "application/vnd.android.package-archive",
        _ => "application/octet-stream",
    }
}

fn extension_for_mimetype(mimetype: &str, kind: MediaKind) -> &'static str {
    let base = mimetype
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/3gpp" => "3gp",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/ogg" | "audio/opus" | "application/ogg" => "ogg",
        "audio/mpeg" => "mp3",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/aac" => "aac",
        "audio/wav" | "audio/x-wav" => "wav",
        "application/pdf" => "pdf",
        _ => match kind {
            MediaKind::Image => "jpg",
            MediaKind::Video => "mp4",
            MediaKind::Audio | MediaKind::Voice => "ogg",
            MediaKind::Sticker => "webp",
            MediaKind::Document => "bin",
        },
    }
}

mod b64 {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize as _, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_source() -> MediaSource {
        MediaSource {
            kind: MediaKind::Image,
            direct_path: "/v/t62.7118-24/abc".to_owned(),
            media_key: vec![7; 32],
            file_sha256: vec![8; 32],
            file_enc_sha256: vec![9; 32],
            file_length: 123_456,
            mimetype: "image/jpeg".to_owned(),
            file_name: String::new(),
            caption: "pantai".to_owned(),
            width: 1280,
            height: 960,
            duration_secs: 0,
        }
    }

    #[test]
    fn source_roundtrips_through_json() {
        let source = sample_source();
        let json = source.to_json();
        assert_eq!(MediaSource::from_json(&json), Some(source.clone()));
        assert!(source.downloadable());
        assert_eq!(source.cache_extension(), "jpg");
    }

    #[test]
    fn document_cache_names_prefer_mimetype_then_safe_extension() {
        assert_eq!(
            cache_extension("application/pdf", MediaKind::Document, "laporan.pdf"),
            "pdf"
        );
        assert_eq!(
            cache_extension("application/octet-stream", MediaKind::Document, "Arsip.TAR"),
            "tar"
        );
        assert_eq!(
            cache_extension("application/octet-stream", MediaKind::Document, "tanpa-ekstensi"),
            "bin"
        );
        assert_eq!(
            cache_extension(
                "application/octet-stream",
                MediaKind::Document,
                "aneh.\u{202e}exe"
            ),
            "bin"
        );
    }

    #[test]
    fn incomplete_sources_are_not_downloadable() {
        let mut source = sample_source();
        source.media_key.clear();
        assert!(!source.has_download_source());
        assert!(!source.downloadable());

        let mut source = sample_source();
        source.file_length = MAX_DOWNLOAD_BYTES + 1;
        assert!(source.has_download_source());
        assert!(!source.downloadable());

        let mut source = sample_source();
        source.direct_path.clear();
        assert!(!source.downloadable());
    }

    #[test]
    fn cache_paths_are_hashed_and_stable() {
        let source = sample_source();
        let dir = Path::new("C:/data/account/media");
        let first = download_path(dir, "628111@s.whatsapp.net", "MSG1", &source);
        let second = download_path(dir, "628111@s.whatsapp.net", "MSG1", &source);
        assert_eq!(first, second);
        assert!(first.starts_with(dir.join("files")));
        assert!(first.to_string_lossy().ends_with(".jpg"));
        assert!(!first.to_string_lossy().contains("628111"));
        assert!(!first.to_string_lossy().contains("MSG1"));
        let thumb = thumbnail_path(dir, "628111@s.whatsapp.net", "MSG1");
        assert!(thumb.starts_with(dir.join("thumbs")));
        assert!(!thumb.to_string_lossy().contains("628111"));
    }

    #[test]
    fn uploads_are_classified_by_extension() {
        assert_eq!(
            classify_upload("Liburan.JPG"),
            (MediaKind::Image, "image/jpeg".to_owned())
        );
        assert_eq!(
            classify_upload("stiker.webp"),
            (MediaKind::Image, "image/webp".to_owned())
        );
        assert_eq!(
            classify_upload("laporan.pdf"),
            (MediaKind::Document, "application/pdf".to_owned())
        );
        assert_eq!(
            classify_upload("catatan"),
            (MediaKind::Document, "application/octet-stream".to_owned())
        );
    }

    #[test]
    fn cache_extensions_follow_mimetypes() {
        assert_eq!(
            extension_for_mimetype("audio/ogg; codecs=opus", MediaKind::Voice),
            "ogg"
        );
        assert_eq!(extension_for_mimetype("video/mp4", MediaKind::Video), "mp4");
        assert_eq!(
            extension_for_mimetype("application/pdf", MediaKind::Document),
            "pdf"
        );
        assert_eq!(extension_for_mimetype("", MediaKind::Sticker), "webp");
    }

    #[test]
    fn write_atomic_replaces_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("file.bin");
        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let leftovers = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1);
    }
}
