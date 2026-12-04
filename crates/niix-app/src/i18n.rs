//! Translations, shared by both apps.
//!
//! Text is written in English in the code, wrapped in [`tr`], [`trf`] or [`trn`]; the English
//! is the key. Each other language has a catalog, `locales/<code>.json`, built into the app,
//! mapping the English to its translation. Anything a catalog lacks shows in English, so a
//! missing translation can never break a screen. A test reads both apps' source code and checks
//! that every catalog has every text, with the same `{placeholders}`.
//!
//! Placeholders are written `{name}` and filled with [`trf`]. Counts use [`trn`], which picks the
//! right plural form for the language (Arabic has six, Russian three, Chinese one) and fills
//! `{count}`.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

/// The languages NiiX speaks: code, and the language's name in itself.
pub const LANGUAGES: [(&str, &str); 12] = [
    ("en", "English"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("ru", "Русский"),
    ("fa", "فارسی"),
    ("zh", "中文"),
    ("ar", "العربية"),
    ("ja", "日本語"),
    ("th", "ไทย"),
    ("ko", "한국어"),
];

/// The catalogs, built into the app. English has none: it is the key.
const CATALOGS: [(&str, &str); 11] = [
    ("de", include_str!("../locales/de.json")),
    ("fr", include_str!("../locales/fr.json")),
    ("es", include_str!("../locales/es.json")),
    ("it", include_str!("../locales/it.json")),
    ("ru", include_str!("../locales/ru.json")),
    ("fa", include_str!("../locales/fa.json")),
    ("zh", include_str!("../locales/zh.json")),
    ("ar", include_str!("../locales/ar.json")),
    ("ja", include_str!("../locales/ja.json")),
    ("th", include_str!("../locales/th.json")),
    ("ko", include_str!("../locales/ko.json")),
];

#[derive(Debug, Clone)]
enum Entry {
    Text(String),
    /// Plural forms by CLDR category: zero, one, two, few, many, other.
    Plural(HashMap<String, String>),
}

/// One language's translations.
#[derive(Debug, Clone)]
pub struct Catalog {
    language: &'static str,
    entries: HashMap<String, Entry>,
}

impl Catalog {
    /// The catalog for `code`, one of [`LANGUAGES`]; English for anything else.
    pub fn load(code: &str) -> Self {
        let Some((language, _)) = LANGUAGES.iter().find(|(c, _)| *c == code) else {
            return Self::english();
        };
        let Some((_, json)) = CATALOGS.iter().find(|(c, _)| c == language) else {
            return Self::english();
        };
        match parse(json) {
            Ok(entries) => Self { language, entries },
            Err(_) => Self::english(),
        }
    }

    /// No translations: the English in the code.
    pub fn english() -> Self {
        Self { language: "en", entries: HashMap::new() }
    }

    /// The language's code.
    pub fn language(&self) -> &'static str {
        self.language
    }

    /// True for languages written right to left.
    pub fn is_rtl(&self) -> bool {
        matches!(self.language, "ar" | "fa")
    }

    /// `english` in this language.
    pub fn text(&self, english: &str) -> String {
        match self.entries.get(english) {
            Some(Entry::Text(text)) => text.clone(),
            _ => english.to_owned(),
        }
    }

    /// `english` in this language, with each `{name}` filled from `args`.
    pub fn format(&self, english: &str, args: &[(&str, &str)]) -> String {
        fill(&self.text(english), args)
    }

    /// The form of `one`/`other` for `count` in this language, with `{count}` and `args` filled.
    /// `other` is the key in the catalogs.
    pub fn plural(&self, one: &str, other: &str, count: u64, args: &[(&str, &str)]) -> String {
        let number = count.to_string();
        let mut all: Vec<(&str, &str)> = vec![("count", number.as_str())];
        all.extend_from_slice(args);
        let form = match self.entries.get(other) {
            Some(Entry::Plural(forms)) => forms
                .get(plural_category(self.language, count))
                .or_else(|| forms.get("other"))
                .cloned()
                .unwrap_or_else(|| other.to_owned()),
            _ if count == 1 => one.to_owned(),
            _ => other.to_owned(),
        };
        fill(&form, &all)
    }

    /// The English keys this catalog has, for the tests.
    #[cfg(test)]
    fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }
}

