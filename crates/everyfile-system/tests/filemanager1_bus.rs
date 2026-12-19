//! The FileManager1 service on a private bus (TRD CLI-6, ROB-3).

mod common;

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use everyfile_system::filemanager1::{BUS_NAME, OBJECT_PATH};
use everyfile_system::{FileManager1, FmRequest};
use zbus::blocking::Connection;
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
    let fm = FileManager1::at_address(&bus.address, move |r| {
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
    let fm = FileManager1::at_address(&bus.address, move |r| {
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
    let fm = FileManager1::at_address(&bus.address, |_| {}).unwrap();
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
