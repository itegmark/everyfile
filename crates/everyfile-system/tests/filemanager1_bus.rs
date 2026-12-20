//! The FileManager1 service on a private bus (TRD CLI-6, ROB-3).

mod common;

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use everyfile_system::filemanager1::{
    BUS_NAME, Connection, OBJECT_PATH, ask_to_quit, bus_at, claimants_on, hold, own_program,
    owner_on,
};
use everyfile_system::{Claim, FileManager1, FmRequest, HoldEnd};
use zbus::fdo::{RequestNameFlags, RequestNameReply};

const IFACE: &str = "org.freedesktop.FileManager1";

fn call(conn: &Connection, dest: &str, method: &str, uris: &[&str], id: &str) -> zbus::Result<()> {
    conn.call_method(Some(dest), OBJECT_PATH, Some(IFACE), method, &(uris, id))
        .map(|_| ())
}

#[test]
fn delivers_validated_requests() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    let fm = FileManager1::at_address(&bus.address, Claim::IfFree, move |r| {
        let _ = tx.send(r);
    })
    .unwrap();
    assert!(fm.name_acquired());
    let client = zbus::blocking::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .unwrap();
    let recv = || rx.recv_timeout(Duration::from_secs(5)).unwrap();

    call(
        &client,
        BUS_NAME,
        "ShowItems",
        &[
            "file:///tmp/a%20b.txt",
            "https://example.com/",
            "file://host/x",
        ],
        "token_1",
    )
    .unwrap();
    assert_eq!(
        recv(),
        FmRequest::ShowItems {
            paths: vec![PathBuf::from("/tmp/a b.txt")],
            startup_id: "token_1".into()
        }
    );

    call(
        &client,
        BUS_NAME,
        "ShowFolders",
        &["file:///srv"],
        "bad token\n",
    )
    .unwrap();
    assert_eq!(
        recv(),
        FmRequest::ShowFolders {
            paths: vec![PathBuf::from("/srv")],
            startup_id: String::new()
        }
    );

    call(
        &client,
        BUS_NAME,
        "ShowItemProperties",
        &["file:///etc/hosts"],
        "",
    )
    .unwrap();
    assert_eq!(
        recv(),
        FmRequest::ShowItemProperties {
            paths: vec![PathBuf::from("/etc/hosts")],
            startup_id: String::new()
        }
    );

    // Nothing usable: InvalidArgs, and nothing reaches the app.
    let err = call(&client, BUS_NAME, "ShowFolders", &["smb://nas/share"], "t").unwrap_err();
    assert!(err.to_string().contains("InvalidArgs"), "{err}");
    // Wrong argument types are refused by zbus before our code runs.
    assert!(
        client
            .call_method(
                Some(BUS_NAME),
                OBJECT_PATH,
                Some(IFACE),
                "ShowFolders",
                &(7u32,)
            )
            .is_err()
    );
    // Too many: capped.
    let many: Vec<String> = (0..1500).map(|i| format!("file:///f{i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    call(&client, BUS_NAME, "ShowItems", &many, "t").unwrap();
    assert_eq!(recv().paths().len(), 1000);
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn never_replaces_another_owner() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    // Another file manager holds the name and allows replacement; we must still not take it.
    let other = zbus::blocking::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .unwrap();
    let reply = other
        .request_name_with_flags(
            BUS_NAME,
            RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue,
        )
        .unwrap();
    assert_eq!(reply, RequestNameReply::PrimaryOwner);

    let (tx, rx) = mpsc::channel();
    let fm = FileManager1::at_address(&bus.address, Claim::IfFree, move |r| {
        let _ = tx.send(r);
    })
    .unwrap();
    assert!(!fm.name_acquired());
    let dbus = zbus::blocking::fdo::DBusProxy::new(&other).unwrap();
    let owner = dbus.get_name_owner(BUS_NAME.try_into().unwrap()).unwrap();
    assert_eq!(
        Some(owner.as_ref()),
        other.unique_name().map(|n| n.as_ref())
    );

    // Still served on our unique name.
    let ours = fm.connection().unique_name().unwrap().to_string();
    call(&other, &ours, "ShowFolders", &["file:///"], "").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap().paths(),
        &[PathBuf::from("/")]
    );
}

#[test]
fn gives_the_name_back_on_drop() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    let fm = FileManager1::at_address(&bus.address, Claim::IfFree, |_| {}).unwrap();
    assert!(fm.name_acquired());
    drop(fm);
    let next = zbus::blocking::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .unwrap();
    let reply = next
        .request_name_with_flags(BUS_NAME, RequestNameFlags::DoNotQueue.into())
        .unwrap();
    assert_eq!(reply, RequestNameReply::PrimaryOwner);
}

/// Waits until `f` holds, for at most five seconds.
fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// A stand-in for COSMIC's `cosmic-files-applet`, which takes the name at login. It asks
/// the way that program does: through zbus's connection builder, so with zbus's default
/// flags (`AllowReplacement | ReplaceExisting | DoNotQueue`). `None` when it is refused.
fn desktops_helper(address: &str) -> Option<Connection> {
    zbus::blocking::connection::Builder::address(address)
        .unwrap()
        .name(BUS_NAME)
        .unwrap()
        .build()
        .ok()
}

/// `RequestName` with the flags as a plain number (0: wait in the queue, do not allow
/// replacement, replace nobody), and the bus's reply code.
fn raw_request(conn: &Connection, flags: u32) -> u32 {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "RequestName",
        &(BUS_NAME, flags),
    )
    .unwrap()
    .body()
    .deserialize()
    .unwrap()
}

