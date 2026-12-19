//! The key-file format shared by desktop entries, `mimeapps.list` and `mimeinfo.cache`
//! (Desktop Entry specification, "Basic format"). Input comes from outside, so nothing here
//! panics; the caller decides whether a bad line spoils the whole file (TRD ROB-3).

/// One `key[locale]=value` line, with the value still escaped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub locale: Option<String>,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub entries: Vec<Entry>,
}

impl Group {
    /// The last unlocalised value of `key`, still escaped.
    pub fn raw(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.key == key && e.locale.is_none())
            .map(|e| e.value.as_str())
    }

    /// The value of `key` as a string, unescaped.
    pub fn string(&self, key: &str) -> Option<String> {
        self.raw(key).map(unescape)
    }

    /// The best localised value of `key` for `locale` (`de_DE.UTF-8@euro`), trying
    /// `lang_COUNTRY@MODIFIER`, `lang_COUNTRY`, `lang@MODIFIER`, `lang`, then the plain key.
    pub fn localised(&self, key: &str, locale: Option<&str>) -> Option<String> {
        if let Some(locale) = locale {
            for want in locale_candidates(locale) {
                if let Some(e) = self
                    .entries
                    .iter()
                    .rev()
                    .find(|e| e.key == key && e.locale.as_deref() == Some(want.as_str()))
                {
                    return Some(unescape(&e.value));
                }
            }
        }
        self.string(key)
    }

    /// A boolean; anything but `true`/`false` (or `1`/`0`) counts as absent.
    pub fn boolean(&self, key: &str) -> Option<bool> {
        match self.raw(key)?.trim() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    }

    /// A `;`-separated list, with `\;` kept as a literal semicolon; empty items dropped.
    pub fn list(&self, key: &str) -> Vec<String> {
        self.raw(key).map(split_list).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyFile {
    pub groups: Vec<Group>,
}

impl KeyFile {
    /// The first group with this name.
    pub fn group(&self, name: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.name == name)
    }
}

/// Parses `text`. With `strict`, any line that is not blank, a comment, a group header or a
/// `key=value` pair (and any pair before the first group) is an error naming the line;
/// otherwise such lines are skipped.
pub fn parse(text: &str, strict: bool) -> Result<KeyFile, String> {
    let mut kf = KeyFile::default();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let rest = rest.trim_end();
            match rest.strip_suffix(']') {
                Some(name) if !name.is_empty() && !name.contains(['[', ']']) => {
                    kf.groups.push(Group {
                        name: name.to_string(),
                        entries: Vec::new(),
                    });
                    continue;
                }
                _ => {
                    if strict {
                        return Err(format!("line {}: bad group header", n + 1));
                    }
                    continue;
                }
            }
        }
        let Some((k, v)) = line.split_once('=') else {
            if strict {
                return Err(format!("line {}: not a key=value pair", n + 1));
            }
            continue;
        };
        let k = k.trim_end();
        let (key, locale) = match k.split_once('[') {
            Some((key, loc)) => match loc.strip_suffix(']') {
                Some(loc) if !loc.is_empty() && !loc.contains(['[', ']']) => {
                    (key, Some(loc.to_string()))
                }
                _ => {
                    if strict {
                        return Err(format!("line {}: bad locale in key", n + 1));
                    }
                    continue;
                }
            },
            None => (k, None),
        };
        if key.is_empty() || key.contains(']') {
            if strict {
                return Err(format!("line {}: bad key", n + 1));
            }
            continue;
        }
        let Some(group) = kf.groups.last_mut() else {
            if strict {
                return Err(format!("line {}: key before the first group", n + 1));
            }
            continue;
        };
        group.entries.push(Entry {
            key: key.to_string(),
            locale,
            value: v.trim_start().to_string(),
        });
    }
    Ok(kf)
}

/// Undoes `\s`, `\n`, `\t`, `\r` and `\\`; other backslashes stay as written.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Splits a list value at unescaped `;` and unescapes each item (`\;` becomes `;`).
pub fn split_list(s: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next() {
                Some(';') => cur.push(';'),
                Some(o) => {
                    cur.push('\\');
                    cur.push(o);
                }
                None => cur.push('\\'),
            },
            ';' => {
                items.push(unescape(&cur));
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    items.push(unescape(&cur));
    items
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `lang_COUNTRY@MODIFIER`, `lang_COUNTRY`, `lang@MODIFIER`, `lang`, as applicable; the
/// encoding (`.UTF-8`) is ignored.
pub fn locale_candidates(locale: &str) -> Vec<String> {
    let (rest, modifier) = match locale.split_once('@') {
        Some((r, m)) => (r, Some(m)),
        None => (locale, None),
    };
    let rest = rest.split('.').next().unwrap_or(rest);
    let (lang, country) = match rest.split_once('_') {
        Some((l, c)) => (l, Some(c)),
        None => (rest, None),
    };
    if lang.is_empty() {
        return Vec::new();
    }
    let mut v = Vec::new();
    if let (Some(c), Some(m)) = (country, modifier) {
        v.push(format!("{lang}_{c}@{m}"));
    }
    if let Some(c) = country {
        v.push(format!("{lang}_{c}"));
    }
    if let Some(m) = modifier {
        v.push(format!("{lang}@{m}"));
    }
    v.push(lang.to_string());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_groups_keys_and_locales() {
        let kf = parse(
            "# c\n[Desktop Entry]\nName=Files\nName[de]=Dateien\nName[de_AT]=Ordner\n  \n[Other]\nX = y\n",
            true,
        )
        .unwrap();
        let g = kf.group("Desktop Entry").unwrap();
        assert_eq!(g.string("Name").as_deref(), Some("Files"));
        assert_eq!(
            g.localised("Name", Some("de_DE.UTF-8")).as_deref(),
            Some("Dateien")
        );
        assert_eq!(
            g.localised("Name", Some("de_AT.UTF-8@euro")).as_deref(),
            Some("Ordner")
        );
        assert_eq!(g.localised("Name", Some("fr_FR")).as_deref(), Some("Files"));
        assert_eq!(kf.group("Other").unwrap().string("X").as_deref(), Some("y"));
    }

    #[test]
    fn strict_rejects_garbage_and_lenient_skips_it() {
        assert!(parse("[A]\nthis is not a pair\n", true).is_err());
        assert!(parse("k=v\n[A]\n", true).is_err());
        assert!(parse("[A\n", true).is_err());
        assert!(parse("[A]\nName[=x\n", true).is_err());
        let kf = parse("junk\n[A]\nnope\nk=v\n", false).unwrap();
        assert_eq!(kf.group("A").unwrap().string("k").as_deref(), Some("v"));
    }

    #[test]
    fn escapes_and_lists() {
        assert_eq!(unescape(r"a\sb\\c\nd\x"), "a b\\c\nd\\x");
        assert_eq!(split_list(r"a;b\;c;;d;"), vec!["a", "b;c", "d"]);
        assert_eq!(split_list(""), Vec::<String>::new());
        assert_eq!(
            locale_candidates("sr_RS@latin"),
            vec!["sr_RS@latin", "sr_RS", "sr@latin", "sr"]
        );
        assert!(locale_candidates("").is_empty());
    }

    #[test]
    fn booleans() {
        let kf = parse("[A]\nT=true\nF=false\nX=maybe\n", true).unwrap();
        let g = kf.group("A").unwrap();
        assert_eq!(g.boolean("T"), Some(true));
        assert_eq!(g.boolean("F"), Some(false));
        assert_eq!(g.boolean("X"), None);
        assert_eq!(g.boolean("Missing"), None);
    }
}
