//! The profiles tab: the editor for the selected profile and the operations
//! on it. A field reaches the config when Enter is pressed or it loses focus.
//! A half-typed value stays in the draft.

use font_picker::FontPicker;
use rune::{col, el, row, text, Cx, El, ScrollSpec, TextEdit};
use rune_kit::{
    Collapsible, ComboboxState, Field, Kit, SegmentedControl, Select, SelectAppearance, Switch,
    TextInput,
};

use super::SettingsModel;
use crate::settings::{self, Profile, ShellSpec};

/// The profile being edited.
pub struct ProfileDraft {
    /// The profile as it was loaded, for revert.
    saved: Profile,
    /// The name the profile has in the config, before this edit.
    pub original: String,
    /// Profile name field.
    pub name: TextEdit,
    /// Font family override field.
    pub font_family: String,
    /// Font family picker state.
    pub font_picker: ComboboxState,
    /// Font size field.
    pub font_size: TextEdit,
    /// The theme's name; empty means the global theme.
    pub theme: String,
    /// Whether the theme list is open.
    pub theme_open: bool,
    /// Starting directory field.
    pub cwd: TextEdit,
    /// Shell program field.
    pub shell_program: TextEdit,
    /// Shell arguments field.
    pub shell_args: TextEdit,
    /// `local`, or the multiplexer a session profile attaches.
    pub backend: String,
    /// Whether the backend list is open.
    pub backend_open: bool,
    /// Session host field.
    pub host: TextEdit,
    /// Extra ssh words (`-A`, `-o ...`), one line.
    pub ssh_args: TextEdit,
    /// Local forwards (`-L`), one per line.
    pub ssh_forward: TextEdit,
    /// Remote forwards (`-R`), one per line.
    pub ssh_remote: TextEdit,
    /// SOCKS port (`-D`).
    pub ssh_dynamic: TextEdit,
    /// Jump host (`-J`).
    pub ssh_jump: TextEdit,
    /// tmux server name field.
    pub server: TextEdit,
    /// Session name field.
    pub session: TextEdit,
    /// Tab group field.
    pub group: TextEdit,
    /// Whether the ssh section is open.
    pub ssh_open: bool,
    /// Close behavior override.
    pub on_close: Option<settings::OnClose>,
    /// Session transport override.
    pub transport: settings::Transport,
    /// Shared ssh connection override.
    pub master: Option<bool>,
    /// Option-as-Alt override.
    pub option_as_alt: settings::OptionAsAlt,
    /// Whether links open through this terminal.
    pub browse: bool,
}

impl ProfileDraft {
    /// The draft for the profile the list has selected.
    pub fn from_selected(model: &SettingsModel) -> Self {
        let name = model
            .config
            .profiles
            .keys()
            .nth(model.selected)
            .cloned()
            .unwrap_or_else(|| settings::DEFAULT_PROFILE.to_owned());
        let profile = model
            .config
            .profile(&name)
            .cloned()
            .unwrap_or_else(Profile::default);
        Self::from_profile(&name, &profile)
    }

    /// Draft a profile from a stored profile.
    pub fn from_profile(name: &str, profile: &Profile) -> Self {
        let (shell_program, shell_args) = profile
            .shell
            .as_ref()
            .map(|shell| {
                (
                    shell.program.clone().unwrap_or_default(),
                    shell.args.join(" "),
                )
            })
            .unwrap_or_default();
        Self {
            saved: profile.clone(),
            original: name.to_owned(),
            name: TextEdit::new(name),
            font_family: profile.font_family.clone(),
            font_picker: ComboboxState::default(),
            font_size: TextEdit::new(profile.font_size.map(format_size).unwrap_or_default()),
            theme: profile.theme.clone().unwrap_or_default(),
            theme_open: false,
            cwd: TextEdit::new(profile.cwd.clone().unwrap_or_default()),
            shell_program: TextEdit::new(shell_program),
            shell_args: TextEdit::new(shell_args),
            backend: profile.backend.clone(),
            backend_open: false,
            host: TextEdit::new(profile.host.clone().unwrap_or_default()),
            ssh_args: TextEdit::new(profile.ssh.args.join(" ")),
            ssh_forward: TextEdit::new(profile.ssh.forward.join("\n")),
            ssh_remote: TextEdit::new(profile.ssh.remote.join("\n")),
            ssh_dynamic: TextEdit::new(
                profile
                    .ssh
                    .dynamic
                    .map(|p| p.to_string())
                    .unwrap_or_default(),
            ),
            ssh_jump: TextEdit::new(profile.ssh.jump.clone().unwrap_or_default()),
            server: TextEdit::new(profile.server.clone().unwrap_or_default()),
            session: TextEdit::new(profile.session.clone().unwrap_or_default()),
            group: TextEdit::new(profile.group.clone().unwrap_or_default()),
            ssh_open: !profile.ssh.is_empty(),
            on_close: profile.on_close,
            transport: profile.transport,
            master: profile.master,
            option_as_alt: profile.option_as_alt,
            browse: profile.browse,
        }
    }

