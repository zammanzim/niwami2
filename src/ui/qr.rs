//! Vector-painted pairing QR code for crisp output at any window scale.

use egui::{Color32, Rect, Ui, pos2, vec2};

/// White border around the code, in modules.
const QUIET_ZONE: usize = 4;

pub struct QrCode {
    modules: usize,
    dark: Vec<bool>,
}

impl QrCode {
    /// Encodes `payload` into a QR symbol, or returns `None` when it does not fit.
    pub fn encode(payload: &str) -> Option<Self> {
        let code = qrcode::QrCode::new(payload.as_bytes()).ok()?;
        let modules = code.width();
        let dark: Vec<bool> = code
            .to_colors()
            .into_iter()
            .map(|color| color == qrcode::Color::Dark)
            .collect();
        Some(Self { modules, dark })
    }

    fn is_dark(&self, row: usize, column: usize) -> bool {
        self.dark[row * self.modules + column]
    }

    /// Draws the largest centred code that fits `rect`, quiet zone included.
    pub fn paint(&self, ui: &Ui, rect: Rect, dark: Color32, light: Color32) {
        let total = self.modules + 2 * QUIET_ZONE;
        let pixels_per_point = ui.ctx().pixels_per_point();
        if !(pixels_per_point.is_finite() && pixels_per_point > 0.0) {
            return;
        }
        // Whole device pixels per module keep the grid sharp at any zoom.
        let raw = rect.width().min(rect.height()) / total as f32;
        let module = (raw * pixels_per_point).floor() / pixels_per_point;
        if module <= 0.0 {
            return;
        }
        let side = module * total as f32;
        // Snap the origin to the physical pixel grid so adjacent rows meet cleanly.
        let pixel = 1.0 / pixels_per_point;
        let left = ((rect.center().x - side / 2.0) / pixel).round() * pixel;
        let top = ((rect.center().y - side / 2.0) / pixel).round() * pixel;
        let origin = pos2(left, top);
        let painter = ui.painter();
        painter.rect_filled(Rect::from_min_size(origin, vec2(side, side)), 0.0, light);

        let grid = origin + vec2(module * QUIET_ZONE as f32, module * QUIET_ZONE as f32);
        for row in 0..self.modules {
            let mut column = 0;
            while column < self.modules {
                if !self.is_dark(row, column) {
                    column += 1;
                    continue;
                }
                let start = column;
                while column < self.modules && self.is_dark(row, column) {
                    column += 1;
                }
                let min = grid + vec2(start as f32 * module, row as f32 * module);
                let max = pos2(min.x + (column - start) as f32 * module, min.y + module);
                painter.rect_filled(Rect::from_min_max(min, max), 0.0, dark);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_linking_payload() {
        let qr = QrCode::encode("2@abcdefghijklmnopqrstuvwxyz,ABCDEFGHIJKLMNOPQRSTUVWXYZ,0123456789,=")
            .expect("payload fits in a QR code");
        assert!(qr.modules >= 21);
        assert_eq!(qr.dark.len(), qr.modules * qr.modules);
        // Every QR symbol has dark modules in all three finder corners.
        assert!(qr.is_dark(0, 0));
        assert!(qr.is_dark(0, qr.modules - 1));
        assert!(qr.is_dark(qr.modules - 1, 0));
    }

    #[test]
    fn oversized_payload_is_rejected() {
        let huge = "x".repeat(8000);
        assert!(QrCode::encode(&huge).is_none());
    }
}
