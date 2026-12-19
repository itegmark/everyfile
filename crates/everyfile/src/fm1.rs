//! `org.freedesktop.FileManager1` (TRD CLI-6): other programs' "Show in folder" opens a
//! window here. The name is taken only when Everyfile is the user's file manager (its
//! service file is installed by Settings, CLI-4) or was started for it (`--dbus-service`),
//! and never from another owner.

use everyfile_desktop::Dirs;
use everyfile_system::filemanager1::{FileManager1, FmRequest};
use gpui_kit::*;

use crate::explorer::Launch;

struct Server(#[allow(dead_code)] FileManager1);
impl Global for Server {}

/// Serves FileManager1 when `started_for_it` or Everyfile is the default file manager.
pub fn start(started_for_it: bool, cx: &mut App) {
    let (tx, rx) = smol::channel::unbounded::<FmRequest>();
    let (server_tx, server_rx) = smol::channel::bounded::<FileManager1>(1);
    // Connecting to the session bus is a round trip: off the UI thread (ROB-1).
    std::thread::Builder::new()
        .name("everyfile-fm1".into())
        .spawn(move || {
            if !started_for_it && !everyfile_desktop::is_default_file_manager(&Dirs::from_env()) {
                return;
            }
            let send = move |r: FmRequest| {
                let _ = tx.try_send(r);
            };
            match FileManager1::session(send) {
                Ok(s) if s.name_acquired() => {
                    let _ = server_tx.send_blocking(s);
                }
                Ok(_) => log::info!("another program serves org.freedesktop.FileManager1"),
                Err(e) => log::warn!("cannot serve org.freedesktop.FileManager1: {e}"),
            }
        })
        .ok();
    cx.spawn(async move |cx| {
        if let Ok(server) = server_rx.recv().await {
            cx.update(|cx| cx.set_global(Server(server)));
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Ok(req) = rx.recv().await {
            let token = Some(req.startup_id().to_string()).filter(|t| !t.is_empty());
            let launch = match &req {
                FmRequest::ShowFolders { paths, .. } => Launch {
                    folders: paths.clone(),
                    ..Default::default()
                },
                // Items open their folder with them selected.
                FmRequest::ShowItems { paths, .. } => Launch {
                    select: paths.clone(),
                    ..Default::default()
                },
                FmRequest::ShowItemProperties { paths, .. } => Launch {
                    select: paths.clone(),
                    properties: true,
                    ..Default::default()
                },
            };
            cx.update(|cx| crate::instance::open_with_token(launch, token, cx));
        }
    })
    .detach();
}