    /// Whether the draft differs from the profile it was loaded from.
    pub fn is_dirty(&self) -> bool {
        match self.to_profile() {
            Ok((name, profile)) => name != self.original || profile != self.saved,
            Err(_) => true,
        }
    }

    /// The profile's theme followed a rename of that theme.
    pub(crate) fn retarget_theme(&mut self, from: &str, to: &str) {
        if self.theme == from {
            self.theme = to.to_owned();
        }
        if self.saved.theme.as_deref() == Some(from) {
            self.saved.theme = Some(to.to_owned());
        }
    }

    /// Puts the fields back as they were loaded.
    pub fn revert(&mut self) {
        let (original, saved) = (self.original.clone(), self.saved.clone());
        *self = Self::from_profile(&original, &saved);
    }

    /// The profile the draft describes, or why it cannot make one.
    pub fn to_profile(&self) -> Result<(String, Profile), String> {
        let name = self.name.text.trim().to_owned();
        if name.is_empty() {
            return Err("A profile needs a name".to_owned());
        }
        if !settings::name_ok(&name) {
            return Err(format!("'{name}' cannot be a file name"));
        }
        let font_family = self.font_family.trim().to_owned();
        if font_family.is_empty() {
            return Err("A profile needs a font family".to_owned());
        }
        let font_size = match self.font_size.text.trim() {
            "" => None,
            text => Some(settings::clamp_font_size(
                text.parse::<f32>()
                    .map_err(|_| format!("'{text}' is not a font size"))?,
            )),
        };
        let server = non_empty(&self.server.text);
        if let Some(server) = server.as_deref().filter(|s| !settings::server_ok(s)) {
            return Err(server_refused(server));
        }
        let ssh = settings::SshOptions {
            args: self.ssh_args.text.split_whitespace().map(str::to_owned).collect(),
            forward: lines(&self.ssh_forward.text),
            remote: lines(&self.ssh_remote.text),
            dynamic: non_empty(&self.ssh_dynamic.text)
                .map(|port| {
                    port.parse::<u16>()
                        .map_err(|_| format!("'{port}' is not a port"))
                })
                .transpose()?,
            jump: non_empty(&self.ssh_jump.text),
        };
        if let Some(refused) = ssh.refused() {
            return Err(refused);
        }
        let shell_program = non_empty(&self.shell_program.text);
        let shell_args: Vec<String> = self
            .shell_args
            .text
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let shell = if shell_program.is_some() || !shell_args.is_empty() {
            Some(ShellSpec {
                program: shell_program,
                args: shell_args,
            })
        } else {
            None
        };
        Ok((
            name,
            Profile {
                font_family,
                font_size,
                theme: non_empty(&self.theme),
                shell,
                cwd: non_empty(&self.cwd.text),
                backend: self.backend.clone(),
                host: non_empty(&self.host.text),
                ssh,
                server,
                session: non_empty(&self.session.text),
                group: non_empty(&self.group.text),
                on_close: self.on_close,
                transport: self.transport,
                master: self.master,
                option_as_alt: self.option_as_alt,
                browse: self.browse,
            },
        ))
    }
}

/// One entry per non-blank line, trimmed.
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn format_size(size: f32) -> String {
    if size.fract().abs() < 0.001 {
        format!("{size:.0}")
    } else {
        format!("{size:.2}")
    }
}

/// Which section of the profile editor is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProfileTab {
    /// What every profile has: its name, theme and font.
    #[default]
    General,
    /// The backend, and the fields that follow from it.
    Session,
}

/// Build the profile editor.
pub fn editor(
    kit: &Kit,
    model: &SettingsModel,
    overlays: &mut Vec<El>,
    cx: &Cx<SettingsModel>,
) -> El {
    let body = match model.profile_tab {
        ProfileTab::General => general_editor(kit, model, overlays, cx),
        ProfileTab::Session => session_editor(kit, model, overlays, cx),
    };
    super::with_actions(Some(sections(kit, model)), actions(kit, model), body)
}

