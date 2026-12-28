//! Pairing and connection screen shown while no account is linked.

use egui::{Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, Sense, Stroke, Ui, Vec2};

use crate::app::App;
use crate::model::{Action, LinkState};
use crate::ui::qr::QrCode;
use crate::ui::theme::{self, PALETTE};

pub fn show(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    let rect = ui.max_rect();
    let has_qr = matches!(app.link, LinkState::Qr { .. });
    // Rough card height, only used to place the card near the vertical middle.
    let estimate = if has_qr { 540.0 } else { 330.0 };
    let top_gap = ((rect.height() - estimate) * 0.42).max(16.0);
    let card_width = (430.0_f32.min(rect.width() - 32.0)).max(260.0);
    let inner_width = card_width - 56.0;

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("login-scroll")
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(top_gap);
                Frame::new()
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0, p.outline))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::symmetric(28, 26))
                    .show(ui, |ui| {
                        ui.set_width(inner_width);
                        ui.vertical_centered(|ui| {
                            brand(ui);
                            ui.add_space(16.0);
                            body(app, ui);
                            ui.add_space(18.0);
                            ui.label(
                                RichText::new(
                                    "Klien tidak resmi. Penggunaan dapat melanggar ketentuan layanan WhatsApp.",
                                )
                                .size(11.0)
                                .color(p.dim),
                            );
                        });
                    });
                ui.add_space(24.0);
            });
        });
}

fn brand(ui: &mut Ui) {
    let p = PALETTE;
    theme::avatar(ui, "Niwami2", 54.0);
    ui.add_space(6.0);
    ui.label(RichText::new("Niwami2").size(24.0).strong().color(p.text));
    ui.label(
        RichText::new("Klien WhatsApp untuk Windows")
            .size(13.0)
            .color(p.secondary),
    );
}

fn body(app: &mut App, ui: &mut Ui) {
    let p = PALETTE;
    match app.link.clone() {
        LinkState::Starting => {
            busy(ui, "Menyiapkan Niwami2…");
        }
        LinkState::Unlinked => {
            busy(ui, "Menunggu kode QR dari WhatsApp…");
            ui.add_space(4.0);
            ui.label(
                RichText::new("Kode QR akan muncul di sini secara otomatis.")
                    .size(12.0)
                    .color(p.dim),
            );
        }
        LinkState::Qr { code } => qr_view(ui, &code),
        LinkState::Connecting => {
            busy(ui, "Perangkat tertaut. Menghubungkan ke WhatsApp…");
        }
        LinkState::Disconnected { reason } => {
            ui.label(
                RichText::new("Koneksi terputus")
                    .size(15.5)
                    .strong()
                    .color(p.warning),
            );
            ui.add_space(4.0);
            if !reason.trim().is_empty() {
                ui.label(
                    RichText::new(reason)
                        .size(12.0)
                        .color(p.secondary),
                );
            }
            ui.add_space(12.0);
            if theme::secondary_button(ui, "Hubungkan ulang").clicked() {
                app.act(Action::Reconnect);
            }
        }
        LinkState::Failed { message } => {
            ui.label(
                RichText::new("Tidak dapat terhubung")
                    .size(15.5)
                    .strong()
                    .color(p.danger),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(message)
                    .size(13.0)
                    .color(p.secondary),
            );
            ui.add_space(12.0);
            if theme::secondary_button(ui, "Coba lagi").clicked() {
                app.act(Action::Reconnect);
            }
        }
        LinkState::Connected => {
            busy(ui, "Terhubung. Menyiapkan akun…");
        }
    }
}

fn busy(ui: &mut Ui, label: &str) {
    let p = PALETTE;
    ui.horizontal(|ui| {
        ui.add(egui::Spinner::new().size(18.0).color(p.accent));
        ui.label(RichText::new(label).size(14.0).color(p.text));
    });
}

fn qr_view(ui: &mut Ui, code: &str) {
    let p = PALETTE;
    ui.label(
        RichText::new("Tautkan perangkat")
            .size(16.0)
            .strong()
            .color(p.text),
    );
    ui.add_space(12.0);

    let tile = 236.0;
    let (tile_rect, _) = ui.allocate_exact_size(Vec2::splat(tile), Sense::hover());
    ui.painter()
        .rect_filled(tile_rect, CornerRadius::same(14), Color32::WHITE);
    let code_rect = tile_rect.shrink(12.0);
    match QrCode::encode(code) {
        Some(qr) => qr.paint(ui, code_rect, Color32::BLACK, Color32::WHITE),
        None => {
            ui.painter().text(
                code_rect.center(),
                Align2::CENTER_CENTER,
                "Kode QR tidak dapat ditampilkan",
                FontId::proportional(12.0),
                p.danger,
            );
        }
    }

    ui.add_space(10.0);
    ui.label(
        RichText::new("Pindai dengan WhatsApp")
            .size(12.5)
            .color(p.secondary),
    );
    ui.add_space(12.0);

    let steps = [
        "Buka WhatsApp di ponsel Anda",
        "Buka Setelan → Perangkat tertaut",
        "Ketuk Tautkan perangkat, lalu pindai kode ini",
    ];
    ui.allocate_ui_with_layout(
        Vec2::new(300.0, 10.0),
        Layout::top_down(Align::Min),
        |ui| {
            for (index, step) in steps.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.label(
                        RichText::new(format!("{}.", index + 1))
                            .size(12.5)
                            .strong()
                            .color(p.accent),
                    );
                    ui.label(RichText::new(*step).size(12.5).color(p.secondary));
                });
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("Kode QR berganti otomatis bila kedaluwarsa.")
                    .size(11.5)
                    .color(p.dim),
            );
        },
    );
}
