//! Open conversation: header, message bubbles and the composer.

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Label, Layout, Margin, RichText, ScrollArea,
    Sense, TextEdit, Ui, Vec2,
};

use crate::app::App;
use crate::model::{Action, ChatSummary, LinkState, MessageStatus, MessageView};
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
            let gap = 10.0;
            let edit_width = (ui.available_width() - send_width - gap).max(140.0);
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
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .id_salt(("messages", chat_id))
                .show(ui, |ui| {
                    Frame::new()
                        .inner_margin(Margin::symmetric(18, 14))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let mut current_day = String::new();
                            for message in &app.messages {
                                let day = util::day_label(message.timestamp);
                                if !day.is_empty() && day != current_day {
                                    day_divider(ui, &day);
                                    current_day = day;
                                }
                                bubble(ui, message, is_group, &mut pending);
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

fn bubble(ui: &mut Ui, message: &MessageView, is_group: bool, pending: &mut Vec<Action>) {
    let max_width = (ui.available_width() * 0.72).clamp(180.0, 520.0);
    ui.horizontal(|ui| {
        if message.from_me {
            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                bubble_content(ui, message, is_group, max_width, pending);
            });
        } else {
            bubble_content(ui, message, is_group, max_width, pending);
        }
    });
}

fn bubble_content(
    ui: &mut Ui,
    message: &MessageView,
    is_group: bool,
    max_width: f32,
    pending: &mut Vec<Action>,
) {
    let p = PALETTE;
    let fill = if message.from_me {
        p.bubble_out
    } else {
        p.bubble_in
    };
    let shown = Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(11, 7))
        .show(ui, |ui| {
            ui.set_max_width(max_width);
            ui.spacing_mut().item_spacing.y = 2.0;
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
            let body = ui.add(
                Label::new(RichText::new(&message.body).size(14.0).color(p.text))
                    .wrap()
                    .sense(Sense::click()),
            );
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
                    if message.status == MessageStatus::Failed {
                        let retry = Button::new(
                            RichText::new("Kirim ulang").size(10.5).color(p.link),
                        )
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
            body
        });

    let body_text = message.body.clone();
    shown.inner.context_menu(|ui| {
        if ui.button("Salin teks").clicked() {
            pending.push(Action::Copy(body_text));
            ui.close();
        }
    });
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
