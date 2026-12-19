//! Which terminal to start, and how, for "Open in terminal" (TRD CTX-10) and for desktop
//! entries with `Terminal=true` (TRD OPN-7). Nothing here goes through a shell.
//!
//! The default is `xdg-terminal-exec --dir=FOLDER` when it is installed, else the first found
//! of this documented list, each with its own working-directory flag: `cosmic-term -w`,
//! `kgx --working-directory=`, `ptyxis --working-directory=`, `gnome-terminal
//! --working-directory=`, `konsole --workdir`, `xfce4-terminal --working-directory=`,
//! `alacritty --working-directory`, `kitty --directory`, `foot --working-directory=`,
//! `x-terminal-emulator` and `xterm` (these two rely on the working directory alone). The
//! process's working directory is always the folder as well.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::dirs::Dirs;
use crate::exec::split_exec;

/// A program to start: resolved program path, arguments and working directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Copy)]
enum DirFlag {
    /// The working directory is enough.
    None,
    /// `--flag=DIR` in one argument.
    Joined(&'static str),
    /// `--flag DIR` in two.
    Separate(&'static str),
}

struct Known {
    name: &'static str,
    dir: DirFlag,
    /// What goes before the command to run inside; `None` means the command follows the
    /// options directly.
    exec: Option<&'static str>,
}

const XDG_TERMINAL_EXEC: Known = Known {
    name: "xdg-terminal-exec",
    dir: DirFlag::Joined("--dir="),
    exec: None,
};

/// The fallback list of CTX-10, in order.
const KNOWN: [Known; 11] = [
    Known {
        name: "cosmic-term",
        dir: DirFlag::Separate("-w"),
        exec: Some("-e"),
    },
    Known {
        name: "kgx",
        dir: DirFlag::Joined("--working-directory="),
        exec: Some("--"),
    },
    Known {
        name: "ptyxis",
        dir: DirFlag::Joined("--working-directory="),
        exec: Some("--"),
    },
    Known {
        name: "gnome-terminal",
        dir: DirFlag::Joined("--working-directory="),
        exec: Some("--"),
    },
    Known {
        name: "konsole",
        dir: DirFlag::Separate("--workdir"),
        exec: Some("-e"),
    },
    Known {
        name: "xfce4-terminal",
        dir: DirFlag::Joined("--working-directory="),
        exec: Some("-x"),
    },
    Known {
        name: "alacritty",
        dir: DirFlag::Separate("--working-directory"),
        exec: Some("-e"),
    },
    Known {
        name: "kitty",
        dir: DirFlag::Separate("--directory"),
        exec: None,
    },
    Known {
        name: "foot",
        dir: DirFlag::Joined("--working-directory="),
        exec: None,
    },
    Known {
        name: "x-terminal-emulator",
        dir: DirFlag::None,
        exec: Some("-e"),
    },
    Known {
        name: "xterm",
        dir: DirFlag::None,
        exec: Some("-e"),
    },
];

fn known(program: &Path) -> Option<&'static Known> {
    let base = program.file_name()?.to_str()?;
    std::iter::once(&XDG_TERMINAL_EXEC)
        .chain(KNOWN.iter())
        .find(|k| k.name == base)
}

fn push_dir_flag(args: &mut Vec<OsString>, flag: DirFlag, dir: &Path) {
    match flag {
        DirFlag::None => {}
        DirFlag::Joined(f) => {
            let mut a = OsString::from(f);
            a.push(dir.as_os_str());
            args.push(a);
        }
        DirFlag::Separate(f) => {
            args.push(f.into());
            args.push(dir.as_os_str().to_os_string());
        }
    }
}

/// Replaces every `{dir}` in `arg`; `None` when there is none.
fn substitute(arg: &str, dir: &Path) -> Option<OsString> {
    if !arg.contains("{dir}") {
        return None;
    }
    let mut out = OsString::new();
    let mut parts = arg.split("{dir}");
    if let Some(first) = parts.next() {
        out.push(first);
    }
    for p in parts {
        out.push(dir.as_os_str());
        out.push(p);
    }
    Some(out)
}

/// The terminal to open in `dir`, without a command (TRD CTX-10). `configured` is the user's
/// setting: when not blank it is split like an `Exec` line (quotes allowed, no shell), and
/// `{dir}` in it stands for the folder; without `{dir}`, a terminal from the list above gets
/// its working-directory flag appended and any other program relies on the working
/// directory. When blank, the default list applies. `None` when no terminal is found or the
/// setting cannot be split.
pub fn terminal_command(dirs: &Dirs, configured: &str, dir: &Path) -> Option<Plan> {
    build(dirs, configured, dir, None)
}

/// Like [`terminal_command`], but runs `argv` inside the terminal (for `Terminal=true`
/// entries): it follows the terminal's own flag (`-e`, `--`, `-x`, or nothing for
/// `xdg-terminal-exec`, kitty and foot); a configured program not in the list gets `-e`.
pub fn terminal_run_command(
    dirs: &Dirs,
    configured: &str,
    dir: &Path,
    argv: &[OsString],
) -> Option<Plan> {
    if argv.is_empty() {
        return None;
    }
    build(dirs, configured, dir, Some(argv))
}

fn build(dirs: &Dirs, configured: &str, dir: &Path, run: Option<&[OsString]>) -> Option<Plan> {
    let configured = configured.trim();
    let (program, mut args, known_term) = if configured.is_empty() {
        default_terminal(dirs, dir)?
    } else {
        let tokens = match split_exec(configured) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("terminal setting cannot be split: {e}");
                return None;
            }
        };
        let (first, rest) = tokens.split_first()?;
        let first_os = substitute(first, dir).unwrap_or_else(|| first.into());
        let Some(program) = first_os
            .to_str()
            .and_then(|p| dirs.find_program(p))
            .or_else(|| {
                let p = Path::new(&first_os);
                (p.is_absolute() && crate::dirs::is_executable(p)).then(|| p.to_path_buf())
            })
        else {
            log::warn!("terminal {first} not found");
            return None;
        };
        let mut placed = false;
        let mut args = Vec::new();
        for a in rest {
            match substitute(a, dir) {
                Some(s) => {
                    placed = true;
                    args.push(s);
                }
                None => args.push(a.into()),
            }
        }
        let k = known(&program);
        if !placed && let Some(k) = k {
            push_dir_flag(&mut args, k.dir, dir);
        }
        (program, args, k)
    };
    if let Some(argv) = run {
        match known_term {
            Some(k) => {
                if let Some(flag) = k.exec {
                    args.push(flag.into());
                }
            }
            None => args.push("-e".into()),
        }
        args.extend(argv.iter().cloned());
    }
    Some(Plan {
        program,
        args,
        cwd: Some(dir.to_path_buf()),
    })
}

