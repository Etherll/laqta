//! Small wording rules shared by the views: counts with their noun, the platform modifier key.

/// `n` with its noun: `one` for exactly one, `many` for any other count ("0 files", "3 files").
pub fn count(n: usize, one: &str, many: &str) -> String {
    let noun = if n == 1 { one } else { many };
    format!("{n} {noun}")
}

/// A path as the views show it: under `home` it starts with `~` ("~/Pictures/Laqta").
pub fn home_path(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The modifier key in shortcut text: ⌘ on macOS, Ctrl elsewhere.
pub fn modifier(mac: bool) -> &'static str {
    if mac { "⌘" } else { "Ctrl" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_under_home_starts_with_a_tilde() {
        use std::path::Path;
        let home = Some(Path::new("/home/u"));
        assert_eq!(home_path(Path::new("/home/u/.local/share/Laqta"), home), "~/.local/share/Laqta");
        assert_eq!(home_path(Path::new("/home/u"), home), "~");
        assert_eq!(home_path(Path::new("/data/Laqta"), home), "/data/Laqta");
        assert_eq!(home_path(Path::new("/home/u/x"), None), "/home/u/x");
    }

    #[test]
    fn a_count_takes_the_singular_only_for_one() {
        assert_eq!(count(1, "file", "files"), "1 file");
        assert_eq!(count(3, "file", "files"), "3 files");
        assert_eq!(count(0, "file", "files"), "0 files");
    }

    #[test]
    fn the_modifier_is_the_platforms() {
        assert_eq!(modifier(true), "⌘");
        assert_eq!(modifier(false), "Ctrl");
    }
}
