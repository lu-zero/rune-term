//! Persisted window geometry across a restart.

use std::fs;
use std::path::PathBuf;

use etcetera::BaseStrategy;

const FILE: &str = "window.size";

fn path() -> Option<PathBuf> {
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    Some(xdg.state_dir()?.join("rune-term").join(FILE))
}

/// Where the geometry lived before it moved to the state directory.
fn old_path() -> Option<PathBuf> {
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    let dir = xdg.runtime_dir().unwrap_or_else(std::env::temp_dir);
    Some(dir.join("rune-term").join(FILE))
}

fn parse(text: &str) -> Option<(f32, f32)> {
    let mut parts = text.split_whitespace();
    let width = parts.next()?.parse().ok()?;
    let height = parts.next()?.parse().ok()?;
    Some((width, height))
}

/// The size of the last live window, in points.
pub(crate) fn load() -> Option<(f32, f32)> {
    let path = path()?;
    if let Ok(text) = fs::read_to_string(&path) {
        return parse(&text);
    }
    // Carry forward a size written by a build that still used the temp dir.
    let text = fs::read_to_string(old_path()?).ok()?;
    let size = parse(&text)?;
    save(size);
    Some(size)
}

/// Remember the size of the live window so the next launch opens at it.
pub(crate) fn save((width, height): (f32, f32)) {
    if cfg!(test) || std::env::var_os("RUNE_TERM_NO_GEOMETRY").is_some() {
        return;
    }
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return;
    }
    let Some(path) = path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(path, format!("{width} {height}\n"));
}