/// The two sections, on the left of the profile actions.
fn sections(kit: &Kit, model: &SettingsModel) -> El {
    row()
        .key("profile-sections")
        .gap(2.0)
        .child(section(
            kit,
            model,
            ProfileTab::General,
            "General",
            "profile-tab-general",
        ))
        .child(section(
            kit,
            model,
            ProfileTab::Session,
            "Session",
            "profile-tab-session",
        ))
}

fn section(kit: &Kit, model: &SettingsModel, tab: ProfileTab, label: &str, key: &str) -> El {
    let on = model.profile_tab == tab;
    let mut chip = row()
        .key(key)
        .h(24.0)
        .px(10.0)
        .center_y()
        .radius(kit.radius.sm)
        .hover(kit.c.hover)
        .on_press(move |m: &mut SettingsModel| m.profile_tab = tab)
        .child(text(label).font(kit.ty.ui).color(if on {
            kit.c.text_base
        } else {
            kit.c.text_muted
        }));
    if on {
        chip = chip
            .fill(kit.c.surface_raised)
            .border(1.0, kit.c.border_muted);
    }
    chip
}

/// The fields every profile has.
fn general_editor(
    kit: &Kit,
    model: &SettingsModel,
    overlays: &mut Vec<El>,
    cx: &Cx<SettingsModel>,
) -> El {
    let draft = &model.profile;
    let body = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(20.0)
        .pt(8.0)
        .pb(16.0)
        .gap(14.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            row()
                .key("profile-general-identity")
                .w_full()
                .gap(12.0)
                .child(
                    Field::new()
                        .label("Name")
                        .control(
                            super::when_finished(
                                TextInput::new(&draft.name)
                                    .placeholder("Profile name")
                                    .width(None)
                                    .on_edit(|m: &mut SettingsModel| &mut m.profile.name),
                                reflect_name,
                            )
                            .build(kit),
                        )
                        .build(kit)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Field::new()
                        .label("Theme")
                        .control(theme_select(kit, model, overlays, cx))
                        .build(kit)
                        .grow(1.0)
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .key("profile-general-font")
                .w_full()
                .gap(12.0)
                .child(
                    Field::new()
                        .label("Font family")
                        .control(font_picker(kit, model, overlays, cx))
                        .build(kit)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Field::new()
                        .label("Font size")
                        .control(
                            super::when_finished(
                                TextInput::new(&draft.font_size)
                                    .placeholder("14")
                                    .width(None)
                                    .on_edit(|m: &mut SettingsModel| &mut m.profile.font_size),
                                reflect_font_size,
                            )
                            .build(kit),
                        )
                        .build(kit)
                        .grow(1.0)
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .key("profile-general-behavior")
                .w_full()
                .gap(12.0)
                .child(half(
                    Field::new()
                        .label("Open links via terminal")
                        .control(browse_switch(kit, model.profile.browse))
                        .build(kit),
                ))
                .child(half(option_field(kit, model))),
        );
    body
}

/// Option as Alt, on the platforms that read it.
fn option_field(kit: &Kit, model: &SettingsModel) -> El {
    if !cfg!(target_os = "macos") {
        return el();
    }
    Field::new()
        .label("Option as Alt")
        .control(option_as_alt(kit, model.profile.option_as_alt))
        .build(kit)
}

/// The backend, and the fields it brings.
fn session_editor(
    kit: &Kit,
    model: &SettingsModel,
    overlays: &mut Vec<El>,
    cx: &Cx<SettingsModel>,
) -> El {
    let draft = &model.profile;
    let attaches = draft.backend != "local";
    let backend = Field::new()
        .label("Backend")
        .control(backend_select(kit, model, overlays, cx))
        .build(kit)
        .grow(1.0)
        .min_w(0.0);
    let body = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(20.0)
        .pt(8.0)
        .pb(16.0)
        .gap(14.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let body = if attaches {
        body.child(
            row()
                .key("profile-backend-target")
                .w_full()
                .gap(12.0)
                .child(backend)
                .child(half(text_field(
                    kit,
                    "Session",
                    &draft.session,
                    "A new one each time",
                    |m| &mut m.profile.session,
                    reflect_session,
                ))),
        )
        .child(
            row()
                .key("profile-backend-host")
                .w_full()
                .gap(12.0)
                .child(half(text_field(
                    kit,
                    "Host",
                    &draft.host,
                    "This machine",
                    |m| &mut m.profile.host,
                    reflect_host,
                )))
                .child(half(text_field(
                    kit,
                    "Server",
                    &draft.server,
                    "The default",
                    |m| &mut m.profile.server,
                    reflect_server,
                ))),
        )
        .child(
            row()
                .key("profile-backend-close")
                .w_full()
                .gap(12.0)
                .child(half(
                    Field::new()
                        .label("On close")
                        .control(on_close(kit, model.profile.on_close))
                        .build(kit),
                ))
                .child(half(
                    Field::new()
                        .label("Transport")
                        .control(transport(kit, model.profile.transport))
                        .build(kit),
                )),
        )
        // Heavy only for those who need it: closed unless the profile uses it.
        .child(el().key("profile-ssh").w_full().child(
            Collapsible::new("Advanced ssh", model.profile.ssh_open)
                .arrow_always()
                .on_toggle(|m: &mut SettingsModel| m.profile.ssh_open = !m.profile.ssh_open)
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .child(half(text_field(
                            kit,
                            "ssh arguments",
                            &draft.ssh_args,
                            "-A, -p 2222, -o Foo=bar",
                            |m| &mut m.profile.ssh_args,
                            reflect_ssh,
                        )))
                        .child(half(text_field(
                            kit,
                            "Jump host",
                            &draft.ssh_jump,
                            "None",
                            |m| &mut m.profile.ssh_jump,
                            reflect_ssh,
                        ))),
                )
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .child(half(text_field(
                            kit,
                            "Local forwards (-L)",
                            &draft.ssh_forward,
                            "8080:localhost:8080",
                            |m| &mut m.profile.ssh_forward,
                            reflect_ssh,
                        )))
                        .child(half(text_field(
                            kit,
                            "Remote forwards (-R)",
                            &draft.ssh_remote,
                            "9000:localhost:9000",
                            |m| &mut m.profile.ssh_remote,
                            reflect_ssh,
                        ))),
                )
                .child(half(text_field(
                    kit,
                    "SOCKS port (-D)",
                    &draft.ssh_dynamic,
                    "None",
                    |m| &mut m.profile.ssh_dynamic,
                    reflect_ssh,
                )))
                .child(half(
                    Field::new()
                        .label("Shared ssh connection")
                        .control(shared_ssh(kit, model.profile.master))
                        .build(kit),
                ))
                .build(kit),
        ))
    } else {
        body.child(
            row()
                .key("profile-local-target")
                .w_full()
                .gap(12.0)
                .child(backend)
                .child(half(text_field(
                    kit,
                    "Working directory",
                    &draft.cwd,
                    "Use current directory",
                    |m| &mut m.profile.cwd,
                    reflect_cwd,
                )))
                .child(half(text_field(
                    kit,
                    "Tab group",
                    &draft.group,
                    "No group",
                    |m| &mut m.profile.group,
                    reflect_group,
                ))),
        )
        .child(
            row()
                .key("profile-local-shell")
                .w_full()
                .gap(12.0)
                .child(half(text_field(
                    kit,
                    "Shell program",
                    &draft.shell_program,
                    "Default shell",
                    |m| &mut m.profile.shell_program,
                    reflect_shell_program,
                )))
                .child(half(text_field(
                    kit,
                    "Shell arguments",
                    &draft.shell_args,
                    "-l",
                    |m| &mut m.profile.shell_args,
                    reflect_shell_args,
                ))),
        )
    };
    body
}

fn text_field(
    kit: &Kit,
    label: &str,
    edit: &TextEdit,
    placeholder: &str,
    field: fn(&mut SettingsModel) -> &mut TextEdit,
    done: fn(&mut SettingsModel),
) -> El {
    Field::new()
        .label(label)
        .control(
            super::when_finished(
                TextInput::new(edit)
                    .placeholder(placeholder)
                    .width(None)
                    .on_edit(field),
                done,
            )
            .build(kit),
        )
        .build(kit)
}

/// A field that takes half of its row.
pub(super) fn half(field: El) -> El {
    field.grow(1.0).min_w(0.0)
}

/// Whether the profile runs a shell here or attaches a tmux or rmux session.
fn backend_select(
    kit: &Kit,
    model: &SettingsModel,
    overlays: &mut Vec<El>,
    cx: &Cx<SettingsModel>,
) -> El {
    let mut select = Select::new("profile-backend", &BACKENDS)
        .label("Backend")
        .appearance(SelectAppearance::Field)
        .current(Some(model.profile.backend.as_str()))
        .fill()
        .open(model.profile.backend_open);
    if let Some([width, _]) = cx.layout_size("profile-backend-trigger") {
        select = select.menu_width(width);
    }
    select
        .on_toggle(|m: &mut SettingsModel| {
            m.profile.backend_open = !m.profile.backend_open;
        })
        .on_close(|m: &mut SettingsModel| {
            m.profile.backend_open = false;
        })
        .on_choose(|m: &mut SettingsModel, value: &str, _tx| {
            m.profile.backend = value.to_owned();
            m.profile.backend_open = false;
            reflect_backend(m);
        })
        .build(kit, overlays)
}

const BACKENDS: [&str; 3] = ["local", "tmux", "rmux"];

/// Whether closing a session's tab or last pane kills the window, keeps it
/// running, hidden, or does what the General tab says.
fn on_close(kit: &Kit, current: Option<settings::OnClose>) -> El {
    use settings::OnClose;
    let at = match current {
        None => 0,
        Some(OnClose::Kill) => 1,
        Some(OnClose::Detach) => 2,
    };
    SegmentedControl::new(&["Default", "Kill", "Detach"], Some(at))
        .label("On close")
        .width(None)
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            m.profile.on_close = [None, Some(OnClose::Kill), Some(OnClose::Detach)][at];
            reflect_field(m, |draft, profile| {
                let changed = profile.on_close != draft.on_close;
                profile.on_close = draft.on_close;
                Ok(changed)
            });
        })
        .build(kit)
}

