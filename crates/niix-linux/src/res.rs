//! The old app's own text, looked up by the same names it used, with its translations: the
//! desktop's few strings first, then the phone app's, as the old desktop app did. Formats are
//! Android's (`%1$s`, `%d`, `%%`); plurals follow the language's rules.

use std::collections::HashMap;
use std::sync::OnceLock;

/// The text tables, one per language: this app's own, then the phone app's.
const SOURCES: [(&str, &str, &str); 12] = [
    (
        "en",
        include_str!("../strings/values/strings.xml"),
        include_str!("../../../android/app/src/main/res/values/strings.xml"),
    ),
    (
        "ar",
        include_str!("../strings/values-ar/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-ar/strings.xml"),
    ),
    (
        "de",
        include_str!("../strings/values-de/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-de/strings.xml"),
    ),
    (
        "es",
        include_str!("../strings/values-es/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-es/strings.xml"),
    ),
    (
        "fa",
        include_str!("../strings/values-fa/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-fa/strings.xml"),
    ),
    (
        "fr",
        include_str!("../strings/values-fr/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-fr/strings.xml"),
    ),
    (
        "it",
        include_str!("../strings/values-it/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-it/strings.xml"),
    ),
    (
        "ja",
        include_str!("../strings/values-ja/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-ja/strings.xml"),
    ),
    (
        "ko",
        include_str!("../strings/values-ko/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-ko/strings.xml"),
    ),
    (
        "ru",
        include_str!("../strings/values-ru/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-ru/strings.xml"),
    ),
    (
        "th",
        include_str!("../strings/values-th/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-th/strings.xml"),
    ),
    (
        "zh",
        include_str!("../strings/values-zh/strings.xml"),
        include_str!("../../../android/app/src/main/res/values-zh/strings.xml"),
    ),
];

/// One language's text.
#[derive(Default)]
struct Table {
    strings: HashMap<String, String>,
    plurals: HashMap<String, HashMap<String, String>>,
    arrays: HashMap<String, Vec<String>>,
}

/// The tables for the language in use, then English.
fn chain() -> &'static [Table] {
    static CHAIN: OnceLock<Vec<Table>> = OnceLock::new();
    CHAIN.get_or_init(|| {
        let language = niix_app::i18n::current().language();
        let mut tables = Vec::new();
        for code in [language, "en"] {
            if let Some((_, own, phone)) = SOURCES.iter().find(|(c, _, _)| *c == code) {
                tables.push(parse(own));
                tables.push(parse(phone));
            }
            if code == "en" || language == "en" {
                break;
            }
        }
        tables
    })
}

/// The text called `name`, or the name itself if there is none.
pub fn s(name: &str) -> String {
    chain().iter().find_map(|t| t.strings.get(name)).cloned().unwrap_or_else(|| name.to_owned())
}

/// The text called `name` with `args` put in its `%1$s`-style places.
pub fn sf(name: &str, args: &[&dyn std::fmt::Display]) -> String {
    format(&s(name), args)
}

/// The plural called `name` for `count`, with `count` put in its places when no `args` are given.
pub fn plural(name: &str, count: u64, args: &[&dyn std::fmt::Display]) -> String {
    let category = niix_app::i18n::plural_category(niix_app::i18n::current().language(), count);
    let raw = chain()
        .iter()
        .find_map(|t| t.plurals.get(name).and_then(|forms| forms.get(category).or_else(|| forms.get("other"))))
        .cloned();
    let Some(raw) = raw else { return name.to_owned() };
    if args.is_empty() { format(&raw, &[&count]) } else { format(&raw, args) }
}

/// Puts `args` in an Android format: `%1$s`, `%2$d`, `%s`, `%d` and `%%`.
fn format(raw: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut next = 0usize;
    let mut chars = raw.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut digits = String::new();
        while let Some(&(_, d)) = chars.peek() {
            if d.is_ascii_digit() {
                digits.push(d);
                chars.next();
            } else {
                break;
            }
        }
        match chars.peek().map(|&(_, d)| d) {
            Some('%') if digits.is_empty() => {
                chars.next();
                out.push('%');
            }
            Some('$') if !digits.is_empty() => {
                chars.next();
                let kind = chars.next().map(|(_, k)| k);
                let index = digits.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
                match (kind, index.and_then(|i| args.get(i))) {
                    (Some('s' | 'd'), Some(arg)) => out.push_str(&arg.to_string()),
                    (kind, _) => {
                        out.push('%');
                        out.push_str(&digits);
                        out.push('$');
                        if let Some(k) = kind {
                            out.push(k);
                        }
                    }
                }
            }
            Some(k @ ('s' | 'd')) if digits.is_empty() => {
                chars.next();
                match args.get(next) {
                    Some(arg) => out.push_str(&arg.to_string()),
                    None => {
                        out.push('%');
                        out.push(k);
                    }
                }
                next = next.saturating_add(1);
            }
            _ => {
                out.push('%');
                out.push_str(&digits);
            }
        }
    }
    out
}

