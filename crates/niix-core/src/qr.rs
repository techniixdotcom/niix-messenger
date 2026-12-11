use qrcode::{Color, EcLevel, QrCode};

pub const MAX_QR_TEXT: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    pub size: u32,
    pub modules: Vec<bool>,
}

// ---- Qr ----
impl Qr {
    pub fn new(text: &str) -> Option<Self> {
        if text.is_empty() || text.len() > MAX_QR_TEXT {
            return None;
        }
        let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M).ok()?;
        let size = u32::try_from(code.width()).ok()?;
        Some(Self { size, modules: code.into_colors().into_iter().map(|c| c == Color::Dark).collect() })
    }

    pub fn dark(&self, x: u32, y: u32) -> bool {
        if x >= self.size || y >= self.size {
            return false;
        }
        let at = u64::from(y).checked_mul(u64::from(self.size)).and_then(|row| row.checked_add(u64::from(x)));
        at.and_then(|at| usize::try_from(at).ok()).and_then(|at| self.modules.get(at).copied()).unwrap_or(false)
    }
}

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_square_and_has_finder_patterns() {
        let qr = Qr::new("niix:abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvwxyz234567").unwrap();
        assert_eq!(qr.modules.len(), (qr.size * qr.size) as usize);
        assert_eq!(qr.size % 4, 1, "QR sizes are 17 + 4 × version");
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