fn parse(json: &str) -> Result<HashMap<String, Entry>, serde_json::Error> {
    let raw: HashMap<String, serde_json::Value> = serde_json::from_str(json)?;
    Ok(raw
        .into_iter()
        .filter_map(|(key, value)| match value {
            serde_json::Value::String(text) => Some((key, Entry::Text(text))),
            serde_json::Value::Object(forms) => {
                let forms = forms
                    .into_iter()
                    .filter_map(|(category, text)| text.as_str().map(|t| (category, t.to_owned())))
                    .collect();
                Some((key, Entry::Plural(forms)))
            }
            _ => None,
        })
        .collect())
}

/// Replaces each `{name}` in `text` with its value. Unknown names are left as they are.
fn fill(text: &str, args: &[(&str, &str)]) -> String {
    let mut out = text.to_owned();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// The CLDR plural category of a whole number `n` in `language`.
pub fn plural_category(language: &str, n: u64) -> &'static str {
    match language {
        "zh" | "ja" | "ko" | "th" => "other",
        "fr" | "fa" => {
            if n <= 1 {
                "one"
            } else {
                "other"
            }
        }
        "ru" => {
            let (ten, hundred) = (n % 10, n % 100);
            if ten == 1 && hundred != 11 {
                "one"
            } else if (2..=4).contains(&ten) && !(12..=14).contains(&hundred) {
                "few"
            } else {
                "many"
            }
        }
        "ar" => {
            let hundred = n % 100;
            match n {
                0 => "zero",
                1 => "one",
                2 => "two",
                _ if (3..=10).contains(&hundred) => "few",
                _ if (11..=99).contains(&hundred) => "many",
                _ => "other",
            }
        }
        _ => {
            if n == 1 {
                "one"
            } else {
                "other"
            }
        }
    }
}

/// The categories each language uses, which its catalog must give.
pub fn plural_categories(language: &str) -> &'static [&'static str] {
    match language {
        "zh" | "ja" | "ko" | "th" => &["other"],
        "ru" => &["one", "few", "many", "other"],
        "ar" => &["zero", "one", "two", "few", "many", "other"],
        _ => &["one", "other"],
    }
}

/// Which language to use: `chosen` if it is one of [`LANGUAGES`], or else the first of the
/// system's languages (`de_DE.UTF-8`, `pt-BR`, `zh-Hans-CN`…) that NiiX speaks, or else English.
pub fn choose(chosen: Option<&str>, system: &[String]) -> &'static str {
    let known = |code: &str| LANGUAGES.iter().map(|(c, _)| *c).find(|c| *c == code);
    if let Some(code) = chosen.and_then(known) {
        return code;
    }
    system
        .iter()
        .filter_map(|name| {
            let primary = name.split(['_', '-', '.', '@']).next()?.to_ascii_lowercase();
            known(&primary)
        })
        .next()
        .unwrap_or("en")
}

static CURRENT: RwLock<Option<Arc<Catalog>>> = RwLock::new(None);

/// Makes `catalog` the one [`tr`], [`trf`] and [`trn`] use.
pub fn set_current(catalog: Catalog) {
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(catalog));
}

/// The catalog in use; English until [`set_current`] is called.
pub fn current() -> Arc<Catalog> {
    CURRENT.read().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_else(|| Arc::new(Catalog::english()))
}

/// `english` in the current language.
pub fn tr(english: &str) -> String {
    current().text(english)
}

/// `english` in the current language, with each `{name}` filled from `args`.
pub fn trf(english: &str, args: &[(&str, &str)]) -> String {
    current().format(english, args)
}

