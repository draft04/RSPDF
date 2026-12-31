//! Visual roles and device-independent metrics for the native reader.

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub surface: u32,
    pub panel: u32,
    pub canvas: u32,
    pub text: u32,
    pub secondary_text: u32,
    pub accent: u32,
    pub accent_text: u32,
    pub selection: u32,
    pub selection_text: u32,
    pub selection_marker: u32,
    pub search_match: u32,
    pub search_active: u32,
    pub border: u32,
}

impl Palette {
    pub const LIGHT: Self = Self {
        surface: colorref(0xFAF9F6),
        panel: colorref(0xF6F5F1),
        canvas: colorref(0xF2F1EC),
        text: colorref(0x292D32),
        secondary_text: colorref(0x62676E),
        accent: colorref(0x287F76),
        accent_text: colorref(0xFFFFFF),
        selection: colorref(0xD8EFED),
        selection_text: colorref(0x18232E),
        selection_marker: colorref(0x087F79),
        search_match: colorref(0xFFE08A),
        search_active: colorref(0xFFB347),
        border: colorref(0xE3E1DA),
    };

    pub const DARK: Self = Self {
        surface: colorref(0x20252C),
        panel: colorref(0x292F37),
        canvas: colorref(0x14171C),
        text: colorref(0xE8EBEF),
        secondary_text: colorref(0xBAC4CB),
        accent: colorref(0x66C9BB),
        accent_text: colorref(0x10201F),
        selection: colorref(0x2A464A),
        selection_text: colorref(0xEDF3FA),
        selection_marker: colorref(0x62D1C7),
        search_match: colorref(0x8A7424),
        search_active: colorref(0xFFB347),
        border: colorref(0x363D46),
    };
}

/// Converts an sRGB hex token into GDI's 0x00BBGGRR encoding.
const fn colorref(rgb: u32) -> u32 {
    ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
}

/// Borrowed DEFAULT_GUI_FONT, selected by Windows.
pub const NATIVE_UI_FONT: i32 = 17;

/// Typographic roles. The face stays the system UI font; only pixel height at
/// 96 DPI and GDI weight change. Heights fit the existing Home metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRole {
    /// RSPDF identity.
    Brand,
    /// Section titles such as the recent-documents heading.
    Heading,
    /// Primary action label and drop-zone title.
    Emphasis,
    /// Welcome line, list rows and empty states.
    Body,
    /// Hints and notices.
    Caption,
}

impl TextRole {
    /// Pixel height at 96 DPI (positive magnitude of GDI lfHeight).
    pub const fn height(self) -> i32 {
        match self {
            Self::Brand => 20,
            Self::Heading => 15,
            Self::Emphasis => 14,
            Self::Body => 14,
            Self::Caption => 12,
        }
    }

    /// GDI weight (FW_NORMAL 400, FW_SEMIBOLD 600, FW_BOLD 700).
    pub const fn weight(self) -> i32 {
        match self {
            Self::Brand => 700,
            Self::Heading | Self::Emphasis => 600,
            Self::Body | Self::Caption => 400,
        }
    }
}

pub mod metrics {
    pub const BASE_DPI: i32 = 96;
    pub const GRID: i32 = 4;
    pub const TOOLBAR_HEIGHT: i32 = 10 * GRID;
    pub const TAB_HEIGHT: i32 = 8 * GRID;
    pub const STATUS_HEIGHT: i32 = 7 * GRID;
    pub const PANEL_WIDTH: i32 = 40 * GRID;
    pub const PANEL_MIN_WINDOW: i32 = 144 * GRID;
    pub const PAGE_PADDING: i32 = 4 * GRID;
    pub const PANEL_HEADING: i32 = 8 * GRID;
    pub const THUMB_SIDE: i32 = 3 * GRID;
    pub const THUMB_HEIGHT: i32 = 28 * GRID;
    pub const THUMB_LABEL_HEIGHT: i32 = 5 * GRID;
    pub const THUMB_PADDING: i32 = GRID;
    pub const THUMB_GAP: i32 = 2 * GRID;
    pub const TOOLBAR_INSET: i32 = 3 * GRID;
    pub const CONTROL_INSET: i32 = GRID;
    pub const CONTROL_HEIGHT: i32 = 8 * GRID;
    pub const CONTROL_GAP: i32 = GRID;
    pub const CONTROL_ICON: i32 = 20;
    pub const CONTROL_HEIGHT_COMPACT: i32 = 7 * GRID;
    pub const WORKSPACE_GAP: i32 = GRID;
    pub const WORKSPACE_MIN: i32 = 80;
    pub const WORKSPACE_MAX: i32 = 100;
    pub const TOOLBAR_STATUS_WIDTH: i32 = 92;
    pub const TOOLBAR_STATUS_GAP: i32 = 2 * GRID;
    pub const TAB_MIN_WIDTH: i32 = 96;
    pub const TAB_PREFERRED_WIDTH: i32 = 156;
    pub const TAB_MAX_WIDTH: i32 = 200;
    pub const TAB_CLOSE_WIDTH: i32 = CONTROL_HEIGHT_COMPACT;
    pub const TAB_OVERFLOW_WIDTH: i32 = CONTROL_HEIGHT;
    pub const SEARCH_MAX_WIDTH: i32 = 680;
    pub const SEARCH_WRAP_WIDTH: i32 = 416;
    pub const SEARCH_PADDING: i32 = 6;
    pub const SEARCH_STATUS_MAX_WIDTH: i32 = 220;
    pub const CONTROL_WIDTHS: [i32; 7] = [104, 32, 32, 32, 32, 32, 32];
    pub const HOME_PADDING: i32 = 6 * GRID;
    pub const HOME_MAX_WIDTH: i32 = 1440;
    pub const HOME_GAP: i32 = 3 * GRID;
    pub const HOME_TITLE_HEIGHT: i32 = 8 * GRID;
    pub const HOME_LINE_HEIGHT: i32 = 6 * GRID;
    pub const HOME_DROP_HEIGHT: i32 = 21 * GRID;
    pub const HOME_BUTTON_HEIGHT: i32 = 9 * GRID;
    pub const HOME_BUTTON_WIDTH: i32 = 40 * GRID;
    pub const HOME_HEADING_HEIGHT: i32 = 7 * GRID;
    pub const HOME_NOTICE_HEIGHT: i32 = 5 * GRID;
    pub const HOME_ACTION_HEIGHT: i32 = 8 * GRID;
    pub const HOME_LIST_ITEM_HEIGHT: i32 = 9 * GRID;

