//! Group by (TRD LST-4): the rows of a list split under headers by type, date modified or
//! size. Groups keep the list's sort inside them; a collapsed group keeps its header and
//! hides its rows. Headers are drawn as lines of the list, so the list maps its lines to
//! headers and rows here.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};

use super::rows::{RowView, Rows};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupBy {
    #[default]
    None,
    Type,
    Modified,
    Size,
}

impl GroupBy {
    pub const ALL: [GroupBy; 4] = [
        GroupBy::None,
        GroupBy::Type,
        GroupBy::Modified,
        GroupBy::Size,
    ];

    pub fn title(self) -> &'static str {
        match self {
            GroupBy::None => "(None)",
            GroupBy::Type => "Type",
            GroupBy::Modified => "Date modified",
            GroupBy::Size => "Size",
        }
    }
}

/// One header and the rows under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub label: String,
    /// The first row of the group (rows are in group order).
    pub first: usize,
    /// Rows shown: zero when collapsed.
    pub len: usize,
    /// Items in the group, shown or not.
    pub total: usize,
    pub collapsed: bool,
}

/// What a line of the list is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Header(usize),
    Row(usize),
}

/// Groups above this many rows are not made: grouping needs every row's details.
const GROUP_LIMIT: usize = 200_000;

/// The day boundaries for date groups, from the local date `today`.
struct Days {
    today: i64,
    yesterday: i64,
    week: i64,
    last_week: i64,
    month: i64,
    last_month: i64,
    year: i64,
}

fn start_of(d: NaiveDate) -> i64 {
    Local
        .from_local_datetime(&d.and_hms_opt(0, 0, 0).expect("midnight exists"))
        .earliest()
        .map_or(0, |t| t.timestamp())
}

impl Days {
    fn new(today: NaiveDate) -> Days {
        let monday = today - Duration::days(today.weekday().num_days_from_monday() as i64);
        let first = today.with_day(1).unwrap_or(today);
        let last_month = (first - Duration::days(1)).with_day(1).unwrap_or(first);
        let year = NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today);
        Days {
            today: start_of(today),
            yesterday: start_of(today - Duration::days(1)),
            week: start_of(monday),
            last_week: start_of(monday - Duration::days(7)),
            month: start_of(first),
            last_month: start_of(last_month),
            year: start_of(year),
        }
    }

    /// Rank (newest first) and label, as Windows names them.
    fn group(&self, t: Option<i64>) -> (u8, &'static str) {
        let Some(t) = t else {
            return (9, "Unknown");
        };
        if t >= self.today + 86_400 {
            (0, "In the future")
        } else if t >= self.today {
            (1, "Today")
        } else if t >= self.yesterday {
            (2, "Yesterday")
        } else if t >= self.week {
            (3, "Earlier this week")
        } else if t >= self.last_week {
            (4, "Last week")
        } else if t >= self.month {
            (5, "Earlier this month")
        } else if t >= self.last_month {
            (6, "Last month")
        } else if t >= self.year {
            (7, "Earlier this year")
        } else {
            (8, "A long time ago")
        }
    }
}

fn size_group(v: &RowView) -> (u8, &'static str) {
    if v.is_dir {
        return (0, "Folders");
    }
    match v.size {
        None => (8, "Unspecified"),
        Some(0) => (1, "Empty (0 KB)"),
        Some(s) if s <= 16 << 10 => (2, "Tiny (0 – 16 KB)"),
        Some(s) if s <= 1 << 20 => (3, "Small (16 KB – 1 MB)"),
        Some(s) if s <= 128 << 20 => (4, "Medium (1 – 128 MB)"),
        Some(s) if s <= 1 << 30 => (5, "Large (128 MB – 1 GB)"),
        Some(s) if s <= 4 << 30 => (6, "Huge (1 – 4 GB)"),
        Some(_) => (7, "Gigantic (> 4 GB)"),
    }
}

