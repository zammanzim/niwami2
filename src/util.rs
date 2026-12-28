//! Small formatting and identity helpers shared across layers.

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
}
