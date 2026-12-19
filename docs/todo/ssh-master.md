# A shared ssh master for a session

## Why

`ssh -A` forwards an agent socket that lives exactly as long as its ssh
process. Our agent's ssh exits as soon as the agent detaches, so a roaming
session loses the forwarded agent, and every reconnect pays a fresh
handshake. mosh has the same limit and does not solve it either.

An ssh **ControlMaster** does: one connection stays up, every later ssh
to that host reuses it, and its forwardings (the agent socket included)
live as long as the master.

## What

- One master per (host, ssh words), for the app's life:
  `ssh -M -S <runtime>/rune-term/ssh/<hash>.sock -fN -o ControlPersist=yes
  <words> -- <host>`.
- Every ssh to that host - the agent start, a reconnect, and later the
  listings - adds
  `-o ControlMaster=auto -o ControlPath=<sock> -o ControlPersist=yes`
  and reuses it.
- Once it is up, ask it for the remote socket:
  `ssh -S <sock> <host> 'printf %s "$SSH_AUTH_SOCK"'`, and give it to the
  multiplexer with `set-environment -g SSH_AUTH_SOCK <path>`, so panes
  started from then on have a working forwarded agent.
- Close it when the app exits: `ssh -S <sock> -O exit <host>`, then
  remove the socket. Masters must not outlive the app, as keepers must
  not.
- It is per host and on by default: `[hosts.<name>] master = false` leaves
  each ssh on its own, for a host where sharing gets in the way.

## Choices to settle

- Per host or per group: a host master is shared by every tab, but can
  outlive the group that needed it.
- Whether listings share it (fewer connections, and the 5 s refresh
  keeps it warm) or only the agent does.
- What to do when the master dies: restart lazily on the next ssh.
- Unix only: Windows has no ControlMaster, so `-A` stays ephemeral there.

## Slices

1. Control options on the agent's ssh, plus closing masters at exit.
   **Done.**
2. Set `SSH_AUTH_SOCK` in the multiplexer environment after attach.
   **Done**: the socket is read over the master and set with
   `set-environment -g`, so panes started afterwards have it.
3. Share the master with the listings.

A master can still outlive a crashed app (ControlPersist holds it),
until it is closed by hand or the machine reboots.
