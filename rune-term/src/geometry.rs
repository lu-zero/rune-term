//! Persisted window geometry across a handover restart.

use std::fs;
use std::path::PathBuf;

use etcetera::BaseStrategy;

const FILE: &str = "window.size";

fn path() -> Option<PathBuf> {
    let xdg = etcetera::base_strategy::Xdg::new().ok()?;
    let dir = xdg.runtime_dir().unwrap_or_else(std::env::temp_dir);
    Some(dir.join("rune-term").join(FILE))
}

/// The size of the last live window, in points.
pub(crate) fn load() -> Option<(f32, f32)> {
    let text = fs::read_to_string(path()?).ok()?;
    let mut parts = text.split_whitespace();
    let width = parts.next()?.parse().ok()?;
    let height = parts.next()?.parse().ok()?;
    Some((width, height))
}

/// Remember the size of the live window so the next launch opens at it.
pub(crate) fn save((width, height): (f32, f32)) {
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
