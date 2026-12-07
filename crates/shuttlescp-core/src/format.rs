//! Turning values into text for display: sizes, dates, shortened titles.

use std::borrow::Cow;
use std::time::SystemTime;

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// Marker inserted where text was shortened.
const ELLIPSIS: &str = "...";

/// Format a byte count with binary units, e.g. `1536` becomes `"1.5 KiB"`.
///
/// # Arguments
///
/// * `bytes` - Size in bytes
///
/// # Returns
///
/// Whole bytes below 1 KiB, otherwise one decimal place in the largest fitting unit
pub fn format_size(bytes: u64) -> String {
    // Each unit's name is the interface language's (`size` in the translations).
    const UNITS: [&str; 6] = ["kib", "mib", "gib", "tib", "pib", "eib"];
    if bytes < 1024 {
        return crate::tr!("size", unit = "b", size = bytes.to_string());
    }
    // `as f64` is an explicit numeric cast; Rust never converts number types implicitly.
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    // Written here, with the language's decimal mark: given to Fluent as a number,
    // it would be formatted again.
    let size = format!("{value:.1}").replace('.', &crate::tr!("size-decimal-mark"));
    crate::tr!("size", unit = UNITS[unit], size = size)
}

/// Format a timestamp as `YYYY-MM-DD HH:MM` in the local time zone.
///
/// # Arguments
///
/// * `time` - Timestamp to format
///
/// # Returns
///
/// The formatted local time, or nothing for a time outside the years -9999 to 9999
pub fn format_modified(time: SystemTime) -> String {
    // jiff remembers the system's time zone, so looking it up for every row is cheap.
    Timestamp::try_from(time).map_or_else(
        |_| String::new(),
        |stamp| {
            stamp
                .to_zoned_datetime(TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

/// Format a duration for a "time left" estimate: "0:45", "12:05", "1:02:03".
///
/// # Arguments
///
/// * `duration` - How long; rounded up to whole seconds, so "0:00" means done
///
/// # Returns
///
/// Minutes and seconds, with hours in front when there are any
pub fn format_duration(duration: std::time::Duration) -> String {
    let total = duration.as_secs() + u64::from(duration.subsec_nanos() > 0);
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Format permission bits as `ls -l` shows them, without the type letter: "rwxr-x---".
///
/// In each execute place, `s` (owner, group) or `t` (others) means execute plus the
/// setuid / setgid / sticky bit, and a capital `S` / `T` the special bit alone.
///
/// # Arguments
///
/// * `mode` - Permission bits, such as `0o4755`
///
/// # Returns
///
/// Nine letters, owner first
///
/// # Examples
///
/// ```
/// assert_eq!(shuttlescp_core::format::format_rights(0o4755), "rwsr-xr-x");
/// ```
pub fn format_rights(mode: u32) -> String {
    // (shift of the rwx group, its special bit, letter for that special bit)
    [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')]
        .iter()
        .flat_map(|&(shift, special, letter)| {
            let bits = (mode >> shift) & 0o7;
            let execute = match (bits & 1 == 1, mode & special != 0) {
                (true, true) => letter,
                (false, true) => letter.to_ascii_uppercase(),
                (true, false) => 'x',
                (false, false) => '-',
            };
            [
                if bits & 4 != 0 { 'r' } else { '-' },
                if bits & 2 != 0 { 'w' } else { '-' },
                execute,
            ]
        })
        .collect()
}

/// Format an owner and group the way `chown` writes them: "alex:staff".
///
/// # Arguments
///
/// * `owner` - Owner's name, if known
/// * `group` - Group's name, if known
///
/// # Returns
///
/// "owner:group", just one of them when the other is unknown, or "" when both are
pub fn format_owner(owner: Option<&str>, group: Option<&str>) -> String {
    match (owner, group) {
        (Some(owner), Some(group)) => format!("{owner}:{group}"),
        (Some(owner), None) => owner.to_owned(),
        (None, Some(group)) => format!(":{group}"),
        (None, None) => String::new(),
    }
}

/// Shorten `text` to at most `max_chars` characters by replacing its middle with "...".
///
/// # Arguments
///
/// * `text` - Text to shorten
/// * `max_chars` - Maximum length in characters (Unicode scalar values), including "..."
///
/// # Returns
///
/// `text` unchanged (borrowed, no allocation) when it fits, otherwise its start and end
/// joined by "..."
///
/// # Examples
///
/// ```
/// assert_eq!(shuttlescp_core::format::shorten_middle("abcdefghij", 7), "ab...ij");
/// ```
pub fn shorten_middle(text: &str, max_chars: usize) -> Cow<'_, str> {
    let length = text.chars().count();
    if length <= max_chars {
        return Cow::Borrowed(text);
    }
    let kept = max_chars.saturating_sub(ELLIPSIS.len());
    // The start gets the extra character when `kept` is odd.
    let head_chars = kept.div_ceil(2);
    let tail_chars = kept - head_chars;
    // Convert character counts to byte offsets: Rust strings are UTF-8, so slicing by a
    // character count directly could split a multi-byte character.
    let head_end = text
        .char_indices()
        .nth(head_chars)
        .map_or(text.len(), |(offset, _)| offset);
    let tail_start = text
        .char_indices()
        .nth(length - tail_chars)
        .map_or(text.len(), |(offset, _)| offset);
    Cow::Owned(format!(
        "{}{ELLIPSIS}{}",
        &text[..head_end],
        &text[tail_start..]
    ))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    fn rights_read_like_ls() {
        assert_eq!(format_rights(0o644), "rw-r--r--");
        assert_eq!(format_rights(0o755), "rwxr-xr-x");
        assert_eq!(format_rights(0o2775), "rwxrwsr-x");
        assert_eq!(format_rights(0o1777), "rwxrwxrwt");
        assert_eq!(format_rights(0o5644), "rwSr--r-T");
        assert_eq!(format_rights(0), "---------");
    }

    #[test]
    fn owner_and_group_join_like_chown() {
        assert_eq!(format_owner(Some("alex"), Some("staff")), "alex:staff");
        assert_eq!(format_owner(Some("1000"), None), "1000");
        assert_eq!(format_owner(None, Some("staff")), ":staff");
        assert_eq!(format_owner(None, None), "");
    }

    #[test]
    fn format_size_uses_bytes_below_one_kibibyte() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
    }

    #[test]
    fn format_size_scales_to_largest_unit() {
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(format_size(u64::MAX), "16.0 EiB");
    }

    #[test]
    fn format_modified_produces_date_and_minutes() {
        // Arrange: noon UTC keeps the date stable in every time zone within +-11h.
        let time =
            UNIX_EPOCH + Duration::from_secs(1_700_000_000 - 1_700_000_000 % 86_400 + 43_200);

        // Act
        let text = format_modified(time);

        // Assert
        assert!(text.starts_with("2023-11-14 "), "unexpected: {text}");
        assert_eq!(text.len(), "2023-11-14 12:00".len());
    }

    #[test]
    fn format_duration_rounds_up_and_adds_hours() {
        assert_eq!(format_duration(Duration::from_millis(44_200)), "0:45");
        assert_eq!(format_duration(Duration::from_secs(725)), "12:05");
        assert_eq!(format_duration(Duration::from_secs(3723)), "1:02:03");
        assert_eq!(format_duration(Duration::ZERO), "0:00");
    }

    #[test]
    fn shorten_middle_keeps_short_text() {
        assert!(matches!(
            shorten_middle("host - home", 32),
            Cow::Borrowed("host - home")
        ));
        let exact = "a".repeat(32);
        assert_eq!(shorten_middle(&exact, 32), exact);
    }

    #[test]
    fn shorten_middle_cuts_long_text_to_the_limit() {
        // Arrange
        let title = "workstation.example.com - a-very-long-project-folder-name";

        // Act
        let short = shorten_middle(title, 32);

        // Assert
        assert_eq!(short.chars().count(), 32);
        assert_eq!(short, "workstation.exa...ct-folder-name");
    }

    #[test]
    fn shorten_middle_counts_characters_not_bytes() {
        let short = shorten_middle("ééééééééééééééé", 9);
        assert_eq!(short, "ééé...ééé");
    }
}
