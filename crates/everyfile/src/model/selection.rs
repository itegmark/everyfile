//! The selection of a list, with Windows rules (TRD KEY-1, KEY-3, KEY-8): a set of rows, an
//! anchor for Shift ranges, and a focused row that the keyboard moves.

#[derive(Clone, Debug, Default)]
pub struct Selection {
    bits: Vec<u64>,
    len: usize,
    count: usize,
    /// Where a Shift range starts.
    pub anchor: Option<usize>,
    /// The row with the keyboard focus (drawn with an outline).
    pub focus: Option<usize>,
}

impl Selection {
    pub fn new(len: usize) -> Selection {
        Selection {
            bits: vec![0; len.div_ceil(64)],
            len,
            ..Selection::default()
        }
    }

    /// How many rows are selected.
    pub fn count(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn is_selected(&self, i: usize) -> bool {
        i < self.len && self.bits[i / 64] & (1 << (i % 64)) != 0
    }

    fn set(&mut self, i: usize, on: bool) {
        if i >= self.len || self.is_selected(i) == on {
            return;
        }
        self.bits[i / 64] ^= 1 << (i % 64);
        if on {
            self.count += 1;
        } else {
            self.count -= 1;
        }
    }

    pub fn clear(&mut self) {
        self.bits.iter_mut().for_each(|w| *w = 0);
        self.count = 0;
    }

    /// Plain click: only this row.
    pub fn select_only(&mut self, i: usize) {
        self.clear();
        self.set(i, true);
        self.anchor = Some(i);
        self.focus = Some(i);
    }

    /// Ctrl+click and Ctrl+Space: flip one row.
    pub fn toggle(&mut self, i: usize) {
        let on = !self.is_selected(i);
        self.set(i, on);
        self.anchor = Some(i);
        self.focus = Some(i);
    }

    /// Shift+click: the range from the anchor; Ctrl+Shift+click adds it to the selection.
    pub fn extend_to(&mut self, i: usize, additive: bool) {
        let anchor = self.anchor.unwrap_or(i);
        if !additive {
            self.clear();
        }
        let (a, b) = if anchor <= i {
            (anchor, i)
        } else {
            (i, anchor)
        };
        for r in a..=b.min(self.len.saturating_sub(1)) {
            self.set(r, true);
        }
        self.anchor = Some(anchor);
        self.focus = Some(i);
    }

    pub fn select_all(&mut self) {
        for r in 0..self.len {
            self.set(r, true);
        }
    }

    /// Replaces the selection with `rows` (rubber band); `additive` keeps the earlier ones.
    pub fn set_rows(&mut self, base: Option<&Selection>, rows: std::ops::Range<usize>) {
        match base {
            Some(b) => {
                self.bits.clone_from(&b.bits);
                self.count = b.count;
            }
            None => self.clear(),
        }
        for r in rows {
            self.set(r, true);
        }
    }

    /// The selected rows in ascending order.
    pub fn rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.bits.iter().enumerate().flat_map(|(w, &bits)| {
            let mut b = bits;
            std::iter::from_fn(move || {
                if b == 0 {
                    return None;
                }
                let t = b.trailing_zeros() as usize;
                b &= b - 1;
                Some(w * 64 + t)
            })
        })
    }

    /// Keyboard movement (TRD KEY-8): `to` is the target row. Shift extends from the
    /// anchor, Ctrl moves only the focus, neither selects just the target.
    pub fn move_to(&mut self, to: usize, shift: bool, ctrl: bool) {
        if self.len == 0 {
            return;
        }
        let to = to.min(self.len - 1);
        if shift {
            let additive = ctrl;
            self.extend_to(to, additive);
        } else if ctrl {
            self.focus = Some(to);
        } else {
            self.select_only(to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(s: &Selection) -> Vec<usize> {
        s.rows().collect()
    }

    #[test]
    fn click_ctrl_shift() {
        let mut s = Selection::new(200);
        s.select_only(3);
        assert_eq!(rows(&s), [3]);
        s.toggle(70);
        assert_eq!(rows(&s), [3, 70]);
        s.toggle(3);
        assert_eq!(rows(&s), [70]);
        // Shift from the anchor: the last Ctrl+click (3), even though it deselected, as in
        // Windows.
        s.extend_to(6, false);
        assert_eq!(rows(&s), [3, 4, 5, 6]);
        s.select_only(0);
        s.extend_to(2, false);
        s.toggle(10);
        s.extend_to(12, true);
        assert_eq!(rows(&s), [0, 1, 2, 10, 11, 12]);
        assert_eq!(s.count(), 6);
    }

    #[test]
    fn keyboard() {
        let mut s = Selection::new(10);
        s.move_to(4, false, false);
        s.move_to(6, true, false);
        assert_eq!(rows(&s), [4, 5, 6]);
        s.move_to(8, false, true);
        assert_eq!(rows(&s), [4, 5, 6], "Ctrl moves focus only");
        assert_eq!(s.focus, Some(8));
        s.toggle(8);
        assert_eq!(rows(&s), [4, 5, 6, 8]);
        s.move_to(99, false, false);
        assert_eq!(rows(&s), [9], "clamped to the last row");
        s.select_all();
        assert_eq!(s.count(), 10);
    }

    #[test]
    fn rubber_band() {
        let mut s = Selection::new(10);
        s.select_only(0);
        let base = s.clone();
        s.set_rows(Some(&base), 4..7);
        assert_eq!(rows(&s), [0, 4, 5, 6]);
        s.set_rows(None, 2..3);
        assert_eq!(rows(&s), [2]);
    }
}
