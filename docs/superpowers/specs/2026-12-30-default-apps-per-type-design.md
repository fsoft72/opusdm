# Default Apps: one check box per file type - design

## Intent

Let the owner choose exactly which file types are moved to OpusDM Viewer.
Today a whole group moves at once, and the "now:" text of a group mixes the
applications of different types, so it is not clear what gets replaced.

## UI

Settings > Advanced > Default Apps. The groups stay and can be opened:

```text
[-] v Images                 8 of 10
      [x] PNG image      image/png       now: GLiv
      [ ] SVG image      image/svg+xml   now: Inkscape
      ...
[x] > Video                 10 of 10     now: Haruna
[x] > PDF, comics, books     6 of 6      now: Brave
[ ] > Text and Markdown      0 of 3      now: Zed
[ Set as default ]
```

## Behaviour

- Groups start closed. The initial selection is the one of today: every type
  of Images, Video and PDF, no type of Text and Markdown.
- A group box checks or unchecks all its types. It shows a dash when only
  some are checked; a click on the dash checks all.
- "n of m" counts the checked types and follows every click.
- A type row shows the system description of the type, the MIME type and its
  current default application ("none" when there is none).
- "Set as default" sets only the checked types. Then every "now:" is
  refreshed; the selection and the open groups stay as they are.
- The list scrolls; the button and the result text stay visible.
- The selection is not saved: leaving Settings forgets it.
- Unchanged: the type list comes from the installed Viewer entry, failures are
  logged and counted, a missing Viewer disables the button, no undo.

## Non-goals

- No choice of another application per type.
- No search field, no filter by current application.
- No audio and no other OpusDM application.

## Approaches

- **Groups that open, one box per type (chosen):** precise, and the quick
  choice by category stays.
- **One flat list with a search field:** finds a type faster, loses the choice
  by category.

## Left to the builder

The widgets used to open a group and the column layout.

## Verification

- Unit and GTK tests: only the checked types are set; the group box follows
  its types (all, some, none) and drives them; the handlers still fire after
  main context iterations.
- By hand in a sandbox with a scratch `XDG_CONFIG_HOME`: open a group, uncheck
  a type, apply, check `mimeapps.list`.
