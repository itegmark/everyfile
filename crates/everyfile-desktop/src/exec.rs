//! The `Exec` key of a desktop entry turned into argument lists without a shell (TRD OPN-7),
//! following the Desktop Entry specification's "The Exec key": quoting, then field codes.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// Splits an (already unescaped) `Exec` value into arguments. Double quotes group, and inside
/// them `\"`, `` \` ``, `\$` and `\\` stand for the character. As GLib does, single quotes and
/// backslashes outside quotes are accepted too. An unterminated quote is an error.
pub fn split_exec(s: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_arg = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if in_arg {
                    args.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            '"' => {
                in_arg = true;
                loop {
                    match it.next() {
                        None => return Err("unterminated double quote".into()),
                        Some('"') => break,
                        Some('\\') => match it.next() {
                            Some(e @ ('"' | '`' | '$' | '\\')) => cur.push(e),
                            Some(o) => {
                                cur.push('\\');
                                cur.push(o);
                            }
                            None => return Err("unterminated double quote".into()),
                        },
                        Some(o) => cur.push(o),
                    }
                }
            }
            '\'' => {
                in_arg = true;
                loop {
                    match it.next() {
                        None => return Err("unterminated single quote".into()),
                        Some('\'') => break,
                        Some(o) => cur.push(o),
                    }
                }
            }
            '\\' => {
                in_arg = true;
                match it.next() {
                    Some(o) => cur.push(o),
                    None => cur.push('\\'),
                }
            }
            _ => {
                in_arg = true;
                cur.push(c);
            }
        }
    }
    if in_arg {
        args.push(cur);
    }
    Ok(args)
}

/// What field codes other than the file ones stand for.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExecContext<'a> {
    /// `%c`: the translated name.
    pub name: &'a str,
    /// `%i`: `--icon <Icon>` when the entry has one.
    pub icon: Option<&'a str>,
    /// `%k`: where the desktop file is.
    pub desktop_file: Option<&'a Path>,
}

#[derive(Default)]
struct Codes {
    single: bool,
    multi: bool,
}

fn scan(tokens: &[String]) -> Codes {
    let mut codes = Codes::default();
    for t in tokens {
        let mut it = t.chars();
        while let Some(c) = it.next() {
            if c == '%' {
                match it.next() {
                    Some('f' | 'u') => codes.single = true,
                    Some('F' | 'U') => codes.multi = true,
                    _ => {}
                }
            }
        }
    }
    codes
}

/// Expands field codes for `files` and returns one argument list per process to start.
/// `%F`/`%U` take all files in one process; `%f`/`%u` start one process per file; with no
/// file code at all the files are appended as paths, as KDE does, so they are not silently
/// lost. `%i`, `%c`, `%k` and `%%` are expanded; deprecated and unknown codes are dropped,
/// and an argument made only of codes that expand to nothing is left out.
pub fn expand(tokens: &[String], files: &[PathBuf], ctx: &ExecContext) -> Vec<Vec<OsString>> {
    let codes = scan(tokens);
    if codes.multi || files.is_empty() {
        vec![expand_one(
            tokens,
            files,
            ctx,
            !codes.multi && !codes.single,
        )]
    } else if codes.single {
        files
            .iter()
            .map(|f| expand_one(tokens, std::slice::from_ref(f), ctx, false))
            .collect()
    } else {
        vec![expand_one(tokens, files, ctx, true)]
    }
}

fn expand_one(
    tokens: &[String],
    files: &[PathBuf],
    ctx: &ExecContext,
    append: bool,
) -> Vec<OsString> {
    let mut argv: Vec<OsString> = Vec::new();
    for t in tokens {
        match t.as_str() {
            "%F" => {
                argv.extend(files.iter().map(|f| f.as_os_str().to_os_string()));
                continue;
            }
            "%U" => {
                argv.extend(files.iter().map(|f| OsString::from(file_uri(f))));
                continue;
            }
            "%i" => {
                if let Some(icon) = ctx.icon.filter(|i| !i.is_empty()) {
                    argv.push("--icon".into());
                    argv.push(icon.into());
                }
                continue;
            }
            _ => {}
        }
        let mut out = OsString::new();
        let mut literal = false;
        let mut it = t.chars();
        while let Some(c) = it.next() {
            if c != '%' {
                out.push(c.encode_utf8(&mut [0; 4]));
                literal = true;
                continue;
            }
            match it.next() {
                Some('%') => {
                    out.push("%");
                    literal = true;
                }
                Some('f') => {
                    if let Some(f) = files.first() {
                        out.push(f.as_os_str());
                    }
                }
                Some('u') => {
                    if let Some(f) = files.first() {
                        out.push(file_uri(f));
                    }
                }
                Some('c') => out.push(ctx.name),
                Some('k') => {
                    if let Some(p) = ctx.desktop_file {
                        out.push(p.as_os_str());
                    }
                }
                // %F, %U and %i are only valid as whole arguments; %d %D %n %N %v %m are
                // deprecated; anything else is invalid. All are dropped.
                _ => {}
            }
        }
        if literal || !out.is_empty() {
            argv.push(out);
        }
    }
    if append {
        argv.extend(files.iter().map(|f| f.as_os_str().to_os_string()));
    }
    argv
}

