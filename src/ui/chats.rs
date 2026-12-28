//! Sidebar: account header, chat search, sync notice and the chat list.

use egui::{
    Align, Button, Color32, CornerRadius, Frame, Label, Layout, Margin, RichText, ScrollArea,
    Sense, TextEdit, Ui, Vec2,
};

use crate::app::App;
use crate::model::{Action, ChatSummary, LinkState};
use crate::ui::theme::{self, PALETTE};
use crate::util;

/// Fixed height of one chat row including its margins.
const ROW_HEIGHT: f32 = 60.0;

pub fn show(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    header(app, ui);
    search(app, ui);
    sync_notice(app, ui);
    ui.add_space(2.0);

    if app.chats.is_empty() {
        empty_list(app, ui);
        return;
    }

    let query = app.search.trim().to_lowercase();
    let visible: Vec<usize> = app
        .chats
        .iter()
        .enumerate()
        .filter(|(_, chat)| {
            query.is_empty()
                || chat.title.to_lowercase().contains(&query)
                || chat.preview.to_lowercase().contains(&query)
        })
        .map(|(index, _)| index)
        .collect();
    if visible.is_empty() {
        ui.add_space(28.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new("Tidak ada chat yang cocok")
                    .size(13.0)
                    .color(p.secondary),
            );
        });
        return;
    }

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("chat-list")
        .show(ui, |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for index in visible {
                        let chat = &app.chats[index];
                        let selected = app.active_chat.as_deref() == Some(chat.id.as_str());
                        let id = chat.id.clone();
                        if chat_row(ui, chat, selected) {
                            app.act(Action::OpenChat(id));
                        }
                    }
                });
        });
}

fn header(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    egui::Panel::top("sidebar-header")
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(p.panel)
                .inner_margin(Margin::symmetric(12, 10)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::avatar(ui, "Niwami2", 36.0);
                ui.add_space(2.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(RichText::new("Niwami2").size(15.5).strong().color(p.text));
                    let account = app
                        .me
                        .name
                        .clone()
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| "Akun tertaut".to_owned());
                    ui.add(
                        Label::new(RichText::new(account).size(11.5).color(p.secondary))
                            .truncate(),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = Button::new(RichText::new("Keluar").size(12.5).color(p.danger))
                        .fill(p.surface)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(58.0, 28.0));
                    if ui.add_enabled(!app.logging_out, button).clicked() {
                        app.act(Action::AskLogout);
                    }
                    if app.logging_out {
                        ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                    }
                });
            });
        });
}

fn search(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    Frame::new()
        .inner_margin(Margin::symmetric(12, 2))
        .show(ui, |ui| {
            let frame = Frame::new()
                .fill(p.surface)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::ZERO);
            ui.add(
                TextEdit::singleline(&mut app.search)
                    .hint_text(RichText::new("Cari chat").color(p.dim))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(10, 8))
                    .frame(frame),
            );
        });
    ui.add_space(4.0);
}

fn sync_notice(app: &App, ui: &mut Ui) {
    let p = PALETTE;
    let Some(progress) = app.sync_progress else {
        return;
    };
    Frame::new()
        .inner_margin(Margin::symmetric(14, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if progress < 100 {
                    ui.add(egui::Spinner::new().size(12.0).color(p.accent));
                    ui.label(
                        RichText::new(format!("Menyinkronkan riwayat… {progress}%"))
                            .size(11.5)
                            .color(p.secondary),
                    );
                } else {
                    ui.label(
                        RichText::new("Riwayat tersinkron")
                            .size(11.5)
                            .color(p.accent),
                    );
                }
            });
        });
}

fn empty_list(app: &App, ui: &mut Ui) {
    let p = PALETTE;
    ui.add_space(28.0);
    ui.vertical_centered(|ui| {
        if matches!(app.link, LinkState::Connected | LinkState::Connecting) {
            ui.add(egui::Spinner::new().size(20.0).color(p.accent));
            ui.add_space(6.0);
            ui.label(
                RichText::new("Menyiapkan daftar chat…")
                    .size(13.0)
                    .color(p.secondary),
            );
        } else {
            ui.label(
                RichText::new("Belum ada chat")
                    .size(13.5)
                    .color(p.secondary),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new("Pesan masuk dan riwayat akan muncul di sini.")
                    .size(12.0)
                    .color(p.dim),
            );
        }
    });
}

/// Draws one chat row and reports whether it was clicked.
fn chat_row(ui: &mut Ui, chat: &ChatSummary, selected: bool) -> bool {
    let p = PALETTE;
    let width = ui.available_width();
    let row_rect = egui::Rect::from_min_size(ui.cursor().min, Vec2::new(width, ROW_HEIGHT));
    let response = ui.interact(
        row_rect,
        ui.scope_id().with(("chat-row", &chat.id)),
        Sense::click(),
    );
    let fill = if selected {
        p.selected
    } else if response.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };

    Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_min_width(width - 20.0);
            ui.horizontal(|ui| {
                theme::avatar_for(ui, &chat.id, &chat.title, 44.0);
                ui.add_space(2.0);
                let text_width = ui.available_width();
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let time_text = util::chat_time(chat.timestamp);
                        let time_width = 52.0;
                        let title_width = (text_width - time_width - 6.0).max(40.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(title_width, 19.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.add(
                                    Label::new(
                                        RichText::new(&chat.title)
                                            .size(14.5)
                                            .strong()
                                            .color(p.text),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(time_width, 19.0),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                if !time_text.is_empty() {
                                    ui.label(
                                        RichText::new(time_text).size(11.0).color(
                                            if chat.unread > 0 { p.accent } else { p.dim },
                                        ),
                                    );
                                }
                            },
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let badge_width = if chat.unread > 0 { 38.0 } else { 0.0 };
                        let gap = if badge_width > 0.0 { 6.0 } else { 0.0 };
                        let preview_width = (text_width - badge_width - gap).max(40.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(preview_width, 17.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.add(
                                    Label::new(RichText::new(&chat.preview).size(12.5).color(
                                        if chat.unread > 0 { p.secondary } else { p.dim },
                                    ))
                                    .truncate(),
                                );
                            },
                        );
                        if chat.unread > 0 {
                            ui.allocate_ui_with_layout(
                                Vec2::new(badge_width, 17.0),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    theme::badge(ui, chat.unread);
                                },
                            );
                        }
                    });
                });
            });
        });

    response.clicked()
}
