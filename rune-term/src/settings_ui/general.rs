//! The general tab: what is the app's, not a profile's or a theme's. A change
//! is saved as it is made.

use rune::{col, el, row, text, El, ScrollSpec};
use rune_kit::{Kit, SegmentedControl, Switch};

use super::SettingsModel;
use crate::settings::{OnClose, ScrollbarPolicy, Settings, TabStyle};

/// Build the General tab.
pub fn editor(kit: &Kit, model: &SettingsModel) -> El {
    let settings = &model.config.settings;
    let confirm = Switch::new(settings.confirm_close)
        .label("Ask before closing a running program")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.confirm_close = !settings.confirm_close
            });
        })
        .build(kit)
        .key("confirm-close");
    let at = match settings.on_close {
        OnClose::Kill => 0,
        OnClose::Detach => 1,
    };
    let on_close = SegmentedControl::new(&["Kill", "Detach"], Some(at))
        .label("Closing a session tab")
        .width(Some(204.0))
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            change(m, |settings| {
                settings.on_close = [OnClose::Kill, OnClose::Detach][at]
            });
        })
        .build(kit);
    let report = Switch::new(settings.report_right_click)
        .label("Send right-clicks to a program using the mouse")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.report_right_click = !settings.report_right_click
            });
        })
        .build(kit)
        .key("report-right-click");
    let inherit_cwd = Switch::new(settings.inherit_cwd)
        .label("New tabs and panes open in the current tab's directory")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| settings.inherit_cwd = !settings.inherit_cwd);
        })
        .build(kit)
        .key("inherit-cwd");

    let hint = Switch::new(settings.hint_fallback)
        .label("Hint fallback glyphs")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.hint_fallback = !settings.hint_fallback
            });
        })
        .build(kit)
        .key("hint-fallback");

    let in_app = Switch::new(settings.in_app_notifications)
        .label("Show notifications in the window")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.in_app_notifications = !settings.in_app_notifications
            });
        })
        .build(kit)
        .key("in-app-notifications");
    let system = Switch::new(settings.system_notifications)
        .label("Post notifications to the system")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.system_notifications = !settings.system_notifications
            });
        })
        .build(kit)
        .key("system-notifications");

    #[cfg(feature = "mdns")]
    let discover = Switch::new(settings.discover_hosts)
        .label("Find ssh hosts on the local network")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.discover_hosts = !settings.discover_hosts
            });
            crate::discovery::set_enabled(m.config.settings.discover_hosts);
        })
        .build(kit)
        .key("discover-hosts");

    let confirm_paste = Switch::new(settings.confirm_paste)
        .label("Ask before a multi-line paste")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.confirm_paste = !settings.confirm_paste
            });
        })
        .build(kit)
        .key("confirm-paste");

    let at = match settings.tab_style {
        TabStyle::Compact => 0,
        TabStyle::Detailed => 1,
        TabStyle::Grouped => 2,
    };
    let tab_style = SegmentedControl::new(&["Compact", "Detailed", "Grouped"], Some(at))
        .label("Tab style")
        .fit()
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            change(m, |settings| {
                settings.tab_style = [TabStyle::Compact, TabStyle::Detailed, TabStyle::Grouped][at]
            });
        })
        .build(kit)
        .key("tab-style");

    const SCROLLBACK_CHOICES: &[(&str, usize)] = &[
        ("1k", 1_000),
        ("10k", 10_000),
        ("50k", 50_000),
        ("100k", 100_000),
        ("∞", 0),
    ];
    let at = SCROLLBACK_CHOICES
        .iter()
        .position(|(_, lines)| *lines == settings.scrollback_lines)
        .unwrap_or(1);
    let scrollback_lines = SegmentedControl::new(&["1k", "10k", "50k", "100k", "∞"], Some(at))
        .label("Scrollback lines")
        .fit()
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            change(m, |settings| {
                settings.scrollback_lines = SCROLLBACK_CHOICES[at].1
            });
        })
        .build(kit)
        .key("scrollback-lines");

    let snap = Switch::new(settings.scroll_to_bottom_on_input)
        .label("Scroll to the bottom when output arrives")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            change(m, |settings| {
                settings.scroll_to_bottom_on_input = !settings.scroll_to_bottom_on_input
            });
        })
        .build(kit)
        .key("scroll-to-bottom");

    let at = match settings.scrollbar {
        ScrollbarPolicy::Auto => 0,
        ScrollbarPolicy::Always => 1,
        ScrollbarPolicy::Never => 2,
    };
    let scrollbar = SegmentedControl::new(&["Auto", "Always", "Never"], Some(at))
        .label("Scrollbar")
        .width(Some(204.0))
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            change(m, |settings| {
                settings.scrollbar = [
                    ScrollbarPolicy::Auto,
                    ScrollbarPolicy::Always,
                    ScrollbarPolicy::Never,
                ][at]
            });
        })
        .build(kit)
        .key("scrollbar");

    let body = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(24.0)
        .pt(16.0)
        .pb(24.0)
        .gap(24.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .key("general-header")
                .gap(2.0)
                .child(text("General").font(kit.ty.ui_medium).color(kit.c.text_base))
                .child(
                    text("How the terminal closes tabs, handles input and shows notifications.")
                        .font(kit.ty.caption())
                        .color(kit.c.text_muted),
                ),
        )
        .child(section(
            kit,
            "general-closing",
            "Closing",
            vec![
                setting(
                    kit,
                    "Ask before closing a running program",
                    "Confirm when a close would end a program that is still running.",
                    confirm,
                ),
                setting(
                    kit,
                    "Closing a session tab",
                    "Kill the window, or hide it and leave the session running.",
                    on_close,
                ),
            ],
        ))
        .child(section(
            kit,
            "general-mouse",
            "Mouse",
            vec![setting(
                kit,
                "Send right-clicks to a program",
                "When the program reports the mouse, pass the right-click through instead of opening the menu.",
                report,
            )],
        ))
        .child(section(
            kit,
            "general-cwd",
            "Working directory",
            vec![setting(
                kit,
                "Follow the current directory",
                "A new tab or split starts where this tab's shell is, falling back to the profile's directory.",
                inherit_cwd,
            )],
        ))
        .child(section(
            kit,
            "general-scrollback",
            "Scrollback",
            vec![
                setting(
                    kit,
                    "Scrollback lines",
                    "How much history a new pane keeps; ∞ keeps it all. Takes effect when the pane opens.",
                    scrollback_lines,
                ),
                setting(
                    kit,
                    "Scroll to the bottom on output",
                    "New output pulls the view back from history to the live row.",
                    snap,
                ),
                setting(
                    kit,
                    "Scrollbar",
                    "Auto shows it while there is history; Always keeps it; Never hides it.",
                    scrollbar,
                ),
            ],
        ))
        .child(section(
            kit,
            "general-rendering",
            "Rendering",
            vec![setting(
                kit,
                "Hint fallback glyphs",
                "Turn off for a faster first render when your installed faces already look right.",
                hint,
            )],
        ))
        .child(section(
            kit,
            "general-tabs",
            "Tabs",
            vec![setting(
                kit,
                "Tab style",
                "Detailed tabs are taller and show the status subtitle under the title.",
                tab_style,
            )],
        ))
        .child(section(
            kit,
            "general-notifications",
            "Notifications",
            vec![
                setting(
                    kit,
                    "Show notifications in the window",
                    "Display OSC 9 and OSC 777 messages as toasts here, on every platform.",
                    in_app,
                ),
                setting(
                    kit,
                    "Post notifications to the system",
                    "Where Rune supports it: macOS from a bundle and Windows with an identity.",
                    system,
                ),
            ],
        ))
        .child(section(
            kit,
            "general-paste",
            "Paste",
            vec![setting(
                kit,
                "Ask before a multi-line paste",
                "An unbracketed paste with line breaks runs each line; turn this off to send it as it is.",
                confirm_paste,
            )],
        ));
    #[cfg(feature = "mdns")]
    let body = body.child(section(
        kit,
        "general-hosts",
        "Hosts",
        vec![setting(
            kit,
            "Find ssh hosts on the local network",
            "Browse mDNS for announced ssh services and list them with the other hosts.",
            discover,
        )],
    ));
    super::with_actions(None, Vec::new(), body)
}

