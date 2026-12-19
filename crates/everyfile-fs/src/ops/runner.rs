//! How each job is carried out. See the module documentation of [`super`].

use super::*;

impl Runner<'_> {
    pub(super) fn job(&mut self, job: Job, out: &mut Outcome) -> Res<()> {
        match job {
            Job::Copy { sources, dest } => self.copy_or_move(&sources, &dest, false, out),
            Job::Move { sources, dest } => self.copy_or_move(&sources, &dest, true, out),
            Job::Link { sources, dest } => self.link(&sources, &dest, out),
            Job::Rename { path, name } => self.rename(&path, &name, out),
            Job::NewFolder { dir, name } => self.new_item(&dir, &name, true, None, out),
            Job::NewFile {
                dir,
                name,
                template,
            } => self.new_item(&dir, &name, false, template.as_deref(), out),
            Job::Trash { items } => self.trash_items(&items, out),
            Job::Delete { items } => self.delete(&items, out),
            Job::Restore { items } => self.restore(&items, out),
            Job::Erase { items } => self.erase(&items),
            Job::Undo { record } => self.undo(record, out),
            Job::Compress {
                sources,
                dest,
                format,
            } => self.compress(&sources, &dest, format, out),
            Job::Extract {
                archive,
                dir,
                new_folder,
            } => self.extract(&archive, &dir, new_folder.as_deref(), out),
        }
    }

    // -----------------------------------------------------------------------------------
    // Asking
    // -----------------------------------------------------------------------------------

    /// Waits while paused; stops when cancelled; asks once about free space when the
    /// count has finished (OPS-3).
    pub(super) fn checkpoint(&mut self) -> Res<()> {
        if !self.control.proceed() {
            return Err(Stop);
        }
        if !self.space_checked && self.progress.counted.load(Ordering::Relaxed) {
            self.space_checked = true;
            if let Some(dest) = self.space_dest.clone() {
                let need = self
                    .progress
                    .bytes_total
                    .load(Ordering::Relaxed)
                    .saturating_sub(self.progress.bytes_done.load(Ordering::Relaxed));
                if let Ok((free, _)) = crate::devices::space(&dest)
                    && need > free
                {
                    let reply = (self.ask)(Question::NoSpace {
                        dest,
                        needed: need,
                        free,
                    });
                    if reply.answer != Answer::Continue {
                        return Err(Stop);
                    }
                }
            }
        }
        Ok(())
    }

    fn fail(&mut self, path: &Path, action: &'static str, e: &io::Error) -> Res<Next> {
        if sys::is_cancelled(e) || self.control.is_cancelled() {
            return Err(Stop);
        }
        self.fail_msg(path, action, describe(e), classify(e))
    }

    fn fail_msg(
        &mut self,
        path: &Path,
        action: &'static str,
        message: String,
        class: ErrorClass,
    ) -> Res<Next> {
        if self.skip_classes.contains(&class) {
            return Ok(Next::Skip);
        }
        let reply = (self.ask)(Question::Error {
            path: path.to_path_buf(),
            action,
            message,
            class,
        });
        match reply.answer {
            Answer::Retry => Ok(Next::Retry),
            Answer::SkipAll => {
                self.skip_classes.insert(class);
                Ok(Next::Skip)
            }
            Answer::Cancel => Err(Stop),
            _ => Ok(Next::Skip),
        }
    }

    /// Runs `f` until it succeeds or the user skips (`None`) or cancels.
    fn attempt<T>(
        &mut self,
        path: &Path,
        action: &'static str,
        mut f: impl FnMut() -> io::Result<T>,
    ) -> Res<Option<T>> {
        loop {
            match f() {
                Ok(v) => return Ok(Some(v)),
                Err(e) => match self.fail(path, action, &e)? {
                    Next::Retry => continue,
                    Next::Skip => return Ok(None),
                },
            }
        }
    }

    /// A note reported once per job (OPS-20: links and permissions a drive cannot store).
    fn warn_once(&mut self, key: &'static str, text: &str) {
        if self.warned.insert(key) {
            self.warnings.push(text.to_string());
        }
    }

    /// What to do about the name `dname` in `ddir` (OPS-4).
    #[allow(clippy::too_many_arguments)]
    fn resolve(
        &mut self,
        st: &rustix::fs::Stat,
        src: &Path,
        ddir: BorrowedFd<'_>,
        dname: &[u8],
        ddir_path: &Path,
        copying: bool,
        merge_ok: bool,
    ) -> Res<Decision> {
        let dpath = sys::path_of(ddir_path, dname);
        let Ok(cd) = sys::cstr(dname) else {
            return Ok(Decision::Skip);
        };
        let dst = loop {
            match sys::lstat_at(ddir, &cd) {
                Ok(d) => break d,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(Decision::Fresh(dname.to_vec()));
                }
                Err(e) => match self.fail(&dpath, "check", &e)? {
                    Next::Retry => continue,
                    Next::Skip => return Ok(Decision::Skip),
                },
            }
        };
        let src_dir = sys::is_dir(st);
        if dst.st_dev == st.st_dev && dst.st_ino == st.st_ino {
            // The item onto itself: a copy into its own folder keeps both, as in Windows;
            // a move there does nothing.
            return Ok(if copying {
                Decision::Fresh(self.unique(ddir, dname, src_dir))
            } else {
                Decision::Skip
            });
        }
        let dst_dir = sys::is_dir(&dst);
        if src_dir && dst_dir && merge_ok {
            return Ok(Decision::Merge);
        }
        // A link that points at the item it would replace would leave a link to itself.
        let links_to_dest = {
            use std::os::unix::fs::MetadataExt;
            sys::file_type(st) == FileType::Symlink
                && std::fs::metadata(src)
                    .is_ok_and(|m| m.dev() == dst.st_dev && m.ino() == dst.st_ino)
        };
        let replace_allowed = !src_dir && !dst_dir && !links_to_dest;
        let answer = match self.conflict_all {
            Some(a) if a != Answer::Replace || replace_allowed => a,
            _ => {
                let reply = (self.ask)(Question::Conflict {
                    source: src.to_path_buf(),
                    dest: dpath,
                    source_info: Brief::of(st),
                    dest_info: Brief::of(&dst),
                    replace_allowed,
                });
                if reply.for_all {
                    self.conflict_all = Some(reply.answer);
                }
                reply.answer
            }
        };
        match answer {
            Answer::Replace if replace_allowed => Ok(Decision::Replace),
            Answer::KeepBoth | Answer::Replace => {
                Ok(Decision::Fresh(self.unique(ddir, dname, src_dir)))
            }
            Answer::Cancel => Err(Stop),
            _ => Ok(Decision::Skip),
        }
    }

    /// `name (2).ext`, `name (3).ext`, … whichever is free.
    fn unique(&self, ddir: BorrowedFd<'_>, name: &[u8], is_dir: bool) -> Vec<u8> {
        (2u32..)
            .map(|n| names::numbered(name, n, is_dir))
            .find(|c| {
                sys::cstr(c).is_ok_and(|cc| {
                    matches!(sys::lstat_at(ddir, &cc), Err(e) if e.kind() == io::ErrorKind::NotFound)
                })
            })
            .expect("numbers are unbounded")
    }

    // -----------------------------------------------------------------------------------
    // Copy and move
    // -----------------------------------------------------------------------------------

    fn copy_or_move(
        &mut self,
        sources: &[PathBuf],
        dest: &Path,
        is_move: bool,
        out: &mut Outcome,
    ) -> Res<()> {
        if let Some(msg) = into_itself(sources, dest) {
            out.refused = Some(msg);
            return Ok(());
        }
        let Some(dfd) = self.attempt(dest, "open", || sys::open_dir(dest))? else {
            return Ok(());
        };
        self.limits = Limits::of_fs_type(rustix::fs::fstatfs(&dfd).map(|s| s.f_type).unwrap_or(0));
        self.space_dest = Some(dest.to_path_buf());
        out.dirs.push(dest.to_path_buf());
        for src in sources {
            self.checkpoint()?;
            let Ok((parent, name)) = sys::split(src) else {
                continue;
            };
            if is_move {
                out.dirs.push(parent.to_path_buf());
            }
            let Some(sfd) = self.attempt(src, "open", || sys::open_dir(parent))? else {
                continue;
            };
            let placed = if is_move {
                self.move_entry(sfd.as_fd(), name, src, dfd.as_fd(), dest, name)?
            } else {
                let mut pending = Vec::new();
                self.transfer(
                    sfd.as_fd(),
                    name,
                    src,
                    dfd.as_fd(),
                    dest,
                    name,
                    Way::Copy,
                    &mut pending,
                )?
            };
            if let Placed::Done(p) | Placed::Partial(p) = placed {
                out.results.push(p);
            }
        }
        // OPS-22: on a removable drive, done means flushed.
        if on_removable(dest) {
            self.progress.set_current(dest);
            let _ = rustix::fs::syncfs(&dfd);
        }
        Ok(())
    }

    /// Copies one item (Way::Copy), or moves it across file systems (Way::MoveAcross,
    /// where file sources are deleted later by [`Runner::flush`]).
    #[allow(clippy::too_many_arguments)]
    fn transfer(
        &mut self,
        sdir: BorrowedFd<'_>,
        sname: &[u8],
        spath: &Path,
        ddir: BorrowedFd<'_>,
        ddir_path: &Path,
        dname: &[u8],
        mode: Way,
        pending: &mut Vec<Pending>,
    ) -> Res<Placed> {
        self.checkpoint()?;
        self.progress.set_current(spath);
        let Ok(cs) = sys::cstr(sname) else {
            return Ok(Placed::Skipped);
        };
        let Some(st) = self.attempt(spath, "read", || sys::lstat_at(sdir, &cs))? else {
            self.progress.item();
            return Ok(Placed::Skipped);
        };
        let ft = sys::file_type(&st);
        let size = st.st_size as u64;
        let skip_bytes = |r: &Self| {
            if ft == FileType::RegularFile {
                r.progress.bytes_done.fetch_add(size, Ordering::Relaxed);
            }
            r.progress.item();
        };
        if !matches!(
            ft,
            FileType::Directory | FileType::RegularFile | FileType::Symlink | FileType::Fifo
        ) {
            self.warn_once(
                "special",
                "Sockets and device files were skipped; they cannot be copied.",
            );
            self.progress.item();
            return Ok(Placed::Skipped);
        }
        // OPS-20: what the destination cannot store, before writing it.
        let limit = self.limits.name_problem(dname).or_else(|| {
            (ft == FileType::RegularFile)
                .then(|| self.limits.size_problem(size))
                .flatten()
        });
        if let Some(msg) = limit {
            self.fail_msg(spath, "copy", msg, ErrorClass::NotAllowed)?;
            skip_bytes(self);
            return Ok(Placed::Skipped);
        }
        let decision = self.resolve(&st, spath, ddir, dname, ddir_path, mode == Way::Copy, true)?;
        let (name, replace) = match decision {
            Decision::Fresh(n) => (n, false),
            Decision::Replace => (dname.to_vec(), true),
            Decision::Skip => {
                skip_bytes(self);
                return Ok(Placed::Skipped);
            }
            Decision::Merge => {
                let dpath = sys::path_of(ddir_path, dname);
                let Ok(cd) = sys::cstr(dname) else {
                    return Ok(Placed::Skipped);
                };
                let all = self.fill_dir(sdir, &cs, spath, &st, ddir, &cd, &dpath, mode, false)?;
                self.progress.item();
                if mode == Way::MoveAcross {
                    if all && rustix::fs::unlinkat(sdir, &cs, AtFlags::REMOVEDIR).is_ok() {
                        self.steps.push(Step::Uncreated {
                            path: spath.to_path_buf(),
                            dir: true,
                        });
                        return Ok(Placed::Done(dpath));
                    }
                    return Ok(Placed::Partial(dpath));
                }
                return Ok(Placed::Done(dpath));
            }
        };
        let dpath = sys::path_of(ddir_path, &name);
        let Ok(cd) = sys::cstr(&name) else {
            return Ok(Placed::Skipped);
        };
        let durable = mode == Way::MoveAcross;
        if durable && ft == FileType::Directory && sys::is_mount_point(sdir, &cs) {
            self.mounted_inside();
            self.progress.item();
            return Ok(Placed::Skipped);
        }
        match ft {
            FileType::Directory => {
                let made = self.attempt(&dpath, "create", || {
                    Ok(rustix::fs::mkdirat(ddir, &cd, Mode::from_raw_mode(0o700))?)
                })?;
                if made.is_none() {
                    self.progress.item();
                    return Ok(Placed::Skipped);
                }
                // OPS-11: the new folder's entry must be on disk before any original goes.
                let parent_synced = !durable || rustix::fs::fsync(ddir).is_ok();
                let mark = self.steps.len();
                let all = self.fill_dir(sdir, &cs, spath, &st, ddir, &cd, &dpath, mode, true);
                self.progress.item();
                let all = match all {
                    Ok(a) => a,
                    Err(Stop) => {
                        // Keep what was done undoable: the folder was made by this job.
                        match mode {
                            Way::Copy => {
                                self.steps.truncate(mark);
                                self.steps.push(Step::Copied {
                                    from: spath.to_path_buf(),
                                    to: dpath.clone(),
                                    stamp: None,
                                });
                            }
                            // Sources already deleted are in the steps since `mark`: undo
                            // moves them back, then removes the folder.
                            Way::MoveAcross => self.steps.insert(
                                mark,
                                Step::Created {
                                    path: dpath.clone(),
                                    dir: true,
                                    stamp: None,
                                },
                            ),
                        }
                        return Err(Stop);
                    }
                };
                match mode {
                    Way::Copy => {
                        self.steps.truncate(mark);
                        self.steps.push(Step::Copied {
                            from: spath.to_path_buf(),
                            to: dpath.clone(),
                            stamp: None,
                        });
                        Ok(Placed::Done(dpath))
                    }
                    Way::MoveAcross => {
                        if all
                            && parent_synced
                            && rustix::fs::unlinkat(sdir, &cs, AtFlags::REMOVEDIR).is_ok()
                        {
                            self.steps.truncate(mark);
                            self.steps.push(Step::Moved {
                                from: spath.to_path_buf(),
                                to: dpath.clone(),
                                stamp: None,
                            });
                            Ok(Placed::Done(dpath))
                        } else {
                            self.steps.insert(
                                mark,
                                Step::Created {
                                    path: dpath.clone(),
                                    dir: true,
                                    stamp: None,
                                },
                            );
                            Ok(Placed::Partial(dpath))
                        }
                    }
                }
            }
            FileType::RegularFile => {
                let copied = self.copy_file(sdir, &cs, spath, size, ddir, &cd, replace, durable)?;
                self.progress.item();
                let Some(ident) = copied else {
                    return Ok(Placed::Skipped);
                };
                self.placed_leaf(mode, cs, spath, &dpath, replace, ident, pending);
                Ok(Placed::Done(dpath))
            }
            _ => {
                let made = self.attempt(&dpath, "create", || {
                    make_special(sdir, &cs, &st, ddir, &cd, replace)
                })?;
                self.progress.item();
                match made {
                    None => Ok(Placed::Skipped),
                    Some(false) => {
                        self.warn_once(
                            "links",
                            "This drive cannot store symbolic links; links were skipped.",
                        );
                        Ok(Placed::Skipped)
                    }
                    Some(true) => {
                        self.placed_leaf(
                            mode,
                            cs,
                            spath,
                            &dpath,
                            replace,
                            sys::Ident::of(&st),
                            pending,
                        );
                        Ok(Placed::Done(dpath))
                    }
                }
            }
        }
    }

    fn mounted_inside(&mut self) {
        self.warn_once(
            "mounted",
            "Drives mounted inside the moved folders were left where they are.",
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn placed_leaf(
        &mut self,
        mode: Way,
        name: CString,
        from: &Path,
        to: &Path,
        replace: bool,
        ident: sys::Ident,
        pending: &mut Vec<Pending>,
    ) {
        match mode {
            // A replaced file cannot be undone (OPS-13), so it gets no step.
            Way::Copy if !replace => self.steps.push(Step::Copied {
                from: from.to_path_buf(),
                to: to.to_path_buf(),
                stamp: None,
            }),
            Way::Copy => {}
            Way::MoveAcross => pending.push(Pending {
                name,
                from: from.to_path_buf(),
                to: to.to_path_buf(),
                ident,
            }),
        }
    }

    /// Copies the contents of folder `cs` in `sdir` into folder `cd` in `ddir`; a `fresh`
    /// folder then gets the source's permissions, attributes and times. True when every
    /// item was done completely.
    #[allow(clippy::too_many_arguments)]
    fn fill_dir(
        &mut self,
        sdir: BorrowedFd<'_>,
        cs: &CStr,
        spath: &Path,
        st: &rustix::fs::Stat,
        ddir: BorrowedFd<'_>,
        cd: &CStr,
        dpath: &Path,
        mode: Way,
        fresh: bool,
    ) -> Res<bool> {
        let Some(sfd) = self.attempt(spath, "open", || sys::open_dir_at(sdir, cs))? else {
            return Ok(false);
        };
        if mode == Way::MoveAcross
            && matches!((sys::mount_of(sdir), sys::mount_of(sfd.as_fd())), (Some(a), Some(b)) if a != b)
        {
            self.mounted_inside();
            return Ok(false);
        }
        let Some(dfd) = self.attempt(dpath, "open", || sys::open_dir_at(ddir, cd))? else {
            return Ok(false);
        };
        let Some(names) = self.attempt(spath, "read", || sys::read_names(sfd.as_fd()))? else {
            return Ok(false);
        };
        let mut all = true;
        let mut pending = Vec::new();
        for n in &names {
            let child = sys::path_of(spath, n.as_bytes());
            match self.transfer(
                sfd.as_fd(),
                n.as_bytes(),
                &child,
                dfd.as_fd(),
                dpath,
                n.as_bytes(),
                mode,
                &mut pending,
            ) {
                Ok(Placed::Done(_)) => {}
                Ok(_) => all = false,
                Err(Stop) => {
                    self.flush(sfd.as_fd(), dfd.as_fd(), &mut pending);
                    return Err(Stop);
                }
            }
            // Sources are deleted in small batches, soon after they are copied.
            if pending.len() >= FLUSH_BATCH {
                all &= self.flush(sfd.as_fd(), dfd.as_fd(), &mut pending);
            }
        }
        all &= self.flush(sfd.as_fd(), dfd.as_fd(), &mut pending);
        if fresh {
            if rustix::fs::fchmod(&dfd, sys::safe_mode(st)).is_err() {
                self.warn_once("mode", "Permissions could not be kept on this drive.");
            }
            if let Ok(s) = sys::open_dir_at(sdir, cs)
                && !sys::copy_xattrs(s.as_fd(), dfd.as_fd())
            {
                self.warn_once(
                    "xattr",
                    "Some extended attributes or ACLs could not be kept.",
                );
            }
            let _ = rustix::fs::futimens(&dfd, &sys::times_of(st));
            // A folder whose own entries are not known to be on disk keeps its original.
            if mode == Way::MoveAcross && rustix::fs::fsync(&dfd).is_err() {
                all = false;
            }
        }
        Ok(all)
    }

    /// OPS-11: flushes the destination folder, then deletes the sources whose copies are in
    /// it. True when every source was deleted.
    fn flush(
        &mut self,
        sdir: BorrowedFd<'_>,
        ddir: BorrowedFd<'_>,
        pending: &mut Vec<Pending>,
    ) -> bool {
        if pending.is_empty() {
            return true;
        }
        let synced = rustix::fs::fsync(ddir).is_ok();
        let mut all = true;
        // An edit saved since the copy was made must not be deleted (OPS-11). All are
        // checked before any is deleted: deleting one hard link changes the others' ctime.
        let same: Vec<bool> = pending
            .iter()
            .map(|p| sys::lstat_at(sdir, &p.name).is_ok_and(|st| sys::Ident::of(&st) == p.ident))
            .collect();
        for (p, same) in pending.drain(..).zip(same) {
            if !same {
                all = false;
                self.warn_once(
                    "changed",
                    "Some originals changed while they were being moved; both versions were kept.",
                );
                self.steps.push(Step::Copied {
                    from: p.from,
                    to: p.to,
                    stamp: None,
                });
                continue;
            }
            if synced && rustix::fs::unlinkat(sdir, &p.name, AtFlags::empty()).is_ok() {
                self.steps.push(Step::Moved {
                    from: p.from,
                    to: p.to,
                    stamp: None,
                });
            } else {
                all = false;
                self.warn_once(
                    "unlink",
                    "Some originals could not be removed after moving; they were copied instead.",
                );
                self.steps.push(Step::Copied {
                    from: p.from,
                    to: p.to,
                    stamp: None,
                });
            }
        }
        all
    }

    /// One regular file, through a temporary file placed when complete (OPS-6, OPS-7).
    /// False when skipped.
    #[allow(clippy::too_many_arguments)]
    fn copy_file(
        &mut self,
        sdir: BorrowedFd<'_>,
        cs: &CStr,
        spath: &Path,
        size: u64,
        ddir: BorrowedFd<'_>,
        cd: &CStr,
        replace: bool,
        durable: bool,
    ) -> Res<Option<sys::Ident>> {
        let (progress, control) = (self.progress, self.control);
        loop {
            let done = std::cell::Cell::new(0u64);
            let r = (|| -> io::Result<(bool, bool, sys::Ident)> {
                // NONBLOCK: a FIFO swapped in meanwhile must not hang the job.
                let fd = rustix::fs::openat(
                    sdir,
                    cs,
                    OFlags::RDONLY
                        | OFlags::NOFOLLOW
                        | OFlags::NOCTTY
                        | OFlags::CLOEXEC
                        | OFlags::NONBLOCK,
                    Mode::empty(),
                )?;
                let src = File::from(fd);
                let st = rustix::fs::fstat(&src)?;
                if sys::file_type(&st) != FileType::RegularFile {
                    return Err(io::Error::other("it changed while it was being copied"));
                }
                let tmp = sys::TempFile::create(ddir)?;
                sys::copy_data(&src, &tmp.file, st.st_size as u64, &mut |n| {
                    progress.bytes_done.fetch_add(n, Ordering::Relaxed);
                    done.set(done.get() + n);
                    if control.proceed() {
                        Ok(())
                    } else {
                        Err(sys::cancelled())
                    }
                })?;
                let mode_ok = rustix::fs::fchmod(&tmp.file, sys::safe_mode(&st)).is_ok();
                let attrs_ok = sys::copy_xattrs(src.as_fd(), tmp.file.as_fd());
                let _ = rustix::fs::futimens(&tmp.file, &sys::times_of(&st));
                if durable || replace {
                    rustix::fs::fsync(&tmp.file)?;
                }
                tmp.place(cd, replace)?;
                Ok((mode_ok, attrs_ok, sys::Ident::of(&st)))
            })();
            match r {
                Ok((mode_ok, attrs_ok, ident)) => {
                    if !mode_ok {
                        self.warn_once("mode", "Permissions could not be kept on this drive.");
                    }
                    if !attrs_ok {
                        self.warn_once(
                            "xattr",
                            "Some extended attributes or ACLs could not be kept.",
                        );
                    }
                    return Ok(Some(ident));
                }
                Err(e) => {
                    progress.bytes_done.fetch_sub(done.get(), Ordering::Relaxed);
                    if sys::is_cancelled(&e) {
                        return Err(Stop);
                    }
                    match self.fail(spath, "copy", &e)? {
                        Next::Retry => continue,
                        Next::Skip => {
                            progress.bytes_done.fetch_add(size, Ordering::Relaxed);
                            return Ok(None);
                        }
                    }
                }
            }
        }
    }

    /// Moves one item: a rename where possible, else copy, flush and delete (OPS-11).
    fn move_entry(
        &mut self,
        sdir: BorrowedFd<'_>,
        sname: &[u8],
        spath: &Path,
        ddir: BorrowedFd<'_>,
        ddir_path: &Path,
        dname: &[u8],
    ) -> Res<Placed> {
        self.checkpoint()?;
        self.progress.set_current(spath);
        let Ok(cs) = sys::cstr(sname) else {
            return Ok(Placed::Skipped);
        };
        if let Some(msg) = self.limits.name_problem(dname) {
            self.fail_msg(spath, "move", msg, ErrorClass::NotAllowed)?;
            self.progress.item();
            return Ok(Placed::Skipped);
        }
        let mut name = dname.to_vec();
        loop {
            let Ok(cd) = sys::cstr(&name) else {
                return Ok(Placed::Skipped);
            };
            let dpath = sys::path_of(ddir_path, &name);
            match sys::rename_noreplace(sdir, &cs, ddir, &cd) {
                Ok(()) => {
                    self.steps.push(Step::Moved {
                        from: spath.to_path_buf(),
                        to: dpath.clone(),
                        stamp: None,
                    });
                    self.progress.item();
                    return Ok(Placed::Done(dpath));
                }
                Err(e) if sys::is_errno(&e, Errno::EXIST) || sys::is_errno(&e, Errno::NOTEMPTY) => {
                    let Some(st) = self.attempt(spath, "read", || sys::lstat_at(sdir, &cs))? else {
                        return Ok(Placed::Skipped);
                    };
                    match self.resolve(&st, spath, ddir, &name, ddir_path, false, true)? {
                        Decision::Fresh(n) => name = n,
                        Decision::Skip => {
                            self.progress.item();
                            return Ok(Placed::Skipped);
                        }
                        Decision::Replace => {
                            let done = self.attempt(spath, "move", || {
                                Ok(rustix::fs::renameat(sdir, &cs, ddir, &cd)?)
                            })?;
                            self.progress.item();
                            if done.is_none() {
                                return Ok(Placed::Skipped);
                            }
                            self.steps.push(Step::Moved {
                                from: spath.to_path_buf(),
                                to: dpath.clone(),
                                stamp: None,
                            });
                            return Ok(Placed::Done(dpath));
                        }
                        Decision::Merge => {
                            return self.merge_move(sdir, &cs, spath, ddir, ddir_path, &name);
                        }
                    }
                }
                Err(e) if sys::is_errno(&e, Errno::XDEV) => {
                    let mut pending = Vec::new();
                    let placed = self.transfer(
                        sdir,
                        sname,
                        spath,
                        ddir,
                        ddir_path,
                        &name,
                        Way::MoveAcross,
                        &mut pending,
                    );
                    let all = self.flush(sdir, ddir, &mut pending);
                    return Ok(match placed? {
                        Placed::Done(p) if !all => Placed::Partial(p),
                        p => p,
                    });
                }
                Err(e) => match self.fail(spath, "move", &e)? {
                    Next::Retry => continue,
                    Next::Skip => {
                        self.progress.item();
                        return Ok(Placed::Skipped);
                    }
                },
            }
        }
    }

    /// Moves the contents of a folder into an existing folder of the same name, then
    /// removes the emptied source (OPS-4: folders merge).
    fn merge_move(
        &mut self,
        sdir: BorrowedFd<'_>,
        cs: &CStr,
        spath: &Path,
        ddir: BorrowedFd<'_>,
        ddir_path: &Path,
        dname: &[u8],
    ) -> Res<Placed> {
        let dpath = sys::path_of(ddir_path, dname);
        let Ok(cd) = sys::cstr(dname) else {
            return Ok(Placed::Skipped);
        };
        let Some(sfd) = self.attempt(spath, "open", || sys::open_dir_at(sdir, cs))? else {
            return Ok(Placed::Skipped);
        };
        let Some(dfd) = self.attempt(&dpath, "open", || sys::open_dir_at(ddir, &cd))? else {
            return Ok(Placed::Skipped);
        };
        let Some(names) = self.attempt(spath, "read", || sys::read_names(sfd.as_fd()))? else {
            return Ok(Placed::Skipped);
        };
        let mut all = true;
        for n in &names {
            let child = sys::path_of(spath, n.as_bytes());
            if !matches!(
                self.move_entry(
                    sfd.as_fd(),
                    n.as_bytes(),
                    &child,
                    dfd.as_fd(),
                    &dpath,
                    n.as_bytes()
                )?,
                Placed::Done(_)
            ) {
                all = false;
            }
        }
        self.progress.item();
        drop(sfd);
        if all && rustix::fs::unlinkat(sdir, cs, AtFlags::REMOVEDIR).is_ok() {
            self.steps.push(Step::Uncreated {
                path: spath.to_path_buf(),
                dir: true,
            });
            Ok(Placed::Done(dpath))
        } else {
            Ok(Placed::Partial(dpath))
        }
    }

    // -----------------------------------------------------------------------------------
    // The small ones
    // -----------------------------------------------------------------------------------

    fn link(&mut self, sources: &[PathBuf], dest: &Path, out: &mut Outcome) -> Res<()> {
        let Some(dfd) = self.attempt(dest, "open", || sys::open_dir(dest))? else {
            return Ok(());
        };
        out.dirs.push(dest.to_path_buf());
        for src in sources {
            self.checkpoint()?;
            self.progress.item();
            let Ok((_, name)) = sys::split(src) else {
                continue;
            };
            let Some(st) = self.attempt(src, "read", || sys::lstat(src))? else {
                continue;
            };
            let target = std::path::absolute(src).unwrap_or_else(|_| src.clone());
            let (name, replace) =
                match self.resolve(&st, src, dfd.as_fd(), name, dest, true, false)? {
                    Decision::Fresh(n) => (n, false),
                    Decision::Replace => (name.to_vec(), true),
                    _ => continue,
                };
            let path = sys::path_of(dest, &name);
            let Ok(cn) = sys::cstr(&name) else { continue };
            let made = self.attempt(&path, "create a link", || {
                let at = if replace {
                    sys::temp_name()
                } else {
                    cn.clone()
                };
                rustix::fs::symlinkat(target.as_os_str().as_bytes(), &dfd, at.as_c_str())?;
                if replace {
                    rustix::fs::renameat(&dfd, at.as_c_str(), &dfd, cn.as_c_str()).inspect_err(
                        |_| {
                            let _ = rustix::fs::unlinkat(&dfd, at.as_c_str(), AtFlags::empty());
                        },
                    )?;
                }
                Ok(())
            })?;
            if made.is_some() {
                self.steps.push(Step::Linked {
                    path: path.clone(),
                    target,
                    stamp: None,
                });
                out.results.push(path);
            }
        }
        Ok(())
    }

    fn rename(&mut self, path: &Path, name: &[u8], out: &mut Outcome) -> Res<()> {
        let Ok((parent, old)) = sys::split(path) else {
            return Ok(());
        };
        if old == name {
            return Ok(());
        }
        if let Err(p) = names::check(name) {
            out.refused = Some(p.message().into());
            return Ok(());
        }
        let Some(pfd) = self.attempt(path, "open", || sys::open_dir(parent))? else {
            return Ok(());
        };
        let (Ok(co), Ok(cn)) = (sys::cstr(old), sys::cstr(name)) else {
            return Ok(());
        };
        let to = sys::path_of(parent, name);
        out.dirs.push(parent.to_path_buf());
        let case_only = String::from_utf8_lossy(old).to_lowercase()
            == String::from_utf8_lossy(name).to_lowercase();
        let done = self.attempt(path, "rename", || {
            match sys::rename_noreplace(pfd.as_fd(), &co, pfd.as_fd(), &cn) {
                Err(e)
                    if sys::is_errno(&e, Errno::EXIST)
                        && case_only
                        && same_item(pfd.as_fd(), &co, &cn) =>
                {
                    // A case-insensitive drive sees the new name as the old one: go
                    // through a temporary name (OPS-16).
                    let tmp = sys::temp_name();
                    rustix::fs::renameat(&pfd, co.as_c_str(), &pfd, tmp.as_c_str())?;
                    sys::rename_noreplace(pfd.as_fd(), &tmp, pfd.as_fd(), &cn).inspect_err(|_| {
                        let _ = rustix::fs::renameat(&pfd, tmp.as_c_str(), &pfd, co.as_c_str());
                    })
                }
                r => r,
            }
        })?;
        if done.is_some() {
            self.steps.push(Step::Moved {
                from: path.to_path_buf(),
                to: to.clone(),
                stamp: None,
            });
            out.results.push(to);
        }
        Ok(())
    }

    fn new_item(
        &mut self,
        dir: &Path,
        name: &[u8],
        is_dir: bool,
        template: Option<&Path>,
        out: &mut Outcome,
    ) -> Res<()> {
        if let Err(p) = names::check(name) {
            out.refused = Some(p.message().into());
            return Ok(());
        }
        let Some(dfd) = self.attempt(dir, "open", || sys::open_dir(dir))? else {
            return Ok(());
        };
        out.dirs.push(dir.to_path_buf());
        if let Some(t) = template {
            let Ok((tp, tn)) = sys::split(t) else {
                return Ok(());
            };
            let Some(tfd) = self.attempt(t, "open", || sys::open_dir(tp))? else {
                return Ok(());
            };
            let mut pending = Vec::new();
            if let Placed::Done(p) | Placed::Partial(p) = self.transfer(
                tfd.as_fd(),
                tn,
                t,
                dfd.as_fd(),
                dir,
                name,
                Way::Copy,
                &mut pending,
            )? {
                out.results.push(p);
            }
            return Ok(());
        }
        let path = sys::path_of(dir, name);
        let Ok(cn) = sys::cstr(name) else {
            return Ok(());
        };
        let made = self.attempt(&path, "create", || {
            if is_dir {
                Ok(rustix::fs::mkdirat(&dfd, &cn, Mode::from_raw_mode(0o777))?)
            } else {
                rustix::fs::openat(
                    &dfd,
                    &cn,
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o666),
                )
                .map(drop)
                .map_err(Into::into)
            }
        })?;
        self.progress.item();
        if made.is_some() {
            self.steps.push(Step::Created {
                path: path.clone(),
                dir: is_dir,
                stamp: None,
            });
            out.results.push(path);
        }
        Ok(())
    }

    fn trash_items(&mut self, items: &[PathBuf], out: &mut Outcome) -> Res<()> {
        let mut cannot = Vec::new();
        let mut reason = String::new();
        for p in items {
            self.checkpoint()?;
            self.progress.set_current(p);
            out.dirs.push(parent_of(p));
            loop {
                match trash::trash(self.trash, p) {
                    Ok(item) => {
                        self.steps.push(Step::Trashed { item, stamp: None });
                        break;
                    }
                    Err(TrashError::Unsupported(r)) => {
                        reason = r;
                        cannot.push(p.clone());
                        break;
                    }
                    Err(TrashError::Io(e)) => match self.fail(p, "move to the trash", &e)? {
                        Next::Retry => continue,
                        Next::Skip => break,
                    },
                }
            }
            self.progress.item();
        }
        if !cannot.is_empty() {
            let reply = (self.ask)(Question::CannotTrash {
                paths: cannot.clone(),
                reason,
            });
            match reply.answer {
                Answer::DeletePermanently => self.delete(&cannot, out)?,
                Answer::Cancel => return Err(Stop),
                _ => {}
            }
        }
        Ok(())
    }

    fn delete(&mut self, items: &[PathBuf], out: &mut Outcome) -> Res<()> {
        let (progress, control) = (self.progress, self.control);
        for p in items {
            self.checkpoint()?;
            self.progress.set_current(p);
            out.dirs.push(parent_of(p));
            self.attempt(p, "delete", || {
                sys::remove_path(p, &mut || {
                    progress.item();
                    if control.proceed() {
                        Ok(())
                    } else {
                        Err(sys::cancelled())
                    }
                })
            })?;
        }
        Ok(())
    }

    fn restore(&mut self, items: &[TrashItem], out: &mut Outcome) -> Res<()> {
        for item in items {
            self.checkpoint()?;
            self.progress.item();
            let Ok((parent, name)) = sys::split(&item.original) else {
                continue;
            };
            let parent = parent.to_path_buf();
            self.progress.set_current(&item.original);
            out.dirs.push(parent.clone());
            // TRS-3: missing folders are made again.
            if self
                .attempt(&parent, "create", || std::fs::create_dir_all(&parent))?
                .is_none()
            {
                continue;
            }
            let Some(pfd) = self.attempt(&parent, "open", || sys::open_dir(&parent))? else {
                continue;
            };
            let tfile = item.file_path();
            let Some(st) = self.attempt(&tfile, "read", || sys::lstat(&tfile))? else {
                continue;
            };
            let (dest, replace) = match self.resolve(
                &st,
                &item.original,
                pfd.as_fd(),
                name,
                &parent,
                false,
                false,
            )? {
                Decision::Fresh(n) => (sys::path_of(&parent, &n), false),
                Decision::Replace => (item.original.clone(), true),
                _ => continue,
            };
            if self
                .attempt(&dest, "restore", || trash::restore(item, &dest, replace))?
                .is_some()
            {
                self.steps.push(Step::Restored {
                    path: dest.clone(),
                    stamp: None,
                });
                out.results.push(dest);
            }
        }
        Ok(())
    }

    fn erase(&mut self, items: &[TrashItem]) -> Res<()> {
        let control = self.control;
        for item in items {
            self.checkpoint()?;
            self.progress.set_current(&item.original);
            self.attempt(&item.original, "delete", || {
                trash::erase(item, &mut || {
                    if control.proceed() {
                        Ok(())
                    } else {
                        Err(sys::cancelled())
                    }
                })
            })?;
            self.progress.item();
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------
    // Undo
    // -----------------------------------------------------------------------------------

    fn undo(&mut self, record: Record, out: &mut Outcome) -> Res<()> {
        // OPS-14: nothing is touched if any item is no longer what the operation left.
        // A copy is deleted by undo, so nothing inside it may have changed either.
        let changed: Vec<String> = record
            .steps
            .iter()
            .filter_map(|s| {
                let (p, want) = (s.result()?, s.stamp()?);
                let inside = matches!(s, Step::Copied { .. } | Step::Extracted { .. })
                    && record.ended.is_none_or(|t| sys::changed_after(&p, t));
                (inside || Stamp::read(&p).ok() != Some(want))
                    .then(|| s.shown().display().to_string())
            })
            .collect();
        if !changed.is_empty() {
            let shown: Vec<_> = changed.iter().take(5).map(|s| format!("\"{s}\"")).collect();
            let more = if changed.len() > 5 {
                format!(" and {} more", changed.len() - 5)
            } else {
                String::new()
            };
            out.refused = Some(format!(
                "Nothing was undone: {}{more} changed after the operation.",
                shown.join(", ")
            ));
            return Ok(());
        }
        // Steps are undone last first. If the job stops part way, the steps not reached
        // (and the one it stopped in) stay undoable: they go back to the history.
        let mut steps = record.steps;
        while let Some(step) = steps.pop() {
            let keep = step.clone();
            let done = self.checkpoint().and_then(|()| {
                self.progress.item();
                self.undo_step(step, out)
            });
            if let Err(Stop) = done {
                steps.push(keep);
                out.remaining = Some(Record {
                    label: record.label,
                    steps,
                    ended: record.ended,
                });
                return Err(Stop);
            }
        }
        Ok(())
    }

    fn undo_step(&mut self, step: Step, out: &mut Outcome) -> Res<()> {
        match step {
            Step::Moved { from, to, stamp } => {
                if stamp.is_none() {
                    return Ok(());
                }
                let (Ok((tp, tn)), Ok((fp, fname))) = (sys::split(&to), sys::split(&from)) else {
                    return Ok(());
                };
                // A case-only rename goes back the way it came, through a temporary name
                // on a case-insensitive drive (OPS-16).
                if tp == fp
                    && String::from_utf8_lossy(tn).to_lowercase()
                        == String::from_utf8_lossy(fname).to_lowercase()
                {
                    let fname = fname.to_vec();
                    return self.rename(&to, &fname, out);
                }
                out.dirs.extend([tp.to_path_buf(), fp.to_path_buf()]);
                let Some(tfd) = self.attempt(&to, "open", || sys::open_dir(tp))? else {
                    return Ok(());
                };
                let Some(ffd) = self.attempt(&from, "open", || sys::open_dir(fp))? else {
                    return Ok(());
                };
                self.limits =
                    Limits::of_fs_type(rustix::fs::fstatfs(&ffd).map(|s| s.f_type).unwrap_or(0));
                if let Placed::Done(p) | Placed::Partial(p) =
                    self.move_entry(tfd.as_fd(), tn, &to, ffd.as_fd(), fp, fname)?
                {
                    out.results.push(p);
                }
            }
            Step::Copied { from, to, stamp } => {
                if stamp.is_none() {
                    return Ok(());
                }
                out.dirs.push(parent_of(&to));
                if self
                    .attempt(&to, "delete", || sys::remove_path(&to, &mut || Ok(())))?
                    .is_some()
                {
                    self.steps.push(Step::Uncopied { from, to });
                }
            }
            Step::Extracted { archive, to, stamp } => {
                if stamp.is_none() {
                    return Ok(());
                }
                out.dirs.push(parent_of(&to));
                if self
                    .attempt(&to, "delete", || sys::remove_path(&to, &mut || Ok(())))?
                    .is_some()
                {
                    self.steps.push(Step::Unextracted { archive, to });
                }
            }
            Step::Unextracted { archive, to } => self.re_extract(&archive, &to, out)?,
            Step::Compressed {
                sources,
                to,
                format,
                stamp,
            } => {
                if stamp.is_none() {
                    return Ok(());
                }
                out.dirs.push(parent_of(&to));
                if self
                    .attempt(&to, "delete", || std::fs::remove_file(&to))?
                    .is_some()
                {
                    self.steps.push(Step::Uncompressed {
                        sources,
                        to,
                        format,
                    });
                }
            }
            Step::Uncompressed {
                sources,
                to,
                format,
            } => self.compress(&sources, &to, format, out)?,
            Step::Uncopied { from, to } => {
                let (Ok((fp, fname)), Ok((tp, tn))) = (sys::split(&from), sys::split(&to)) else {
                    return Ok(());
                };
                out.dirs.push(tp.to_path_buf());
                let Some(ffd) = self.attempt(&from, "open", || sys::open_dir(fp))? else {
                    return Ok(());
                };
                let Some(tfd) = self.attempt(&to, "open", || sys::open_dir(tp))? else {
                    return Ok(());
                };
                let mut pending = Vec::new();
                if let Placed::Done(p) | Placed::Partial(p) = self.transfer(
                    ffd.as_fd(),
                    fname,
                    &from,
                    tfd.as_fd(),
                    tp,
                    tn,
                    Way::Copy,
                    &mut pending,
                )? {
                    out.results.push(p);
                }
            }
            Step::Created { path, dir, stamp } => {
                if stamp.is_none() {
                    return Ok(());
                }
                out.dirs.push(parent_of(&path));
                let done = self.attempt(&path, "remove", || {
                    if dir {
                        std::fs::remove_dir(&path)
                    } else {
                        std::fs::remove_file(&path)
                    }
                })?;
                if done.is_some() {
                    self.steps.push(Step::Uncreated { path, dir });
                }
            }
            Step::Uncreated { path, dir } => {
                out.dirs.push(parent_of(&path));
                let done = self.attempt(&path, "create", || {
                    if dir {
                        std::fs::create_dir(&path)
                    } else {
                        std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&path)
                            .map(drop)
                    }
                })?;
                if done.is_some() {
                    self.steps.push(Step::Created {
                        path: path.clone(),
                        dir,
                        stamp: None,
                    });
                    out.results.push(path);
                }
            }
            Step::Trashed { item, stamp } => {
                if stamp.is_some() {
                    self.restore(&[item], out)?;
                }
            }
            Step::Restored { path, stamp } => {
                if stamp.is_some() {
                    self.trash_items(&[path], out)?;
                }
            }
            Step::Linked {
                path,
                target,
                stamp,
            } => {
                if stamp.is_none() {
                    return Ok(());
                }
                out.dirs.push(parent_of(&path));
                let done = self.attempt(&path, "remove", || {
                    if sys::lstat(&path).is_ok_and(|st| sys::file_type(&st) == FileType::Symlink) {
                        std::fs::remove_file(&path)
                    } else {
                        Err(io::Error::other("it is no longer a link"))
                    }
                })?;
                if done.is_some() {
                    self.steps.push(Step::Unlinked { path, target });
                }
            }
            Step::Unlinked { path, target } => {
                out.dirs.push(parent_of(&path));
                if self
                    .attempt(&path, "create a link", || {
                        std::os::unix::fs::symlink(&target, &path)
                    })?
                    .is_some()
                {
                    self.steps.push(Step::Linked {
                        path: path.clone(),
                        target,
                        stamp: None,
                    });
                    out.results.push(path);
                }
            }
        }
        Ok(())
    }
}

/// OPS-12: a folder cannot go into itself or below itself.
fn into_itself(sources: &[PathBuf], dest: &Path) -> Option<String> {
    let d = std::fs::canonicalize(dest).ok()?;
    sources.iter().find_map(|s| {
        let md = std::fs::symlink_metadata(s).ok()?;
        if !md.is_dir() {
            return None;
        }
        let c = std::fs::canonicalize(s).ok()?;
        d.starts_with(&c).then(|| {
            format!(
                "\"{}\" cannot be copied or moved into itself or a folder inside it.",
                short(s)
            )
        })
    })
}

/// Removable drives, which are flushed when a job writing to them ends (OPS-22).
fn on_removable(p: &Path) -> bool {
    p.starts_with("/media") || p.starts_with("/run/media") || p.starts_with("/mnt")
}

fn same_item(dir: BorrowedFd<'_>, a: &CStr, b: &CStr) -> bool {
    match (sys::lstat_at(dir, a), sys::lstat_at(dir, b)) {
        (Ok(x), Ok(y)) => x.st_dev == y.st_dev && x.st_ino == y.st_ino,
        _ => false,
    }
}

/// A link or a FIFO at `cd` (replacing through a temporary name). False when the drive
/// cannot store links.
fn make_special(
    sdir: BorrowedFd<'_>,
    cs: &CStr,
    st: &rustix::fs::Stat,
    ddir: BorrowedFd<'_>,
    cd: &CStr,
    replace: bool,
) -> io::Result<bool> {
    let at = if replace {
        sys::temp_name()
    } else {
        cd.to_owned()
    };
    if sys::file_type(st) == FileType::Symlink {
        let target = rustix::fs::readlinkat(sdir, cs, Vec::new())?;
        match rustix::fs::symlinkat(target.as_c_str(), ddir, at.as_c_str()) {
            Err(Errno::PERM) => return Ok(false),
            r => r?,
        }
    } else {
        rustix::fs::mknodat(
            ddir,
            at.as_c_str(),
            FileType::Fifo,
            Mode::from_raw_mode((st.st_mode & 0o777) as _),
            0,
        )?;
    }
    if replace {
        rustix::fs::renameat(ddir, at.as_c_str(), ddir, cd).inspect_err(|_| {
            let _ = rustix::fs::unlinkat(ddir, at.as_c_str(), AtFlags::empty());
        })?;
    }
    let _ = rustix::fs::utimensat(ddir, cd, &sys::times_of(st), AtFlags::SYMLINK_NOFOLLOW);
    Ok(true)
}