/// One shared ssh connection: the host's default, on, or off.
fn shared_ssh(kit: &Kit, current: Option<bool>) -> El {
    let at = match current {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    };
    SegmentedControl::new(&["Default", "On", "Off"], Some(at))
        .label("Shared ssh connection")
        .width(None)
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            m.profile.master = [None, Some(true), Some(false)][at];
            reflect_field(m, |draft, profile| {
                let changed = profile.master != draft.master;
                profile.master = draft.master;
                Ok(changed)
            });
        })
        .build(kit)
}

/// ssh for as long as its connection lasts, or the agent, which roams.
fn transport(kit: &Kit, current: settings::Transport) -> El {
    use settings::Transport;
    let at = match current {
        Transport::Ssh => 0,
        Transport::Agent => 1,
    };
    SegmentedControl::new(&["ssh", "Agent"], Some(at))
        .label("Transport")
        .width(None)
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            m.profile.transport = [Transport::Ssh, Transport::Agent][at];
            reflect_field(m, |draft, profile| {
                let changed = profile.transport != draft.transport;
                profile.transport = draft.transport;
                Ok(changed)
            });
        })
        .build(kit)
}

/// Send link opens back through the terminal with a `BROWSER` helper.
fn browse_switch(kit: &Kit, current: bool) -> El {
    Switch::new(current)
        .label("Inject a BROWSER helper for links")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            m.profile.browse = !m.profile.browse;
            reflect_field(m, |draft, profile| {
                let changed = profile.browse != draft.browse;
                profile.browse = draft.browse;
                Ok(changed)
            });
        })
        .build(kit)
}

