//! Central public URL configuration for Help actions.
//!
//! Set a destination only after it exists and is authorized for public use.
//! `None` keeps the related action informational and makes no network request.

pub const SOURCE: Option<&str> = Some("https://github.com/zerfert/RSPDF");
pub const ISSUES: Option<&str> = Some("https://github.com/zerfert/RSPDF/issues");
pub const DOWNLOADS: Option<&str> = Some("https://github.com/zerfert/RSPDF/releases");
pub const UPDATES: Option<&str> = None;
pub const SUPPORT: &str = "https://github.com/sponsors/zerfert";

#[cfg(test)]
mod tests {
    #[test]
    fn confirmed_public_destinations_are_active_and_updates_stays_off() {
        assert_eq!(super::SUPPORT, "https://github.com/sponsors/zerfert");
        assert_eq!(super::SOURCE, Some("https://github.com/zerfert/RSPDF"));
        assert_eq!(
            super::ISSUES,
            Some("https://github.com/zerfert/RSPDF/issues")
        );
        assert_eq!(
            super::DOWNLOADS,
            Some("https://github.com/zerfert/RSPDF/releases")
        );
        assert!(super::UPDATES.is_none());
    }
}
