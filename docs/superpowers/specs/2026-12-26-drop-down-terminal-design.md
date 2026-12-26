# Drop-down terminal - design

Status: waiting for the owner's approval.

## Intent

The owner keeps opening new terminals to run a single command and then forgets
the windows around the desktop. One terminal, always the same, comes down from
the top of the screen with a global hotkey (like Guake) and goes away by itself.

## Goals

- `opusdm-terminal --drop-down` shows or hides one resident window.
- Inside it is the standard terminal: same tabs, splits, agent sidebar, themes,
  hotkeys and Preferences, from the same code.
- Hiding never stops the shells or the programs that run in them.
- A global hotkey, `Ctrl+1` by default, edited in the same place as the others.
- The terminal slides down when shown and up when hidden, from the first version.

## Non-goals

- No change to a plain `opusdm-terminal` launch, to `Ctrl+\`, or to the F4
  drawer of the Lister.
- The contents do not survive a logout.

## Anti-goals

- More forgotten windows: there must never be two drop-down windows.
- A hotkey that does nothing without a line in the log.

## Constraints

- It must work on X11/openbox and on the native compositor.
- `CLAUDE.md` rules: explicit ownership, logged failures, checks in the real app.

## Approaches

- **A. A mode of `opusdm-terminal`, single instance through GTK (picked by the
  owner).** A second launch activates the first process, which toggles its
  window. Full terminal, crash isolated from the hub. Cost: a short-lived
  process per key press; its delay will be measured.
- B. The hub signals the terminal directly. No process per press, but it changes
  the most delicate component for a gain that may not be noticeable.
- C. The hub hides and shows a normal window from outside. Fragile, with
  separate logic for X11 and Wayland.

## Behaviour

Decided by the owner: approach A, a configurable hotkey, default `Ctrl+1`, the
slide animation in the first version.
The rest was proposed in the conversation, or is a call made here (marked *).

- **Placement:** top of the monitor, full width, half height, above the other
  windows, on the current desktop, not in the task list*. It stays clear of a
  top panel*. X11: the monitor under the pointer. Native: the monitor the
  compositor picks (the focused one)*, because a client cannot ask where the
  pointer is.
- **Toggle:** visible -> hide; hidden -> show and focus the last used terminal.
- **Animation:** about 150 ms* in both directions. The window itself does not
  move: it is transparent, already at its final place and size, and the content
  slides inside it. So nothing crosses the panel or another monitor, and the
  terminal keeps its size (no resize, no redraw of the running programs).
  Typing works from the first frame*. A key press during the slide reverses it*.
  With no X11 compositor (no transparency) or with the GTK animations turned
  off, the window appears and disappears at once*.
- **Focus loss:** hides the window, except when the focus goes to one of its own
  dialogs (Preferences, export, confirmations). A Preferences checkbox, "Hide
  the drop-down terminal when it loses the focus", on by default, turns this off.
- **Last tab closed (`exit`):** the window hides; the next show has a new shell.
- **Close request (Alt+F4)*:** hides, does not end the shells.
- **`New Window` action*:** opens a normal terminal window, which stays open
  when the drop-down hides.
- **First press after login*:** starts the process. No autostart entry.
- **`-d`, `-e`, `-x` with `--drop-down`*:** refused with a usage error.

## Hotkey

- A saved function `builtin-drop-down-terminal` ("Drop-down terminal") runs
  `opusdm-terminal --drop-down`; the default global hotkey `Ctrl+1` points to it.
- Existing configurations get both once, with the pattern already used for the
  screen lock: nothing is added when the function already exists or `Ctrl+1` is
  taken. Deleting only the hotkey is therefore permanent.
- Known cost: a global `Ctrl+1` no longer reaches applications that use it
  (for example Chrome's first tab, VS Code's first editor group).

## Risks for the builder

- On X11 a global key grab can make the window lose the focus for a moment. The
  focus-loss rule must not hide the window just before the toggle shows it
  again: the toggle has to win.
- picom may add its own shadow or fade to the window, which would show around the
  still empty area during the slide: check it and exclude the window if needed.
- The window may be unmapped only after the slide up has ended, and never when a
  new toggle has reversed it in the meantime.
- Ownership: the primary process must own the drop-down state for its whole run,
  also while the window is hidden and has no tabs. A dead object is logged.
- The existing "last page removed closes the window" rule must stay as it is for
  normal windows.
- The hub's launch-focus watcher sees a new process with no new window on each
  toggle: check that it does no harm.
- Dialogs must appear above the drop-down window, also on the native compositor.

## Verification

- Unit tests: arguments, geometry, hotkey upgrade, toggle (also during a slide)
  and focus-loss rules.
- GTK test: the window survives hide/show and the closing of its last tab.
- Real app, X11 and native: toggle, smooth slide with no terminal
  resize, fast repeated presses, focus loss, dialogs, `exit`, a long command
  while hidden, two monitors, plus the hotkey list in `CLAUDE.md`. Multi-monitor
  checks on the real display only after asking the owner.
- Toggle delay measured; anything not exercised is listed in `CHANGES.md`.

## Left to the builder

Module layout, window hints and retry timing, the focus-loss debounce, wording.
