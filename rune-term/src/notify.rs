//! Notifications from pane output: a window toast on every platform, plus a
//! system post where Rune can make one.

use rune_notify::Notification;
use term_vt::SurfaceId;

use crate::model::Model;

/// Serialize tests that use POSTED: separately initialized models reuse
/// surface ids, so the capture is not isolated by surface alone.
#[cfg(all(test, not(feature = "pty")))]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The title, body and originating tab of the last notification posted in
/// tests, per surface.
#[cfg(all(test, not(feature = "pty")))]
static POSTED: std::sync::Mutex<
    Option<std::collections::HashMap<SurfaceId, (String, String, String)>>,
> = std::sync::Mutex::new(None);

/// Take the last notification `surface` posted in tests.
#[cfg(all(test, not(feature = "pty")))]
pub(crate) fn take_posted(surface: SurfaceId) -> Option<(String, String, String)> {
    POSTED
        .lock()
        .expect("posted")
        .as_mut()
        .and_then(|posted| posted.remove(&surface))
}

/// Keep a notification with its pane and post it to the system.
/// Returns whether a window toast was added, so `poll` can commit the view.
pub(crate) fn post(model: &mut Model, window: crate::model::WindowId, surface: SurfaceId, title: String, body: String) -> bool {
    let tab_title = crate::tabs::tab_of_surface(model, surface)
        .and_then(|index| {
            let window = model.window_of_surface(surface)?;
            model.tab(window, index)
        })
        .map(|tab| tab.title)
        .unwrap_or_default();
    model
        .notifications
        .insert(surface, (title.clone(), body.clone()));

    // A bare OSC 9 has no title: the body is the toast's title, as WezTerm does.
    let (notice_title, notice_detail) = if title.is_empty() {
        (body.clone(), String::new())
    } else {
        (title.clone(), body.clone())
    };
    let shown = model.config.settings.in_app_notifications;
    if shown {
        if let Some(w) = model.window_mut(window) {
            w.notices.push(crate::chrome::Notice {
                title: notice_title,
                detail: notice_detail,
                source: Some(surface),
                group: None,
                retry: None,
            });
        }
    }

    if !model.config.settings.system_notifications {
        return shown;
    }
    // The same pair the toast shows: a bare OSC 9 has no title, so the
    // body is the notification's title, as WezTerm sends it.
    let (system_title, system_body) = if title.is_empty() {
        (body.clone(), String::new())
    } else {
        (title.clone(), body.clone())
    };
    let notification = Notification::new(format!("rune-term/{surface}"), system_title)
        .body(system_body)
        .info("surface", surface.to_string())
        .info("tab", tab_title.clone());

    #[cfg(all(test, not(feature = "pty")))]
    {
        POSTED
            .lock()
            .expect("posted")
            .get_or_insert_with(Default::default)
            .insert(surface, (title, body, tab_title));
    }
    rune_notify::post(&notification);
    shown
}
