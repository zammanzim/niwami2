//! UI layer: renders state snapshots and turns interactions into [`Action`]s.

pub mod chats;
pub mod conversation;
pub mod login;
pub mod media;
pub mod qr;
pub mod theme;

use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Stroke, Ui};

use crate::app::App;
use crate::model::{Action, LinkState};
use crate::ui::theme::PALETTE;

/// Draws the whole window for the current state.
pub fn show(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    egui::CentralPanel::default()
        .frame(Frame::new().fill(p.window).inner_margin(Margin::same(0)))
        .show(ui, |ui| {
            error_banner(app, ui);
            if app.me.id.is_some() {
                workspace(app, ui);
            } else {
                login::show(app, ui);
            }
        });
    if app.confirm_logout {
        logout_modal(app, ui.ctx());
    }
}

fn workspace(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    connection_banner(app, ui);
    egui::Panel::left("sidebar")
        .resizable(true)
        .default_size(340.0)
        .min_size(280.0)
        .max_size(460.0)
        .show_separator_line(false)
        .frame(Frame::new().fill(p.panel))
        .show(ui, |ui| chats::show(app, ui));
    egui::CentralPanel::default()
        .frame(Frame::new().fill(p.window).inner_margin(Margin::same(0)))
        .show(ui, |ui| {
            if app.active_chat.is_some() {
                conversation::show(app, ui);
            } else {
                empty_state(ui);
            }
        });
}

fn empty_state(ui: &mut Ui) {
    let p = PALETTE;
    ui.add_space((ui.available_height() * 0.30).max(24.0));
    ui.vertical_centered(|ui| {
        theme::avatar(ui, "Niwami2", 72.0);
        ui.add_space(10.0);
        ui.label(RichText::new("Niwami2").size(20.0).strong().color(p.text));
        ui.add_space(2.0);
        ui.label(
            RichText::new("Pilih chat di sebelah kiri untuk membaca dan mengirim pesan.")
                .size(13.5)
                .color(p.secondary),
        );
    });
}

fn error_banner(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    let Some(message) = app.error.clone() else {
        return;
    };
    egui::Panel::top("error-banner")
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(theme::blend(p.panel, p.danger, 0.20))
                .inner_margin(Margin::symmetric(16, 8)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(message).size(13.0).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::secondary_button(ui, "Tutup").clicked() {
                        app.act(Action::DismissError);
                    }
                });
            });
        });
}

fn connection_banner(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    if matches!(app.link, LinkState::Connected) || app.logging_out {
        return;
    }
    let fill = theme::blend(p.panel, p.warning, 0.16);
    egui::Panel::top("connection-banner")
        .show_separator_line(false)
        .frame(Frame::new().fill(fill).inner_margin(Margin::symmetric(16, 8)))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                match &app.link {
                    LinkState::Starting => {
                        ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                        ui.label(RichText::new("Menyiapkan koneksi…").size(13.0).color(p.text));
                    }
                    LinkState::Connecting => {
                        ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                        ui.label(
                            RichText::new("Menghubungkan ke WhatsApp…")
                                .size(13.0)
                                .color(p.text),
                        );
                    }
                    LinkState::Disconnected { .. } => {
                        ui.add(egui::Spinner::new().size(14.0).color(p.warning));
                        ui.label(
                            RichText::new("Koneksi terputus. Mencoba menyambung ulang…")
                                .size(13.0)
                                .color(p.text),
                        );
                    }
                    LinkState::Failed { message } => {
                        ui.label(RichText::new(message.clone()).size(13.0).color(p.text));
                    }
                    LinkState::Unlinked | LinkState::Qr { .. } | LinkState::Connected => {}
                }
                if matches!(
                    app.link,
                    LinkState::Disconnected { .. } | LinkState::Failed { .. }
                ) {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::secondary_button(ui, "Hubungkan ulang").clicked() {
                            app.act(Action::Reconnect);
                        }
                    });
                }
            });
        });
}

fn logout_modal(app: &mut App, ctx: &egui::Context) {
    let p = PALETTE;
    let modal = egui::Modal::new(egui::Id::unique("logout-modal"))
        .backdrop_color(Color32::from_black_alpha(160))
        .frame(
            Frame::new()
                .fill(p.panel)
                .stroke(Stroke::new(1.0, p.outline))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(24)),
        );
    let response = modal.show(ctx, |ui| {
        ui.set_width(380.0);
        ui.label(
            RichText::new("Keluarkan perangkat ini?")
                .size(17.0)
                .strong()
                .color(p.text),
        );
        ui.add_space(8.0);
        ui.label(
            RichText::new(
                "Sesi WhatsApp di komputer ini akan dihapus beserta arsip chat dan berkas media lokal. Anda perlu memindai kode QR lagi untuk menautkan ulang.",
            )
            .size(13.5)
            .color(p.secondary),
        );
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            if theme::secondary_button(ui, "Batal").clicked() {
                app.act(Action::CancelLogout);
            }
            ui.add_space(4.0);
            if theme::danger_button(ui, "Keluarkan").clicked() {
                app.act(Action::Logout);
            }
        });
    });
    if response.should_close() {
        app.act(Action::CancelLogout);
    }
}
