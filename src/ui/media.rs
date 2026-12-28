//! Decoded image cache for media bubbles.
//!
//! Files live under the account's media folder with hashed names. This module
//! only decodes them on demand and keeps the resulting GPU textures while a
//! conversation stays open.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use egui::{ColorImage, Context, TextureHandle, TextureOptions, Vec2, vec2};

/// How many decoded images stay resident before the least recently used one
/// is evicted.
const MAX_CACHED: usize = 24;
/// Upper bounds that keep a corrupt or oversized image from exhausting RAM.
const DECODE_MAX_EDGE: u32 = 8192;
const DECODE_MAX_ALLOC: u64 = 256 * 1024 * 1024;

/// Texture cache keyed by file path and target size.
#[derive(Default)]
pub struct MediaCache {
    clock: u64,
    entries: HashMap<(PathBuf, u32), CachedTexture>,
}

struct CachedTexture {
    modified: Option<SystemTime>,
    len: u64,
    last_used: u64,
    /// `None` remembers a file that failed to decode so it is not retried
    /// every frame.
    texture: Option<TextureHandle>,
    size: [u32; 2],
}

impl MediaCache {
    /// Drops every texture; called when the open chat changes or the account
    /// is unlinked.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Texture and pixel size for the image at `path`, downscaled to fit
    /// `max_edge`. Returns `None` when the file is missing or not decodable.
    pub fn texture(
        &mut self,
        ctx: &Context,
        path: &Path,
        max_edge: u32,
    ) -> Option<(TextureHandle, [u32; 2])> {
        let metadata = std::fs::metadata(path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let modified = metadata.modified().ok();
        let len = metadata.len();
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        let key = (path.to_path_buf(), max_edge);
        let stale = match self.entries.get(&key) {
            Some(entry) => entry.modified != modified || entry.len != len,
            None => true,
        };
        if stale {
            let decoded = load_color_image(path, max_edge).map(|(image, size)| {
                let texture =
                    ctx.load_texture(format!("media-{clock}"), image, TextureOptions::LINEAR);
                (texture, size)
            });
            let (texture, size) = match decoded {
                Some((texture, size)) => (Some(texture), size),
                None => (None, [0, 0]),
            };
            self.entries.insert(
                key.clone(),
                CachedTexture {
                    modified,
                    len,
                    last_used: clock,
                    texture,
                    size,
                },
            );
            if self.entries.len() > MAX_CACHED {
                let oldest = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest
                    && oldest != key
                {
                    self.entries.remove(&oldest);
                }
            }
        }
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = clock;
        entry
            .texture
            .as_ref()
            .map(|texture| (texture.clone(), entry.size))
    }
}

/// Decodes an image file and shrinks it to fit within `max_edge` on both axes.
fn load_color_image(path: &Path, max_edge: u32) -> Option<(ColorImage, [u32; 2])> {
    let bytes = std::fs::read(path).ok()?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(DECODE_MAX_EDGE);
    limits.max_image_height = Some(DECODE_MAX_EDGE);
    limits.max_alloc = Some(DECODE_MAX_ALLOC);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }
    let max_edge = max_edge.max(1);
    let scaled = if width > max_edge || height > max_edge {
        decoded.thumbnail(max_edge, max_edge)
    } else {
        decoded
    };
    let rgba = scaled.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    if width == 0 || height == 0 {
        return None;
    }
    let image = ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        rgba.as_raw(),
    );
    Some((image, [width, height]))
}

/// Scales `pixels` to fit inside `max_w × max_h` while keeping its aspect
/// ratio. Without `allow_upscale`, small images keep their natural size.
pub fn fit_size(pixels: [u32; 2], max_w: f32, max_h: f32, allow_upscale: bool) -> Vec2 {
    let width = pixels[0].max(1) as f32;
    let height = pixels[1].max(1) as f32;
    let fit = (max_w.max(1.0) / width).min(max_h.max(1.0) / height);
    let scale = if allow_upscale { fit } else { fit.min(1.0) };
    vec2((width * scale).max(1.0), (height * scale).max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_png(path: &Path, width: u32, height: u32) {
        use image::ImageEncoder as _;
        let rgba = vec![0x80u8; (width * height * 4) as usize];
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&rgba, width, height, image::ExtendedColorType::Rgba8)
            .unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn decoding_shrinks_images_to_the_edge_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.png");
        write_png(&path, 8, 4);
        let (_, size) = load_color_image(&path, 100).unwrap();
        assert_eq!(size, [8, 4]);
        let (_, size) = load_color_image(&path, 4).unwrap();
        assert_eq!(size, [4, 2]);
    }

    #[test]
    fn broken_files_do_not_decode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.img");
        std::fs::write(&path, b"bukan gambar").unwrap();
        assert!(load_color_image(&path, 100).is_none());
        assert!(load_color_image(&dir.path().join("missing.img"), 100).is_none());
    }

    fn assert_near(actual: Vec2, expected: Vec2) {
        assert!(
            (actual.x - expected.x).abs() < 0.01 && (actual.y - expected.y).abs() < 0.01,
            "expected {expected:?}, got {actual:?}"
        );
    }

    #[test]
    fn fit_size_keeps_aspect_ratio() {
        assert_near(fit_size([4000, 3000], 300.0, 280.0, false), vec2(300.0, 225.0));
        assert_near(fit_size([100, 50], 300.0, 280.0, false), vec2(100.0, 50.0));
        assert_near(fit_size([100, 50], 300.0, 280.0, true), vec2(300.0, 150.0));
        assert_near(fit_size([1000, 4000], 300.0, 280.0, false), vec2(70.0, 280.0));
    }
}
