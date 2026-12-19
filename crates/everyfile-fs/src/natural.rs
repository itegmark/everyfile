//! The name order of the file list (TRD LST-3): letter case is ignored and runs of digits
//! compare as numbers, so `file2` comes before `file10`. Ties fall back to the raw bytes, so
//! the order is total and stable.

use std::cmp::Ordering;

/// Compares two names, given as raw bytes (which may not be UTF-8).
pub fn compare(a: &[u8], b: &[u8]) -> Ordering {
    compare_folded(a, b).then_with(|| a.cmp(b))
}

fn compare_folded(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (ca, cb) = (a[i], b[j]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let ea = i + a[i..].iter().take_while(|c| c.is_ascii_digit()).count();
            let eb = j + b[j..].iter().take_while(|c| c.is_ascii_digit()).count();
            let na = trim_zeros(&a[i..ea]);
            let nb = trim_zeros(&b[j..eb]);
            // Longer number (without leading zeros) is larger; equal lengths compare digit by digit.
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
            // `01` after `1`, so different spellings of one number still order.
            let ord = (ea - i).cmp(&(eb - j));
            if ord != Ordering::Equal {
                return ord;
            }
            i = ea;
            j = eb;
            continue;
        }
        if ca.is_ascii() && cb.is_ascii() {
            let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
            continue;
        }
        // Non-ASCII: compare the next character, lowercased, when both are valid UTF-8.
        let (ra, la) = next_char(&a[i..]);
        let (rb, lb) = next_char(&b[j..]);
        let ord = match (ra, rb) {
            (Some(x), Some(y)) => x.to_lowercase().cmp(y.to_lowercase()),
            _ => a[i..i + la].cmp(&b[j..j + lb]),
        };
        if ord != Ordering::Equal {
            return ord;
        }
        i += la;
        j += lb;
    }
    (a.len() - i).cmp(&(b.len() - j))
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let z = d.iter().take_while(|&&c| c == b'0').count();
    &d[z.min(d.len().saturating_sub(1))..]
}

/// The next character and its length in bytes; an invalid byte is one byte with no char.
fn next_char(s: &[u8]) -> (Option<char>, usize) {
    let len = match s[0] {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => return (None, 1),
    };
    match s.get(..len).and_then(|b| std::str::from_utf8(b).ok()) {
        Some(t) => (t.chars().next(), len),
        None => (None, 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<&str> = names.to_vec();
        v.sort_by(|a, b| compare(a.as_bytes(), b.as_bytes()));
        v.into_iter().map(String::from).collect()
    }

    #[test]
    fn digits_compare_as_numbers() {
        assert_eq!(
            sorted(&["file10", "file2", "file1", "File3", "file02"]),
            ["file1", "file2", "file02", "File3", "file10"]
        );
        assert_eq!(
            sorted(&["a99999999999999999999b", "a3b"]),
            ["a3b", "a99999999999999999999b"]
        );
    }

    #[test]
    fn case_is_ignored_but_order_is_total() {
        assert_eq!(sorted(&["b", "B", "a", "A"]), ["A", "a", "B", "b"]);
        assert_eq!(
            sorted(&["Ärger", "ärger", "zebra", "apfel"]),
            ["apfel", "zebra", "Ärger", "ärger"]
        );
    }

    #[test]
    fn invalid_utf8_does_not_panic() {
        let mut v = [b"a\xff".to_vec(), b"a".to_vec(), b"a\xc3".to_vec()];
        v.sort_by(|a, b| compare(a, b));
        assert_eq!(v[0], b"a");
    }
}
