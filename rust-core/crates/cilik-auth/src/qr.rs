use anyhow::{Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use image::Luma;
use qrcode::QrCode;
use std::io::Cursor;

/// Build standard Telegram QR login deep-link (`tg://login?token=...`).
pub fn build_tg_login_url(token: &[u8]) -> String {
    format!("tg://login?token={}", URL_SAFE_NO_PAD.encode(token))
}

/// Render a crisp scannable PNG QR code for the Telegram login URL.
pub fn render_qr_png_bytes(login_url: &str) -> Result<Vec<u8>> {
    let code = QrCode::new(login_url.as_bytes()).context("Failed to encode QR code")?;
    let img = code
        .render::<Luma<u8>>()
        .min_dimensions(320, 320)
        .quiet_zone(true)
        .build();
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .context("Failed to serialize QR PNG")?;
    Ok(out)
}

/// Render QR code directly as a `data:image/png;base64,...` URI for the Telegram Mini App.
pub fn render_qr_png_data_url(login_url: &str) -> Result<String> {
    let bytes = render_qr_png_bytes(login_url)?;
    Ok(format!("data:image/png;base64,{}", STANDARD.encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_tg_login_url_and_png() {
        let url = build_tg_login_url(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(url.starts_with("tg://login?token="));
        let png = render_qr_png_bytes(&url).expect("qr png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let data_url = render_qr_png_data_url(&url).expect("qr data url");
        assert!(data_url.starts_with("data:image/png;base64,"));
    }
}