/// Reads an Android string resource file.
fn parse(xml: &str) -> Table {
    let mut table = Table::default();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        rest = rest.get(start..).unwrap_or_default();
        if let Some(body) = rest.strip_prefix("<!--") {
            rest = body.find("-->").and_then(|end| body.get(end.saturating_add(3)..)).unwrap_or_default();
            continue;
        }
        let Some(tag_end) = rest.find('>') else { break };
        let tag = rest.get(1..tag_end).unwrap_or_default();
        let after = rest.get(tag_end.saturating_add(1)..).unwrap_or_default();
        let element = tag.split_whitespace().next().unwrap_or_default();
        match (element, attribute(tag, "name")) {
            ("string", Some(name)) if !tag.ends_with('/') => {
                let (value, remaining) = content(after, "string");
                table.strings.insert(name, unescape(value));
                rest = remaining;
            }
            ("plurals", Some(name)) => {
                let (inner, remaining) = content(after, "plurals");
                let mut forms = HashMap::new();
                for (attrs, value) in items(inner) {
                    if let Some(quantity) = attribute(attrs, "quantity") {
                        forms.insert(quantity, unescape(value));
                    }
                }
                table.plurals.insert(name, forms);
                rest = remaining;
            }
            ("string-array", Some(name)) => {
                let (inner, remaining) = content(after, "string-array");
                table.arrays.insert(name, items(inner).into_iter().map(|(_, v)| unescape(v)).collect());
                rest = remaining;
            }
            _ => rest = after,
        }
    }
    table
}

/// The text up to the closing tag of `element`, and what follows it.
fn content<'a>(after: &'a str, element: &str) -> (&'a str, &'a str) {
    let close = format!("</{element}>");
    match after.find(&close) {
        Some(end) => {
            (after.get(..end).unwrap_or_default(), after.get(end.saturating_add(close.len())..).unwrap_or_default())
        }
        None => (after, ""),
    }
}

/// The `<item>`s inside a plural or a list, with their attributes.
fn items(inner: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    let mut rest = inner;
    while let Some(start) = rest.find("<item") {
        let tail = rest.get(start..).unwrap_or_default();
        let Some(tag_end) = tail.find('>') else { break };
        let attrs = tail.get(5..tag_end).unwrap_or_default();
        let after = tail.get(tag_end.saturating_add(1)..).unwrap_or_default();
        let (value, remaining) = content(after, "item");
        found.push((attrs, value));
        rest = remaining;
    }
    found
}

/// The value of `name="..."` in a tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)?.checked_add(key.len())?;
    let value = tag.get(start..)?;
    let end = value.find('"')?;
    Some(value.get(..end)?.to_owned())
}

/// Android's escapes and XML's entities, and the quotes that keep spaces as they are.
fn unescape(raw: &str) -> String {
    let trimmed = raw.trim();
    let quoted = trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"');
    let text = if quoted { trimmed.get(1..trimmed.len().saturating_sub(1)).unwrap_or_default() } else { trimmed };
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_android() {
        assert_eq!(format("%1$s has %2$d", &[&"Ann", &3]), "Ann has 3");
        assert_eq!(format("%d%% done", &[&40]), "40% done");
        assert_eq!(format("%s and %s", &[&"a", &"b"]), "a and b");
    }

    #[test]
    fn reads_every_table() {
        for (code, own, phone) in SOURCES {
            let phone = parse(phone);
            assert!(phone.strings.len() > 300, "{code}");
            assert!(!parse(own).strings.is_empty(), "{code}");
            assert!(phone.strings.contains_key("lock_mismatch"), "{code}");
        }
        let en = parse(SOURCES.first().map(|(_, _, phone)| *phone).unwrap_or_default());
        assert_eq!(en.strings.get("app_name").map(String::as_str), Some("NiiX"));
        assert_eq!(en.strings.get("lock_mismatch").map(String::as_str), Some("Passcodes do not match"));
        assert_eq!(en.strings.get("desktop_link_explain").map(String::as_str), None);
        assert!(en.plurals.get("duration_hours").is_some_and(|f| f.contains_key("one")));
        assert!(en.arrays.get("decoy_names").is_some_and(|a| !a.is_empty()));
        let own = parse(SOURCES.first().map(|(_, own, _)| *own).unwrap_or_default());
        assert_eq!(own.strings.get("desktop_link_later").map(String::as_str), Some("Use this computer on its own"));
        assert_eq!(
            own.strings.get("desktop_link_explain").map(String::as_str).map(|s| s.contains("it's this computer's own")),
            Some(true)
        );
    }
}
