//! A systemd scope of its own for a program the app started (TRD CLI-6).
//!
//! A started program lives in its starter's control group, and systemd ends what is left
//! in a unit's group when the unit stops. So a window opened by the background service
//! would close with that service, and the service started from a window would end with
//! the window's unit. Moving the new process into a transient scope, as desktops do for
//! the apps they launch, separates the two. Where systemd is not on the bus the call fails
//! and the process stays where it was.

use zbus::blocking::Connection;
use zbus::zvariant::Value;

use crate::error::Result;

/// The unit name desktops give a launched app: `app-<app id>-<pid>.scope`. `app_id` must
/// hold only letters, digits and dots (no escaping is done).
pub fn app_scope_name(app_id: &str, pid: u32) -> String {
    format!("app-{app_id}-{pid}.scope")
}

/// Asks the user's systemd, over `conn` (the session bus), to put process `pid` into a new
/// scope named `unit` under `app.slice`. The scope is removed when the process ends.
pub fn move_to_scope(conn: &Connection, pid: u32, unit: &str, description: &str) -> Result<()> {
    let properties: Vec<(&str, Value<'_>)> = vec![
        ("Description", Value::from(description)),
        ("PIDs", Value::from(vec![pid])),
        ("CollectMode", Value::from("inactive-or-failed")),
        ("Slice", Value::from("app.slice")),
    ];
    let auxiliary: Vec<(&str, Vec<(&str, Value<'_>)>)> = Vec::new();
    conn.call_method(
        Some("org.freedesktop.systemd1"),
        "/org/freedesktop/systemd1",
        Some("org.freedesktop.systemd1.Manager"),
        "StartTransientUnit",
        &(unit, "fail", properties, auxiliary),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_scope_as_desktops_do() {
        assert_eq!(
            app_scope_name("io.github.itegmark.Everyfile", 4242),
            "app-io.github.itegmark.Everyfile-4242.scope"
        );
    }
}