/// The right form of `one`/`other` for `count` in the current language, `{count}` and `args`
/// filled.
pub fn trn(one: &str, other: &str, count: u64, args: &[(&str, &str)]) -> String {
    current().plural(one, other, count, args)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::arithmetic_side_effects, clippy::panic)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    /// A text to translate, found in the source.
    #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
    enum Found {
        Text(String),
        Plural { one: String, other: String },
    }

    fn sources() -> Vec<PathBuf> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        let mut dirs = vec![
            root.join("crates/niix-linux/src"),
            root.join("crates/niix-app/src"),
            root.join("crates/niix-ffi/src"),
            root.join("android/app/src/main/java"),
        ];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs" || e == "kt") && !path.ends_with("i18n.rs") {
                    files.push(path);
                }
            }
        }
        assert!(files.len() > 20, "the sources weren't found");
        files
    }

    /// Reads a string literal starting at the opening quote; returns it and where it ends.
    fn literal(text: &[char], start: usize, kotlin: bool) -> Option<(String, usize)> {
        if text.get(start) != Some(&'"') {
            return None;
        }
        let mut out = String::new();
        let mut i = start + 1;
        while let Some(&c) = text.get(i) {
            match c {
                '"' => return Some((out, i + 1)),
                '\\' => {
                    let next = *text.get(i + 1)?;
                    match next {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        '"' | '\\' | '\'' | '$' => out.push(next),
                        '\n' if !kotlin => {
                            // Rust's line continuation: the newline and the next line's indent go.
                            i += 2;
                            while text.get(i).is_some_and(|c| *c == ' ' || *c == '\t') {
                                i += 1;
                            }
                            continue;
                        }
                        other => panic!("unexpected escape \\{other} in a translated text"),
                    }
                    i += 2;
                }
                '$' if kotlin && text.get(i + 1).is_some_and(|c| *c == '{' || c.is_alphabetic()) => {
                    panic!("a Kotlin template inside a translated text: {out}$…; use trf and {{name}}")
                }
                _ => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        None
    }

    fn skip_space(text: &[char], mut i: usize) -> usize {
        while text.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        i
    }

    fn found_in(path: &Path) -> Vec<Found> {
        let kotlin = path.extension().is_some_and(|e| e == "kt");
        let text: Vec<char> = std::fs::read_to_string(path).unwrap().chars().collect();
        let mut found = Vec::new();
        let mut i = 0;
        while i < text.len() {
            let before = if i == 0 { ' ' } else { text[i - 1] };
            let word_start = !(before.is_alphanumeric() || before == '_' || before == '.');
            let rest: String = text[i..text.len().min(i + 4)].iter().collect();
            let call = ["trn(", "trf(", "tr("].into_iter().find(|f| rest.starts_with(f));
            match call {
                Some(name) if word_start => {
                    let open = skip_space(&text, i + name.len());
                    let Some((first, end)) = literal(&text, open, kotlin) else {
                        // A call with a variable, like `tr(problem)`, is checked elsewhere.
                        i += name.len();
                        continue;
                    };
                    if name == "trn(" {
                        let comma = skip_space(&text, end);
                        assert_eq!(text.get(comma), Some(&','), "{}: trn needs two texts", path.display());
                        let (second, end2) = literal(&text, skip_space(&text, comma + 1), kotlin)
                            .unwrap_or_else(|| panic!("{}: trn's second text must be a literal", path.display()));
                        found.push(Found::Plural { one: first, other: second });
                        i = end2;
                    } else {
                        found.push(Found::Text(first));
                        i = end;
                    }
                }
                _ => i += 1,
            }
        }
        found
    }

    fn all_found() -> BTreeSet<Found> {
        sources().iter().flat_map(|p| found_in(p)).collect()
    }

    fn placeholders(text: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else { break };
            let name = &after[..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                names.insert(name.to_owned());
            }
            rest = &after[close + 1..];
        }
        names
    }

    /// Writes every text to translate to `$NIIX_I18N_DUMP` as JSON, for translators. Run with
    /// `NIIX_I18N_DUMP=texts.json cargo test -p niix-app dump_texts -- --ignored`.
    #[test]
    #[ignore = "a tool, not a check"]
    fn dump_texts() {
        let path = std::env::var("NIIX_I18N_DUMP").unwrap();
        let list: Vec<serde_json::Value> = all_found()
            .into_iter()
            .map(|f| match f {
                Found::Text(t) => serde_json::Value::String(t),
                Found::Plural { one, other } => serde_json::json!({ "one": one, "other": other }),
            })
            .collect();
        std::fs::write(path, serde_json::to_string_pretty(&list).unwrap()).unwrap();
    }

    #[test]
    fn every_catalog_parses() {
        for (code, json) in CATALOGS {
            parse(json).unwrap_or_else(|e| panic!("{code}.json: {e}"));
            assert_eq!(Catalog::load(code).language(), code);
        }
    }

    #[test]
    fn every_text_is_translated_with_the_same_placeholders() {
        let found = all_found();
        assert!(found.len() > 80, "only {} texts found: is the scanner working?", found.len());
        let mut problems = Vec::new();
        for (code, _) in CATALOGS {
            let catalog = Catalog::load(code);
            let wanted: BTreeSet<&str> = found
                .iter()
                .map(|f| match f {
                    Found::Text(t) => t.as_str(),
                    Found::Plural { other, .. } => other.as_str(),
                })
                .collect();
            for key in catalog.keys() {
                if !wanted.contains(key.as_str()) {
                    problems.push(format!("{code}: unused: {key:?}"));
                }
            }
            for f in &found {
                match f {
                    Found::Text(english) => match catalog.entries.get(english) {
                        Some(Entry::Text(t)) => {
                            if placeholders(t) != placeholders(english) {
                                problems.push(format!("{code}: placeholders differ: {english:?} → {t:?}"));
                            }
                            if t.trim().is_empty() {
                                problems.push(format!("{code}: empty: {english:?}"));
                            }
                        }
                        Some(Entry::Plural(_)) => problems.push(format!("{code}: should be text: {english:?}")),
                        None => problems.push(format!("{code}: missing: {english:?}")),
                    },
                    Found::Plural { one, other } => match catalog.entries.get(other) {
                        Some(Entry::Plural(forms)) => {
                            let mut wanted_names = placeholders(other);
                            wanted_names.extend(placeholders(one));
                            wanted_names.remove("count");
                            for category in plural_categories(code) {
                                match forms.get(*category) {
                                    Some(t) => {
                                        let mut names = placeholders(t);
                                        // A form for one number may spell it out.
                                        names.remove("count");
                                        if names != wanted_names {
                                            problems
                                                .push(format!("{code}: placeholders differ: {other:?} [{category}]"));
                                        }
                                    }
                                    None => problems.push(format!("{code}: missing form {category}: {other:?}")),
                                }
                            }
                        }
                        _ => problems.push(format!("{code}: missing plural: {other:?}")),
                    },
                }
            }
        }
        assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    }

    #[test]
    fn plural_rules() {
        assert_eq!(plural_category("en", 1), "one");
        assert_eq!(plural_category("en", 0), "other");
        assert_eq!(plural_category("fr", 0), "one");
        assert_eq!(plural_category("ru", 21), "one");
        assert_eq!(plural_category("ru", 11), "many");
        assert_eq!(plural_category("ru", 23), "few");
        assert_eq!(plural_category("ru", 112), "many");
        assert_eq!(plural_category("ar", 2), "two");
        assert_eq!(plural_category("ar", 103), "few");
        assert_eq!(plural_category("ar", 111), "many");
        assert_eq!(plural_category("ar", 100), "other");
        assert_eq!(plural_category("ja", 1), "other");
        for (code, _) in LANGUAGES {
            for n in 0..300 {
                assert!(plural_categories(code).contains(&plural_category(code, n)), "{code} {n}");
            }
        }
    }

    #[test]
    fn choosing_a_language() {
        let system = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(choose(None, &system(&["de_DE.UTF-8", "de_DE", "de", "C"])), "de");
        assert_eq!(choose(None, &system(&["pt-BR", "zh-Hans-CN"])), "zh");
        assert_eq!(choose(None, &system(&["C"])), "en");
        assert_eq!(choose(Some("fa"), &system(&["de"])), "fa");
        assert_eq!(choose(Some("xx"), &system(&["ko_KR"])), "ko");
    }

    #[test]
    fn english_and_fallbacks() {
        let en = Catalog::english();
        assert_eq!(en.format("Delete {name}?", &[("name", "Ada")]), "Delete Ada?");
        assert_eq!(en.plural("{count} message", "{count} messages", 1, &[]), "1 message");
        assert_eq!(en.plural("{count} message", "{count} messages", 2, &[]), "2 messages");
        assert_eq!(Catalog::load("de").text("no such text"), "no such text");
        assert!(Catalog::load("ar").is_rtl());
        assert!(!Catalog::load("ja").is_rtl());
    }
}