/// Which Option keys send Alt, as Meta. Off, Option types the layout's characters.
fn option_as_alt(kit: &Kit, current: settings::OptionAsAlt) -> El {
    use settings::OptionAsAlt;
    const KEYS: [OptionAsAlt; 4] = [
        OptionAsAlt::None,
        OptionAsAlt::Left,
        OptionAsAlt::Right,
        OptionAsAlt::Both,
    ];
    let at = KEYS.iter().position(|keys| *keys == current);
    SegmentedControl::new(&["Off", "Left", "Right", "Both"], at)
        .label("Option as Alt")
        .width(None)
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            m.profile.option_as_alt = KEYS[at];
            reflect_field(m, |draft, profile| {
                let changed = profile.option_as_alt != draft.option_as_alt;
                profile.option_as_alt = draft.option_as_alt;
                Ok(changed)
            });
        })
        .build(kit)
}

/// The theme the profile uses, chosen from the built-in and the custom ones.
/// An empty theme inherits the global one.
fn theme_select(
    kit: &Kit,
    model: &SettingsModel,
    overlays: &mut Vec<El>,
    cx: &Cx<SettingsModel>,
) -> El {
    let names = super::themes::names(&model.config);
    let current = match model.profile.theme.is_empty() {
        true => None,
        false => Some(model.profile.theme.as_str()),
    };
    let inherit = if model.config.follows_appearance() {
        "Appearance".to_owned()
    } else {
        model.config.settings.theme.clone()
    };
    let mut select = Select::new("profile-theme", names.as_slice())
        .label("Theme")
        .appearance(SelectAppearance::Field)
        .placeholder(format!("Inherit ({inherit})"))
        .current(current)
        .fill()
        .open(model.profile.theme_open);
    if let Some([width, _]) = cx.layout_size("profile-theme-trigger") {
        select = select.menu_width(width);
    }
    select
        .on_toggle(|m: &mut SettingsModel| {
            m.profile.theme_open = !m.profile.theme_open;
        })
        .on_close(|m: &mut SettingsModel| {
            m.profile.theme_open = false;
        })
        .on_choose(|m: &mut SettingsModel, value: &str, _tx| {
            m.profile.theme = value.to_owned();
            m.profile.theme_open = false;
            reflect_profile_theme(m);
            preview_theme(m);
        })
        .build(kit, overlays)
}

