//! The rune-term binary.
fn main() {
    let _ = rune::set_app_icon(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../assets/rune-term.png"
    )));
    // Windows needs an AppUserModelID before a window opens for toasts to post.
    let identity = rune_notify::Identity::new("org.lu-zero.rune-term", "rune-term");
    if let Err(err) = rune_notify::register(&identity) {
        eprintln!("rune-term: notification identity: {err}");
    }
    rune_term::cli::RuneTerm::run();
}
