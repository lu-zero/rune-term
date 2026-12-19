//! Which multiplexer a group talks to, and over what: tmux or rmux, here or on
//! an ssh host. Both speak tmux's control mode, so only the command differs.

use std::process::Command;
#[cfg(unix)]
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Program {
    Tmux,
    Rmux,
}

impl Program {
    pub fn name(self) -> &'static str {
        match self {
            Program::Tmux => "tmux",
            Program::Rmux => "rmux",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "tmux" => Some(Program::Tmux),
            "rmux" => Some(Program::Rmux),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Target {
    pub program: Program,
    /// An ssh destination, as `ssh` takes it: a host, `user@host`, or a config alias.
    pub host: Option<String>,
    /// A server other than the default one, tmux's `-L`.
    pub socket: Option<String>,
    /// The ssh options the profile adds, before the host.
    pub ssh: Vec<String>,
}

impl Target {
    pub fn local(program: Program) -> Self {
        Self {
            program,
            host: None,
            socket: None,
            ssh: Vec::new(),
        }
    }

    /// The group's label before the multiplexer names the session.
    pub fn label(&self, session: &str) -> String {
        let label = match &self.host {
            Some(host) => format!("{session}@{host}"),
            None => session.to_owned(),
        };
        match &self.socket {
            Some(server) => format!("{label} ({server})"),
            None => label,
        }
    }

    /// The multiplexer with `args`. On a host, ssh joins its arguments into one
    /// line for the remote shell, so each is quoted. BatchMode keeps ssh from
    /// waiting on a password prompt nobody can see, and the timeout on a host that is down.
    pub fn command(&self, args: &[String]) -> Command {
        let mut line: Vec<&str> = vec![self.program.name()];
        if let Some(socket) = &self.socket {
            line.extend(["-L", socket]);
        }
        line.extend(args.iter().map(String::as_str));
        self.run(&line)
    }

    /// `line`, a program and its arguments, here or on the host. Either way the
    /// multiplexer's client carries TERM and COLORTERM: without a TERM it cannot
    /// name the terminal, so it stops answering device attributes and color
    /// queries itself and forwards them to rune-term, whose answers then land in
    /// the pane's input. TERM is xterm-256color, not the pane's rio entry: what
    /// the multiplexer needs is a name whose capabilities match what it will
    /// forward, not our own.
    pub fn run(&self, line: &[&str]) -> Command {
        self.run_with(line, None)
    }

    /// [`Self::run`] over a shared ssh connection: the first call opens the
    /// master and keeps it, so its forwardings (a forwarded agent) outlive
    /// the command, and later calls reuse it.
    #[cfg(unix)]
    pub fn run_shared(&self, line: &[&str]) -> Command {
        let control = self.host.as_ref().and_then(|_| master(self));
        self.run_with(line, control.as_deref())
    }

    fn run_with(&self, line: &[&str], control: Option<&Path>) -> Command {
        match &self.host {
            None => {
                let mut command = Command::new(line[0]);
                command
                    .args(&line[1..])
                    .env("TERM", REMOTE_TERM)
                    .env("COLORTERM", "truecolor");
                command
            }
            Some(host) => {
                let mut command = Command::new("ssh");
                // The profile's options go before `--`: after the host every
                // word would be part of the remote command instead.
                command.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
                if let Some(control) = control {
                    command
                        .args(["-o", "ControlMaster=auto"])
                        .arg("-o")
                        .arg(format!("ControlPath={}", control.display()))
                        .args(["-o", "ControlPersist=yes"]);
                }
                command
                    .args(&self.ssh)
                    .args(["--", host])
                    .arg(format!(
                        "TERM={} COLORTERM=truecolor {}",
                        REMOTE_TERM,
                        line.iter()
                            .map(|arg| quote(arg))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                command
            }
        }
    }
}

/// The TERM a remote multiplexer client runs with.
const REMOTE_TERM: &str = "xterm-256color";

/// One word for a POSIX shell, whatever it holds.
pub(super) fn quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

#[cfg(unix)]
mod shared {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::Target;

    /// The masters this app opened, with their hosts, to close at exit.
    static MASTERS: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());

    /// The control socket of a target's host, short enough for a unix socket.
    pub(super) fn control_path(target: &Target) -> Option<PathBuf> {
        use etcetera::BaseStrategy as _;
        use std::hash::{DefaultHasher, Hash, Hasher};
        let host = target.host.as_ref()?;
        let mut hasher = DefaultHasher::new();
        host.hash(&mut hasher);
        target.ssh.hash(&mut hasher);
        let xdg = etcetera::base_strategy::Xdg::new().ok()?;
        let base = xdg.runtime_dir().or_else(|| xdg.state_dir())?;
        Some(base.join("rune-term").join("ssh").join(format!("{:016x}.sock", hasher.finish())))
    }

    /// The target's control socket, remembered so [`close_all`] can end it.
    pub(super) fn master(target: &Target) -> Option<PathBuf> {
        let path = control_path(target)?;
        let host = target.host.clone()?;
        let mut masters = MASTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !masters.iter().any(|(_, known)| known == &path) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            masters.push((host, path.clone()));
        }
        Some(path)
    }

    /// Ends every master this app started. A master outliving the app would
    /// hold its connection, and its forwarded agent, open.
    pub(crate) fn close_all() {
        let masters = std::mem::take(&mut *MASTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for (host, path) in masters {
            let _ = std::process::Command::new("ssh")
                .args(["-S", &path.to_string_lossy(), "-O", "exit", &host])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output();
            let _ = std::fs::remove_file(&path);
        }
    }

}

#[cfg(unix)]
use shared::master;

/// Ends every shared ssh master; run at exit.
pub(crate) fn close_shared_ssh() {
    #[cfg(unix)]
    shared::close_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn env_of(command: &Command, name: &str) -> Option<String> {
        command
            .get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
    }

    /// A local client names the terminal too: without TERM tmux forwards the
    /// program's queries to rune-term and echoes both answers into the pane.
    /// One control socket per host and ssh words, carried into the ssh.
    #[cfg(unix)]
    #[test]
    fn a_shared_connection_reuses_one_control_socket() {
        let target = Target {
            program: Program::Tmux,
            host: Some("rune-term-shared.invalid".to_owned()),
            socket: None,
            ssh: vec!["-A".to_owned()],
        };
        let path = super::shared::control_path(&target).expect("a path");
        assert_eq!(super::shared::control_path(&target), Some(path.clone()), "stable");
        let other = Target {
            host: Some("elsewhere.invalid".to_owned()),
            ..target.clone()
        };
        assert_ne!(super::shared::control_path(&other), Some(path.clone()));

        let command = target.run_with(&["sh"], Some(&path));
        let args = args(&command);
        assert!(args.contains(&"ControlMaster=auto".to_owned()), "{args:?}");
        assert!(
            args.iter()
                .any(|arg| arg == &format!("ControlPath={}", path.display())),
            "{args:?}"
        );
        assert!(args.contains(&"-A".to_owned()), "the profile's words stay");
    }

    #[test]
    fn a_local_client_carries_a_term() {
        let target = Target::local(Program::Tmux);
        let command = target.command(&["-C".to_owned(), "new-session".to_owned()]);
        assert_eq!(command.get_program(), "tmux");
        assert_eq!(env_of(&command, "TERM").as_deref(), Some(REMOTE_TERM));
        assert_eq!(env_of(&command, "COLORTERM").as_deref(), Some("truecolor"));
    }

    #[test]
    fn a_remote_session_name_reaches_the_far_shell_as_one_word() {
        let target = Target {
            program: Program::Rmux,
            host: Some("box".to_owned()),
            socket: Some("work".to_owned()),
            ssh: Vec::new(),
        };
        let name = "it's a $HOME `x`";
        let command = target.command(&[
            "-C".to_owned(),
            "new-session".to_owned(),
            "-s".to_owned(),
            name.to_owned(),
        ]);
        assert_eq!(command.get_program(), "ssh");
        let mut args = args(&command);
        let line = args.pop().unwrap();
        assert_eq!(
            args,
            [
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "--",
                "box"
            ]
        );
        assert!(
            line.starts_with(&format!("TERM={REMOTE_TERM} COLORTERM=truecolor 'rmux'")),
            "{line}"
        );
        let out = Command::new("/bin/sh")
            .args([
                "-c",
                &format!(
                    "printf '%s\\n' {}",
                    line.replacen(&format!("TERM={REMOTE_TERM} COLORTERM=truecolor "), "", 1)
                        .replacen("'rmux'", "", 1)
                ),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("-L\nwork\n-C\nnew-session\n-s\n{name}\n")
        );
    }
}
