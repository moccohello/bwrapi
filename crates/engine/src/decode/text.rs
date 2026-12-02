//! Text the game keeps, as the game reads it for the screen: valid UTF-8 as it is, otherwise Korean code page 949 when every byte
//! fits it, otherwise Windows-1252. The code pages are read through the Windows API, so off Windows only valid UTF-8 decodes and any other text is empty.

use std::borrow::Cow;

use crate::columns::Text;

#[cfg(windows)]
#[path = "text_windows.rs"]
mod legacy;

#[cfg(not(windows))]
mod legacy {
    pub fn decode(_: &[u8]) -> Option<String> {
        None
    }
}

/// The text up to the first NUL; empty when no code page reads it.
pub fn decode(bytes: &[u8]) -> Cow<'_, str> {
    let bytes = &bytes[..bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len())];
    match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => legacy::decode(bytes).map_or(Cow::Borrowed(""), Cow::Owned),
    }
}

impl<const N: usize> Text<N> {
    pub fn from_game(bytes: &[u8]) -> Self {
        Self::from_str_prefix(&decode(bytes))
    }

    pub(crate) fn from_str_prefix(text: &str) -> Self {
        let mut end = text.len().min(N - 1);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let mut cell = [0; N];
        cell[..end].copy_from_slice(&text.as_bytes()[..end]);
        Self(cell)
    }
}