/// Shows the theme the profile has in the terminal and in this window.
pub fn preview_theme(model: &mut SettingsModel) {
    let palette = match model.profile.theme.is_empty() {
        true => model.config.resolve_palette(),
        false => super::themes::palette(&model.config, &model.profile.theme),
    };
    super::preview(model, palette);
}

/// Build the profile list's action bar.
pub fn actions(kit: &Kit, model: &SettingsModel) -> Vec<El> {
    let dirty = model.profile.is_dirty();
    vec![
        super::action(kit, "profile-save", &super::SAVE, "Save", dirty, save),
        super::action(
            kit,
            "profile-revert",
            &super::REVERT,
            "Revert",
            dirty,
            revert,
        ),
        super::action(
            kit,
            "profile-duplicate",
            kit.glyph.copy,
            "Duplicate",
            true,
            duplicate,
        ),
        super::action(
            kit,
            "profile-delete",
            kit.glyph.close,
            "Delete",
            model.config.profiles.len() > 1,
            delete,
        ),
    ]
}

/// Puts the name into the list. The rest of the draft stays, so a field that
/// is still focused keeps its caret.
pub(crate) fn reflect_name(model: &mut SettingsModel) {
    let name = model.profile.name.text.trim().to_owned();
    if name.is_empty() {
        model.status = Some("A profile needs a name".to_owned());
        return;
    }
    if !settings::name_ok(&name) {
        model.status = Some(format!("'{name}' cannot be a file name"));
        return;
    }
    if name == model.profile.original {
        if model.profile.name.text != name {
            model.profile.name.replace_text(name);
        }
        model.status = None;
        return;
    }
    if !model.config.rename_profile(&model.profile.original, &name) {
        model.status = Some(format!("A profile named '{name}' already exists"));
        return;
    }
    model.profile.original = name.clone();
    if model.profile.name.text != name {
        model.profile.name.replace_text(&name);
    }
    if let Some(index) = model.config.profiles.keys().position(|key| key == &name) {
        model.selected = index;
    }
    model.status = None;
    if super::write_config(model) {
        super::push(model);
    }
}

/// Writes one finished field. The rest of the draft stays, so a field that is
/// still focused keeps its caret.
fn reflect_field(
    model: &mut SettingsModel,
    edit: impl FnOnce(&mut ProfileDraft, &mut Profile) -> Result<bool, String>,
) {
    let Some(mut profile) = model.config.profiles.get(&model.profile.original).cloned() else {
        return;
    };
    match edit(&mut model.profile, &mut profile) {
        Err(err) => model.status = Some(err),
        Ok(false) => model.status = None,
        Ok(true) => {
            model.profile.saved = profile.clone();
            let name = model.profile.original.clone();
            model.config.profiles.insert(name, profile);
            model.status = None;
            if super::write_config(model) {
                super::push(model);
            }
        }
    }
}

