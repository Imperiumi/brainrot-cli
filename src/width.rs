//! Display-width helpers. The UI never pulls in a unicode table crate; this covers
//! combining marks, zero-width joiners/selectors and the wide/fullwidth blocks
//! that show up in brainrot titles.

pub fn char_width(c: char) -> usize {
    let u = c as u32;
    if u == 0 {
        return 0;
    }
    if u < 0x20 || (0x7f..0xa0).contains(&u) {
        return 0;
    }
    // Soft hyphen, ZWSP, ZWNJ, ZWJ, variation selectors, combining marks.
    if matches!(u, 0x00ad | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060 | 0xfe00..=0xfe0f | 0xfeff | 0xe0100..=0xe01ef)
        || (0x0300..=0x036f).contains(&u)
        || (0x1ab0..=0x1aff).contains(&u)
        || (0x1dc0..=0x1dff).contains(&u)
        || (0x20d0..=0x20ff).contains(&u)
        || (0xfe20..=0xfe2f).contains(&u)
    {
        return 0;
    }
    let wide = (0x1100..=0x115f).contains(&u)
        || (0x2e80..=0x303e).contains(&u)
        || (0x3041..=0x33ff).contains(&u)
        || (0x3400..=0x4dbf).contains(&u)
        || (0x4e00..=0x9fff).contains(&u)
        || (0xa000..=0xa4cf).contains(&u)
        || (0xac00..=0xd7a3).contains(&u)
        || (0xf900..=0xfaff).contains(&u)
        || (0xfe30..=0xfe4f).contains(&u)
        || (0xff00..=0xff60).contains(&u)
        || (0xffe0..=0xffe6).contains(&u)
        || (0x1f000..=0x1faff).contains(&u)
        || (0x20000..=0x3fffd).contains(&u);
    if wide {
        2
    } else {
        1
    }
}

pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// Longest prefix of `s` that fits in `max` columns.
pub fn truncate_to(s: &str, max: usize) -> &str {
    if max == 0 {
        return "";
    }
    let mut w = 0usize;
    for (i, c) in s.char_indices() {
        let cw = char_width(c);
        if w + cw > max {
            return &s[..i];
        }
        w += cw;
    }
    s
}

/// Fit `s` into `max` columns, appending an ellipsis when it had to be cut.
pub fn ellipsize(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if str_width(s) <= max {
        return s.to_string();
    }
    if max == 1 {
        return "…".to_string();
    }
    let mut out = truncate_to(s, max - 1).to_string();
    // Drop trailing zero-width junk so the ellipsis sits cleanly.
    while out
        .chars()
        .last()
        .map(|c| char_width(c) == 0)
        .unwrap_or(false)
    {
        out.pop();
    }
    out.push('…');
    out
}

/// Greedy word wrap by display width. Always returns at least one line.
pub fn wrap(s: &str, max: usize) -> Vec<String> {
    if max == 0 {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    for para in s.split('\n') {
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in para.split_whitespace() {
            let ww = str_width(word);
            if cur_w > 0 && cur_w + 1 + ww > max {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            if ww > max {
                // Long unbroken token: hard-split it.
                let mut rest = word;
                while str_width(rest) > max {
                    let cut = truncate_to(rest, max);
                    let cut_len = cut.len().max(1);
                    if cur_w > 0 {
                        lines.push(std::mem::take(&mut cur));
                        cur_w = 0;
                    }
                    lines.push(rest[..cut_len].to_string());
                    rest = &rest[cut_len..];
                }
                if !rest.is_empty() {
                    cur.push_str(rest);
                    cur_w += str_width(rest);
                }
            } else {
                if cur_w > 0 {
                    cur.push(' ');
                    cur_w += 1;
                }
                cur.push_str(word);
                cur_w += ww;
            }
        }
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_widths() {
        assert_eq!(str_width("hello"), 5);
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('\u{300}'), 0);
    }

    #[test]
    fn wide_and_emoji() {
        assert_eq!(char_width('漢'), 2);
        assert_eq!(char_width('🔥'), 2);
        assert_eq!(str_width("a🔥b"), 4);
    }

    #[test]
    fn ellipsize_fits() {
        let e = ellipsize("abcdefghij", 6);
        assert!(str_width(&e) <= 6);
        assert!(e.ends_with('…'));
        assert_eq!(ellipsize("abc", 6), "abc");
        assert_eq!(ellipsize("abc", 0), "");
    }

    #[test]
    fn wrap_breaks() {
        let lines = wrap("the quick brown fox jumps", 10);
        assert!(lines.iter().all(|l| str_width(l) <= 10));
        assert_eq!(lines.join(" "), "the quick brown fox jumps");
    }
}
