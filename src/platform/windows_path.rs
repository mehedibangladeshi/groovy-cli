//! Which typed or playlist text names a local Windows file.

/// Accepts relative, rooted and `C:\` paths. Rejects URI schemes, drive-relative
/// names, UNC and device namespaces, device names, data streams, and names that
/// Windows would silently change.
pub fn is_local_path(text: &str) -> bool {
    let separator = ['/', '\\'];
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\');
    let rest = if drive { &text[2..] } else { text };
    let mut start = rest.chars();
    let network = start.next().is_some_and(|c| separator.contains(&c))
        && start.next().is_some_and(|c| separator.contains(&c));
    !text.is_empty()
        && !network
        && !rest
            .chars()
            .any(|c| c.is_control() || ":<>\"|?*".contains(c))
        && rest.split(separator).all(|part| {
            matches!(part, "" | "." | "..") || !(part.ends_with(['.', ' ']) || is_device(part))
        })
}

/// Whether Windows may treat this file name as a device in any directory.
pub fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            let mut n = n.chars();
            matches!(n.next(), Some('0'..='9' | '¹' | '²' | '³')) && n.next().is_none()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_local_paths() {
        for path in [
            r"C:\Music\a.mp3",
            "c:/Music/a.mp3",
            r"D:\a b\..\c.flac",
            r"\Music\a.mp3",
            "/Music/a.mp3",
            r".\a.mp3",
            r"..\albums\a.mp3",
            "a.mp3",
            "console.mp3",
            "COM10.mp3",
            r"C:\",
        ] {
            assert!(is_local_path(path), "{path}");
        }
    }

    #[test]
    fn rejects_schemes_network_devices_and_streams() {
        for path in [
            "",
            "http://example.test/a",
            "file:///C:/a.mp3",
            "fd://0",
            "edl:x",
            "C:a.mp3",
            "C:",
            "1:\\a",
            r"\\server\share\a.mp3",
            "//server/share/a.mp3",
            r"\/server\a",
            r"\\.\pipe\x",
            r"\\?\C:\a.mp3",
            r"\??\C:\a.mp3",
            r"C:\\server",
            "NUL",
            "con",
            "nul.mp3",
            r"C:\dir\AUX .wav",
            r"dir\com1.mp3",
            "LPT¹",
            "CONIN$",
            r"a.mp3:stream",
            r".\a:b",
            "a.mp3.",
            "a.mp3 ",
            "a\n.mp3",
        ] {
            assert!(!is_local_path(path), "{path:?}");
        }
    }
}
