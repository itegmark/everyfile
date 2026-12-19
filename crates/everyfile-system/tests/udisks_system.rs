//! Read-only checks against the real UDisks2 on the system bus: only GetManagedObjects.
//! Nothing is mounted, unmounted, ejected or powered off. Skipped when there is no system
//! bus or no UDisks2.

use std::path::Path;

use everyfile_system::Udisks;

#[test]
fn lists_real_devices_read_only() {
    let client = match Udisks::system() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipped: no system bus ({e})");
            return;
        }
    };
    let blocks = match client.list() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("skipped: UDisks2 not reachable ({e})");
            return;
        }
    };
    for b in &blocks {
        assert!(b.object_path.starts_with("/org/freedesktop/UDisks2/"));
        assert!(b.mount_points.iter().all(|p| p.is_absolute()));
    }
    let drives = client.drives().unwrap();
    for b in blocks.iter().filter_map(|b| b.drive.as_ref()) {
        assert!(drives.iter().any(|d| d.object_path == b.object_path));
    }
    // "/" is either on a UDisks file system or not (a container); either way no error.
    client.block_for_mount_point(Path::new("/")).unwrap();
    eprintln!("{} file systems, {} drives", blocks.len(), drives.len());
}