fn default_terminal(
    dirs: &Dirs,
    dir: &Path,
) -> Option<(PathBuf, Vec<OsString>, Option<&'static Known>)> {
    std::iter::once(&XDG_TERMINAL_EXEC)
        .chain(KNOWN.iter())
        .find_map(|k| {
            let program = dirs.find_program(k.name)?;
            let mut args = Vec::new();
            push_dir_flag(&mut args, k.dir, dir);
            Some((program, args, Some(k)))
        })
}

/// The bytes of an argument list joined with spaces, for log lines.
pub(crate) fn describe(program: &Path, args: &[OsString]) -> String {
    let mut s = String::from_utf8_lossy(program.as_os_str().as_bytes()).into_owned();
    for a in args {
        s.push(' ');
        s.push_str(&String::from_utf8_lossy(OsStr::as_bytes(a)));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_bin(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn dirs_with(bin: &Path) -> Dirs {
        let mut d = Dirs::under(Path::new("/nonexistent-root"));
        d.path = vec![bin.to_path_buf()];
        d
    }

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn default_list_order_and_flags() {
        let t = tempfile::tempdir().unwrap();
        let bin = t.path().join("bin");
        let d = dirs_with(&bin);
        let dir = Path::new("/home/u/My Folder");
        assert_eq!(terminal_command(&d, "", dir), None);

        fake_bin(&bin, "xterm");
        let p = terminal_command(&d, "", dir).unwrap();
        assert_eq!(p.program, bin.join("xterm"));
        assert!(p.args.is_empty());
        assert_eq!(p.cwd.as_deref(), Some(dir));

        fake_bin(&bin, "konsole");
        let p = terminal_command(&d, "", dir).unwrap();
        assert_eq!(p.program, bin.join("konsole"));
        assert_eq!(p.args, os(&["--workdir", "/home/u/My Folder"]));

        fake_bin(&bin, "cosmic-term");
        let p = terminal_command(&d, "  ", dir).unwrap();
        assert_eq!(p.args, os(&["-w", "/home/u/My Folder"]));
        let p = terminal_run_command(&d, "", dir, &os(&["htop", "-d", "5"])).unwrap();
        assert_eq!(
            p.args,
            os(&["-w", "/home/u/My Folder", "-e", "htop", "-d", "5"])
        );

        fake_bin(&bin, "xdg-terminal-exec");
        let p = terminal_command(&d, "", dir).unwrap();
        assert_eq!(p.program, bin.join("xdg-terminal-exec"));
        assert_eq!(p.args, os(&["--dir=/home/u/My Folder"]));
        let p = terminal_run_command(&d, "", dir, &os(&["htop"])).unwrap();
        assert_eq!(p.args, os(&["--dir=/home/u/My Folder", "htop"]));
        assert_eq!(terminal_run_command(&d, "", dir, &[]), None);
    }

    #[test]
    fn configured_command() {
        let t = tempfile::tempdir().unwrap();
        let bin = t.path().join("bin");
        fake_bin(&bin, "alacritty");
        fake_bin(&bin, "myterm");
        let d = dirs_with(&bin);
        let dir = Path::new("/w");
        // A placeholder is replaced and nothing else is added.
        let p = terminal_command(
            &d,
            "alacritty --title \"A b\" --working-directory={dir}",
            dir,
        )
        .unwrap();
        assert_eq!(p.args, os(&["--title", "A b", "--working-directory=/w"]));
        // A known terminal without a placeholder gets its flag.
        let p = terminal_command(&d, "alacritty", dir).unwrap();
        assert_eq!(p.args, os(&["--working-directory", "/w"]));
        let p = terminal_run_command(&d, "alacritty", dir, &os(&["vim"])).unwrap();
        assert_eq!(p.args, os(&["--working-directory", "/w", "-e", "vim"]));
        // An unknown program relies on the working directory and gets -e for commands.
        let p = terminal_command(&d, "myterm --x", dir).unwrap();
        assert_eq!(p.args, os(&["--x"]));
        assert_eq!(p.cwd.as_deref(), Some(dir));
        let p = terminal_run_command(&d, "myterm", dir, &os(&["vim", "a"])).unwrap();
        assert_eq!(p.args, os(&["-e", "vim", "a"]));
        // Absolute paths work; missing programs and bad quoting give None.
        let abs = bin.join("myterm");
        let p = terminal_command(&d, &format!("\"{}\"", abs.display()), dir).unwrap();
        assert_eq!(p.program, abs);
        assert_eq!(terminal_command(&d, "nosuchterm", dir), None);
        assert_eq!(terminal_command(&d, "alacritty \"x", dir), None);
    }
}
