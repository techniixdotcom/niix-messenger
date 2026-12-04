//! QR codes for contact codes and link codes, so a phone can read them off another screen.
//!
//! Only making them is here. Reading them is the phone's camera's job, done on the phone.

use qrcode::{Color, EcLevel, QrCode};

/// The longest text made into a QR code. Contact and link codes are far shorter.
pub const MAX_QR_TEXT: usize = 1024;

/// A QR code as a square of modules, row by row, `true` for dark. Draw it with a light margin
/// of at least four modules around it, or cameras won't find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    /// Modules along each side.
    pub size: u32,
    /// `size * size` modules, row by row.
    pub modules: Vec<bool>,
}

impl Qr {
    /// The QR code for `text`, with medium error correction (a damaged or glared code still
    /// reads). `None` if the text is empty or longer than [`MAX_QR_TEXT`].
    pub fn new(text: &str) -> Option<Self> {
        if text.is_empty() || text.len() > MAX_QR_TEXT {
            return None;
        }
        let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).ok()?;
        let size = u32::try_from(code.width()).ok()?;
        Some(Self { size, modules: code.into_colors().into_iter().map(|c| c == Color::Dark).collect() })
    }

    /// Whether the module at column `x`, row `y` is dark. Outside the code it is light.
    pub fn dark(&self, x: u32, y: u32) -> bool {
        if x >= self.size || y >= self.size {
            return false;
        }
        let at = u64::from(y).checked_mul(u64::from(self.size)).and_then(|row| row.checked_add(u64::from(x)));
        at.and_then(|at| usize::try_from(at).ok()).and_then(|at| self.modules.get(at).copied()).unwrap_or(false)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_square_and_has_finder_patterns() {
        let qr = Qr::new("niix:abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwxyz234567").unwrap();
        assert_eq!(qr.modules.len(), (qr.size * qr.size) as usize);
        assert_eq!(qr.size % 4, 1, "QR sizes are 17 + 4 × version");
        // The three finder patterns: a dark corner, then a light ring inside the dark one.
        for (x, y) in [(0, 0), (qr.size - 7, 0), (0, qr.size - 7)] {
            assert!(qr.dark(x, y));
            assert!(!qr.dark(x + 1, y + 1));
            assert!(qr.dark(x + 3, y + 3));
        }
        assert!(!qr.dark(qr.size, 0));
    }

    #[test]
    fn empty_or_huge_text_is_refused() {
        assert!(Qr::new("").is_none());
        assert!(Qr::new(&"a".repeat(MAX_QR_TEXT + 1)).is_none());
        assert!(Qr::new(&"a".repeat(MAX_QR_TEXT)).is_some());
    }
}
