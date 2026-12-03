# OpusDM screen lock (X11 and native) - design

Status: approved by the owner 2026-11-29. Parent: `docs/superpowers/specs/2026-11-25-opusdm-compositor-design.md` (stage 5: screen lock). OpusDM runs only in the X11 session and in its own native compositor session (labwc / Wayfire removed 2026-11-29).

## Intent

Today OpusDM has no screen lock at all, in either session; closing the lid suspends with the desktop open. The owner wants the screen to lock when he walks away, when he closes the lid, and on a hotkey, with an OpusDM-looking lock screen and his usual password.

## Goals (owner decisions)

- Lock on: the hotkey **Ctrl+Shift+L** (a normal OpusDM global hotkey, changeable); **10 minutes** without input; **before suspend** (lid close or any suspend) and on `loginctl lock-session`.
- Before the idle lock the screen **dims** (at 9:30 by default); any input in between undims without a password. Both times configurable in Settings.
- Nothing dims or locks while an app inhibits idle (video, call).
- Lock screen: OpusDM style, darkened wallpaper, time and date, the user's name, a password field; the password is the login password (PAM). No notifications, no window titles, nothing from the desktop.
- After a few seconds without input on the lock screen, the monitors turn off; input turns them back on.
- Every monitor is covered; the password field is on one of them (the primary / under the pointer).
- Same lock screen in X11 and in the native session (approach A).

## Non-goals

- Fingerprint, smart card, profile picture, user switching, a "switch user / log out" button on the lock screen.
- Locking other sessions or other users.
- labwc / Wayfire / other Wayland compositors.

## Anti-goals (failure even if it "works")

- The desktop (windows, notifications, titles) is visible or reachable by keyboard or mouse while locked, even for a moment after resume from suspend.
- The locker crashing leaves the session unlocked (native: never; X11: see Constraints).
- A wrong password, a PAM error or a missing PAM service leaves the user unable to unlock with nothing in the log (rule 3), or a silent lock that cannot be undone.
- A shared screen or window (stage 5 screen sharing) keeps showing the desktop while locked.
- Any change in X11 or native behaviour outside locking (CLAUDE.md rule 1).

## Constraints

- Ubuntu's `gtk4-layer-shell` 1.3 is built without its session-lock API, so a GTK locker cannot use `ext-session-lock-v1`; hence the native compositor's own lock mode (approach A).
- PAM: `libpam0g-dev` is not installed (only `libpam.so.0`); CI and the Docker build would need it too.
- X11 has no lock protocol: a locker is a full-screen window holding the keyboard and pointer grabs; another client already holding a grab (an open menu) can make the grab fail until it is released.
- The hub already owns global hotkeys (X11 grabs; native `hotkeys/set` on the compositor IPC), persistence (`settings.json`, `desktop.json`, `hotkeys.json`) and child supervision; zbus is the D-Bus crate; the compositor already tracks idle and idle inhibitors (`crates/compositor/src/idle.rs`), draws its own UI with cairo, and has a private JSON IPC where the hub connection is known (`After::Hub`).
- `hotkeys.json` is seeded only on first run, so a new default hotkey does not reach the owner's existing file by itself.
- Sandbox rules of stage 5 apply; the owner's live session is never touched by agents; real-hardware checks (lid, suspend, VT, monitors off) are owner steps.

## Approaches

- **A. One OpusDM GTK4 locker for both sessions (chosen by the owner).** X11: full-screen windows holding the grabs. Native: a compositor lock mode that shows only the locker's surfaces and black elsewhere and sends all input to it. One UI, one PAM code path.
- B. Native with the standard `ext-session-lock-v1` and a non-GTK locker, X11 with a GTK locker: two UIs, a poorer one in native. Rejected.
- C. External lockers (swaylock, i3lock / xsecurelock, swayidle / xss-lock): no OpusDM look, extra packages, the dim-then-lock and no-titles requirements hard to meet. Rejected.

## Design

### Locker app (`opusdm-lock`, new GTK4 crate in the `opusdm` package)

