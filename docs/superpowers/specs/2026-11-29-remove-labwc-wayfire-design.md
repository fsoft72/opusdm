# Remove the labwc and Wayfire sessions - design (short)

Status: approved by the owner 2026-11-29.

## Intent

The owner decided (2026-11-29) that OpusDM runs only in the X11 session and in
its own native compositor session. The labwc and Wayfire sessions and all their
code go away, so later work (screen lock first) is designed for two sessions
only, and there is less code to keep correct.

## Goals

- No labwc / Wayfire code, scripts, config files, session entries or package
  references left (history in CHANGES.md and docs/superpowers stays).
- The X11 and native sessions behave exactly as before (CLAUDE.md rule 1).
- `install.sh` removes the old "OpusDM (Wayland)" / labwc / Wayfire session
  entries already installed in `/usr/share/wayland-sessions/` (owner decision).

## Non-goals

- The generic support for other Wayland desktops (GlobalShortcuts portal
  hotkeys, `wlr-randr` screens, the panel's wlr-foreign-toplevel fallback)
  stays; it is noted in NEXT-PHASE.md for a later removal (owner decision "A").
- No new features, no refactors beyond what the removal needs.

## Anti-goals

- Any change in what the X11 or native session does (hotkeys, Lister, hub,
  panel tasklist, input settings, logout, live-update).
- An `install.sh` that can no longer install an X11-only or a native session.

## Approach (one sensible way)

Delete in small, independently revertable commits, each building and passing
`cargo test --workspace`, with the CLAUDE.md rule 4 checks in `run-native.sh`
and `run-x11.sh` after the code commits. Map of every reference:
`.superpowers/sdd/2026-11-29-remove-labwc-wayfire/map-summary.md`.

1. Move the two shared pieces first, no behaviour change: `Rect` (now in
   `crates/wayland/src/wayfire.rs`, re-exported by `native.rs`) into the
   native/model module with the same derives and fields; `fold` (now in
   `crates/input-config/src/labwc.rs`, used by the native input backend) into
   `change.rs` / `model.rs` with its test.
2. Panel: remove the Wayfire window worker and the Wayfire branch of the five
   window actions; the native and generic paths stay as they are.
3. Hub: remove the labwc keybind backend (`GlobalKeysWl::Labwc`, rc.xml block
   writer and its tests); native and portal stay.
4. input-config: `SessionBackend` becomes `{ X, Native }`; a non-native
   Wayland session is reported as unsupported ("run OpusDM in the native
   session or in X11"), as unknown compositors are today.
5. wayland crate: delete `labwc.rs`, `wayfire.rs`, `wayfire_ini.rs`, the
   Wayfire example; `compositor::pid` loses only its `LABWC_PID` branch (logout
   under native already uses the socket peer pid).
6. Environment lists: drop `LABWC_PID`, `WAYFIRE_SOCKET`,
   `WAYFIRE_CONFIG_FILE`, `OPUSDM_LABWC_RC` from the compositor child
   environment, `run-native.sh`, `run-x11.sh`, `native-vt-check.sh` and
   `live-update.sh` together (a test compares the lists).
7. Packaging: drop the `opusdm-session-wayland` script, `opusdm-wayland.desktop`,
   `install.sh --wayland`, `labwc-rc.xml`, `wayfire.ini`, `run-wayland.sh`,
   `opusdm-portals.conf` (only the Wayland session used it; the native session
   has its own full file), labwc / wayfire from `Recommends`. `install.sh`
   needs X11 and/or the native session (X11 by default as today with `--x11`,
   native when the compositor is in the dist) and deletes the old
   `opusdm-wayland.desktop`, `opusdm-labwc.desktop`, `opusdm-wayfire.desktop`.
   The owner's `~/.config` files (labwc rc.xml, wayfire.ini, portals file) are
   never touched.
8. Docs: WAYLAND-PORT.md, usage.md, the Features Guide, OPTIMIZE.md.

Separate commit (Claude's call, owner may veto): `live-update.sh` does not pass
`OPUSDM_COMPOSITOR_SOCKET` to the restarted hub, so under the native session a
hub restarted by `live-update.sh` loses the compositor; add it to the list.

## Testing

- `cargo test --workspace` and clippy after every commit; deleted tests are only
  the labwc / Wayfire ones; mixed tests are split, not dropped.
- After commits 2-5: `run-native.sh` and `run-x11.sh` in a private Xvfb with the
  rule 4 checklist (Lister, global hotkeys, hub, panel tasklist, logout).
- Packaging: generated scripts extracted and run with stubs; `bash -n`;
  `build-deb.sh` listings before / after; never installed by an agent.
- Owner: reinstall, then one login into X11 and one into native.

## Left to the builder

Exact module for `Rect` and `fold`, the wording of the unsupported-session
message, how to split the commits further if one grows.
