//! Human-readable spellings of canonical paths without filesystem access.

use std::path::{Path, PathBuf};

/// Removes a Windows verbatim drive prefix only when ordinary Win32 spelling
/// preserves its meaning. UNC, device, long and special-name paths are kept.
/// The checks are string-only, so Windows inputs behave the same on every OS.
pub fn normalise_canonical_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    let Some(drive) = text.strip_prefix(r"\\?\") else {
        return path.to_path_buf();
    };
    let bytes = drive.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || &bytes[1..3] != b":\\"
        || drive.encode_utf16().count() >= 260
    {
        return path.to_path_buf();
    }
    // Ordinary Win32 paths trim dots/spaces and interpret reserved device
    // names. Removing the prefix for those paths would select something else.
    for component in drive[3..].split('\\').filter(|part| !part.is_empty()) {
        let stem = component
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if component.ends_with(['.', ' '])
            || device
            || component.chars().any(|c| {
                c.is_control() || matches!(c, '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            })
        {
            return path.to_path_buf();
        }
    }
    PathBuf::from(drive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_drive_paths_are_readable_on_every_platform() {
        for (input, expected) in [
            (r"\\?\C:\", r"C:\"),
            (r"\\?\c:\work\project", r"c:\work\project"),
            (r"\\?\D:\work\çalışma 漢字", r"D:\work\çalışma 漢字"),
            (r"C:\work\project", r"C:\work\project"),
            ("/work/project", "/work/project"),
            ("relative/path", "relative/path"),
        ] {
            assert_eq!(
                normalise_canonical_path(Path::new(input)),
                Path::new(expected)
            );
        }
    }

    #[test]
    fn paths_that_need_verbatim_spelling_are_unchanged() {
        let long = format!(r"\\?\C:\{}", "a".repeat(260));
        for input in [
            r"\\?\UNC\server\share\project",
            r"\\server\share\project",
            r"\\?\Volume{volume}\project",
            r"\\.\C:\project",
            r"\\?\C:relative",
            r"\\?\C:\trailing.",
            r"\\?\C:\trailing ",
            r"\\?\C:\..\project",
            r"\\?\C:\CON.txt",
            r"\\?\C:\LPT1",
            r"\\?\C:\COM¹",
            r"\\?\C:\project/file",
            r"\\?\C:\file:stream",
            &long,
        ] {
            assert_eq!(normalise_canonical_path(Path::new(input)), Path::new(input));
        }
    }
}
