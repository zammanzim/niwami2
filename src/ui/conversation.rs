//! Open conversation: header, message bubbles and the composer.

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Image, Label, Layout, Margin, RichText, ScrollArea,
    Sense, Spinner, TextEdit, Ui, Vec2,
};

use crate::app::App;
use crate::media::{self as media_core, MediaKind};
use crate::model::{
    Action, ChatSummary, LinkState, MediaState, MediaView, MessageStatus, MessageView,
};
use crate::ui::media::{fit_size, MediaCache};
use crate::ui::theme::{self, PALETTE};
use crate::util;

pub fn show(app: &mut App, ui: &mut Ui) {
    let Some(chat_id) = app.active_chat.clone() else {
        return;
    };
    let chat = app
        .chats
        .iter()
        .find(|chat| chat.id == chat_id)
        .cloned();
    header(ui, chat.as_ref());
    composer(app, ui, &chat_id);
    messages(app, ui, &chat_id, chat.as_ref());
}

fn header(ui: &mut Ui, chat: Option<&ChatSummary>) {
    let p = PALETTE;
    egui::Panel::top("conversation-header")
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(p.panel)
                .inner_margin(Margin::symmetric(16, 10)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(chat) = chat {
                    theme::avatar_for(ui, &chat.id, &chat.title, 40.0);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            RichText::new(&chat.title)
                                .size(15.5)
                                .strong()
                                .color(p.text),
                        );
                        ui.label(
                            RichText::new(util::chat_subtitle(&chat.id, chat.is_group))
                                .size(12.0)
                                .color(p.secondary),
                        );
                    });
                } else {
                    ui.label(
                        RichText::new("Percakapan")
                            .size(15.5)
                            .strong()
                            .color(p.text),
                    );
                }
            });
        });
}

fn composer(app: &mut App, ui: &mut Ui, chat_id: &str) {
    let p = PALETTE;
    let can_send = app.link.can_send() && !app.logging_out;
    egui::Panel::bottom("conversation-composer")
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(p.panel)
                .inner_margin(Margin::symmetric(16, 12)),
        )
        .show(ui, |ui| {
            let send_width = 84.0;
            let attach_width = 92.0;
            let gap = 10.0;
            let edit_width =
                (ui.available_width() - send_width - attach_width - gap * 2.0).max(104.0);
            let enter_pressed = ui.input(|input| {
                input.key_pressed(egui::Key::Enter)
                    && !input.modifiers.shift
                    && !input.modifiers.ctrl
                    && !input.modifiers.alt
            });
            let hint = if can_send {
                "Ketik pesan"
            } else {
                "Menunggu koneksi…"
            };
            let mut submit = false;
            let mut attach_clicked = false;

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                Frame::new()
                    .fill(p.surface)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(edit_width - 24.0);
                        let output = TextEdit::multiline(&mut app.draft)
                            .id_salt(("composer", chat_id))
                            .hint_text(RichText::new(hint).color(p.dim))
                            .desired_width(f32::INFINITY)
                            .desired_rows(1)
                            .frame(Frame::NONE)
                            .margin(Margin::same(0))
                            .show(ui);
                        if app.focus_composer {
                            output.response.request_focus();
                            app.focus_composer = false;
                        }
                        // Enter sends; Shift+Enter was already handled by the
                        // multiline editor as a newline.
                        if output.response.has_focus() && enter_pressed {
                            while app.draft.ends_with('\n') || app.draft.ends_with('\r') {
                                app.draft.pop();
                            }
                            if !app.draft.trim().is_empty() {
                                submit = true;
                            }
                        }
                    });

                let attach_color = if can_send { p.text } else { p.dim };
                let attach = Button::new(RichText::new("Lampirkan").size(13.0).color(attach_color))
                    .fill(p.surface)
                    .corner_radius(CornerRadius::same(12))
                    .min_size(Vec2::new(attach_width, 38.0));
                if ui
                    .add_enabled(can_send, attach)
                    .on_hover_text("Kirim foto atau dokumen (teks di kotak dipakai sebagai keterangan)")
                    .clicked()
                {
                    attach_clicked = true;
                }

                let can_submit = can_send && !app.draft.trim().is_empty();
                let button = Button::new(RichText::new("Kirim").size(13.5).color(if can_submit {
                    p.on_accent
                } else {
                    p.dim
                }))
                .fill(if can_submit { p.accent } else { p.surface })
                .corner_radius(CornerRadius::same(12))
                .min_size(Vec2::new(send_width, 38.0));
                if ui.add_enabled(can_submit, button).clicked() {
                    submit = true;
                }
            });

            if attach_clicked
                && let Some(path) = util::pick_media_file()
            {
                let caption = app.draft.trim().to_owned();
                app.act(Action::SendMedia {
                    chat_id: chat_id.to_owned(),
                    path,
                    caption,
                });
            }

            if submit {
                let text = app.draft.trim().to_owned();
                if !text.is_empty() {
                    app.act(Action::SendText {
                        chat_id: chat_id.to_owned(),
                        text,
                    });
                }
            }
        });
}

