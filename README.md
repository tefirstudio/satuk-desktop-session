# Satuk Session Manager

[![Checks](https://github.com/tefirstudio/satuk-desktop-session/actions/workflows/check.yml/badge.svg)](https://github.com/tefirstudio/satuk-desktop-session/actions/workflows/check.yml)

Session startup, locking, power transitions and orderly logout for Satuk Desktop.

**Stage** · Second working increment. The first increment is verified end to end against stub executables under `cargo test`: session desktop entries for the display manager, the `satuk-session` launcher with session-scoped environment and startup graph, readiness wait, XDG autostart, supervision with orderly logout and the `logout` control request. This increment adds systemd user units as data with verified staging and a real lock path: `lock` requests on the control socket and the `satuk-session lock` command lock the current logind session through `org.freedesktop.login1.Session.Lock` on D-Bus and fall back to the fixed `loginctl lock-session` argument list, while `suspend`, `reboot` and `poweroff` stay fixed argument lists. Not yet implemented: the interactive probe against real compositor frames and a visible fallback frame, suspend coordination, the secret and policy agents, display handoff and peer credential checks on the control socket. The units are untested against a real systemd user manager and the lock path is untested against real logind on this server; no real Wayland compositor or X server run has been exercised yet.

Provide separate Satuk Wayland and Satuk X11 sessions alongside KDE Plasma. Coordinate login, display handoff, locking, suspend, restart and logout. Preserve the existing login manager, rescue access and session choices.

## Session entries

`data/satuk-wayland.desktop` and `data/satuk-x11.desktop` define the two login sessions (`DesktopNames=Satuk`). `scripts/stage.sh DESTDIR` copies them into `DESTDIR/usr/share/wayland-sessions` and `DESTDIR/usr/share/xsessions`. It never touches the running system; a test runs it into a temporary directory.

## Systemd user units

`data/systemd/user/satuk-session@.service` is a template unit; the instance name is the session type, so `satuk-session@wayland.service` or `satuk-session@x11.service`. `scripts/stage-units.sh DESTDIR [prefix]` copies it into `DESTDIR/usr/lib/systemd/user/` with mode `0644` and enables nothing; enabling is a decision for the login manager. Without the prefix argument the staged `ExecStart` keeps `%h/.local/bin`, because this repository stages into a user home; a distribution package passes its own prefix (for example `scripts/stage-units.sh DESTDIR /usr/bin`) and the script rewrites the path. The unit is opt-in staging today: it has never run under a real systemd user manager on this server, since starting one would need privileges this environment does not grant.

Key choices: `Type=notify` is not implementable yet because the launcher does not speak the `sd_notify` protocol, so the unit is `Type=simple` and readiness stays with the launcher's own startup graph. `Restart=no` because the launcher supervises its own children and a session must never restart silently. `TimeoutStopSec=15` matches the bounded logout described below. `PAMName=` is omitted: the user manager already runs inside a session that PAM established, and nested PAM setup belongs to the display manager. `Slice=session-<n>.slice` is omitted: the display manager owns the session slice and the user manager inherits it. `OOMScoreAdjust` stays at the kernel defaults. A drop-in setting `Environment=SATUK_NAMESPACE=` was considered and deliberately not shipped: the launcher derives the namespace from its own pid and sets it for every child itself, so such a line would be inert.

The unit passes `systemd-analyze verify --user`; the test suite runs that check whenever `systemd-analyze` exists, staging the unit into a temporary tree with the launcher present at a simulated `%h`.

## The launcher

`satuk-session wayland` and `satuk-session x11` start a session. The launcher exports only the session-scoped variables to its children and passes every other variable through unchanged, writing no global files:

- `XDG_CURRENT_DESKTOP=Satuk`
- `XDG_SESSION_DESKTOP=satuk`
- `XDG_SESSION_TYPE=wayland` or `x11`
- `DESKTOP_SESSION=satuk`
- `SATUK_SESSION=wayland` or `x11`
- `SATUK_NAMESPACE=session-<pid>`
- `SATUK_SOCKET=$XDG_RUNTIME_DIR/satuk-desktop/$SATUK_NAMESPACE.sock` when `XDG_RUNTIME_DIR` is set

The session never starts or restarts an X server; on X11 the display manager provides `DISPLAY`.

`satuk-session plan <wayland|x11>` prints the declarative startup graph as JSON without running anything. The stages are `wm`, `ready-wait`, `shell`, `probe`, `autostart` and `ready`, each with a timeout and an explicit failure outcome.

## Command overrides

`SATUK_SESSION_WM` and `SATUK_SESSION_SHELL` override the window manager (`satuk-wayland` / `satuk-x11`) and the shell (`satuk-shell`). The value is an executable name or absolute path plus optional arguments. Arguments are split by a quote-aware tokenizer, never through a shell: outside quotes a backslash escapes the next character; inside double quotes a backslash escapes `\`, `"`, `` ` `` and `$`; single quotes protect everything until the closing quote. Example:

```
SATUK_SESSION_WM='/opt/bin/satuk-wayland --drm-device /dev/dri/card1' satuk-session wayland
```

An empty value keeps the default. Invalid quoting makes the session exit with code 1.

## Readiness, probe and autostart

The window manager is ready when the socket at `SATUK_SOCKET` accepts a connection, probed every 50 ms up to the deadline (`--ready-timeout-ms`, default 15000). Without `XDG_RUNTIME_DIR` the session falls back to process liveness for 500 ms. On timeout it records `wm-not-ready`, terminates the window manager it started and exits with code 3 without starting anything else.

The shell starts next and the session probes it: the shell is still alive after one second and the window manager socket still accepts connections (or the window manager is alive in fallback mode). Only then does the session launch XDG autostart entries from `$XDG_CONFIG_HOME/autostart` (default `~/.config/autostart`) and every `$XDG_CONFIG_DIRS/autostart` (default `/etc/xdg`), with the user entry winning over a system entry with the same basename. It honors `Type=Application`, `Hidden`, `X-GNOME-Autostart-enabled=false`, `OnlyShowIn`/`NotShowIn` against `XDG_CURRENT_DESKTOP`, `TryExec`, `X-GNOME-Autostart-Delay` in seconds bounded at 60, and desktop entry `Exec` quoting and field codes (`%f %F %u %U %d %D %n %N %v %m` are removed, `%%` becomes `%`, a leading `@name@` group prefix is dropped). Localized `Name[...]` and `Comment[...]` keys are selected with the standard locale matching and fall back to the unlocalized key.

## Supervision and orderly logout

One watcher thread per child blocks in `wait`; the session event loop waits on those events, on `SIGTERM`/`SIGINT`/`SIGHUP` (via signal-hook) and on control connections with bounded timeouts, so there is no busy polling. When the window manager exits the session logs out. When the shell exits the session restarts it at most `--shell-restarts` times (default 3) within `--shell-restart-window-ms` (default 60000) and then logs `shell-gave-up` and keeps running without a shell.

Logout stops the autostarted processes and the shell first, then the window manager, sending `SIGTERM` only to processes the session started, waiting up to `--stop-timeout-ms` (default 5000) per process, recording each child as `exited(code)`, `signaled(number)` or `killed-timeout`, and sending `SIGKILL` only to leftover direct children. The session exits 0 when clean and 4 when a kill was needed. Forced power-off is never used as success.

## Control socket, locking and power actions

The session creates `$XDG_RUNTIME_DIR/satuk-desktop/$SATUK_NAMESPACE.control` with mode `0600` inside a directory created with mode `0700`. It accepts exactly two requests, `logout` and `lock`; `satuk-session logout` and `satuk-session lock` send them. Both requests answer `ok` before the action runs and `error` for anything else. A `logout` request ends the session; a `lock` request locks the session and keeps it running. During logout every control connection receives `busy`. Peer credential checks are not implemented yet; the `0700` runtime directory is the boundary.

The lock path is the same in and out of the session. The current logind session is found from `XDG_SESSION_ID` when it holds a short digit-only id, otherwise through the executor with the fixed argument list `loginctl show-session self --property=Id`. With a session id the lock goes to `org.freedesktop.login1.Session.Lock` on the system bus (object path `/org/freedesktop/login1/session/_<id>`, via zbus), and every bus failure is reduced to a static category so that no environment value such as a bus address is ever logged. Any bus failure, and every run without a session id, falls back to the fixed `loginctl lock-session` argument list through the executor. Every attempt emits a `lock-requested` timeline event carrying the method used (`bus` or `loginctl`) and its outcome, preceded by a `lock-bus-unavailable` event when the bus was tried and failed; no password or environment value is ever logged. Verified here: argument lists, fallback order and timeline events under `cargo test` with a stub `loginctl`, and the real D-Bus call against a private `dbus-daemon` serving `org.freedesktop.login1.Session.Lock`. Untested on this server: a real logind lock, since deliberately locking the live session is out of bounds, and a real systemd user manager. `suspend`, `reboot` and `poweroff` still only run the fixed argument lists `systemctl suspend`, `systemctl reboot` and `systemctl poweroff` with no user-controlled text.

## Timeline and exit codes

The session writes JSON Lines with monotonic nanoseconds, wall clock in ISO 8601 UTC, stage, event, pid and detail to stderr or to the file named by `SATUK_SESSION_LOG`. Lock attempts appear as `lock-requested` events with the method used, both inside the session and from the standalone `lock` command. Only the session and display variables listed above are ever logged; no other environment values, passwords or user data appear in the timeline.

Exit codes: `0` clean run and clean logout, `1` usage, environment, spawn, control or lock failure, `3` window manager not ready, `4` logout completed with a forced kill. Power actions return the exit status of the system tool; the lock command exits `0` on success and `1` with an error message when the fallback fails or cannot run.

## Start here

Read the [implementation scope and acceptance cases](ACCEPTANCE.md) and [desktop architecture](https://github.com/tefirstudio/satuk-desktop). Run `bash scripts/check.sh` at the repository root. It enforces formatting, lint, tests and release builds.

Changes belong in this repository. The [integrated source tree](https://github.com/tefirstudio/satuk-desktop/tree/main/components/session) tracks the verified main revision.

## Community

[Contributing](CONTRIBUTING.md) · [Conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Issues](https://github.com/tefirstudio/satuk-desktop-session/issues)

License pending. No open source license has been granted.