/// The families the grid can draw, as the field the box around it leaves room for.
fn font_picker(
    kit: &Kit,
    model: &SettingsModel,
    overlays: &mut Vec<El>,
    cx: &Cx<SettingsModel>,
) -> El {
    let picker = FontPicker::new(
        "profile-font",
        &model.profile.font_picker,
        term_grid::monospace_families(),
        |m: &mut SettingsModel| &mut m.profile.font_picker,
    )
    .current(&model.profile.font_family)
    .note(term_grid::BUNDLED_FAMILY, "Bundled")
    .on_choose(|m: &mut SettingsModel, family, _tx| choose_font_family(m, family));
    #[cfg(feature = "font-cascadia")]
    let picker = picker.note(term_grid::CASCADIA_FAMILY, "Bundled");
    let mut picker = picker;
    if let Some([width, _]) = cx.layout_size("profile-font-box") {
        picker = picker.width(width);
    }
    el().key("profile-font-box")
        .w_full()
        .child(picker.build(kit, overlays))
}

pub(crate) fn choose_font_family(model: &mut SettingsModel, family: &str) {
    reflect_field(model, |draft, profile| {
        draft.font_family = family.to_owned();
        let family = family.to_owned();
        let changed = profile.font_family != family;
        profile.font_family = family;
        Ok(changed)
    });
}

pub(crate) fn reflect_font_size(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let text = draft.font_size.text.trim();
        let size = match text {
            "" => None,
            text => Some(settings::clamp_font_size(
                text.parse::<f32>()
                    .map_err(|_| format!("'{text}' is not a font size"))?,
            )),
        };
        let shown = size.map(format_size).unwrap_or_default();
        show(&mut draft.font_size, &shown);
        let changed = profile.font_size != size;
        profile.font_size = size;
        Ok(changed)
    });
}

fn reflect_shell_program(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let program = non_empty(&draft.shell_program.text);
        show(&mut draft.shell_program, program.as_deref().unwrap_or(""));
        Ok(set_program(&mut profile.shell, program))
    });
}

fn reflect_shell_args(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let args: Vec<String> = draft
            .shell_args
            .text
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        show(&mut draft.shell_args, &args.join(" "));
        Ok(set_args(&mut profile.shell, args))
    });
}

pub(crate) fn reflect_group(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let group = non_empty(&draft.group.text);
        show(&mut draft.group, group.as_deref().unwrap_or(""));
        let changed = profile.group != group;
        profile.group = group;
        Ok(changed)
    });
}

pub(crate) fn reflect_cwd(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let cwd = non_empty(&draft.cwd.text);
        show(&mut draft.cwd, cwd.as_deref().unwrap_or(""));
        let changed = profile.cwd != cwd;
        profile.cwd = cwd;
        Ok(changed)
    });
}

fn reflect_backend(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let changed = profile.backend != draft.backend;
        profile.backend = draft.backend.clone();
        Ok(changed)
    });
}

/// Every ssh field lands through the same reflection: the draft is the source,
/// and the profile is re-made from it, so one field's edit cannot leave another's
/// value stale.
fn reflect_ssh(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let ssh = match draft.to_profile() {
            Ok((_, fresh)) => fresh.ssh,
            Err(err) => return Err(err),
        };
        let changed = profile.ssh != ssh;
        profile.ssh = ssh;
        Ok(changed)
    });
}

fn reflect_host(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let host = non_empty(&draft.host.text);
        show(&mut draft.host, host.as_deref().unwrap_or(""));
        let changed = profile.host != host;
        profile.host = host;
        Ok(changed)
    });
}

fn server_refused(server: &str) -> String {
    format!("'{server}' cannot name a server: letters, digits, '-', '_' and '.'")
}

/// The server's `-L` name, which the menu carries in its ids.
fn reflect_server(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let server = non_empty(&draft.server.text);
        if let Some(server) = server.as_deref().filter(|s| !settings::server_ok(s)) {
            return Err(server_refused(server));
        }
        show(&mut draft.server, server.as_deref().unwrap_or(""));
        let changed = profile.server != server;
        profile.server = server;
        Ok(changed)
    });
}

fn reflect_session(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let session = non_empty(&draft.session.text);
        show(&mut draft.session, session.as_deref().unwrap_or(""));
        let changed = profile.session != session;
        profile.session = session;
        Ok(changed)
    });
}

fn reflect_profile_theme(model: &mut SettingsModel) {
    reflect_field(model, |draft, profile| {
        let theme = non_empty(&draft.theme);
        let changed = profile.theme != theme;
        profile.theme = theme;
        Ok(changed)
    });
}

fn show(edit: &mut TextEdit, text: &str) {
    if edit.text != text {
        edit.replace_text(text);
    }
}