fn section(kit: &Kit, key: &str, title: &str, rows: Vec<El>) -> El {
    let fill = if kit.dark {
        kit.light(0.035)
    } else {
        kit.dark_a(0.025)
    };
    let mut card = col()
        .key("card")
        .px(12.0)
        .py(6.0)
        .radius(kit.radius.md)
        .fill(fill)
        .border(1.0, kit.c.border_muted);
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            card = card.child(
                el().key(format!("separator-{index}"))
                    .h(1.0)
                    .ml(4.0)
                    .mr(4.0)
                    .fill(kit.c.border_muted)
                    .a11y_hidden(),
            );
        }
        card = card.child(row);
    }
    col()
        .key(key)
        .gap(8.0)
        .child(
            text(title.to_owned())
                .key("header")
                .font(kit.ty.ui_medium)
                .color(kit.c.text_muted)
                .pl(4.0),
        )
        .child(card)
}

fn setting(kit: &Kit, title: &str, description: &str, control: El) -> El {
    row()
        .w_full()
        .min_h(52.0)
        .py(10.0)
        .gap(16.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(2.0)
                .child(
                    text(title.to_owned())
                        .font(kit.ty.ui_medium)
                        .color(kit.c.text_base),
                )
                .child(
                    text(description.to_owned())
                        .font(kit.ty.caption())
                        .color(kit.c.text_muted),
                ),
        )
        .child(control)
}

fn change(model: &mut SettingsModel, edit: impl FnOnce(&mut Settings)) {
    edit(&mut model.config.settings);
    if super::write_config(model) {
        super::push(model);
    }
}
