//! The search syntax.
//!
//! - Words are ANDed: `invoice 2024` finds names containing both.
//! - `a|b` (or `a | b`) is OR; `!word` excludes; `"two words"` matches literally.
//! - A word with `/` is matched against the full path instead of the name.
//! - `*` and `?` are wildcards over the whole name (or whole path, if it has a `/`).
//! - Modifiers, which can be stacked: `case:`, `nocase:`, `path:`, `nopath:`, `regex:`,
//!   `wfn:` (whole file name), `file:`, `folder:`; filters `ext:rs;toml` and
//!   `size:>10mb`, `size:1k..2m`, `size:empty|tiny|small|medium|large|huge|gigantic`.
//!
//! Matching is case-insensitive unless asked otherwise. Case-insensitive terms are folded
//! once here and compared against the pre-folded name arena, so no per-entry folding
//! happens while searching.

use memchr::memmem::Finder;
use regex::bytes::{Regex, RegexBuilder};

use crate::fold::fold;

/// The toggles a UI shows next to the search box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub match_case: bool,
    /// Match every term against the full path, not just the name.
    pub match_path: bool,
    /// Treat the whole query as one regular expression.
    pub regex: bool,
}

/// A compiled query.
pub struct Query {
    pub(crate) terms: Vec<Term>,
    pub(crate) driver: Option<Driver>,
    highlights: Vec<Highlight>,
}

/// A plain substring to mark in result names.
#[derive(Clone, Debug)]
pub struct Highlight {
    pub needle: Vec<u8>,
    /// If false, `needle` is folded and should be found in the folded name.
    pub match_case: bool,
}

/// The term the search scans the name arena for; the other terms only check its hits.
pub(crate) struct Driver {
    pub term: usize,
    pub finder: Finder<'static>,
    pub match_case: bool,
    /// The hit alone proves the term matches (a plain substring); otherwise the term
    /// is still checked on each hit (a wildcard pattern whose longest piece this is).
    pub sufficient: bool,
}

/// Entries match a term if any alternative matches (or, with `negate`, if none does).
pub(crate) struct Term {
    pub negate: bool,
    pub alts: Vec<Atom>,
}

// A query has a handful of atoms; keeping `Finder` inline avoids a pointer hop per entry.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Atom {
    Sub {
        finder: Finder<'static>,
        match_case: bool,
        path: bool,
    },
    Exact {
        name: Vec<u8>,
        match_case: bool,
    },
    Re {
        re: Box<Regex>,
        path: bool,
    },
    /// A `*`-only wildcard pattern over the whole name, as its literal pieces: the first
    /// must start the name, the last must end it, the rest appear in order between.
    Glob {
        pieces: Vec<Finder<'static>>,
        match_case: bool,
    },
    /// Folded extensions, without the dot. Never matches folders.
    Ext(Vec<Vec<u8>>),
    Files,
    Folders,
    /// Inclusive size range in bytes.
    Size(u64, u64),
    And(Vec<Atom>),
}

impl Query {
    pub fn parse(text: &str, opts: SearchOptions) -> Result<Query, String> {
        let mut q = Query {
            terms: Vec::new(),
            driver: None,
            highlights: Vec::new(),
        };
        if opts.regex {
            let pattern = text.trim();
            if !pattern.is_empty() {
                let re = build_regex(pattern, !opts.match_case)?;
                q.terms.push(Term {
                    negate: false,
                    alts: vec![Atom::Re {
                        re,
                        path: opts.match_path,
                    }],
                });
            }
            return Ok(q);
        }

        let mut or_next = false;
        for tok in tokenize(text) {
            if !tok.quoted && !tok.negate && tok.text == "|" {
                or_next = true;
                continue;
            }
            let mut alts = Vec::new();
            if tok.quoted {
                alts.push(substring(&tok.text, opts.match_case, opts.match_path));
            } else {
                for part in tok.text.split('|').filter(|p| !p.is_empty()) {
                    if let Some(atom) = parse_atom(part, opts)? {
                        alts.push(atom);
                    }
                }
            }
            if alts.is_empty() {
                continue;
            }
            match q.terms.last_mut() {
                Some(last) if or_next && !last.negate && !tok.negate => last.alts.extend(alts),
                _ => q.terms.push(Term {
                    negate: tok.negate,
                    alts,
                }),
            }
            or_next = false;
        }
        q.pick_driver();
        q.collect_highlights();
        Ok(q)
    }

    /// True when the query has no terms: every entry matches.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Plain name substrings worth marking in results.
    pub fn highlights(&self) -> &[Highlight] {
        &self.highlights
    }