fn set_program(shell: &mut Option<ShellSpec>, program: Option<String>) -> bool {
    let current = shell.as_ref().and_then(|spec| spec.program.clone());
    if current == program {
        return false;
    }
    match shell {
        Some(spec) => spec.program = program,
        None => {
            *shell = Some(ShellSpec {
                program,
                args: Vec::new(),
            })
        }
    }
    if shell.as_ref().is_some_and(ShellSpec::is_empty) {
        *shell = None;
    }
    true
}

fn set_args(shell: &mut Option<ShellSpec>, args: Vec<String>) -> bool {
    let current = shell
        .as_ref()
        .map(|spec| spec.args.clone())
        .unwrap_or_default();
    if current == args {
        return false;
    }
    match shell {
        Some(spec) => spec.args = args,
        None => {
            *shell = Some(ShellSpec {
                program: None,
                args,
            })
        }
    }
    if shell.as_ref().is_some_and(ShellSpec::is_empty) {
        *shell = None;
    }
    true
}

/// Writes the draft into the config, renaming the profile when its name
/// changed. `false` when it could not.
pub(crate) fn commit(model: &mut SettingsModel) -> bool {
    let (name, profile) = match model.profile.to_profile() {
        Ok(profile) => profile,
        Err(err) => {
            model.status = Some(err);
            return false;
        }
    };
    let original = model.profile.original.clone();
    if name != original && !model.config.rename_profile(&original, &name) {
        model.status = Some(format!("A profile named '{name}' already exists"));
        return false;
    }
    let changed = name != original || model.config.profiles.get(&original) != Some(&profile);
    model.config.profiles.insert(name.clone(), profile);
    model.profile.original = name.clone();
    changed
}

/// Writes the draft into the config and hands it to the terminal.
pub fn save(model: &mut SettingsModel) {
    if !commit(model) {
        return;
    }
    select_by_name(model, &model.profile.original.clone());
    if super::write_config(model) {
        super::push(model);
    }
}

/// Puts the draft back as it was loaded, and the terminal with it.
pub fn revert(model: &mut SettingsModel) {
    model.profile.revert();
    model.status = None;
    super::restore(model);
}

/// Makes the profile the one new sessions use.
pub fn set_default(model: &mut SettingsModel, name: &str) {
    if model.config.set_default_profile(name) && super::write_config(model) {
        super::push(model);
    }
}

/// Copies the selected profile under a free name.
pub fn duplicate(model: &mut SettingsModel) {
    let Some(name) = selected_name(model) else {
        return;
    };
    let Some(profile) = model.config.profile(&name).cloned() else {
        return;
    };
    let copy = model.config.unique_profile_name(&format!("{name} Copy"));
    model.config.profiles.insert(copy.clone(), profile);
    select_by_name(model, &copy);
    if super::write_config(model) {
        super::push(model);
    }
}

/// Removes the selected profile.
pub fn delete(model: &mut SettingsModel) {
    let Some(name) = selected_name(model) else {
        return;
    };
    if !model.config.remove_profile(&name) {
        model.status = Some("The last profile stays".to_owned());
        return;
    }
    model.selected = model
        .selected
        .min(model.config.profiles.len().saturating_sub(1));
    model.profile = ProfileDraft::from_selected(model);
    if super::write_config(model) {
        super::push(model);
    }
}

/// Adds a profile with the default settings.
pub fn create(model: &mut SettingsModel) {
    let name = model.config.unique_profile_name("Profile");
    model
        .config
        .profiles
        .insert(name.clone(), Profile::default());
    select_by_name(model, &name);
    if super::write_config(model) {
        super::push(model);
    }
}

/// A profile the terminal saved. The window's own config would drop it on its
/// next write, and the row the editor shows stays selected.
pub(crate) fn add(model: &mut SettingsModel, name: String, profile: Profile) {
    let selected = (model.tab == super::Tab::Profiles)
        .then(|| selected_name(model))
        .flatten();
    model.config.profiles.insert(name, profile);
    if let Some(index) =
        selected.and_then(|name| model.config.profiles.keys().position(|key| *key == name))
    {
        model.selected = index;
    }
}

fn selected_name(model: &SettingsModel) -> Option<String> {
    model.config.profiles.keys().nth(model.selected).cloned()
}

/// The list is sorted, so a name moves the row it sits on.
fn select_by_name(model: &mut SettingsModel, name: &str) {
    if let Some(index) = model.config.profiles.keys().position(|key| key == name) {
        model.selected = index;
    }
    model.profile = ProfileDraft::from_selected(model);
}
