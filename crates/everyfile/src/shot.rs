//! Development aid, built only with `--features screenshot` (TRD TEST-6): with
//! `EVERYFILE_SCREENSHOT=out.png` the window is rendered off screen, once the index is
//! ready and the views have settled, and saved as a PNG. `EVERYFILE_SCREENSHOT_SIZE`
//! (default `1280x800`) sets the size. `scripts/screenshot.sh` prepares a demo home, so no
//! real folder or file name appears in a picture (TRD APP-8).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::explorer::{Explorer, Launch};
use crate::services::{IndexHub, IndexState};

/// Whether this run is a screenshot (the navigation pane then shows a stand-in device).
pub fn active() -> bool {
    std::env::var_os("EVERYFILE_SCREENSHOT").is_some()
}

pub fn run(out: PathBuf, launch: Launch) {
    let (w, h) = std::env::var("EVERYFILE_SCREENSHOT_SIZE")
        .ok()
        .and_then(|s| {
            let (a, b) = s.split_once('x')?;
            Some((a.parse::<f32>().ok()?, b.parse::<f32>().ok()?))
        })
        .unwrap_or((1280., 800.));
    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("sans-serif")),
        Arc::new(crate::assets::AppAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.allow_parking();
    cx.update(|cx| {
        crate::window::init_app(false, cx);
        // Dialogs settle on their first frame instead of animating on the off-screen clock.
        cx.set_reduce_motion(true);
    });
    let explorer: std::rc::Rc<std::cell::RefCell<Option<Entity<Explorer>>>> = Default::default();
    let slot = explorer.clone();
    let window = cx
        .open_window(size(px(w), px(h)), move |window, cx| {
            let view = cx.new(|cx| Explorer::new(launch, window, cx));
            *slot.borrow_mut() = Some(view.clone());
            cx.new(|cx| gpui_kit::component::Root::new(view, window, cx))
        })
        .expect("could not open the off-screen window");

    // Let the index build and the folder reads arrive; they run on real threads.
    let started = Instant::now();
    let mut ready_since: Option<Instant> = None;
    while started.elapsed() < Duration::from_secs(30) {
        cx.run_until_parked();
        let ready = cx.update(|cx| IndexHub::global(cx).read(cx).state == IndexState::Ready);
        if ready {
            let since = *ready_since.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_millis(600) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    // EVERYFILE_SCREENSHOT_DO puts the window in a state worth seeing (M2's views).
    if let (Some(what), Some(e)) = (
        std::env::var("EVERYFILE_SCREENSHOT_DO")
            .ok()
            .filter(|w| !w.is_empty()),
        explorer.borrow().clone(),
    ) {
        let home = everyfile_fs::places::home();
        let _ = cx.update_window(window.into(), |_, window, cx| {
            e.update(cx, |e, cx| act(e, &what, &home, window, cx))
        });
        let until = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < until {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(30));
        }
        if what == "rename" {
            // Selecting the stem needs the input laid out once.
            let _ = cx.update_window(window.into(), |_, window, cx| {
                e.update(cx, |e, cx| {
                    if let Some(p) = e.selected_paths().first().cloned() {
                        e.begin_rename(p, false, window, cx);
                    }
                })
            });
            cx.run_until_parked();
        }
    }
    // Let anything still animating finish on the off-screen clock.
    for _ in 0..10 {
        cx.advance_clock(Duration::from_millis(100));
        cx.update(|cx| cx.refresh_windows());
        cx.run_until_parked();
    }
    match cx.capture_screenshot(window.into()) {
        Ok(img) => {
            if let Err(e) = img.save(&out) {
                eprintln!("everyfile: screenshot: {e}");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("everyfile: screenshot: {e}");
            std::process::exit(1);
        }
    }
    std::process::exit(0);
}

/// Puts the window in the state named by `EVERYFILE_SCREENSHOT_DO`.
fn act(
    e: &mut Explorer,
    what: &str,
    home: &std::path::Path,
    window: &mut Window,
    cx: &mut Context<Explorer>,
) {
    use everyfile_fs::ops::Job;

    use crate::jobs::Then;
    use crate::model::history::Location;
    let select = |e: &mut Explorer, name: &str| {
        let ix = e.active;
        let tab = &mut e.tabs[ix];
        if let Some(r) = (0..tab.rows.len()).find(|&r| tab.rows.view(r).name == name) {
            tab.sel.select_only(r);
        }
    };
    match what {
        "trash" => e.navigate(Location::Trash, window, cx),
        "rename" => select(e, "Meeting notes.md"),
        "properties" => {
            select(e, "Contracts");
            e.show_properties(window, cx);
        }
        "properties-file" => {
            select(e, "Meeting notes.md");
            e.show_properties(window, cx);
        }
        "conflict" => e.start_job(
            Job::Copy {
                sources: vec![home.join("Documents/Meeting notes.md")],
                dest: home.join("Documents/Letters"),
            },
            Then::Nothing,
            window,
            cx,
        ),
        "progress" => {
            e.start_job(
                Job::Copy {
                    sources: vec![home.join("Videos/trip.mp4"), home.join("Music/Album")],
                    dest: home.join("Desktop"),
                },
                Then::Nothing,
                window,
                cx,
            );
            // Paused straight away, so the picture shows it part done.
            let hub = e.jobs.clone();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                hub.update(cx, |h, cx| {
                    let ids: Vec<u64> = h.jobs.iter().map(|j| j.id).collect();
                    for id in ids {
                        h.toggle_pause(id, cx);
                    }
                });
            })
            .detach();
        }
        "group" => e.set_group_by(crate::model::groups::GroupBy::Type, cx),
        "group-date" => e.set_group_by(crate::model::groups::GroupBy::Modified, cx),
        "devices" => crate::dialogs::devices(e, window, cx),
        "settings" => crate::dialogs::settings(e, window, cx),
        "extract" => {
            select(e, "archive-2026.zip");
            e.extract(home.join("Downloads/archive-2026.zip"), false, window, cx);
        }
        _ => eprintln!("everyfile: screenshot: unknown EVERYFILE_SCREENSHOT_DO {what}"),
    }
}
