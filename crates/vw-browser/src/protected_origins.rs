//! Origin comparison for a page script's frame-load reach check. The check withholds a result that could contain a
//! protected value, but an earlier protected page does not disable tools on later clean pages of the same site.

/// A page script ran and reached a protected field: its result is not returned.
pub const RESULT_WITHHELD: &str = "Result withheld: this page script reached a card number, PIN or password field, so its result is not returned. Protected field values were withheld from this result. Read the current page before another action.";

/// The key of a page's site: its origin; a page without one (`file:`, `data:`, a sandboxed document) by its own
/// address without query and fragment.
pub(crate) fn site_of(url: &str) -> Option<String> {
    let mut url = url::Url::parse(url).ok()?;
    let origin = url.origin();
    if origin.is_tuple() {
        return Some(origin.ascii_serialization());
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::site_of;

    #[test]
    fn sites_are_origins() {
        assert_eq!(
            site_of("https://shop.test:8443/pay?x=1#f").as_deref(),
            Some("https://shop.test:8443")
        );
        assert_eq!(
            site_of("file:///tmp/a.html?q#f").as_deref(),
            Some("file:///tmp/a.html")
        );
    }
}
