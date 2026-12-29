# Satuk Session Manager

[![Checks](https://github.com/tefirstudio/satuk-desktop-session/actions/workflows/check.yml/badge.svg)](https://github.com/tefirstudio/satuk-desktop-session/actions/workflows/check.yml)

Session startup, locking, power transitions and orderly logout for Satuk Desktop.

**Stage** · Design and acceptance criteria. This repository has no runnable desktop component or published release yet.

Provide separate Satuk Wayland and Satuk X11 sessions alongside KDE Plasma. Coordinate login, display handoff, locking, suspend, restart and logout. Preserve the existing login manager, rescue access and session choices.

## Start here

Read the [implementation scope and acceptance cases](ACCEPTANCE.md) and [desktop architecture](https://github.com/tefirstudio/satuk-desktop). Run `bash scripts/check.sh` at the repository root. It checks project structure today. It enforces formatting, lint, tests and release builds once a Rust manifest exists.

Changes belong in this repository. The [integrated source tree](https://github.com/tefirstudio/satuk-desktop/tree/main/components/session) tracks the verified main revision.

## Community

[Contributing](CONTRIBUTING.md) · [Conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Issues](https://github.com/tefirstudio/satuk-desktop-session/issues)

License pending. No open source license has been granted.
