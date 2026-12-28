//! Plain data types shared between the UI, the application layer, and the worker.
//!
//! The UI never touches the archive or the network directly: it renders this
//! data, produces [`Action`]s, and receives new state through [`Event`]s.

/// Connection / pairing state shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    /// The backend is opening the archive and starting the protocol client.
    Starting,
    /// Not linked yet; waiting for the first pairing QR code.
    Unlinked,
    /// A pairing QR code is available for scanning.
    Qr { code: String },
    /// A linked session is connecting (or reconnecting) to WhatsApp.
    Connecting,
    /// The session is online and can send and receive messages.
    Connected,
    /// A linked session lost its connection; the client may still recover.
    Disconnected { reason: String },
    /// Something prevented the backend from starting or connecting.
    Failed { message: String },
}

impl LinkState {
    pub fn can_send(&self) -> bool {
        matches!(self, Self::Connected)
    }
}

/// The signed-in account, as shown in the sidebar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Me {
    pub id: Option<String>,
    pub name: Option<String>,
}

/// One row of the chat list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub preview: String,
    pub timestamp: i64,
    pub unread: u32,
    pub is_group: bool,
    pub pinned: bool,
}

/// Delivery state of an outgoing message (incoming messages use [`MessageStatus::Sent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageStatus {
    Pending,
    Sent,
    Delivered,
    Read,
    Failed,
}

impl MessageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Delivered => "delivered",
            Self::Read => "read",
            Self::Failed => "failed",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "pending" => Self::Pending,
            "delivered" => Self::Delivered,
            "read" => Self::Read,
            "failed" => Self::Failed,
            _ => Self::Sent,
        }
    }

    /// Ordering used when upgrading a status; `Failed` and `Sent` share a rank.
    pub fn rank(self) -> u8 {
        match self {
            Self::Pending => 0,
            Self::Sent | Self::Failed => 1,
            Self::Delivered => 2,
            Self::Read => 3,
        }
    }

    /// Indonesian label shown next to an outgoing bubble.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "Mengirim…",
            Self::Sent => "Terkirim",
            Self::Delivered => "Diterima",
            Self::Read => "Dibaca",
            Self::Failed => "Gagal",
        }
    }
}

/// A message bubble in the open conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageView {
    pub id: String,
    pub chat_id: String,
    /// Sender JID for incoming group messages; empty for direct chats and our own messages.
    pub sender: String,
    /// Display name of the sender when known.
    pub sender_name: String,
    pub from_me: bool,
    pub timestamp: i64,
    pub body: String,
    pub status: MessageStatus,
}

/// User intent produced by the UI and applied by the application layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Show a conversation and mark it read.
    OpenChat(String),
    /// Send a new text message to the given chat.
    SendText { chat_id: String, text: String },
    /// Try sending a failed outgoing message again.
    Resend { chat_id: String, message_id: String },
    /// Copy text to the clipboard.
    Copy(String),
    /// Ask for confirmation before unlinking the account.
    AskLogout,
    /// Close the logout confirmation.
    CancelLogout,
    /// Unlink the account and erase local session + archive.
    Logout,
    /// Restart the WhatsApp connection.
    Reconnect,
    /// Clear the error banner.
    DismissError,
    /// Close the application.
    Quit,
}

/// State updates emitted by the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Status(LinkState),
    Me(Me),
    Chats(Vec<ChatSummary>),
    Conversation {
        chat_id: String,
        messages: Vec<MessageView>,
    },
    /// The active conversation was dropped (for example after logging out).
    ChatClosed,
    MessageStatus {
        chat_id: String,
        message_id: String,
        status: MessageStatus,
    },
    SyncProgress(u8),
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::MessageStatus;

    #[test]
    fn status_roundtrips_through_db_strings() {
        for status in [
            MessageStatus::Pending,
            MessageStatus::Sent,
            MessageStatus::Delivered,
            MessageStatus::Read,
            MessageStatus::Failed,
        ] {
            assert_eq!(MessageStatus::from_db(status.as_str()), status);
        }
    }

    #[test]
    fn receipts_only_upgrade() {
        assert!(MessageStatus::Delivered.rank() > MessageStatus::Sent.rank());
        assert!(MessageStatus::Read.rank() > MessageStatus::Delivered.rank());
        assert_eq!(MessageStatus::Failed.rank(), MessageStatus::Sent.rank());
    }
}