fn messages(app: &mut App, ui: &mut Ui, chat_id: &str, chat: Option<&ChatSummary>) {
    let p = PALETTE;
    let is_group = chat
        .map(|chat| chat.is_group)
        .unwrap_or_else(|| util::is_group_id(chat_id));
    let can_transfer = app.link.can_send() && !app.logging_out;
    egui::CentralPanel::default()
        .frame(Frame::new().fill(p.window).inner_margin(Margin::same(0)))
        .show(ui, |ui| {
            if app.messages.is_empty() {
                ui.centered_and_justified(|ui| {
                    let text = if matches!(app.link, LinkState::Connected) {
                        "Belum ada pesan. Tulis pesan pertama di bawah."
                    } else {
                        "Belum ada pesan."
                    };
                    ui.label(RichText::new(text).size(13.0).color(p.dim));
                });
                return;
            }
            let scroll_to_bottom = app.scroll_to_bottom;
            let mut pending: Vec<Action> = Vec::new();
            // Split borrows: rendering reads the message snapshot while
            // decoded textures are cached separately.
            let messages = &app.messages;
            let cache = &mut app.media_cache;
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .id_salt(("messages", chat_id))
                .show(ui, |ui| {
                    Frame::new()
                        .inner_margin(Margin::symmetric(18, 14))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let mut current_day = String::new();
                            for message in messages {
                                let day = util::day_label(message.timestamp);
                                if !day.is_empty() && day != current_day {
                                    day_divider(ui, &day);
                                    current_day = day;
                                }
                                bubble(
                                    ui,
                                    message,
                                    is_group,
                                    &mut pending,
                                    cache,
                                    can_transfer,
                                );
                            }
                        });
                    if scroll_to_bottom {
                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                    }
                });
            app.scroll_to_bottom = false;
            for action in pending {
                app.act(action);
            }
        });
}

fn day_divider(ui: &mut Ui, label: &str) {
    let p = PALETTE;
    ui.add_space(6.0);
    ui.vertical_centered(|ui| {
        Frame::new()
            .fill(p.surface)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.label(RichText::new(label).size(11.0).color(p.secondary));
            });
    });
    ui.add_space(4.0);
}

fn bubble(
    ui: &mut Ui,
    message: &MessageView,
    is_group: bool,
    pending: &mut Vec<Action>,
    cache: &mut MediaCache,
    can_transfer: bool,
) {
    let max_width = (ui.available_width() * 0.72).clamp(180.0, 520.0);
    ui.horizontal(|ui| {
        if message.from_me {
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                bubble_content(ui, message, is_group, max_width, pending, cache, can_transfer);
            });
        } else {
            bubble_content(ui, message, is_group, max_width, pending, cache, can_transfer);
        }
    });
}

fn bubble_content(
    ui: &mut Ui,
    message: &MessageView,
    is_group: bool,
    max_width: f32,
    pending: &mut Vec<Action>,
    cache: &mut MediaCache,
    can_transfer: bool,
) {
    let p = PALETTE;
    let sticker = message
        .media
        .as_ref()
        .is_some_and(|media| media.kind == MediaKind::Sticker);
    let fill = if sticker {
        Color32::TRANSPARENT
    } else if message.from_me {
        p.bubble_out
    } else {
        p.bubble_in
    };
    let shown = Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(
            if sticker { 4 } else { 11 },
            if sticker { 4 } else { 7 },
        ))
        .show(ui, |ui| {
            ui.set_max_width(max_width);
            ui.spacing_mut().item_spacing.y = 4.0;
            if !message.from_me && is_group {
                let name = if message.sender_name.is_empty() {
                    util::fallback_title(&message.sender, false)
                } else {
                    message.sender_name.clone()
                };
                if !name.is_empty() {
                    ui.label(
                        RichText::new(&name)
                            .size(12.0)
                            .strong()
                            .color(theme::sender_color(&name)),
                    );
                }
            }
            match &message.media {
                Some(media) => {
                    media_block(
                        ui,
                        message,
                        media,
                        max_width,
                        pending,
                        cache,
                        can_transfer,
                    );
                }
                None => {
                    if !message.body.is_empty() {
                        ui.add(
                            Label::new(RichText::new(&message.body).size(14.0).color(p.text))
                                .wrap()
                                .sense(Sense::click()),
                        );
                    }
                }
            }
            meta_row(ui, message, pending);
        });

    if message.media.is_none() {
        let body_text = message.body.clone();
        shown.response.context_menu(|ui| {
            if ui.button("Salin teks").clicked() {
                pending.push(Action::Copy(body_text.clone()));
                ui.close();
            }
        });
    }
}