impl Rows {
    /// These rows split into groups by `by`; rows of groups named in `collapsed` are
    /// hidden. Sort order inside each group is kept.
    pub fn grouped(self, by: GroupBy, collapsed: &HashSet<String>) -> Rows {
        self.grouped_on(by, collapsed, Local::now().date_naive())
    }

    pub(crate) fn grouped_on(
        mut self,
        by: GroupBy,
        collapsed: &HashSet<String>,
        today: NaiveDate,
    ) -> Rows {
        self.groups = Arc::default();
        if by == GroupBy::None || self.is_empty() || self.len() > GROUP_LIMIT {
            return self;
        }
        let days = Days::new(today);
        // Each row's group: (rank, label). Type groups are ordered by name, folders first.
        let keys: Vec<(u8, String)> = (0..self.len())
            .map(|r| {
                let v = self.view(r);
                match by {
                    GroupBy::Type if v.is_dir => (0, v.type_text),
                    GroupBy::Type => (1, v.type_text),
                    GroupBy::Modified => {
                        let (k, l) = days.group(v.modified);
                        (k, l.to_string())
                    }
                    GroupBy::Size => {
                        let (k, l) = size_group(&v);
                        (k, l.to_string())
                    }
                    GroupBy::None => (0, String::new()),
                }
            })
            .collect();
        let mut idx: Vec<usize> = (0..self.len()).collect();
        idx.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
        let mut order = Vec::with_capacity(idx.len());
        let mut groups: Vec<Group> = Vec::new();
        let mut i = 0;
        while i < idx.len() {
            let key = &keys[idx[i]];
            let end = i + idx[i..].iter().take_while(|&&r| &keys[r] == key).count();
            let label = if key.1.is_empty() {
                "Other".to_string()
            } else {
                key.1.clone()
            };
            let is_collapsed = collapsed.contains(&label);
            let first = order.len();
            if !is_collapsed {
                order.extend(idx[i..end].iter().map(|&r| self.order[r]));
            }
            groups.push(Group {
                label,
                first,
                len: if is_collapsed { 0 } else { end - i },
                total: end - i,
                collapsed: is_collapsed,
            });
            i = end;
        }
        self.order = Arc::new(order);
        self.groups = Arc::new(groups);
        self
    }

    /// Lines in the list: rows plus one header per group.
    pub fn line_count(&self) -> usize {
        self.len() + self.groups.len()
    }

    pub fn line(&self, line: usize) -> Option<Line> {
        if self.groups.is_empty() {
            return (line < self.len()).then_some(Line::Row(line));
        }
        let mut at = 0;
        for (g, grp) in self.groups.iter().enumerate() {
            if line == at {
                return Some(Line::Header(g));
            }
            if line <= at + grp.len {
                return Some(Line::Row(grp.first + line - at - 1));
            }
            at += grp.len + 1;
        }
        None
    }

    /// The line a row is drawn on: the row, plus one header for its own group and each
    /// group before it.
    pub fn line_of(&self, row: usize) -> usize {
        match self
            .groups
            .iter()
            .position(|g| row >= g.first && row < g.first + g.len)
        {
            Some(g) => row + g + 1,
            None => row,
        }
    }

