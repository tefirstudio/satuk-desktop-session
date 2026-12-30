use std::collections::HashMap;
use std::sync::OnceLock;

pub const EN_CATALOG: &str = include_str!("../locales/en.toml");
pub const TR_CATALOG: &str = include_str!("../locales/tr.toml");

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Locale {
    pub language: String,
    pub country: Option<String>,
    pub modifier: Option<String>,
}

impl Locale {
    pub fn parse(tag: &str) -> Locale {
        let mut text = tag.trim();
        let mut modifier = None;
        if let Some(position) = text.find('@') {
            modifier = Some(text[position + 1..].to_ascii_lowercase());
            text = &text[..position];
        }
        if let Some(position) = text.find('.') {
            text = &text[..position];
        }
        let mut parts = text.splitn(2, '_');
        let language = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let country = parts
            .next()
            .map(|value| value.trim().to_ascii_uppercase())
            .filter(|value| !value.is_empty());
        Locale {
            language,
            country,
            modifier,
        }
    }

    pub fn detect<F>(lookup: F) -> Locale
    where
        F: Fn(&str) -> Option<String>,
    {
        let base = lookup("LC_ALL")
            .or_else(|| lookup("LC_MESSAGES"))
            .or_else(|| lookup("LANG"))
            .unwrap_or_else(|| "C".to_string());
        let base = base.trim().to_string();
        let posix = {
            let lowered = base.to_ascii_lowercase();
            lowered == "c" || lowered == "posix"
        };
        let selected = if posix {
            base
        } else {
            match lookup("LANGUAGE") {
                Some(language) => language
                    .split(':')
                    .map(|entry| entry.trim().to_string())
                    .find(|entry| !entry.is_empty())
                    .unwrap_or(base),
                None => base,
            }
        };
        Locale::parse(&selected)
    }

    pub fn candidates(&self) -> Vec<(String, Option<String>, Option<String>)> {
        let mut candidates = Vec::new();
        if let (Some(country), Some(modifier)) = (&self.country, &self.modifier) {
            candidates.push((
                self.language.clone(),
                Some(country.clone()),
                Some(modifier.clone()),
            ));
        }
        if let Some(country) = &self.country {
            candidates.push((self.language.clone(), Some(country.clone()), None));
        }
        if let Some(modifier) = &self.modifier {
            candidates.push((self.language.clone(), None, Some(modifier.clone())));
        }
        candidates.push((self.language.clone(), None, None));
        candidates
    }
}

pub fn detect_from_environment() -> Locale {
    Locale::detect(|name| std::env::var_os(name).map(|value| value.to_string_lossy().to_string()))
}

pub struct Catalog {
    english: HashMap<String, String>,
    turkish: HashMap<String, String>,
}

impl Catalog {
    pub fn global() -> &'static Catalog {
        static CATALOG: OnceLock<Catalog> = OnceLock::new();
        CATALOG.get_or_init(|| Catalog::from_sources(EN_CATALOG, TR_CATALOG))
    }

    pub fn from_sources(english: &str, turkish: &str) -> Catalog {
        Catalog {
            english: flatten(english),
            turkish: flatten(turkish),
        }
    }

    pub fn message(&self, locale: &Locale, key: &str, replacements: &[(&str, &str)]) -> String {
        let table = if locale.language == "tr" {
            &self.turkish
        } else {
            &self.english
        };
        let template = table
            .get(key)
            .or_else(|| self.english.get(key))
            .map(String::as_str)
            .unwrap_or(key);
        let mut text = template.to_string();
        for (name, value) in replacements {
            let pattern = format!("{{{name}}}");
            text = text.replace(&pattern, value);
        }
        text
    }
}

fn flatten(source: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(document) = source.parse::<toml_edit::DocumentMut>() else {
        return out;
    };
    collect_table(document.as_table(), "", &mut out);
    out
}