    /// The longest literal that every match must contain in its name becomes the
    /// driver: a positive, stand-alone name substring, or the longest piece of a wildcard.
    fn pick_driver(&mut self) {
        let mut best: Option<Driver> = None;
        for (i, t) in self.terms.iter().enumerate() {
            if t.negate || t.alts.len() != 1 {
                continue;
            }
            let (finder, match_case, sufficient) = match &t.alts[0] {
                Atom::Sub {
                    finder,
                    match_case,
                    path: false,
                } => (finder, *match_case, true),
                Atom::Glob { pieces, match_case } => {
                    match pieces.iter().max_by_key(|f| f.needle().len()) {
                        Some(f) => (f, *match_case, false),
                        None => continue,
                    }
                }
                _ => continue,
            };
            if !finder.needle().is_empty()
                && best
                    .as_ref()
                    .is_none_or(|b| finder.needle().len() > b.finder.needle().len())
            {
                best = Some(Driver {
                    term: i,
                    finder: finder.clone(),
                    match_case,
                    sufficient,
                });
            }
        }
        self.driver = best;
    }

    fn collect_highlights(&mut self) {
        fn walk(a: &Atom, out: &mut Vec<Highlight>) {
            match a {
                Atom::Sub {
                    finder,
                    match_case,
                    path: false,
                } if !finder.needle().is_empty() => out.push(Highlight {
                    needle: finder.needle().to_vec(),
                    match_case: *match_case,
                }),
                Atom::And(v) => v.iter().for_each(|a| walk(a, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for t in self.terms.iter().filter(|t| !t.negate) {
            t.alts.iter().for_each(|a| walk(a, &mut out));
        }
        self.highlights = out;
    }
}

struct Token {
    text: String,
    quoted: bool,
    negate: bool,
}

/// Splits on unquoted whitespace. Quotes group words and are removed; a `!` that starts
/// a token (outside quotes) negates it.
fn tokenize(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut cur = Token {
        text: String::new(),
        quoted: false,
        negate: false,
    };
    let mut started = false;
    let mut in_quote = false;
    for c in text.chars() {
        match c {
            '"' => {
                in_quote = !in_quote;
                cur.quoted = true;
                started = true;
            }
            c if c.is_whitespace() && !in_quote => {
                if started {
                    out.push(std::mem::replace(
                        &mut cur,
                        Token {
                            text: String::new(),
                            quoted: false,
                            negate: false,
                        },
                    ));
                    started = false;
                }
            }
            '!' if !in_quote && !started => {
                cur.negate = true;
                started = true;
            }
            c => {
                cur.text.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out.retain(|t| !t.text.is_empty());
    out
}

fn parse_atom(part: &str, opts: SearchOptions) -> Result<Option<Atom>, String> {
    let mut match_case = opts.match_case;
    let mut path = opts.match_path;
    let mut regex = false;
    let mut whole = false;
    let mut kind: Option<Atom> = None;
    let mut rest = part;
    while let Some((name, after)) = rest.split_once(':') {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphabetic()) {
            break;
        }
        match name.to_ascii_lowercase().as_str() {
            "case" => match_case = true,
            "nocase" => match_case = false,
            "path" => path = true,
            "nopath" => path = false,
            "regex" => regex = true,
            "wfn" | "exact" => whole = true,
            "file" | "files" => kind = Some(Atom::Files),
            "folder" | "folders" | "dir" => kind = Some(Atom::Folders),
            "ext" => {
                let exts = after
                    .split([';', ','])
                    .map(|e| e.trim().trim_start_matches('.'))
                    .filter(|e| !e.is_empty())
                    .map(|e| fold(e.as_bytes()))
                    .collect();
                return Ok(Some(Atom::Ext(exts)));
            }
            "size" => return parse_size(after).map(Some),
            // Not a modifier (`http://…`, `c:…`): the whole word is text.
            _ => break,
        }
        rest = after;
    }
    let text = if rest.is_empty() {
        None
    } else if regex {
        Some(Atom::Re {
            re: build_regex(rest, !match_case)?,
            path: path || rest.contains('/'),
        })
    } else if rest.contains('*') && !rest.contains('?') && !path && !rest.contains('/') {
        let folded;
        let text = if match_case {
            rest.as_bytes()
        } else {
            folded = fold(rest.as_bytes());
            &folded
        };
        let pieces = text
            .split(|&b| b == b'*')
            .map(|p| Finder::new(p).into_owned())
            .collect();
        Some(Atom::Glob { pieces, match_case })
    } else if rest.contains(['*', '?']) {
        Some(Atom::Re {
            re: build_regex(&glob_to_regex(rest), !match_case)?,
            path: path || rest.contains('/'),
        })
    } else if whole {
        Some(Atom::Exact {
            name: if match_case {
                rest.as_bytes().to_vec()
            } else {
                fold(rest.as_bytes())
            },
            match_case,
        })
    } else {
        Some(substring(rest, match_case, path))
    };
    Ok(match (kind, text) {
        (Some(k), Some(t)) => Some(Atom::And(vec![k, t])),
        (k, t) => k.or(t),
    })
}

fn substring(text: &str, match_case: bool, path: bool) -> Atom {
    let needle = if match_case {
        text.as_bytes().to_vec()
    } else {
        fold(text.as_bytes())
    };
    Atom::Sub {
        finder: Finder::new(&needle).into_owned(),
        match_case,
        path: path || text.contains('/'),
    }
}

fn build_regex(pattern: &str, case_insensitive: bool) -> Result<Box<Regex>, String> {
    RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map(Box::new)
        .map_err(|e| e.to_string())
}

fn glob_to_regex(glob: &str) -> String {
    let mut re = String::from("(?s)^");
    for c in glob.chars() {
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            c => re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    re.push('$');
    re
}

fn parse_size(spec: &str) -> Result<Atom, String> {
    const K: u64 = 1024;
    let s = spec.trim().to_ascii_lowercase();
    let named = match s.as_str() {
        "empty" => Some((0, 0)),
        "tiny" => Some((0, 10 * K)),
        "small" => Some((10 * K + 1, 100 * K)),
        "medium" => Some((100 * K + 1, K * K)),
        "large" => Some((K * K + 1, 16 * K * K)),
        "huge" => Some((16 * K * K + 1, 128 * K * K)),
        "gigantic" => Some((128 * K * K + 1, u64::MAX)),
        _ => None,
    };
    if let Some((lo, hi)) = named {
        return Ok(Atom::Size(lo, hi));
    }
    let (lo, hi) = if let Some((a, b)) = s.split_once("..") {
        (parse_bytes(a)?, parse_bytes(b)?)
    } else if let Some(v) = s.strip_prefix(">=") {
        (parse_bytes(v)?, u64::MAX)
    } else if let Some(v) = s.strip_prefix("<=") {
        (0, parse_bytes(v)?)
    } else if let Some(v) = s.strip_prefix('>') {
        (parse_bytes(v)?.saturating_add(1), u64::MAX)
    } else if let Some(v) = s.strip_prefix('<') {
        (0, parse_bytes(v)?.saturating_sub(1))
    } else {
        let v = parse_bytes(s.strip_prefix('=').unwrap_or(&s))?;
        (v, v)
    };
    Ok(Atom::Size(lo, hi))
}

/// `10`, `1.5mb`, `200k`, `3GiB` (units are powers of 1024).
fn parse_bytes(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let split = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let value: f64 = num
        .parse()
        .map_err(|_| format!("size: '{s}' is not a number"))?;
    let mult: u64 = match unit.trim() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        u => return Err(format!("size: unknown unit '{u}'")),
    };
    Ok((value * mult as f64) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Query {
        Query::parse(s, SearchOptions::default()).unwrap()
    }

    #[test]
    fn tokens() {
        let t = tokenize(r#"foo  !bar "a b" !"c d" x|y"#);
        let got: Vec<_> = t
            .iter()
            .map(|t| (t.text.as_str(), t.quoted, t.negate))
            .collect();
        assert_eq!(
            got,
            vec![
                ("foo", false, false),
                ("bar", false, true),
                ("a b", true, false),
                ("c d", true, true),
                ("x|y", false, false)
            ]
        );
    }

    #[test]
    fn driver_is_longest_plain_term() {
        let q = parse("ab Readme !zzzzzzzz");
        let d = q.driver.as_ref().unwrap();
        assert_eq!(d.finder.needle(), b"readme");
        assert_eq!(d.term, 1);
    }

    #[test]
    fn or_groups() {
        let q = parse("foo | bar baz");
        assert_eq!(q.terms.len(), 2);
        assert_eq!(q.terms[0].alts.len(), 2);
        assert!(q.driver.is_some());
    }

    #[test]
    fn modifiers() {
        assert!(
            matches!(parse("ext:rs;.TOML").terms[0].alts[0], Atom::Ext(ref v) if v == &[b"rs".to_vec(), b"toml".to_vec()])
        );
        assert!(matches!(parse("folder:src").terms[0].alts[0], Atom::And(_)));
        assert!(matches!(parse("file:").terms[0].alts[0], Atom::Files));
        assert!(matches!(
            parse("size:>1mb").terms[0].alts[0],
            Atom::Size(1048577, u64::MAX)
        ));
        assert!(matches!(
            parse("size:1k..2k").terms[0].alts[0],
            Atom::Size(1024, 2048)
        ));
        assert!(matches!(parse("*.rs").terms[0].alts[0], Atom::Glob { .. }));
        assert!(matches!(
            parse("?.rs").terms[0].alts[0],
            Atom::Re { path: false, .. }
        ));
        assert!(matches!(
            parse("src/*.rs").terms[0].alts[0],
            Atom::Re { path: true, .. }
        ));
        let d = parse("*.tar.gz").driver.unwrap();
        assert_eq!((d.finder.needle(), d.sufficient), (&b".tar.gz"[..], false));
        assert!(matches!(
            parse("src/main").terms[0].alts[0],
            Atom::Sub { path: true, .. }
        ));
        assert!(matches!(
            parse("http://x").terms[0].alts[0],
            Atom::Sub { .. }
        ));
        assert!(Query::parse("regex:(", SearchOptions::default()).is_err());
        assert!(Query::parse("size:12zb", SearchOptions::default()).is_err());
    }

    #[test]
    fn empty_query() {
        assert!(parse("   ").is_empty());
        assert!(parse("\"\"").is_empty());
    }
}
