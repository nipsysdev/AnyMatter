//! Minimal HTML escaping for authored text flowing into template
//! markup. Text nodes escape the three markup-significant characters;
//! attribute values additionally escape the double quote.

pub(crate) fn html_escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn escape_attr(text: &str) -> String {
    html_escape_text(text).replace('"', "&quot;")
}
