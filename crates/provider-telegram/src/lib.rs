//! Telegram as a «Subir» origin.
//!
//! The user links their own account (their own `api_id`/`api_hash` from
//! my.telegram.org) with a QR code or phone + code (+ 2FA password). Then
//! files sent anywhere in their Telegram can be found with a global search
//! and streamed in ranges, never written to disk.
//!
//! The connections are MTProto to Telegram's datacenters (not HTTP URLs
//! taken from users), so `net_guard` does not apply here (decision D44).
//!
//! [`TelegramApi`] is what the worker needs; [`TelegramClient`] implements
//! it with `grammers`, tests implement it with an in-memory mock.

mod client;
mod media;
pub mod mock;
mod session;
mod source;
mod types;

pub use client::{LoginStep, PendingPassword, PhoneLogin, QrStep, TelegramClient};
pub use session::{decode_session, encode_session};
pub use source::{CHUNK, TelegramByteSource};
pub use types::{
    Offset, SearchCursor, SearchPage, TgError, TgFileRef, TgFound, TgPeer, TgUser, guess_name,
};

use async_trait::async_trait;
use bytes::Bytes;

/// What the worker needs from a linked Telegram account.
#[async_trait]
pub trait TelegramApi: Send + Sync {
    /// Files (documents and videos) whose message or name matches `query`,
    /// in every chat, group and channel of the account. `cursor` continues
    /// a previous page.
    async fn search(
        &self,
        query: &str,
        cursor: Option<&SearchCursor>,
    ) -> Result<SearchPage, TgError>;

    /// Reads `[offset, offset + CHUNK)` of `file` (shorter at the end).
    /// `offset` is a multiple of [`CHUNK`]. Expired file references are
    /// refreshed by the implementation.
    async fn read_chunk(&self, file: &TgFileRef, offset: u64) -> Result<Bytes, TgError>;
}

/// QR code of a `tg://login` URL as an SVG (Ajustes).
pub fn qr_svg(url: &str) -> Option<String> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    Some(
        code.render::<qrcode::render::svg::Color<'_>>()
            .min_dimensions(220, 220)
            .quiet_zone(true)
            .build(),
    )
}

/// QR code of a `tg://login` URL in terminal blocks (CLI).
pub fn qr_text(url: &str) -> Option<String> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let w = code.width();
    let dark =
        |x: usize, y: usize| -> bool { x < w && y < w && code[(x, y)] == qrcode::Color::Dark };
    // two rows per line with half blocks; quiet zone of 2 modules
    let mut out = String::new();
    let q = 2isize;
    let size = w as isize;
    let mut y = -q;
    while y < size + q {
        for x in -q..size + q {
            let at = |yy: isize| xy_dark(&dark, x, yy);
            let (top, bottom) = (at(y), at(y + 1));
            // light background terminal-independent: print light as blocks
            out.push(match (top, bottom) {
                (true, true) => ' ',
                (true, false) => '▄',
                (false, true) => '▀',
                (false, false) => '█',
            });
        }
        out.push('\n');
        y += 2;
    }
    Some(out)
}

fn xy_dark(dark: &impl Fn(usize, usize) -> bool, x: isize, y: isize) -> bool {
    x >= 0 && y >= 0 && dark(x as usize, y as usize)
}

#[cfg(test)]
mod tests {
    #[test]
    fn qr_renders() {
        let token = data_encoding::BASE64URL_NOPAD.encode(&[0u8; 16]);
        let url = &format!("tg://login?token={token}");
        assert!(super::qr_svg(url).unwrap().starts_with("<?xml"));
        let text = super::qr_text(url).unwrap();
        assert!(text.lines().count() > 10);
    }
}
