pub mod caldav;
pub mod caldav_accounts;
pub mod feed;
pub mod freebusy;
pub mod google;
pub mod graph;
pub mod graph_accounts;
pub mod http;
pub mod ical_edit;
pub mod ics;
pub mod invite;
pub mod reminders;
pub mod scheduling;
pub mod sharing;
pub mod store;
pub mod subscriptions;
pub mod tz;

/// Longest link kept from an event (meeting URL, conference entry, attachment).
const MAX_LINK_LEN: usize = 2048;

/// A link from an event (an `.ics` file, an invitation, Google) as it may be
/// shown as an `href`: http and https only, or also `tel:` for dial-in numbers.
/// Anything else (`javascript:`, `data:`, `file:` ...) is dropped.
pub fn safe_link(url: &str, allow_tel: bool) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.len() > MAX_LINK_LEN || url.chars().any(char::is_control) {
        return None;
    }
    let scheme = url.split_once(':')?.0.to_ascii_lowercase();
    let ok = match scheme.as_str() {
        "http" | "https" => url::Url::parse(url).is_ok_and(|u| u.host_str().is_some_and(|h| !h.is_empty())),
        "tel" => allow_tel && url.len() > 4,
        _ => false,
    };
    ok.then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::safe_link;

    #[test]
    fn only_web_and_phone_links_survive() {
        assert_eq!(safe_link(" https://meet.example.com/abc ", false).as_deref(), Some("https://meet.example.com/abc"));
        assert_eq!(safe_link("HTTP://example.com", false).as_deref(), Some("HTTP://example.com"));
        assert_eq!(safe_link("tel:+15550100,,123#", true).as_deref(), Some("tel:+15550100,,123#"));
        for bad in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            " javascript:alert(1)",
            "java\tscript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox",
            "file:///etc/passwd",
            "//evil.example.com/x",
            "https://",
            "tel:+15550100",
            "",
        ] {
            assert_eq!(safe_link(bad, false), None, "{bad:?}");
        }
        assert_eq!(safe_link("javascript:alert(1)", true), None);
        assert_eq!(safe_link(&format!("https://example.com/{}", "a".repeat(3000)), false), None);
    }
}
