//! Interface localization: English in sources, Russian and Ukrainian in `.po` catalogs.

use std::collections::HashMap;
use std::sync::RwLock;

#[allow(dead_code)]
pub const LANGUAGES: [(&str, &str); 3] = [
    ("en", "English"),
    ("ru", "Русский"),
    ("uk", "Українська"),
];

const RU: &str = include_str!("../translations/ru/LC_MESSAGES/oxitrack.po");
const UK: &str = include_str!("../translations/uk/LC_MESSAGES/oxitrack.po");

#[derive(Default)]
pub struct Catalog {
    entries: HashMap<String, Vec<String>>,
}

struct State {
    code: &'static str,
    catalog: Catalog,
}

static STATE: RwLock<Option<State>> = RwLock::new(None);

fn unquote(line: &str) -> String {
    let inner = line.trim();
    let inner = inner.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or("");
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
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

pub fn parse(text: &str) -> Catalog {
    #[derive(PartialEq, Clone, Copy)]
    enum Field {
        None,
        Id,
        Plural,
        Str(usize),
    }
    let mut catalog = Catalog::default();
    let mut id = String::new();
    let mut forms: Vec<String> = Vec::new();
    let mut field = Field::None;
    let mut flush = |id: &mut String, forms: &mut Vec<String>| {
        if !id.is_empty() && forms.iter().any(|f| !f.is_empty()) {
            catalog.entries.insert(std::mem::take(id), std::mem::take(forms));
        }
        id.clear();
        forms.clear();
    };
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("msgid_plural ") {
            field = Field::Plural;
            let _ = unquote(rest);
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            flush(&mut id, &mut forms);
            id = unquote(rest);
            field = Field::Id;
        } else if let Some(rest) = line.strip_prefix("msgstr[") {
            let (index, value) = rest.split_once(']').unwrap_or(("0", rest));
            let index: usize = index.parse().unwrap_or(0);
            if forms.len() <= index {
                forms.resize(index + 1, String::new());
            }
            forms[index] = unquote(value);
            field = Field::Str(index);
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            forms = vec![unquote(rest)];
            field = Field::Str(0);
        } else if line.starts_with("msgctxt") {
            field = Field::None;
        } else if line.starts_with('"') {
            let more = unquote(line);
            match field {
                Field::Id => id.push_str(&more),
                Field::Str(i) => {
                    if let Some(form) = forms.get_mut(i) {
                        form.push_str(&more);
                    }
                }
                Field::Plural | Field::None => {}
            }
        }
    }
    flush(&mut id, &mut forms);
    catalog
}

impl Catalog {
    pub fn get(&self, id: &str) -> Option<&Vec<String>> {
        self.entries.get(id)
    }
}

pub fn resolve(setting: &str) -> &'static str {
    let wanted = if setting.is_empty() {
        sys_locale::get_locale().unwrap_or_default().to_lowercase()
    } else {
        setting.to_lowercase()
    };
    if wanted.starts_with("ru") {
        "ru"
    } else if wanted.starts_with("uk") || wanted.starts_with("ua") {
        "uk"
    } else {
        "en"
    }
}

pub fn set_language(setting: &str) {
    let code = resolve(setting);
    let catalog = match code {
        "ru" => parse(RU),
        "uk" => parse(UK),
        _ => Catalog::default(),
    };
    if let Ok(mut state) = STATE.write() {
        *state = Some(State { code, catalog });
    }
    let _ = slint::select_bundled_translation(if code == "en" { "" } else { code });
}

pub fn current() -> &'static str {
    STATE.read().ok().and_then(|s| s.as_ref().map(|s| s.code)).unwrap_or("en")
}

pub fn tr(text: &str) -> String {
    let state = STATE.read();
    let found = state
        .as_ref()
        .ok()
        .and_then(|s| s.as_ref())
        .and_then(|s| s.catalog.get(text))
        .and_then(|forms| forms.first())
        .filter(|t| !t.is_empty())
        .cloned();
    found.unwrap_or_else(|| text.to_owned())
}

#[macro_export]
macro_rules! tr_fmt {
    ($id:literal $(, $arg:expr)* $(,)?) => {{
        let mut s = $crate::i18n::tr($id);
        $(
            if let Some(pos) = s.find("{}") {
                s.replace_range(pos..pos + 2, &format!("{}", $arg));
            }
        )*
        s
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(text: &str) -> String {
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => break,
                },
                c => out.push(c),
            }
        }
        out
    }

    fn marked() -> Vec<(String, String)> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![root.join("ui").join("app.slint")];
        for entry in std::fs::read_dir(root.join("src")).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("i18n.rs") {
                files.push(path);
            }
        }
        let mut out = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            for marker in ["@tr(\"", "tr(\"", "tr_fmt!(\""] {
                for (at, _) in text.match_indices(marker) {
                    if marker == "tr(\""
                        && at > 0
                        && let Some(prev) = text[..at].chars().next_back()
                        && (prev.is_ascii_alphanumeric() || prev == '_' || prev == '@')
                    {
                        continue;
                    }
                    let rest = &text[at + marker.len()..];
                    let id = literal(rest);
                    out.push((id, name.clone()));
                }
            }
        }
        out
    }

    #[test]
    fn every_text_is_translated() {
        let mut missing = Vec::new();
        for (code, po) in [("ru", RU), ("uk", UK)] {
            let catalog = parse(po);
            for (id, file) in marked() {
                let ok = catalog
                    .get(&id)
                    .and_then(|forms| forms.first())
                    .is_some_and(|f| !f.is_empty());
                if !ok {
                    missing.push(format!("{code}: {id:?} ({file})"));
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "{} untranslated:\n{}", missing.len(), missing.join("\n"));
    }
}