    /// The rows drawn on lines `from..to`.
    pub fn rows_on_lines(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        let rows: Vec<usize> = (from..to.min(self.line_count()))
            .filter_map(|l| match self.line(l) {
                Some(Line::Row(r)) => Some(r),
                _ => None,
            })
            .collect();
        match (rows.first(), rows.last()) {
            (Some(&a), Some(&b)) => a..b + 1,
            _ => 0..0,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::PathBuf;
    use std::sync::Arc;

    use chrono::NaiveDate;
    use everyfile_fs::listing::{Entry, Kind, Meta};

    use super::{GroupBy, Line};
    use crate::model::rows::{Rows, SortSpec};

    fn entry(name: &str, dir: bool, size: u64, mtime: i64) -> Entry {
        Entry {
            name: name.as_bytes().into(),
            kind: if dir { Kind::Dir } else { Kind::File },
            meta: Some(Meta {
                size,
                modified: Some(mtime),
                ..Meta::default()
            }),
        }
    }

    fn rows(entries: Vec<Entry>) -> Rows {
        Rows::folder(
            PathBuf::from("/d"),
            Arc::new(entries),
            true,
            SortSpec::default(),
            Arc::default(),
        )
    }

    #[test]
    fn groups_by_size_and_maps_lines() {
        let r = rows(vec![
            entry("big.iso", false, 3 << 30, 0),
            entry("a.txt", false, 100, 0),
            entry("Docs", true, 0, 0),
            entry("b.txt", false, 200, 0),
        ])
        .grouped(GroupBy::Size, &HashSet::new());
        let labels: Vec<_> = r.groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, ["Folders", "Tiny (0 – 16 KB)", "Huge (1 – 4 GB)"]);
        let names: Vec<_> = (0..r.len()).map(|i| r.view(i).name).collect();
        assert_eq!(names, ["Docs", "a.txt", "b.txt", "big.iso"]);
        assert_eq!(r.line_count(), 7);
        let lines: Vec<_> = (0..7).map(|l| r.line(l).unwrap()).collect();
        use Line::*;
        assert_eq!(
            lines,
            [
                Header(0),
                Row(0),
                Header(1),
                Row(1),
                Row(2),
                Header(2),
                Row(3)
            ]
        );
        for row in 0..r.len() {
            assert_eq!(r.line(r.line_of(row)), Some(Row(row)));
        }
        assert_eq!(r.rows_on_lines(2, 6), 1..3);
    }

    #[test]
    fn collapsed_groups_hide_rows() {
        let mut closed = HashSet::new();
        closed.insert("Tiny (0 – 16 KB)".to_string());
        let r = rows(vec![
            entry("Docs", true, 0, 0),
            entry("a.txt", false, 100, 0),
            entry("big.iso", false, 3 << 30, 0),
        ])
        .grouped(GroupBy::Size, &closed);
        assert_eq!(r.len(), 2);
        assert_eq!(r.groups[1].total, 1);
        assert!(r.groups[1].collapsed);
        assert_eq!(r.line_count(), 5);
        assert_eq!(r.line(2), Some(Line::Header(1)));
        assert_eq!(r.line(3), Some(Line::Header(2)));
        assert_eq!(r.line(4), Some(Line::Row(1)));
        assert_eq!(r.line_of(1), 4);
        assert_eq!(r.line_of(0), 1);
    }

    #[test]
    fn date_groups_follow_the_calendar() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 17).unwrap(); // a Thursday
        let at = |y, m, d| super::start_of(NaiveDate::from_ymd_opt(y, m, d).unwrap()) + 3600;
        let r = rows(vec![
            entry("today", false, 1, at(2026, 12, 17)),
            entry("yesterday", false, 1, at(2026, 12, 16)),
            entry("monday", false, 1, at(2026, 12, 14)),
            entry("last-week", false, 1, at(2026, 12, 8)),
            entry("month", false, 1, at(2026, 12, 2)),
            entry("november", false, 1, at(2026, 11, 20)),
            entry("march", false, 1, at(2026, 3, 1)),
            entry("old", false, 1, at(2019, 5, 1)),
        ])
        .grouped_on(GroupBy::Modified, &HashSet::new(), today);
        let labels: Vec<_> = r.groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Today",
                "Yesterday",
                "Earlier this week",
                "Last week",
                "Earlier this month",
                "Last month",
                "Earlier this year",
                "A long time ago"
            ]
        );
        assert!(r.groups.iter().all(|g| g.total == 1));
    }

    #[test]
    fn type_groups_put_folders_first() {
        let r = rows(vec![
            entry("z.txt", false, 1, 0),
            entry("a.pdf", false, 1, 0),
            entry("Docs", true, 0, 0),
        ])
        .grouped(GroupBy::Type, &HashSet::new());
        assert_eq!(r.groups[0].label, "File folder");
        assert_eq!(r.view(0).name, "Docs");
        assert_eq!(r.groups.len(), 3);
    }
}
