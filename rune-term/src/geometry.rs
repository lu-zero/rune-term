//! Persisted window geometry across a restart.

use std::fs;
use std::path::PathBuf;

use etcetera::BaseStrategy;

const FILE: &str = "window.size";

pub(crate) type Size = (f32, f32);

fn path() -> Option<PathBuf> {
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    Some(xdg.state_dir()?.join("rune-term").join(FILE))
}

fn parse(text: &str) -> Option<Size> {
    let mut parts = text.split_whitespace();
    let width = parts.next()?.parse().ok()?;
    let height = parts.next()?.parse().ok()?;
    usable((width, height))
}

fn usable((width, height): Size) -> Option<Size> {
    (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
        .then_some((width, height))
}

/// The window size of the last run, in points.
pub(crate) fn load() -> Option<Size> {
    parse(&fs::read_to_string(path()?).ok()?)
}

/// Keep the window's size for the next launch. Written once at exit, to a
/// temporary file renamed over the old one, so a crash mid-write cannot
/// corrupt a size that was already saved.
pub(crate) fn save(size: Size) {
    if cfg!(test) || std::env::var_os("RUNE_TERM_NO_GEOMETRY").is_some() {
        return;
    }
    let Some(size) = usable(size) else {
        return;
    };
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, format!("{} {}\n", size.0, size.1)).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keeps_a_usable_pair_and_drops_the_rest() {
        assert_eq!(parse("1000 700\n"), Some((1000.0, 700.0)));
        assert_eq!(parse("1000.5 700.25"), Some((1000.5, 700.25)));
        assert_eq!(parse(""), None);
        assert_eq!(parse("1000"), None);
        assert_eq!(parse("wide 700"), None);
        assert_eq!(parse("0 700"), None, "a zero side is not a size");
        assert_eq!(parse("-10 700"), None);
        assert_eq!(parse("inf 700"), None);
        assert_eq!(parse("NaN 700"), None);
    }
}
