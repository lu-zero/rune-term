//! Persisted window geometry across a restart.

use std::collections::BTreeMap;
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

/// A window id and its size, as saved.
pub(crate) type Sizes = BTreeMap<usize, Size>;

/// Every window's size from the last run, in points.
pub(crate) fn load() -> Sizes {
    let Some(text) = path().and_then(|path| fs::read_to_string(path).ok()) else {
        return Sizes::new();
    };
    text.lines()
        .filter_map(|line| {
            let (id, size) = line.split_once(' ')?;
            Some((id.parse().ok()?, parse(size)?))
        })
        .collect()
}

/// The size window `id` opened at last run, if it was saved.
pub(crate) fn load_window(id: usize) -> Option<Size> {
    load().get(&id).copied()
}

/// Keep every window's size for the next launch, one `id width height` line
/// each. Written once at exit, to a temporary file renamed over the old one,
/// so a crash mid-write cannot corrupt sizes that were already saved.
pub(crate) fn save(sizes: Sizes) {
    if cfg!(test) || std::env::var_os("RUNE_TERM_NO_GEOMETRY").is_some() {
        return;
    }
    let text: String = sizes
        .iter()
        .filter_map(|(id, size)| Some(format!("{id} {} {}\n", usable(*size)?.0, usable(*size)?.1)))
        .collect();
    if text.is_empty() {
        return;
    }
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, text).is_ok() {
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

    /// Each window keeps its own size: a line per window, read back by id.
    #[test]
    fn each_windows_size_round_trips_by_id() {
        let text = "0 1000 700\n1 900.5 640\nbroken\n2 0 500\n";
        let sizes: Sizes = text
            .lines()
            .filter_map(|line| {
                let (id, size) = line.split_once(' ')?;
                Some((id.parse().ok()?, parse(size)?))
            })
            .collect();
        assert_eq!(sizes.get(&0), Some(&(1000.0, 700.0)));
        assert_eq!(sizes.get(&1), Some(&(900.5, 640.0)));
        assert_eq!(sizes.get(&2), None, "a zero side is dropped");
        assert_eq!(sizes.get(&3), None);
    }
}
