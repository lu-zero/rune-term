//! The hosts tab: one host's defaults, and the operations on them. A field
//! reaches the config when Enter is pressed or it loses focus.

use rune::{col, el, row, text, El, ScrollSpec, TextEdit};
use rune_kit::{Collapsible, Field, Kit, SegmentedControl, Switch, TextInput};

use super::SettingsModel;
use crate::settings::{self, HostConfig, HostMux, SshOptions, Transport};

/// The host being edited.
pub struct HostDraft {
    /// The host as it was loaded, for revert.
    saved: HostConfig,
    /// The name the host has in the config, before this edit.
    pub original: String,
    /// Host name field.
    pub name: TextEdit,
    /// ssh arguments field.
    pub ssh_args: TextEdit,
    /// Jump host field.
    pub ssh_jump: TextEdit,
    /// Local forwards field.
    pub ssh_forward: TextEdit,
    /// Remote forwards field.
    pub ssh_remote: TextEdit,
    /// SOCKS port field.
    pub ssh_dynamic: TextEdit,
    /// How a session reaches the host.
    pub transport: Transport,
    /// Whether one shared ssh connection is kept.
    pub master: bool,
    /// Whether the ssh section is open.
    pub ssh_open: bool,
    /// Whether the menu offers tmux there.
    pub tmux_enabled: bool,
    /// tmux's socket name field.
    pub tmux_socket: TextEdit,
    /// Whether the menu offers rmux there.
    pub rmux_enabled: bool,
    /// rmux's socket name field.
    pub rmux_socket: TextEdit,
}

impl HostDraft {
    /// The draft for the host the list has selected.
    pub fn from_selected(model: &SettingsModel) -> Self {
        let name = model
            .config
            .hosts
            .keys()
            .nth(model.selected)
            .cloned()
            .unwrap_or_default();
        let host = model
            .config
            .hosts
            .get(&name)
            .cloned()
            .unwrap_or_default();
        Self::from_host(&name, &host)
    }

    /// Draft a host from a stored one.
    pub fn from_host(name: &str, host: &HostConfig) -> Self {
        Self {
            saved: host.clone(),
            original: name.to_owned(),
            name: TextEdit::new(name),
            ssh_args: TextEdit::new(host.ssh.args.join(" ")),
            ssh_jump: TextEdit::new(host.ssh.jump.clone().unwrap_or_default()),
            ssh_forward: TextEdit::new(host.ssh.forward.join("\n")),
            ssh_remote: TextEdit::new(host.ssh.remote.join("\n")),
            ssh_dynamic: TextEdit::new(
                host.ssh
                    .dynamic
                    .map(|port| port.to_string())
                    .unwrap_or_default(),
            ),
            transport: host.transport,
            master: host.master,
            ssh_open: !host.ssh.is_empty(),
            tmux_enabled: host.tmux.enabled,
            tmux_socket: TextEdit::new(host.tmux.socket.clone().unwrap_or_default()),
            rmux_enabled: host.rmux.enabled,
            rmux_socket: TextEdit::new(host.rmux.socket.clone().unwrap_or_default()),
        }
    }

    /// Whether the draft differs from the host it was loaded from.
    pub fn is_dirty(&self) -> bool {
        match self.to_host() {
            Ok((name, host)) => name != self.original || host != self.saved,
            Err(_) => true,
        }
    }

    /// Puts the fields back as they were loaded.
    pub fn revert(&mut self) {
        let (original, saved) = (self.original.clone(), self.saved.clone());
        *self = Self::from_host(&original, &saved);
    }

