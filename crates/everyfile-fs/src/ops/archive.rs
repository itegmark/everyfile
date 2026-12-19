//! Compress and extract as jobs (TRD OPS-18, OPS-21, CTX-4): the work is done by
//! `everyfile-archive`; here it gets the job's progress, pause and cancel, conflict
//! questions and undo steps.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use everyfile_archive as ar;

use super::*;

/// Notes shown at most in the job's warnings; the rest are counted.
const NOTES_SHOWN: usize = 5;

impl Runner<'_> {
    /// The progress callback both directions share: counters, the current item, and pause
    /// or cancel.
    fn archive_progress<'b>(
        progress: &'b Progress,
        control: &'b Control,
        base: &'b Path,
    ) -> impl FnMut(&ar::Progress<'_>) -> Result<(), ar::Cancelled> + 'b {
        progress.items_total.store(0, Ordering::Relaxed);
        progress.counted.store(true, Ordering::Relaxed);
        move |p| {
            progress.set_current(&base.join(p.current));
            progress.bytes_total.store(p.total, Ordering::Relaxed);
            progress.bytes_done.store(p.read, Ordering::Relaxed);
            progress.items_done.store(p.entries, Ordering::Relaxed);
            progress.items_total.fetch_max(p.entries, Ordering::Relaxed);
            if control.proceed() {
                Ok(())
            } else {
                Err(ar::Cancelled)
            }
        }
    }

    fn archive_notes(&mut self, s: &ar::Summary) {
        let notes: Vec<&ar::Note> = s.skipped.iter().chain(&s.warnings).collect();
        for n in notes.iter().take(NOTES_SHOWN) {
            self.warnings
                .push(format!("{}: {}", n.path.display(), n.message));
        }
        let more = notes.len().saturating_sub(NOTES_SHOWN) as u64 + s.notes_dropped;
        if more > 0 {
            self.warnings.push(format!("And {more} more items."));
        }
    }

    /// A failure: cancelled stops the job; anything else is reported and ends it.
    fn archive_failed(&mut self, e: ar::Error, out: &mut Outcome) -> Res<()> {
        match e {
            ar::Error::Cancelled => Err(Stop),
            ar::Error::Io(io) => {
                out.refused = Some(describe(&io));
                Ok(())
            }
            other => {
                out.refused = Some(other.to_string());
                Ok(())
            }
        }
    }

    pub(super) fn compress(
        &mut self,
        sources: &[PathBuf],
        dest: &Path,
        format: CompressFormat,
        out: &mut Outcome,
    ) -> Res<()> {
        self.checkpoint()?;
        let parent = parent_of(dest);
        out.dirs.push(parent.clone());
        let (progress, control) = (self.progress, self.control);
        let mut tick = Self::archive_progress(progress, control, &parent);
        match ar::compress(sources, dest, format, &mut tick) {
            Ok(s) => {
                self.archive_notes(&s);
                let to = s.output.clone().unwrap_or_else(|| dest.to_path_buf());
                self.steps.push(Step::Compressed {
                    sources: sources.to_vec(),
                    to: to.clone(),
                    format,
                    stamp: None,
                });
                out.results.push(to);
                Ok(())
            }
            Err(e) => self.archive_failed(e, out),
        }
    }

    pub(super) fn extract(
        &mut self,
        archive: &Path,
        dir: &Path,
        new_folder: Option<&[u8]>,
        out: &mut Outcome,
    ) -> Res<()> {
        self.checkpoint()?;
        out.dirs.push(dir.to_path_buf());
        let (progress, control, ask) = (self.progress, self.control, self.ask);
        let archive_info = sys::lstat(archive).ok().map(|st| Brief::of(&st));
        let mut conflict_all = self.conflict_all;
        // Conflicts are the job's usual question (OPS-4), "for all" included.
        let mut on_conflict = |path: &Path| -> ar::Conflict {
            let answer = match conflict_all {
                Some(a) => a,
                None => {
                    let dest_info = sys::lstat(path).map(|st| Brief::of(&st)).unwrap_or(Brief {
                        is_dir: false,
                        size: 0,
                        modified: 0,
                    });
                    let reply = ask(Question::Conflict {
                        source: archive.to_path_buf(),
                        dest: path.to_path_buf(),
                        source_info: Brief {
                            is_dir: dest_info.is_dir,
                            // The entry's own size is not known here: marked unknown.
                            size: u64::MAX,
                            modified: archive_info.as_ref().map_or(0, |b| b.modified),
                        },
                        dest_info,
                        replace_allowed: true,
                    });
                    if reply.for_all && reply.answer != Answer::Cancel {
                        conflict_all = Some(reply.answer);
                    }
                    reply.answer
                }
            };
            match answer {
                Answer::Replace => ar::Conflict::Replace,
                Answer::KeepBoth => ar::Conflict::KeepBoth,
                Answer::Cancel => ar::Conflict::Cancel,
                _ => ar::Conflict::Skip,
            }
        };
        let options = ar::ExtractOptions::default();
        let result = match new_folder {
            Some(name) => {
                let mut tick = Self::archive_progress(progress, control, dir);
                ar::extract_to_new_folder(
                    archive,
                    dir,
                    OsStr::from_bytes(name),
                    &options,
                    &mut on_conflict,
                    &mut tick,
                )
            }
            None => {
                // Extract here makes a folder of its own only when the archive holds one
                // folder; that folder is what undo removes.
                let mut probe = |_: &ar::Progress<'_>| {
                    if control.proceed() {
                        Ok(())
                    } else {
                        Err(ar::Cancelled)
                    }
                };
                let top = ar::top_level_folder(archive, &mut probe)
                    .ok()
                    .flatten()
                    .filter(|n| sys::lstat(&dir.join(n)).is_err());
                let mut tick = Self::archive_progress(progress, control, dir);
                ar::extract(archive, dir, &options, &mut on_conflict, &mut tick).map(|mut s| {
                    s.output = top.map(|n| dir.join(n));
                    s
                })
            }
        };
        self.conflict_all = conflict_all;
        match result {
            Ok(s) => {
                self.archive_notes(&s);
                if let Some(to) = s.output.clone() {
                    self.steps.push(Step::Extracted {
                        archive: archive.to_path_buf(),
                        to: to.clone(),
                        stamp: None,
                    });
                    out.results.push(to);
                }
                Ok(())
            }
            Err(e) => self.archive_failed(e, out),
        }
    }

    /// Redo of an undone extraction: into the same folder name, which must be free.
    pub(super) fn re_extract(&mut self, archive: &Path, to: &Path, out: &mut Outcome) -> Res<()> {
        let (Ok((parent, name)), true) = (sys::split(to), to.is_absolute()) else {
            return Ok(());
        };
        let parent = parent.to_path_buf();
        let name = name.to_vec();
        self.extract(archive, &parent, Some(&name), out)
    }
}
