## Purpose

Provide separate Satuk Wayland and Satuk X11 sessions alongside KDE Plasma. Coordinate login, display handoff, locking, suspend, restart and logout. Preserve the existing login manager, rescue access and session choices.

## Implementation

1. Supply distinct session entries, launchers and user-service targets for the two backends. Scope environment and services by session, set current desktop and session type correctly and import only required display variables. Do not replace global Plasma configuration or enable autologin.
2. Define a startup graph. Prepare a visible fallback frame, start the selected window manager, wait for a presented frame, then start the shell and declare readiness only after an interactive probe. Release the fallback with a bounded timeout and an explicit recovery route. Record monotonic event times.
3. Coordinate XDG autostart, secret service, policy agent, idle inhibitors, screen lock and suspend with the system services already present. Delegate authentication to the trusted system stack. Never collect or log passwords. Verify a secure lock before allowing suspend or advertising the feature.
4. Share layout and variant choices through supported system mechanisms. Test the greeter-to-session transition, resume and user switching. Respect user repeat preferences. Do not fix dropped inputs by simply extending repeat delay.
5. On logout request orderly client exit, honor unsaved work and cancellation, stop screen capture, close session services in dependency order, release outputs, mounts and runtime handles. Keep other users and other sessions intact. Investigate busy mounts using evidence and identify which stage owns each failure. Never hide unmount warnings or use forced power-off as success.

## Acceptance

- In a disposable VM, log into each session twice, switch back to Plasma, restart from the desktop twice and power off. Inspect session and system logs, device release and previous-boot warnings. Distinguish live media teardown from installed-root teardown.
- Cover cancelled logout, a failed shell, an unavailable renderer, a locked hotplugged output, a slow storage device and a missing optional daemon.
- Report frame intervals separately from login wait. A healthy filesystem check alone is insufficient evidence of clean shutdown.