fn meta_row(ui: &mut Ui, message: &MessageView, pending: &mut Vec<Action>) {
    let p = PALETTE;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let time = util::clock_time(message.timestamp);
        if !time.is_empty() {
            ui.label(RichText::new(time).size(10.5).color(if message.from_me {
                p.meta_out
            } else {
                p.dim
            }));
        }
        if message.from_me {
            let (label, color) = status_style(message.status);
            ui.label(RichText::new(label).size(10.5).color(color));
            // Only text messages can be retried; a failed upload needs the
            // file to be picked again from disk.
            if message.status == MessageStatus::Failed && message.media.is_none() {
                let retry =
                    Button::new(RichText::new("Kirim ulang").size(10.5).color(p.link))
                        .fill(Color32::TRANSPARENT)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 16.0));
                if ui.add(retry).clicked() {
                    pending.push(Action::Resend {
                        chat_id: message.chat_id.clone(),
                        message_id: message.id.clone(),
                    });
                }
            }
        }
    });
}

// ---- media bubbles ----------------------------------------------------------

fn media_block(
    ui: &mut Ui,
    message: &MessageView,
    media: &MediaView,
    max_width: f32,
    pending: &mut Vec<Action>,
    cache: &mut MediaCache,
    can_transfer: bool,
) {
    let content_width = (max_width - 22.0).max(120.0);
    match media.kind {
        MediaKind::Image => {
            picture(ui, media, content_width.min(300.0), 280.0, true, pending, cache);
            media_actions(ui, message, media, pending, can_transfer);
            caption(ui, &media.caption);
        }
        MediaKind::Sticker => {
            picture(ui, media, 132.0, 132.0, true, pending, cache);
            if media.state != MediaState::Downloaded {
                media_actions(ui, message, media, pending, can_transfer);
            }
        }
        MediaKind::Video => {
            picture(ui, media, content_width.min(300.0), 190.0, false, pending, cache);
            let title = with_duration("Video", media.duration_secs);
            info_card(ui, content_width, &title, &media_detail(media));
            media_actions(ui, message, media, pending, can_transfer);
            caption(ui, &media.caption);
        }
        MediaKind::Audio | MediaKind::Voice => {
            let base = if media.kind == MediaKind::Voice {
                "Pesan suara"
            } else {
                "Audio"
            };
            let title = with_duration(base, media.duration_secs);
            info_card(ui, content_width, &title, &media_detail(media));
            media_actions(ui, message, media, pending, can_transfer);
        }
        MediaKind::Document => {
            let title = if media.file_name.trim().is_empty() {
                "Dokumen"
            } else {
                media.file_name.trim()
            };
            info_card(ui, content_width, title, &media_detail(media));
            media_actions(ui, message, media, pending, can_transfer);
            caption(ui, &media.caption);
        }
    }
}

/// Draws the photo/sticker/video preview. Full images come from the cached
/// file once downloaded; otherwise the embedded thumbnail is shown. Clicking a
/// downloaded item opens the cached file.
fn picture(
    ui: &mut Ui,
    media: &MediaView,
    max_w: f32,
    max_h: f32,
    prefer_full: bool,
    pending: &mut Vec<Action>,
    cache: &mut MediaCache,
) {
    let full_path = if prefer_full && media.state == MediaState::Downloaded {
        media.local_path.as_deref()
    } else {
        None
    };
    let (texture_info, upscale) = if let Some(path) = full_path {
        match cache.texture(ui.ctx(), path, 1280) {
            Some((texture, pixels)) => (Some((texture, pixels)), false),
            None => (None, false),
        }
    } else if let Some(path) = media.thumbnail.as_deref() {
        match cache.texture(ui.ctx(), path, 512) {
            Some((texture, pixels)) => (Some((texture, pixels)), true),
            None => (None, false),
        }
    } else {
        (None, false)
    };

    let Some((texture, pixels)) = texture_info else {
        let label = match media.kind {
            MediaKind::Image => "Foto",
            MediaKind::Video => "Video",
            MediaKind::Sticker => "Stiker",
            _ => "Media",
        };
        photo_placeholder(ui, max_w.min(220.0), max_h.min(140.0), label);
        return;
    };

    let size = fit_size(pixels, max_w, max_h, upscale);
    let image = Image::from_texture((texture.id(), size))
        .fit_to_exact_size(size)
        .corner_radius(CornerRadius::same(8));
    let open_target = if media.state == MediaState::Downloaded {
        media.local_path.clone()
    } else {
        None
    };
    if let Some(target) = open_target {
        let response = ui
            .add(image.sense(Sense::click()))
            .on_hover_text("Klik untuk membuka");
        if response.clicked() {
            pending.push(Action::OpenPath(target));
        }
    } else {
        ui.add(image);
    }
}

