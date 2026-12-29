# Lister roles are cleared when their desktop is left - design

Date: 2026-12-29. Size: small change.

## Amendment (2026-12-29, owner's request after the first build)

Arriving on a desktop must not make any Lister SOURCE by itself. This replaces
the "focus it makes it SOURCE, as today" and the focus replay below:

- a switch clears every Lister except those on all desktops;
- a focus reported within 400 ms of a switch is ignored;
- a click in the files of a cleared Lister makes it SOURCE, through the new
  message `ToHub::ViewClicked` (the window may already have the focus).

So the Lister and the IPC protocol do change.

## Intent

When the user switches virtual desktop, every Lister on the desktop that is
left becomes NONE: no SOURCE, no DEST, no lock. A Copy/Move can then never
read from or write into a Lister that is out of sight.

## Behaviour

- Trigger: the current desktop changes, however it was changed (hotkey, pager,
  window manager).
- Every registered Lister whose window is not on the new desktop loses role and
  lock.
- A Lister shown on all desktops keeps them.
- Coming back does not restore anything. Focusing a Lister makes it SOURCE, as
  today.
- Moving a Lister to another desktop without switching changes nothing until
  the next switch.

## Non-goals, anti-goals

- No setting to turn it off, no per-desktop memory of the roles.
- No change to the Lister program or to the IPC protocol.
- A Lister whose window cannot be found (not mapped yet, no PID, unreadable
  desktop) keeps its role: never clear on a guess.

## Approaches

- **A. The hub watches the desktop (chosen).** One watcher, sees every switch,
  Listers untouched. Cost: windows are matched to Listers by PID (a Lister is
  one process with one window).
- **B. Each Lister watches itself.** No PID matching, but one watcher per
  Lister, a new message to drop the lock, a race with the focus of the new
  desktop, and changes to the fragile window code.
- Rejected: hooking the panel pager, it misses the hotkeys.

## Design

- New hub module with one watcher thread, started like `activation_follow`.
  - X11: `PropertyNotify` of `_NET_CURRENT_DESKTOP` on the root window, then
    `_NET_CLIENT_LIST`, `_NET_WM_PID` and `_NET_WM_DESKTOP`.
  - opusdm-compositor: its native state (`current`, `desktop`, `pid`).
  - Other Wayland compositors: nothing is started (they do not tell where a
    window is).
- The thread only reports the PIDs that are away to the hub loop. The hub loop
  maps them to Listers and applies a new pure role event in `roles.rs` that
  removes those slots, locked or not, and broadcasts `RoleChanged` once.
- Race with the focus: the Lister focused on the new desktop may be processed
  while the old locked SOURCE still exists, so its focus is ignored. When the
  event removes a locked SOURCE, the hub applies again the focus of the last
  focused Lister, if that one is not away.
- Ownership: the watcher thread lives as long as the hub process. Every
  failure that stops it, and a closed channel to the hub, is logged with
  `err_log!`.

## Verification

- Unit tests: the new role event (locked and unlocked slots, sticky Lister,
  unknown PID, replayed focus) and the choice of the away PIDs.
- In the running X11 session: two Listers, switch with Alt+1 / Alt+2, with and
  without lock, then the Lister, hotkey and hub checks listed in `CLAUDE.md`.
- opusdm-compositor: in the sandbox if possible, otherwise declared as not
  verified in `CHANGES.md`.

## Left to the builder

Module name, how the watcher hands its list to the hub loop, test layout.