- Started only by the hub (never by the user directly); one undecorated full-screen window per monitor (GTK monitor list, follows hot plug); the password window on the primary monitor (the one under the pointer when locking); the others show time and date only.
- Look: the OpusDM theme, the wallpaper darkened, large time, date, the user's real name (`getpwuid` gecos, else the login name), a password entry, a status line ("Wrong password", "Too many attempts, wait N s", PAM error text).
- PAM: loaded at run time with `dlopen("libpam.so.0")` (no `-dev` package, nothing new for CI); service name `opusdm-lock`, file `/etc/pam.d/opusdm-lock` (`@include common-auth`, `@include common-account`) installed by `install.sh` and the `opusdm` .deb; if the service file is missing, fall back to the `login` service with a log line. The PAM conversation runs in a worker thread (the UI never blocks); after 3 wrong passwords, 5 s wait, doubling, capped at 60 s.
- On success it tells the hub (exit code 0 after the hub acknowledged, or a hub IPC message) and the hub unlocks; it never unlocks the session by itself.
- Monitors off: after `SCREEN_OFF_AFTER` (30 s, Claude's call) without input on the lock screen, the hub turns the monitors off (native: compositor IPC; X11: DPMS force off); any input turns them on and shows the lock screen.

### Hub (lock coordinator)

- One `Lock` controller owns the state `Unlocked / Dimmed / Locked`, the locker child and the triggers. Every transition is logged (start, reason, unlock, locker restart).
- Triggers:
  - hotkey: a new built-in function `builtin-lock` (an `InternalCmd::Lock`), default **Ctrl+Shift+L**, added to the owner's existing `hotkeys.json` once when the function is missing and the key is free (a migration, logged); changeable like any hotkey;
  - idle: native: the compositor tells the hub "dim" / "lock" / "active" (below); X11: the hub reads the idle time with the XScreenSaver extension and honours inhibitors (below);
  - inhibitors from D-Bus: in BOTH sessions the hub serves `org.freedesktop.ScreenSaver` (`Inhibit` / `UnInhibit`, only if no other service owns the name; logged), because XWayland apps and some browsers use it instead of the Wayland idle-inhibit protocol; in native the hub forwards the count to the compositor (`idle/inhibit {"count": n}`), which treats it like a shown Wayland inhibitor;
  - suspend: the hub takes a logind `delay` inhibitor for `sleep`; on `PrepareForSleep(true)` it locks, waits until the lock is safe (native: the compositor has drawn black on every output, which happens at once on `lock/enter`, before the locker's first frame; X11: locker mapped and grabs held), then releases the inhibitor; it re-takes it after resume. logind's default `InhibitDelayMaxSec` (5 s) is not changed (no system drop-in); if the X11 locker is not safe within 4.5 s the hub logs an error and releases anyway (documented X11 limit); `Session.Lock` from logind (`loginctl lock-session`) locks too, `Session.Unlock` is ignored (unlock only by password).
- Locker supervision: while Locked, a locker that dies is restarted at once, with no give-up limit, every restart logged; native stays black meanwhile.
- Hub death or restart while Locked (crash, `live-update.sh`): the lock fails closed and is adopted. Native: the compositor keeps the lock mode without a hub (black, no input to other clients) and tells the next hub connection `{"event":"lock","state":"locked"}`; the new hub starts a new locker and sends `lock/enter` with its pid. X11: the locker keeps its grabs without a hub and writes `$XDG_RUNTIME_DIR/opusdm-lock.pid`; a new hub that finds a live locker adopts it (the locker reports success to whichever hub is connected, retrying until one answers). If no hub ever comes back in the native session, the only ways out are a VT switch and ending the session (logged out): never an unlock without the password.
- While Locked: notifications are held by the notification server (shown in its history after unlock, no popups); global hotkeys do nothing except Ctrl+Alt+Fn (VT switch, native) and the compositor's quit.

### Native compositor (lock mode)

- IPC from the hub connection only (`After::Hub`): `lock/enter {"pid": <locker pid>}`, `lock/exit`, `idle/set {"dim_secs", "lock_secs"}`, `idle/inhibit {"count": n}`, `outputs/power {"on": bool}`; on a new hub connection while locked the compositor sends `{"event":"lock","state":"locked"}`; events to the hub: `{"event":"idle","state":"dim"|"lock"|"active"}`, `{"event":"lock","state":"shown"}` (first locker frame on every output), `{"event":"lock","state":"locker-gone"}`.
- While locked: the scene of every output is solid black plus the locker's surfaces (clients whose pid is the given pid); windows, layers (panel, dock, notifications), menus, switcher, drag icons and the pointer of other clients are not drawn; keyboard and pointer go only to the locker (keyboard focus forced to its surface); hub hotkeys are not sent; new windows map hidden; xdg-activation and foreign-toplevel requests that would raise or focus are refused (logged).
- The lock survives the locker's death (black screen, `locker-gone` event) and output hot plug (new outputs start black).
- Dim: an alpha black overlay drawn over the whole scene, ramping over 2 s; cleared by any input.
- Idle timers: the compositor's existing idle tracking with the hub-set `dim_secs` / `lock_secs`, ignoring time while an inhibitor is shown (as `ext_idle_notifier` does today).
- Screen sharing: while locked, image-copy captures and screencopy are held (the Task 3 pause switch, `State::set_captures_paused`), so a shared window or screen never shows anything new while locked; they resume after unlock.
- Monitors off (`outputs/power`): DRM: outputs disabled / DPMS off, captures paused (the stage 5 carry: "if a DPMS path is added it must call `set_captures_paused`"); nested and headless: logged no-op.

### X11

- Locker windows: full screen on each monitor, above everything (override-redirect or the highest stacking the builder can make reliable), `XGrabKeyboard` + `XGrabPointer` on the root; the lock counts as shown only when both grabs are held; a failed grab is retried every 100 ms for up to 5 s with a log line; if it still fails the locker stays visible, logs an error and keeps retrying (never silently unlocked).
- If the locker dies, the desktop is visible until the hub restarts it (fractions of a second): an X11 limit, documented.
- Idle: XScreenSaver extension (x11rb `screensaver` feature) polled by the hub; inhibitors: the hub serves `org.freedesktop.ScreenSaver` (`Inhibit` / `UnInhibit`) on the session bus, which browsers and players use under X11 (only if no other service owns the name; logged).
- Dim: the laptop backlight through `crates/brightness` (saved and restored); with no backlight (external monitor only), no dim, logged once.
- Monitors off: DPMS force off; on through any input.

### Settings

- New fields in `settings.json` `Behavior` (Claude's call; edited in the Settings app's Behavior section): `lock_dim_after_secs` (default 570), `lock_after_secs` (default 600, 0 = never on idle), `lock_on_suspend` (default true), `lock_screen_off_after_secs` (default 30). The hotkey lives in `hotkeys.json` like the others.
- The hub sends the idle values to the compositor (`idle/set`) at start and after every save.

### Packaging

- `opusdm-lock` binary in the `opusdm` package; `/etc/pam.d/opusdm-lock` installed by `install.sh` (sudo, like the session files) and the .deb; nothing new for the compositor package except the compositor itself.

## Testing

- Unit: lock state machine (triggers, dim then lock, input undims, inhibitors, suspend ordering), PAM conversation with a fake PAM (the dlopen layer behind a trait), hotkey migration, settings defaults.
- Compositor headless tests: `lock/enter` hides other clients and routes input only to the locker pid; only the hub connection may enter/exit; locker death keeps black and sends `locker-gone`; hot-plugged output starts black; captures held while locked; idle events with dim/lock timers and inhibitors.
- Sandbox: nested native and run-x11 in a private Xvfb: hotkey lock, wrong then right password, idle dim and lock with short timers, locker killed and restarted, screenshots opened. PAM in the sandbox uses a test service file pointing at a test module or the owner-free `pam_permit` only inside the sandbox (never the real service with a real password typed by an agent).
- Owner steps (real hardware): lid close and open, suspend from the menu, idle 10 minutes, wrong / right password, external monitor, monitors off and on, VT switch while locked, a video playing (no dim), a shared window while locked; both sessions.

## Trust model

The lock protects against people at the keyboard, not against code already running as the user (the same as other lockers). Any process of the same user can connect to the compositor IPC socket and become the hub (and so send `lock/enter`, `lock/exit` or quit), or kill the locker; the hub then restarts the locker, but a hostile process of the user can also unlock by speaking the hub protocol. Same-user trust is the boundary: the socket lives in the user's `XDG_RUNTIME_DIR` (mode 0700) and the compositor does not tell programs of the same user apart.

## Builder check (done)

A builder read this document; its three questions (hub death while locked, inhibitors from D-Bus in native, logind's 5 s suspend delay) are settled as Claude's calls below and folded into Design.

## Calls made by Claude (owner may correct)

- PAM loaded with dlopen (no `libpam0g-dev`), service `opusdm-lock`, fallback to `login`.
- Monitors turn off after 30 s on the lock screen.
- Wrong-password back-off: after 3 failures, 5 s doubling up to 60 s.
- Only the hub may lock / unlock the native compositor; the locker reports success to the hub.
- X11 dim through the laptop backlight only; native dim drawn by the compositor.
- Notifications held while locked and shown in history after unlock.
- Shared screens / windows are frozen while locked.
- Settings in `Behavior` of `settings.json`.
- Hub death while locked: fail closed and adopted by the next hub (both sessions).
- `org.freedesktop.ScreenSaver` inhibitors served by the hub in both sessions.
- No change to logind's suspend delay; X11 releases the suspend inhibitor after 4.5 s even if the locker is late (logged).

## Left to the builder

- The exact locker-to-hub message (exit code vs IPC), window stacking technique on X11, the dim ramp, the monitor chosen for the password field, the PAM file contents beyond `common-auth` / `common-account`, how notifications are held.