fn photo_placeholder(ui: &mut Ui, width: f32, height: f32, label: &str) {
    let p = PALETTE;
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(width.max(80.0), height.max(68.0)),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(8),
        theme::blend(p.window, p.surface, 0.6),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(12.5),
        p.secondary,
    );
}

fn info_card(ui: &mut Ui, max_width: f32, title: &str, detail: &str) {
    let p = PALETTE;
    Frame::new()
        .fill(theme::blend(p.window, p.surface, 0.55))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(max_width.clamp(140.0, 280.0));
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(
                Label::new(RichText::new(title).size(13.5).strong().color(p.text)).wrap(),
            );
            if !detail.is_empty() {
                ui.add(Label::new(RichText::new(detail).size(11.5).color(p.dim)).wrap());
            }
        });
}

fn caption(ui: &mut Ui, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let p = PALETTE;
    ui.add(Label::new(RichText::new(text).size(14.0).color(p.text)).wrap());
}

fn media_actions(
    ui: &mut Ui,
    message: &MessageView,
    media: &MediaView,
    pending: &mut Vec<Action>,
    can_transfer: bool,
) {
    let p = PALETTE;
    let download = |pending: &mut Vec<Action>| {
        pending.push(Action::DownloadMedia {
            chat_id: message.chat_id.clone(),
            message_id: message.id.clone(),
        });
    };
    match media.state {
        MediaState::Remote => {
            if action_button(ui, "Unduh", can_transfer).clicked() {
                download(pending);
            }
        }
        MediaState::Downloading => {
            ui.add(Spinner::new().size(12.0).color(p.accent));
            ui.label(RichText::new("Mengunduh…").size(12.0).color(p.secondary));
        }
        MediaState::Downloaded => {
            if let Some(path) = &media.local_path {
                if action_button(ui, "Buka", true).clicked() {
                    pending.push(Action::OpenPath(path.clone()));
                }
            } else {
                ui.label(
                    RichText::new("Berkas tidak ditemukan")
                        .size(12.0)
                        .color(p.secondary),
                );
            }
        }
        MediaState::Failed => {
            ui.label(
                RichText::new("Gagal mengunduh")
                    .size(12.0)
                    .color(Color32::from_rgb(0xFF, 0xB4, 0xB4)),
            );
            if action_button(ui, "Coba lagi", can_transfer).clicked() {
                download(pending);
            }
        }
        MediaState::Uploading => {
            ui.add(Spinner::new().size(12.0).color(p.accent));
            ui.label(RichText::new("Mengunggah…").size(12.0).color(p.secondary));
        }
        MediaState::Unavailable => {
            let failed_out = message.from_me && message.status == MessageStatus::Failed;
            let text = if failed_out {
                "Media gagal dikirim"
            } else if media.size > media_core::MAX_DOWNLOAD_BYTES {
                "Media melebihi batas 64 MB"
            } else {
                "Media tidak tersedia"
            };
            ui.label(RichText::new(text).size(12.0).color(p.secondary));
        }
    }
}

fn action_button(ui: &mut Ui, label: &str, enabled: bool) -> egui::Response {
    let p = PALETTE;
    let button = Button::new(RichText::new(label).size(11.5).color(if enabled {
        p.link
    } else {
        p.dim
    }))
    .fill(p.surface)
    .corner_radius(CornerRadius::same(6))
    .min_size(Vec2::new(0.0, 22.0));
    ui.add_enabled(enabled, button)
}

fn with_duration(label: &str, seconds: u32) -> String {
    let duration = util::format_duration(seconds);
    if duration.is_empty() {
        label.to_owned()
    } else {
        format!("{label} · {duration}")
    }
}

fn media_detail(media: &MediaView) -> String {
    let mut parts: Vec<String> = Vec::new();
    if media.size > 0 {
        parts.push(util::human_size(media.size));
    }
    let extension =
        media_core::cache_extension(&media.mimetype, media.kind, &media.file_name);
    if !extension.is_empty() {
        parts.push(extension.to_uppercase());
    }
    parts.join(" · ")
}

fn status_style(status: MessageStatus) -> (&'static str, Color32) {
    let p = PALETTE;
    match status {
        MessageStatus::Pending | MessageStatus::Sent | MessageStatus::Delivered => {
            (status.label(), p.meta_out)
        }
        MessageStatus::Read => (status.label(), Color32::from_rgb(0x7F, 0xD8, 0xFF)),
        MessageStatus::Failed => (status.label(), Color32::from_rgb(0xFF, 0xB4, 0xB4)),
    }
}
