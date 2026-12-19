//! Case folding that never changes the byte length of a name.
//!
//! Keeping the length means the folded name arena shares every offset with the raw
//! one, so one offset table serves both and a match found in folded text maps straight
//! back to the raw name for display. Characters whose lowercase form has a different
//! UTF-8 length (a handful, such as `İ` or `ẞ`) are left as they are; invalid UTF-8 is
//! copied through unchanged.

/// Appends the folded form of `src` to `out`; exactly `src.len()` bytes are appended.
pub fn fold_into(src: &[u8], out: &mut Vec<u8>) {
    if src.is_ascii() {
        out.extend(src.iter().map(u8::to_ascii_lowercase));
        return;
    }
    let mut buf = [0u8; 4];
    for chunk in src.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase() as u8);
                continue;
            }
            let mut lower = c.to_lowercase();
            let folded = match (lower.next(), lower.next()) {
                (Some(l), None) if l.len_utf8() == c.len_utf8() => l,
                _ => c,
            };
            out.extend_from_slice(folded.encode_utf8(&mut buf).as_bytes());
        }
        out.extend_from_slice(chunk.invalid());
    }
}

/// Returns the folded form of `src`, the same length as `src`.
pub fn fold(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    fold_into(src, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_length() {
        for s in [
            "Hello.TXT",
            "ÄÖÜ straße",
            "İstanbul",
            "ẞ",
            "Привет",
            "日本語",
        ] {
            assert_eq!(fold(s.as_bytes()).len(), s.len(), "{s}");
        }
        let invalid = b"A\xffB\xc3";
        assert_eq!(fold(invalid), b"a\xffb\xc3");
    }

    #[test]
    fn lowercases() {
        assert_eq!(fold("ÄÖÜ README".as_bytes()), "äöü readme".as_bytes());
        assert_eq!(fold("ПРИВЕТ".as_bytes()), "привет".as_bytes());
    }
}