    /// The host the draft describes, or why it cannot make one.
    pub fn to_host(&self) -> Result<(String, HostConfig), String> {
        let name = self.name.text.trim().to_owned();
        if name.is_empty() {
            return Err("A host needs a name".to_owned());
        }
        if name.contains(char::is_whitespace) {
            return Err(format!("'{name}' cannot name a host"));
        }
        let socket = |edit: &TextEdit| {
            let text = edit.text.trim().to_owned();
            if text.is_empty() {
                return Ok(None);
            }
            if !settings::server_ok(&text) {
                return Err(format!(
                    "'{text}' cannot name a server: letters, digits, '-', '_' and '.'"
                ));
            }
            Ok(Some(text))
        };
        let ssh = SshOptions {
            args: self
                .ssh_args
                .text
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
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
        Ok((
            name,
            HostConfig {
                ssh,
                transport: self.transport,
                tmux: HostMux {
                    enabled: self.tmux_enabled,
                    socket: socket(&self.tmux_socket)?,
                },
                rmux: HostMux {
                    enabled: self.rmux_enabled,
                    socket: socket(&self.rmux_socket)?,
                },
                master: self.master,
            },
        ))
    }
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Build the host editor.
pub fn editor(kit: &Kit, model: &SettingsModel) -> El {
    if model.config.hosts.is_empty() {
        let body = col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(20.0)
            .pt(8.0)
            .child(
                text("No hosts yet: add one from the list.")
                    .font(kit.ty.ui)
                    .color(kit.c.text_muted),
            );
        return super::with_actions(None, Vec::new(), body);
    }
    let draft = &model.host;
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
                .w_full()
                .gap(12.0)
                .child(
                    Field::new()
                        .label("Name")
                        .control(
                            super::when_finished(
                                TextInput::new(&draft.name)
                                    .placeholder("Host name")
                                    .width(None)
                                    .on_edit(|m: &mut SettingsModel| &mut m.host.name),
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
                        .label("Transport")
                        .control(transport(kit, model.host.transport))
                        .build(kit)
                        .grow(1.0)
                        .min_w(0.0),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(
                    Field::new()
                        .label("Shared ssh connection")
                        .control(master(kit, model.host.master))
                        .build(kit)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(el().grow(1.0)),
        )
        .child(
            Collapsible::new("ssh options", model.host.ssh_open)
                .arrow_always()
                .on_toggle(|m: &mut SettingsModel| m.host.ssh_open = !m.host.ssh_open)
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .child(half(text_field(
                            kit,
                            "ssh arguments",
                            &draft.ssh_args,
                            "-A, -p 2222, -o Foo=bar",
                            |m| &mut m.host.ssh_args,
                            reflect_ssh,
                        )))
                        .child(half(text_field(
                            kit,
                            "Jump host",
                            &draft.ssh_jump,
                            "None",
                            |m| &mut m.host.ssh_jump,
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
                            |m| &mut m.host.ssh_forward,
                            reflect_ssh,
                        )))
                        .child(half(text_field(
                            kit,
                            "Remote forwards (-R)",
                            &draft.ssh_remote,
                            "9000:localhost:9000",
                            |m| &mut m.host.ssh_remote,
                            reflect_ssh,
                        ))),
                )
                .child(half(text_field(
                    kit,
                    "SOCKS port (-D)",
                    &draft.ssh_dynamic,
                    "None",
                    |m| &mut m.host.ssh_dynamic,
                    reflect_ssh,
                )))
                .build(kit),
        )
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(half(
                    Field::new()
                        .label("tmux")
                        .control(switch(kit, model.host.tmux_enabled, |m: &mut SettingsModel| {
                            m.host.tmux_enabled = !m.host.tmux_enabled;
                            reflect_mux(m);
                        }))
                        .build(kit),
                ))
                .child(half(text_field(
                    kit,
                    "tmux socket (-L)",
                    &draft.tmux_socket,
                    "The default",
                    |m| &mut m.host.tmux_socket,
                    reflect_mux,
                ))),
        )
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(half(
                    Field::new()
                        .label("rmux")
                        .control(switch(kit, model.host.rmux_enabled, |m: &mut SettingsModel| {
                            m.host.rmux_enabled = !m.host.rmux_enabled;
                            reflect_mux(m);
                        }))
                        .build(kit),
                ))
                .child(half(text_field(
                    kit,
                    "rmux socket (-L)",
                    &draft.rmux_socket,
                    "The default",
                    |m| &mut m.host.rmux_socket,
                    reflect_mux,
                ))),
        );
    super::with_actions(None, actions(kit, model), body)
}

fn half(field: El) -> El {
    field.grow(1.0).min_w(0.0)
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

fn switch(
    kit: &Kit,
    on: bool,
    toggle: impl Fn(&mut SettingsModel) + 'static,
) -> El {
    Switch::new(on)
        .label("Offered in the menu")
        .hide_label()
        .on_toggle(toggle)
        .build(kit)
}

fn transport(kit: &Kit, current: Transport) -> El {
    let at = match current {
        Transport::Ssh => 0,
        Transport::Agent => 1,
    };
    SegmentedControl::new(&["ssh", "Agent"], Some(at))
        .label("Transport")
        .width(None)
        .on_pick(|m: &mut SettingsModel, at, _tx| {
            m.host.transport = [Transport::Ssh, Transport::Agent][at];
            reflect_field(m, |draft, host| {
                let changed = host.transport != draft.transport;
                host.transport = draft.transport;
                Ok(changed)
            });
        })
        .build(kit)
}

fn master(kit: &Kit, current: bool) -> El {
    Switch::new(current)
        .label("Keep one shared ssh connection")
        .hide_label()
        .on_toggle(|m: &mut SettingsModel| {
            m.host.master = !m.host.master;
            reflect_field(m, |draft, host| {
                let changed = host.master != draft.master;
                host.master = draft.master;
                Ok(changed)
            });
        })
        .build(kit)
}

/// Build the host list's action bar.
pub fn actions(kit: &Kit, model: &SettingsModel) -> Vec<El> {
    let dirty = model.host.is_dirty();
    vec![
        super::action(kit, "host-save", &super::SAVE, "Save", dirty, save),
        super::action(kit, "host-revert", &super::REVERT, "Revert", dirty, revert),
        super::action(kit, "host-delete", kit.glyph.close, "Delete", true, delete),
    ]
}

/// Puts the name into the list. The rest of the draft stays, so a field that
/// is still focused keeps its caret.
pub(crate) fn reflect_name(model: &mut SettingsModel) {
    let name = model.host.name.text.trim().to_owned();
    if name.is_empty() {
        model.status = Some("A host needs a name".to_owned());
        return;
    }
    if name.contains(char::is_whitespace) {
        model.status = Some(format!("'{name}' cannot name a host"));
        return;
    }
    if name == model.host.original {
        if model.host.name.text != name {
            model.host.name.replace_text(name);
        }
        model.status = None;
        return;
    }
    if model.config.hosts.contains_key(&name) {
        model.status = Some(format!("A host named '{name}' already exists"));
        return;
    }
    if let Some(host) = model.config.hosts.remove(&model.host.original) {
        model.config.hosts.insert(name.clone(), host);
    }
    model.host.original = name.clone();
    if model.host.name.text != name {
        model.host.name.replace_text(&name);
    }
    if let Some(index) = model.config.hosts.keys().position(|key| key == &name) {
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
    edit: impl FnOnce(&mut HostDraft, &mut HostConfig) -> Result<bool, String>,
) {
    let Some(mut host) = model.config.hosts.get(&model.host.original).cloned() else {
        return;
    };
    match edit(&mut model.host, &mut host) {
        Err(err) => model.status = Some(err),
        Ok(false) => model.status = None,
        Ok(true) => {
            model.host.saved = host.clone();
            let name = model.host.original.clone();
            model.config.hosts.insert(name, host);
            model.status = None;
            if super::write_config(model) {
                super::push(model);
            }
        }
    }
}

fn reflect_ssh(model: &mut SettingsModel) {
    reflect_field(model, |draft, host| {
        let ssh = match draft.to_host() {
            Ok((_, fresh)) => fresh.ssh,
            Err(err) => return Err(err),
        };
        let changed = host.ssh != ssh;
        host.ssh = ssh;
        Ok(changed)
    });
}

pub(crate) fn reflect_mux(model: &mut SettingsModel) {
    reflect_field(model, |draft, host| {
        let (tmux_socket, rmux_socket) = match draft.to_host() {
            Ok((_, fresh)) => (fresh.tmux.socket, fresh.rmux.socket),
            Err(err) => return Err(err),
        };
        let tmux = HostMux {
            enabled: draft.tmux_enabled,
            socket: tmux_socket,
        };
        let rmux = HostMux {
            enabled: draft.rmux_enabled,
            socket: rmux_socket,
        };
        let changed = host.tmux != tmux || host.rmux != rmux;
        host.tmux = tmux;
        host.rmux = rmux;
        Ok(changed)
    });
}

/// Writes the draft into the config, renaming the host when its name changed.
pub(crate) fn commit(model: &mut SettingsModel) -> bool {
    let (name, host) = match model.host.to_host() {
        Ok(host) => host,
        Err(err) => {
            model.status = Some(err);
            return false;
        }
    };
    let original = model.host.original.clone();
    if name != original {
        if model.config.hosts.contains_key(&name) {
            model.status = Some(format!("A host named '{name}' already exists"));
            return false;
        }
        model.config.hosts.remove(&original);
    }
    let changed = name != original || model.config.hosts.get(&original) != Some(&host);
    model.config.hosts.insert(name.clone(), host);
    model.host.original = name.clone();
    changed
}

/// Writes the draft into the config and hands it to the terminal.
pub fn save(model: &mut SettingsModel) {
    if !commit(model) {
        return;
    }
    if super::write_config(model) {
        super::push(model);
    }
}

/// Puts the draft back as it was loaded.
pub fn revert(model: &mut SettingsModel) {
    model.host.revert();
    model.status = None;
}

/// Removes the selected host.
pub fn delete(model: &mut SettingsModel) {
    let name = model.host.original.clone();
    if model.config.hosts.remove(&name).is_none() {
        return;
    }
    model.selected = model
        .selected
        .min(model.config.hosts.len().saturating_sub(1));
    model.host = HostDraft::from_selected(model);
    if super::write_config(model) {
        super::push(model);
    }
}

/// Adds a host with the default settings.
pub fn create(model: &mut SettingsModel) {
    let mut name = "Host".to_owned();
    let mut n = 2u32;
    while model.config.hosts.contains_key(&name) {
        name = format!("Host {n}");
        n += 1;
    }
    model.config.hosts.insert(name.clone(), HostConfig::default());
    model.selected = model
        .config
        .hosts
        .keys()
        .position(|key| key == &name)
        .unwrap_or(0);
    model.host = HostDraft::from_selected(model);
    if super::write_config(model) {
        super::push(model);
    }
}