    pub fn pixels(dip: i32, dpi: i32) -> i32 {
        let dpi = if dpi > 0 { dpi } else { BASE_DPI };
        let scaled = i64::from(dip) * i64::from(dpi);
        ((scaled + scaled.signum() * i64::from(BASE_DPI / 2)) / i64::from(BASE_DPI)) as i32
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::LIGHT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f64 {
        let linear = |shift: u32| {
            let channel = f64::from((color >> shift) & 0xFF) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(0) + 0.7152 * linear(8) + 0.0722 * linear(16)
    }

    #[test]
    fn converts_rgb_for_gdi() {
        assert_eq!(Palette::LIGHT.accent, 0x0076_7F28);
        assert_eq!(Palette::LIGHT.text, 0x0032_2D29);
    }

    #[test]
    fn reader_palette_has_legible_text_and_selection_marker() {
        let contrast = |first, second| {
            let (a, b) = (luminance(first), luminance(second));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for palette in [Palette::LIGHT, Palette::DARK] {
            for background in [
                palette.surface,
                palette.panel,
                palette.canvas,
                palette.selection,
            ] {
                for foreground in [palette.text, palette.secondary_text] {
                    assert!(contrast(foreground, background) >= 4.5);
                }
            }
            assert!(contrast(palette.selection_marker, palette.selection) >= 3.0);
            assert!(contrast(palette.selection_marker, palette.panel) >= 3.0);
            assert!(contrast(palette.selection_marker, palette.surface) >= 3.0);
            assert!(contrast(palette.accent_text, palette.accent) >= 4.5);
        }
    }

    #[test]
    fn typography_roles_form_a_clear_hierarchy() {
        assert!(TextRole::Brand.height() > TextRole::Heading.height());
        assert!(TextRole::Heading.height() > TextRole::Body.height());
        assert!(TextRole::Emphasis.height() >= TextRole::Body.height());
        assert!(TextRole::Body.height() > TextRole::Caption.height());
        assert!(TextRole::Brand.weight() > TextRole::Heading.weight());
        assert!(TextRole::Heading.weight() > TextRole::Body.weight());
        assert!(TextRole::Emphasis.weight() > TextRole::Body.weight());
    }

    #[test]
    fn scales_metrics_and_falls_back_for_unknown_dpi() {
        for (dpi, expected) in [(0, 32), (96, 32), (120, 40), (144, 48), (192, 64)] {
            assert_eq!(metrics::pixels(metrics::CONTROL_HEIGHT, dpi), expected);
        }
        assert!(
            metrics::CONTROL_WIDTHS
                .iter()
                .all(|width| width % metrics::GRID == 0)
        );
        for values in [
            metrics::HOME_PADDING,
            metrics::HOME_MAX_WIDTH,
            metrics::HOME_GAP,
            metrics::HOME_TITLE_HEIGHT,
            metrics::HOME_LINE_HEIGHT,
            metrics::HOME_DROP_HEIGHT,
            metrics::HOME_BUTTON_HEIGHT,
            metrics::HOME_BUTTON_WIDTH,
            metrics::HOME_HEADING_HEIGHT,
            metrics::HOME_NOTICE_HEIGHT,
            metrics::HOME_ACTION_HEIGHT,
            metrics::HOME_LIST_ITEM_HEIGHT,
        ] {
            assert!(values % metrics::GRID == 0);
        }
    }
}
