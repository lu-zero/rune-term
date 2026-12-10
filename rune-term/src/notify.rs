//! Notifications from pane output: a window toast on every platform, plus a
//! system post where Rune can make one.

use rune_notify::Notification;
use term_vt::SurfaceId;

use crate::model::Model;

#[cfg(all(test, not(feature = "pty")))]
static POSTED: std::sync::Mutex<Option<(String, String, String)>> = std::sync::Mutex::new(None);

/// The title, body and originating tab of the last notification posted in tests.
#[cfg(all(test, not(feature = "pty")))]
pub(crate) fn take_posted() -> Option<(String, String, String)> {
    POSTED.lock().expect("posted").take()
}

/// Keep a notification with its pane and post it to the system.
/// Returns whether a window toast was added, so `poll` can commit the view.
pub(crate) fn post(model: &mut Model, surface: SurfaceId, title: String, body: String) -> bool {
    let tab_title = crate::tabs::tab_of_surface(model, surface)
        .and_then(|index| model.tabs.get(index))
        .map(|tab| tab.title.clone())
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
        model.notices.push(crate::chrome::Notice {
            title: notice_title,
            detail: notice_detail,
            source: Some(surface),
            group: None,
        });
    }

    if !model.config.settings.system_notifications {
        return shown;
    }
    let notification = Notification::new(format!("rune-term/{surface}"), &title)
        .body(&body)
        .info("surface", surface.to_string())
        .info("tab", tab_title.clone());

    #[cfg(all(test, not(feature = "pty")))]
    {
        *POSTED.lock().expect("posted") = Some((title, body, tab_title));
    }
    rune_notify::post(&notification);
    shown
}
