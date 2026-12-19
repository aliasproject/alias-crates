//! Text from a client, made safe to show and to log.

/// Format characters (Unicode Cf: bidi controls, zero-width spaces and
/// joiners, invisible operators, tags), as std has no table for them.
const FORMAT: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x180E, 0x180E),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
];

/// Shown where invisible characters were taken out.
pub const HIDDEN_MARK: char = '\u{fffd}';

/// Whether a character changes how text shows without showing itself:
/// controls (Cc), format characters (Cf) and the line and paragraph
/// separators.
pub fn invisible(c: char) -> bool {
    let u = c as u32;
    c.is_control()
        || u == 0x2028
        || u == 0x2029
        || FORMAT.iter().any(|&(a, b)| (a..=b).contains(&u))
}

/// Text from a client made safe to show: each run of invisible
/// characters (controls, bidi overrides, zero-width…) becomes one
/// `HIDDEN_MARK`, so a name can't break lines, reorder itself or hide
/// what runs, and the person sees that something was there.
pub fn printable(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut hidden = false;
    for c in s.chars() {
        if invisible(c) {
            if !hidden {
                out.push(HIDDEN_MARK);
            }
            hidden = true;
        } else {
            out.push(c);
            hidden = false;
        }
    }
    out
}
