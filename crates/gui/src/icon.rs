//! Icon decoding helper reusing `assets/icon.png`.

use std::io::Cursor;

use anyhow::{bail, Context, Result};
use eframe::egui::{ColorImage, IconData};

/// Embedded primary application icon (`assets/icon.png`).
pub const ICON_PNG_BYTES: &[u8] = include_bytes!("../../../assets/icon.png");

/// Decode `assets/icon.png` into RGBA8 bytes plus `(width, height)`.
pub fn decode_png_rgba(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().context("failed to read PNG header")?;
    let buf_size = reader
        .output_buffer_size()
        .context("failed to determine PNG buffer size")?;
    let mut buf = vec![0; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .context("failed to decode PNG frame")?;
    let raw = &buf[..info.buffer_size()];

    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => bail!("unsupported PNG color type: Indexed"),
    };

    Ok((rgba, info.width, info.height))
}

/// Build an [`IconData`] for the OS window icon from `assets/icon.png`.
pub fn window_icon() -> Option<IconData> {
    let (rgba, width, height) = decode_png_rgba(ICON_PNG_BYTES).ok()?;
    Some(IconData {
        rgba,
        width,
        height,
    })
}

/// Build an [`egui::ColorImage`] for displaying `assets/icon.png` inside the GUI header.
pub fn header_color_image() -> Option<ColorImage> {
    let (rgba, width, height) = decode_png_rgba(ICON_PNG_BYTES).ok()?;
    Some(ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        &rgba,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icon_loads_for_window_and_header() {
        let icon = window_icon().expect("window icon should decode");
        assert!(icon.width > 0 && icon.height > 0);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);

        let image = header_color_image().expect("header image should decode");
        assert_eq!(image.size[0], icon.width as usize);
        assert_eq!(image.size[1], icon.height as usize);
    }
}