fn collect_table(table: &toml_edit::Table, prefix: &str, out: &mut HashMap<String, String>) {
    for (key, item) in table.iter() {
        let full_key = if prefix.is_empty() {
            key.to_string()
        } else {
            format!("{prefix}.{key}")
        };
        match item {
            toml_edit::Item::Value(value) => {
                if let Some(text) = value.as_str() {
                    out.insert(full_key, text.to_string());
                }
            }
            toml_edit::Item::Table(nested) => collect_table(nested, &full_key, out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_splits_language_country_modifier() {
        let locale = Locale::parse("tr_TR.UTF-8");
        assert_eq!(locale.language, "tr");
        assert_eq!(locale.country.as_deref(), Some("TR"));
        assert_eq!(locale.modifier, None);
        let latin = Locale::parse("sr_RS@latin");
        assert_eq!(latin.language, "sr");
        assert_eq!(latin.country.as_deref(), Some("RS"));
        assert_eq!(latin.modifier.as_deref(), Some("latin"));
        let plain = Locale::parse("C");
        assert_eq!(plain.language, "c");
    }

    #[test]
    fn detection_prefers_lc_all_then_lc_messages_then_lang() {
        let table: HashMap<&str, String> = [
            ("LC_ALL", "de_DE.UTF-8"),
            ("LC_MESSAGES", "fr_FR.UTF-8"),
            ("LANG", "en_US.UTF-8"),
        ]
        .into_iter()
        .map(|(key, value)| (key, value.to_string()))
        .collect();
        let locale = Locale::detect(|name| table.get(name).cloned());
        assert_eq!(locale.language, "de");
        let without_all: HashMap<&str, String> =
            [("LC_MESSAGES", "fr_FR.UTF-8"), ("LANG", "en_US.UTF-8")]
                .into_iter()
                .map(|(key, value)| (key, value.to_string()))
                .collect();
        let locale = Locale::detect(|name| without_all.get(name).cloned());
        assert_eq!(locale.language, "fr");
    }

    #[test]
    fn language_variable_beats_lang_except_in_posix_locales() {
        let table: HashMap<&str, String> = [("LANG", "en_US.UTF-8"), ("LANGUAGE", "tr:en")]
            .into_iter()
            .map(|(key, value)| (key, value.to_string()))
            .collect();
        let locale = Locale::detect(|name| table.get(name).cloned());
        assert_eq!(locale.language, "tr");
        let posix: HashMap<&str, String> = [("LC_ALL", "C"), ("LANGUAGE", "tr:en")]
            .into_iter()
            .map(|(key, value)| (key, value.to_string()))
            .collect();
        let locale = Locale::detect(|name| posix.get(name).cloned());
        assert_eq!(locale.language, "c");
    }

    #[test]
    fn candidates_follow_the_spec_order() {
        let locale = Locale::parse("tr_TR.UTF-8");
        assert_eq!(
            locale.candidates(),
            vec![
                ("tr".to_string(), Some("TR".to_string()), None),
                ("tr".to_string(), None, None),
            ]
        );
        let modified = Locale::parse("sr_RS@latin");
        assert_eq!(
            modified.candidates(),
            vec![
                (
                    "sr".to_string(),
                    Some("RS".to_string()),
                    Some("latin".to_string())
                ),
                ("sr".to_string(), Some("RS".to_string()), None),
                ("sr".to_string(), None, Some("latin".to_string())),
                ("sr".to_string(), None, None),
            ]
        );
    }

    #[test]
    fn catalog_embeds_both_languages() {
        let catalog = Catalog::global();
        let english = Locale::parse("en_US.UTF-8");
        let turkish = Locale::parse("tr_TR.UTF-8");
        assert!(
            catalog
                .message(&english, "help.usage", &[])
                .starts_with("Usage: satuk-session")
        );
        let message = catalog.message(&turkish, "error.unknown_command", &[("command", "demo")]);
        assert_eq!(message, "Bilinmeyen komut: demo");
        assert!(
            catalog
                .message(&turkish, "error.unknown_command", &[])
                .starts_with("Bilinmeyen")
        );
    }

    #[test]
    fn english_fallback_for_missing_turkish_key() {
        let catalog = Catalog::from_sources(
            "[a]\nhello = \"Hello\"\nonly_en = \"English only\"\n",
            "[a]\nhello = \"Merhaba\"\n",
        );
        let turkish = Locale::parse("tr_TR.UTF-8");
        assert_eq!(catalog.message(&turkish, "a.hello", &[]), "Merhaba");
        assert_eq!(catalog.message(&turkish, "a.only_en", &[]), "English only");
    }
}
