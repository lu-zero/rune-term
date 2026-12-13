//! Which multiplexer a group talks to, and over what: tmux or rmux, here or on
//! an ssh host. Both speak tmux's control mode, so only the command differs.

use std::process::Command;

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

    /// The submenu of a target other than this machine's default server.
    pub fn place(&self) -> String {
        match (&self.host, &self.socket) {
            (Some(host), Some(server)) => format!("{host} ({server})"),
            (Some(host), None) => host.clone(),
            (None, Some(server)) => format!("Server {server}"),
            (None, None) => "This machine".to_owned(),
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
                command
                    .args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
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
