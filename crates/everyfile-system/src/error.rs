//! Errors of the system services, in words the app can show (TRD DEV-4).
//!
//! UDisks reports failures as D-Bus errors with a name such as
//! `org.freedesktop.UDisks2.Error.DeviceBusy` and a message written by the daemon. The
//! message is kept as it is; the name decides the kind, so the app can say "in use" or
//! "not allowed" without parsing text.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The file system is in use: some program has a file or folder open on it (UDisks'
    /// "target is busy"). `message` is UDisks' own text.
    Busy { message: String },
    /// Polkit refused the action.
    NotAuthorized { message: String },
    /// The user dismissed the password prompt, or the action was cancelled.
    Cancelled { message: String },
    /// The block device or drive no longer exists, or lacks the needed interface (it is
    /// not a file system, not a drive).
    NotFound { message: String },
    /// UDisks is not running or not installed.
    Unavailable { message: String },
    /// Any other error from the service, with its D-Bus error name and message.
    Failed { name: String, message: String },
    /// The bus could not be reached, or a reply was malformed.
    Bus { message: String },
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Sorts a D-Bus error by its name, and by UDisks' wording for busy file systems,
    /// which older UDisks versions report as a plain `Failed`.
    pub fn from_dbus(name: &str, message: &str) -> Error {
        let message = message.trim().to_string();
        let last = name.rsplit('.').next().unwrap_or("");
        let lower = message.to_ascii_lowercase();
        if last == "DeviceBusy"
            || lower.contains("target is busy")
            || lower.contains("device is busy")
        {
            return Error::Busy { message };
        }
        match (name, last) {
            (_, "NotAuthorizedDismissed" | "Cancelled") => Error::Cancelled { message },
            (_, "NotAuthorized" | "NotAuthorizedCanObtain")
            | ("org.freedesktop.DBus.Error.AccessDenied", _) => Error::NotAuthorized { message },
            (
                "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner",
                _,
            ) => Error::Unavailable { message },
            (
                "org.freedesktop.DBus.Error.UnknownObject"
                | "org.freedesktop.DBus.Error.UnknownInterface"
                | "org.freedesktop.DBus.Error.UnknownMethod",
                _,
            ) => Error::NotFound { message },
            _ => Error::Failed {
                name: name.to_string(),
                message,
            },
        }
    }

    /// One sentence for the user.
    pub fn message(&self) -> String {
        match self {
            Error::Busy { message } => format!(
                "The volume is in use. Close the files and programs that use it, then try again. ({message})"
            ),
            Error::NotAuthorized { message } => format!("Not allowed: {message}"),
            Error::Cancelled { .. } => "Cancelled.".to_string(),
            Error::NotFound { message } => format!("The device is gone: {message}"),
            Error::Unavailable { .. } => "The disk service (UDisks2) is not running.".to_string(),
            Error::Failed { message, .. } => message.clone(),
            Error::Bus { message } => format!("Could not talk to the system bus: {message}"),
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Error::Busy { .. })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for Error {}

impl From<zbus::Error> for Error {
    fn from(e: zbus::Error) -> Self {
        use zbus::DBusError;
        match e {
            zbus::Error::MethodError(name, detail, _) => {
                Error::from_dbus(name.as_str(), detail.as_deref().unwrap_or(""))
            }
            zbus::Error::FDO(e) => {
                Error::from_dbus(e.name().as_str(), e.description().unwrap_or(""))
            }
            other => Error::Bus {
                message: other.to_string(),
            },
        }
    }
}

impl From<zbus::fdo::Error> for Error {
    fn from(e: zbus::fdo::Error) -> Self {
        Error::from(zbus::Error::from(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_udisks_errors() {
        let busy = Error::from_dbus(
            "org.freedesktop.UDisks2.Error.DeviceBusy",
            "Error unmounting /dev/sdb1: target is busy",
        );
        assert!(busy.is_busy());
        assert!(busy.message().contains("in use"));
        assert!(busy.message().contains("target is busy"));
        // Older UDisks: plain Failed with the kernel's words.
        assert!(
            Error::from_dbus(
                "org.freedesktop.UDisks2.Error.Failed",
                "Error unmounting: umount: /run/media/a/X: target is busy."
            )
            .is_busy()
        );
        assert!(matches!(
            Error::from_dbus("org.freedesktop.UDisks2.Error.NotAuthorizedCanObtain", "no"),
            Error::NotAuthorized { .. }
        ));
        assert!(matches!(
            Error::from_dbus("org.freedesktop.UDisks2.Error.NotAuthorizedDismissed", "x"),
            Error::Cancelled { .. }
        ));
        assert!(matches!(
            Error::from_dbus("org.freedesktop.DBus.Error.ServiceUnknown", "x"),
            Error::Unavailable { .. }
        ));
        assert!(matches!(
            Error::from_dbus("org.freedesktop.DBus.Error.UnknownObject", "x"),
            Error::NotFound { .. }
        ));
        assert_eq!(
            Error::from_dbus("org.freedesktop.UDisks2.Error.Failed", " Oops "),
            Error::Failed {
                name: "org.freedesktop.UDisks2.Error.Failed".into(),
                message: "Oops".into()
            }
        );
        // Malformed names never panic.
        let _ = Error::from_dbus("", "");
        let _ = Error::from_dbus("....", "\u{0}");
    }
}
