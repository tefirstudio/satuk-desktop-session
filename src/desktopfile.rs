use std::collections::HashMap;

use crate::locale::Locale;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DesktopEntry {
    entries: HashMap<String, HashMap<String, String>>,
}

pub fn parse(content: &str) -> DesktopEntry {
    let mut entries: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current: Option<String> = None;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                let name = rest[..end].trim().to_string();
                entries.entry(name.clone()).or_default();
                current = Some(name);
            }
            continue;
        }
        let Some(group) = current.clone() else {
            continue;
        };
        let Some(separator) = line.find('=') else {
            continue;
        };
        let key = line[..separator].trim().to_string();
        if key.is_empty() {
            continue;
        }
        let value = unescape(line[separator + 1..].trim());
        entries.entry(group).or_default().insert(key, value);
    }
    DesktopEntry { entries }
}

pub fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl DesktopEntry {
    pub fn group(&self, name: &str) -> Option<&HashMap<String, String>> {
        self.entries.get(name)
    }

    pub fn value(&self, group: &str, key: &str) -> Option<&str> {
        self.entries.get(group)?.get(key).map(String::as_str)
    }

    pub fn localized_value(&self, group: &str, key: &str, locale: &Locale) -> Option<String> {
        let table = self.entries.get(group)?;
        let candidates = locale.candidates();
        let mut best_rank: Option<usize> = None;
        let mut best_value: Option<&String> = None;
        for (name, value) in table {
            let Some(tag) = name
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('['))
                .and_then(|rest| rest.strip_suffix(']'))
            else {
                continue;
            };
            let parsed = Locale::parse(tag);
            for (rank, (language, country, modifier)) in candidates.iter().enumerate() {
                if *language == parsed.language
                    && *country == parsed.country
                    && *modifier == parsed.modifier
                {
                    let better = !matches!(best_rank, Some(current) if rank >= current);
                    if better {
                        best_rank = Some(rank);
                        best_value = Some(value);
                    }
                    break;
                }
            }
        }
        best_value.cloned().or_else(|| table.get(key).cloned())
    }

    pub fn display_name(&self, locale: &Locale) -> Option<String> {
        self.localized_value("Desktop Entry", "Name", locale)
    }

    pub fn display_comment(&self, locale: &Locale) -> Option<String> {
        self.localized_value("Desktop Entry", "Comment", locale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_groups_and_keys() {
        let entry = parse("[Desktop Entry]\nName=Demo\nExec=demo --run\n\n[Other]\nX=1\n");
        assert_eq!(entry.value("Desktop Entry", "Name"), Some("Demo"));
        assert_eq!(entry.value("Desktop Entry", "Exec"), Some("demo --run"));
        assert_eq!(entry.value("Other", "X"), Some("1"));
        assert_eq!(entry.value("Missing", "X"), None);
    }

    #[test]
    fn parse_skips_comments_and_malformed_lines() {
        let entry = parse("# comment\n[Desktop Entry]\nno equals sign\nName=Fine\n");
        assert_eq!(entry.value("Desktop Entry", "Name"), Some("Fine"));
        assert!(entry.group("Desktop Entry").expect("group").len() == 1);
    }

    #[test]
    fn unescape_applies_the_specified_sequences() {
        assert_eq!(unescape("a\\sb\\nc"), "a b\nc");
        assert_eq!(unescape("tab\\tcol"), "tab\tcol");
        assert_eq!(unescape("keep\\q"), "keep\\q");
        assert_eq!(unescape("dangling\\"), "dangling\\");
    }

    #[test]
    fn localized_values_follow_the_locale_fallback_chain() {
        let entry = parse(
            "[Desktop Entry]\nName=Fancy App\nName[tr]=Şık Uygulama\nName[tr_TR]=Şık Uygulama TR\nName[sr_RS@latin]=Latin Name\n",
        );
        let turkish = Locale::parse("tr_TR.UTF-8");
        assert_eq!(
            entry.display_name(&turkish).as_deref(),
            Some("Şık Uygulama TR")
        );
        let generic_turkish = Locale::parse("tr");
        assert_eq!(
            entry.display_name(&generic_turkish).as_deref(),
            Some("Şık Uygulama")
        );
        let serbian = Locale::parse("sr_RS.UTF-8@latin");
        assert_eq!(entry.display_name(&serbian).as_deref(), Some("Latin Name"));
        let other = Locale::parse("C");
        assert_eq!(entry.display_name(&other).as_deref(), Some("Fancy App"));
    }

    #[test]
    fn localized_comment_falls_back_to_unlocalized_key() {
        let entry = parse("[Desktop Entry]\nComment=Fancy application\nComment[tr]=Şık uygulama\n");
        assert_eq!(
            entry
                .display_comment(&Locale::parse("tr_TR.UTF-8"))
                .as_deref(),
            Some("Şık uygulama")
        );
        assert_eq!(
            entry.display_comment(&Locale::parse("C")).as_deref(),
            Some("Fancy application")
        );
    }
}
