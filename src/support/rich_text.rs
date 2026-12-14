use std::collections::HashSet;
use std::sync::OnceLock;

use laravel::view::minijinja::Value;

pub fn sanitize_rich_text(value: &str) -> String {
    static SANITIZER: OnceLock<ammonia::Builder<'static>> = OnceLock::new();
    let sanitizer = SANITIZER.get_or_init(|| {
        let mut builder = ammonia::Builder::default();
        builder
            .tags(HashSet::from(["a", "b", "br", "code", "em", "i", "s", "strong", "u"]))
            .clean_content_tags(HashSet::from(["script", "style"]));
        builder
    });

    sanitizer.clean(value).to_string()
}

pub fn rich_text(value: String) -> Value {
    Value::from_safe_string(sanitize_rich_text(&value))
}

/// Sanitize captured job-description HTML for display in the admin drawer.
/// Wider tag set than CV rich text (paragraphs, lists, headings) because job
/// postings use them for readability; scripts and event handlers never survive.
pub fn sanitize_description_html(value: &str) -> String {
    static SANITIZER: OnceLock<ammonia::Builder<'static>> = OnceLock::new();
    let sanitizer = SANITIZER.get_or_init(|| {
        let mut builder = ammonia::Builder::default();
        builder
            .tags(HashSet::from([
                "a",
                "b",
                "blockquote",
                "br",
                "code",
                "div",
                "em",
                "h3",
                "h4",
                "i",
                "li",
                "ol",
                "p",
                "pre",
                "s",
                "span",
                "strong",
                "u",
                "ul",
            ]))
            .clean_content_tags(HashSet::from(["script", "style"]));
        builder
    });

    sanitizer.clean(value).to_string()
}