/// Gives the name up, as the bus does for a program that exits.
fn raw_release(conn: &Connection) {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "ReleaseName",
        &(BUS_NAME,),
    )
    .unwrap();
}

fn unique(conn: &Connection) -> String {
    conn.unique_name().unwrap().to_string()
}

fn queue(conn: &Connection) -> Vec<String> {
    claimants_on(conn).into_iter().map(|o| o.bus_name).collect()
}

#[test]
fn takes_the_name_from_an_owner_that_allows_replacement() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    // COSMIC's helper was first at login: it has the name.
    let desktop = desktops_helper(&bus.address).expect("the free name");
    assert_eq!(queue(&desktop), vec![unique(&desktop)]);

    let (tx, rx) = mpsc::channel();
    let fm = FileManager1::at_address(&bus.address, Claim::Replace, move |r| {
        let _ = tx.send(r);
    })
    .unwrap();
    assert!(fm.name_acquired() && fm.owns_name());
    let owner = owner_on(&desktop).unwrap();
    assert_eq!(owner.pid, std::process::id());
    assert_eq!(owner.program, own_program());
    assert_eq!(owner.bus_name, unique(fm.connection()));
    // The helper asked without queueing, so it is not waiting to get the name back.
    assert_eq!(queue(&desktop), vec![unique(fm.connection())]);

    // What other programs send to the well-known name now arrives here.
    call(&desktop, BUS_NAME, "ShowItems", &["file:///srv/x"], "").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        FmRequest::ShowItems {
            paths: vec![PathBuf::from("/srv/x")],
            startup_id: String::new()
        }
    );

    // The helper starts again (the session restarts it): it is refused, and stays refused
    // with every flag it could set.
    assert!(desktops_helper(&bus.address).is_none());
    assert_eq!(raw_request(&desktop, 7), 3, "Exists");
    assert!(fm.owns_name());
}

#[test]
fn first_at_login_keeps_the_name() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    // Started before the desktop's helper: the name is ours, and its request fails.
    let fm = FileManager1::at_address(&bus.address, Claim::Replace, |_| {}).unwrap();
    assert!(fm.name_acquired() && fm.owns_name());
    assert!(desktops_helper(&bus.address).is_none());
    assert!(fm.owns_name());
}

#[test]
fn waits_behind_an_owner_that_refuses_replacement() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    // A file manager that asked without `AllowReplacement` keeps the name.
    let other = bus_at(&bus.address).unwrap();
    assert_eq!(raw_request(&other, 0), 1, "PrimaryOwner");

    let (tx, rx) = mpsc::channel();
    let fm = FileManager1::at_address(&bus.address, Claim::Replace, move |r| {
        let _ = tx.send(r);
    })
    .unwrap();
    assert!(!fm.name_acquired() && !fm.owns_name());
    assert_eq!(queue(&other), vec![unique(&other), unique(fm.connection())]);
    // Still reachable on its unique name meanwhile.
    call(
        &other,
        &unique(fm.connection()),
        "ShowFolders",
        &["file:///"],
        "",
    )
    .unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap().paths(),
        &[PathBuf::from("/")]
    );

    // That file manager closes: the name comes to the one waiting, which then keeps it.
    raw_release(&other);
    assert!(eventually(|| fm.owns_name()));
    assert!(desktops_helper(&bus.address).is_none());
    assert_eq!(raw_request(&other, 2), 2, "InQueue: not replaced");
    assert!(fm.owns_name());

    // Dropping the service leaves nothing of it on the bus.
    raw_release(&other);
    drop(fm);
    assert!(eventually(|| owner_on(&other).is_none()));
}

#[test]
fn background_service_serves_until_asked_to_quit() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    let desktop = desktops_helper(&bus.address).expect("the free name");
    let me = own_program();
    assert!(!me.is_empty());

    let (tx, rx) = mpsc::channel();
    let service = {
        let (conn, me) = (bus_at(&bus.address).unwrap(), me.clone());
        std::thread::spawn(move || {
            hold(conn, &me, move |r| {
                let _ = tx.send(r);
            })
        })
    };
    assert!(eventually(|| {
        owner_on(&desktop).is_some_and(|o| o.bus_name != unique(&desktop))
    }));
    let holder = owner_on(&desktop).unwrap().bus_name;
    call(&desktop, BUS_NAME, "ShowFolders", &["file:///srv"], "tok").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        FmRequest::ShowFolders {
            paths: vec![PathBuf::from("/srv")],
            startup_id: "tok".into()
        }
    );

    // A second one started while the first serves steps aside and leaves the name alone.
    let second = hold(bus_at(&bus.address).unwrap(), &me, |_| {}).unwrap();
    assert_eq!(second, HoldEnd::AnotherServes);
    assert!(eventually(|| queue(&desktop) == vec![holder.clone()]));

    // Only services of the named program are asked; this one ends and frees the name.
    assert_eq!(ask_to_quit(&desktop, "some-other-file-manager"), 0);
    assert_eq!(owner_on(&desktop).unwrap().bus_name, holder);
    assert_eq!(ask_to_quit(&desktop, &me), 1);
    assert_eq!(service.join().unwrap().unwrap(), HoldEnd::Quit);
    assert!(eventually(|| owner_on(&desktop).is_none()));
}

#[test]
fn background_service_ends_with_the_bus() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    let probe = bus_at(&bus.address).unwrap();
    let service = {
        let conn = bus_at(&bus.address).unwrap();
        std::thread::spawn(move || hold(conn, &own_program(), |_| {}))
    };
    assert!(eventually(|| owner_on(&probe).is_some()));
    // The session ends: its bus goes away.
    drop(bus);
    assert_eq!(service.join().unwrap().unwrap(), HoldEnd::BusGone);
}
