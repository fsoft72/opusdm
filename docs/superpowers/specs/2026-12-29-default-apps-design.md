# Default apps page in OpusDM Settings - design

## Intent

Let the owner make OpusDM the default application for the file types it
handles, without running `xdg-mime` by hand.

## UI

New entry "Default Apps" in Settings > Advanced, after "File Types" (which
stays as it is: it configures actions inside the Lister).

```text
Use OpusDM Viewer to open:
  [x] Images              10 types    now: GLiv, OpusDM Viewer
  [x] Video               10 types    now: Haruna
  [x] PDF, comics, books   6 types    now: Brave
  [ ] Text and Markdown    3 types    now: Zed
                              [ Set as default ]
```

## Behaviour

- The type list is read from the `MimeType=` line of the installed
  `org.opusdm.Viewer.desktop`. No second list to keep in sync.
- Groups: `image/*`, `video/*`, `text/*`, and everything else (PDF, comics,
  EPUB). A group with no types is not shown.
- Images, Video and PDF start checked, Text starts unchecked.
- "now:" lists the current default apps of the group (distinct names, "none"
  when there is none) and is refreshed after applying.
- The button sets the checked groups with GIO `set_as_default_for_type`, the
  same call the hub uses for folders. It writes `~/.config/mimeapps.list`.
- Unchecked groups are not touched. There is no undo.
- The page shows the result: how many types were set and how many failed.
  Every failure is logged with `err_log!`. A missing Viewer entry shows a
  message and disables the button.

## Non-goals

- No per type editor.
- No revert to the previous defaults.
- Folders: the hub already sets them at start.
- Audio: no OpusDM desktop entry declares audio types.
- Nothing is applied automatically.

## Approaches

- **Per group with checkboxes (chosen):** one click, and the editor or the
  video player can be kept.
- One button for everything: simpler, but overrides every choice.
- One row per type: full control, but it is an association editor.

## Verification

- Unit tests: grouping of the MIME list, "now:" text.
- GTK test: the button handler still fires after main context iterations.
- By hand in the running Settings: apply, then check with
  `xdg-mime query default application/pdf`.
