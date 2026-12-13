//! The rune-term binary.
fn main() {
    let _ = rune::set_app_icon(include_bytes!("../assets/rune-term.png"));
    // Windows needs an AppUserModelID before a window opens for toasts to post.
    let identity = rune_notify::Identity::new("org.luminem.rune-term", "rune-term");
    if let Err(err) = rune_notify::register(&identity) {
        eprintln!("rune-term: notification identity: {err}");
    }
    // A click on a system notification focuses what posted it. The handler
    // also installs the macOS delegate that lets a notification show while
    // the app is in front; without it macOS keeps it in Notification Center.
    rune_notify::on_click(|click| {
        let surface = click.get("surface").and_then(|id| id.parse().ok());
        rune_term::focus_from_notification(surface);
        rune_notify::bring_to_front();
    });
    rune_term::cli::RuneTerm::run();
}
