//! Small formatting and identity helpers shared across layers.

use std::path::{Path, PathBuf};

use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};

/// Current Unix time in seconds.
pub fn now_secs() -> i64 {
    Timestamp::now().as_second()
}

fn local_time(unix_seconds: i64) -> Option<ZonedDateTime> {
    if unix_seconds <= 0 {
        return None;
    }
    let timestamp = Timestamp::from_second(unix_seconds).ok()?;
    Some(timestamp.to_zoned_datetime(TimeZone::system()))
}

/// Short clock label for a message bubble (`14:05`).
pub fn clock_time(unix_seconds: i64) -> String {
    local_time(unix_seconds)
        .map(|when| when.strftime("%H:%M").to_string())
        .unwrap_or_default()
}

/// Compact timestamp for the chat list: time today, `Kemarin`, weekday within
/// the last week, or a numeric date for older chats.
pub fn chat_time(unix_seconds: i64) -> String {
    let Some(when) = local_time(unix_seconds) else {
        return String::new();
    };
    let today = Timestamp::now()
        .to_zoned_datetime(TimeZone::system())
        .date();
    let days = today
        .since(when.date())
        .map(|span| span.get_days())
        .unwrap_or(i32::MAX);
    match days {
        0 => when.strftime("%H:%M").to_string(),
        1 => "Kemarin".to_owned(),
        2..=6 => when.strftime("%A").to_string(),
        _ => when.strftime("%d/%m/%y").to_string(),
    }
}

/// Date divider shown between groups of messages from different days.
pub fn day_label(unix_seconds: i64) -> String {
    let Some(when) = local_time(unix_seconds) else {
        return String::new();
    };
    let today = Timestamp::now()
        .to_zoned_datetime(TimeZone::system())
        .date();
    let days = today
        .since(when.date())
        .map(|span| span.get_days())
        .unwrap_or(i32::MAX);
    match days {
        0 => "Hari ini".to_owned(),
        1 => "Kemarin".to_owned(),
        _ => when.strftime("%d/%m/%Y").to_string(),
    }
}

/// Whether a canonical chat id denotes a group conversation.
pub fn is_group_id(id: &str) -> bool {
    id.ends_with("@g.us")
}

/// Human-readable fallback when no contact or group name is known.
pub fn fallback_title(id: &str, is_group: bool) -> String {
    let user = id.split('@').next().unwrap_or(id);
    if id.is_empty() {
        return String::new();
    }
    if is_group {
        format!("Grup {user}")
    } else if id.ends_with("@s.whatsapp.net") {
        format!("+{user}")
    } else if id.ends_with("@lid") {
        format!("~{user}")
    } else {
        user.to_owned()
    }
}

/// Secondary line for the conversation header.
pub fn chat_subtitle(id: &str, is_group: bool) -> String {
    if is_group {
        "Grup WhatsApp".to_owned()
    } else if let Some(user) = id.strip_suffix("@s.whatsapp.net") {
        format!("+{user}")
    } else if let Some(user) = id.strip_suffix("@lid") {
        format!("ID privasi {user}")
    } else {
        id.to_owned()
    }
}

/// Flattens whitespace so a multi-line message fits one chat-list preview line.
pub fn preview_line(body: &str) -> String {
    let mut preview = String::new();
    for (index, word) in body.split_whitespace().enumerate() {
        if index > 0 {
            preview.push(' ');
        }
        if preview.chars().count() >= 140 {
            break;
        }
        preview.push_str(word);
    }
    preview
}

/// Human-readable file size (`1,2 MB`, `340 KB`, `512 B`).
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1} GB", value / GB).replace('.', ",")
    } else if value >= MB {
        format!("{:.1} MB", value / MB).replace('.', ",")
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Media duration label (`0:42`, `12:05`, `1:02:03`); empty for zero.
pub fn format_duration(seconds: u32) -> String {
    if seconds == 0 {
        return String::new();
    }
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// Opens the file picker for an outgoing photo or document. Only Windows
/// ships the native dialog; other targets report "no file chosen".
#[cfg(windows)]
pub fn pick_media_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Pilih foto atau dokumen")
        .add_filter("Foto", &["jpg", "jpeg", "png", "webp"])
        .add_filter(
            "Dokumen",
            &[
                "pdf", "txt", "md", "csv", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "zip",
                "rar", "7z", "mp3", "m4a", "wav", "mp4", "mov", "gif",
            ],
        )
        .add_filter("Semua berkas", &["*"])
        .pick_file()
}

#[cfg(not(windows))]
pub fn pick_media_file() -> Option<PathBuf> {
    None
}

/// Opens a cached media file with the default Windows application.
///
/// The path is always a hashed cache file under the app's media folder, so
/// passing it through `cmd /C start ""` cannot inject shell syntax.
#[cfg(windows)]
pub fn open_path(path: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("cmd")
        .args(["/C", "start", ""])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
}

#[cfg(not(windows))]
pub fn open_path(_path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "hanya tersedia di Windows",
    ))
}

/// Initials shown inside a coloured avatar circle.
pub fn initials(title: &str) -> String {
    let mut letters = title
        .split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .collect::<String>();
    if letters.is_empty() {
        letters.push('#');
    }
    letters.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_titles_do_not_expose_raw_jid_syntax() {
        assert_eq!(
            fallback_title("628123456789@s.whatsapp.net", false),
            "+628123456789"
        );
        assert_eq!(fallback_title("123456@lid", false), "~123456");
        assert_eq!(fallback_title("1203630@g.us", true), "Grup 1203630");
    }

    #[test]
    fn previews_collapse_whitespace() {
        assert_eq!(preview_line(" halo\n\tdunia  "), "halo dunia");
    }

    #[test]
    fn initials_use_two_words() {
        assert_eq!(initials("Budi Santoso"), "BS");
        assert_eq!(initials("+628123456789"), "6");
        assert_eq!(initials(""), "#");
    }

    #[test]
    fn epoch_is_not_rendered_as_a_date() {
        assert_eq!(clock_time(0), "");
        assert_eq!(day_label(0), "");
    }

    #[test]
    fn sizes_and_durations_are_compact_indonesian_labels() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2 * 1024), "2 KB");
        assert_eq!(human_size(1_572_864), "1,5 MB");
        assert_eq!(format_duration(0), "");
        assert_eq!(format_duration(42), "0:42");
        assert_eq!(format_duration(725), "12:05");
        assert_eq!(format_duration(3723), "1:02:03");
    }
}