/// A `file://` URI for a path, with bytes outside the unreserved and path-safe set
/// percent-encoded (non-UTF-8 names survive as `%XX`).
pub fn file_uri(path: &Path) -> String {
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=:@".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// The inverse of [`file_uri`] for `file://` URIs on this host; `None` for anything else.
pub fn path_from_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    if out.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn splits_with_spec_quoting() {
        assert_eq!(split_exec("a b  c").unwrap(), s(&["a", "b", "c"]));
        assert_eq!(
            split_exec(r#""/opt/My App/bin" --x="a b" "q\"q" "\$HOME" "a\\b""#).unwrap(),
            s(&["/opt/My App/bin", "--x=a b", "q\"q", "$HOME", "a\\b"])
        );
        assert_eq!(split_exec(r#"a "" b"#).unwrap(), s(&["a", "", "b"]));
        assert_eq!(split_exec("a 'b c'").unwrap(), s(&["a", "b c"]));
        assert!(split_exec(r#"a "b"#).is_err());
        assert!(split_exec("a 'b").is_err());
        assert_eq!(split_exec("").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn expands_file_codes() {
        let files = vec![PathBuf::from("/a b/x.txt"), PathBuf::from("/c")];
        let ctx = ExecContext {
            name: "Editor",
            icon: Some("ed"),
            desktop_file: Some(Path::new("/apps/ed.desktop")),
        };
        // %F: one process with all.
        let r = expand(&s(&["ed", "%F"]), &files, &ctx);
        assert_eq!(r, vec![os(&["ed", "/a b/x.txt", "/c"])]);
        // %U: URIs.
        let r = expand(&s(&["ed", "%U"]), &files, &ctx);
        assert_eq!(r, vec![os(&["ed", "file:///a%20b/x.txt", "file:///c"])]);
        // %f: one process per file.
        let r = expand(&s(&["ed", "--open=%f"]), &files, &ctx);
        assert_eq!(
            r,
            vec![os(&["ed", "--open=/a b/x.txt"]), os(&["ed", "--open=/c"])]
        );
        // No files: the bare code disappears, one process.
        let r = expand(&s(&["ed", "%u", "%i", "%c", "%k", "100%%"]), &[], &ctx);
        assert_eq!(
            r,
            vec![os(&[
                "ed",
                "--icon",
                "ed",
                "Editor",
                "/apps/ed.desktop",
                "100%"
            ])]
        );
        // Deprecated and unknown codes are dropped.
        let r = expand(&s(&["ed", "%d", "%m", "-x%z"]), &[], &ctx);
        assert_eq!(r, vec![os(&["ed", "-x"])]);
        // No file code: files appended.
        let r = expand(&s(&["ed"]), &files, &ctx);
        assert_eq!(r, vec![os(&["ed", "/a b/x.txt", "/c"])]);
        // No icon: %i vanishes.
        let r = expand(&s(&["ed", "%i"]), &[], &ExecContext::default());
        assert_eq!(r, vec![os(&["ed"])]);
    }

    #[test]
    fn uris_round_trip() {
        let p = PathBuf::from(OsString::from_vec(b"/t/\xffa #%?.txt".to_vec()));
        let u = file_uri(&p);
        assert_eq!(u, "file:///t/%FFa%20%23%25%3F.txt");
        assert_eq!(path_from_uri(&u), Some(p));
        assert_eq!(path_from_uri("file:///x%"), None);
        assert_eq!(path_from_uri("file:///x%0"), None);
        assert_eq!(path_from_uri("file:///x%00"), None);
        assert_eq!(path_from_uri("http://x/"), None);
        assert_eq!(
            path_from_uri("file://localhost/a"),
            Some(PathBuf::from("/a"))
        );
    }
}
