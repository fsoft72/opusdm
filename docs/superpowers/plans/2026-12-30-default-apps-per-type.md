# Default Apps per type Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One check box per file type, in groups that open, on the Default Apps page.

**Architecture:** All in `crates/theme-config/src/default_apps.rs`. A group header (open button, group box, "n of m", "now:") with a hidden list of type rows under it. The group box handler holds the type boxes strongly; a type box holds the group weakly, so there is no reference cycle.

**Tech Stack:** Rust, gtk4, GIO.

**Spec:** `docs/superpowers/specs/2026-12-30-default-apps-per-type-design.md`

## Global Constraints

- Groups start closed; initially checked: all of Images, Video, PDF; none of Text and Markdown.
- A click on a group box showing a dash checks all.
- Type row: system description, MIME type, "now: <app>" or "now: none".
- Button "Set as default" sets only checked types; selection and open groups stay.
- The list scrolls; button and result text stay visible. Nothing is saved.
- A failed `upgrade()` is logged with `err_log!`.

## Review Focus

- Long descriptions or application names must not widen Settings: labels ellipsize or wrap.
- A type listed twice in `MimeType=` gets one row.
- A failed type keeps the selection, so the button can be pressed again.
- Programmatic changes of a group box must not overwrite the type boxes.
- Reopening the page must not leak widgets through handler cycles.

---

### Task 1: Selection per type

**Files:** Modify `crates/theme-config/src/default_apps.rs` (code and tests), `CHANGES.md`, `docs/usage.md`.

**Interfaces:**
- `fn _group_state(checked: usize, total: usize) -> (bool, bool)` - (active, inconsistent).
- `Associations::describe(&self, mime: &str) -> String`
- `struct TypeRow { mime: String, check: gtk::CheckButton, now: gtk::Label }`
- `struct GroupRow { open: gtk::ToggleButton, check: gtk::CheckButton, count: gtk::Label, now: gtk::Label, list: gtk::Grid, types: Vec<TypeRow> }`

- [ ] **Step 1: Failing tests:** `group_state_is_all_some_or_none` (`(3,3)->(true,false)`, `(1,3)->(false,true)`, `(0,3)->(false,false)`); `a_type_listed_twice_gets_one_row`; `the_button_sets_only_the_checked_types` (uncheck one, group shows dash and "1 of 2", only the other is written, still after main context iterations); `the_group_box_drives_its_types` (click on dash checks all, again unchecks all); `a_group_opens_and_closes`; `the_page_is_released` (weak refs of the group box die with the page).
- [ ] **Step 2:** `cargo test -p opusdm-theme-config default_apps` - expected: FAIL.
- [ ] **Step 3:** Implement. `describe` uses `gio::content_type_get_description`.
- [ ] **Step 4:** Tests and `cargo clippy -p opusdm-theme-config --all-targets` pass.
- [ ] **Step 5:** Release build in a sandbox with scratch `XDG_CONFIG_HOME`: open a group, uncheck a type, apply, check `mimeapps.list`. Update `docs/usage.md` and `CHANGES.md`, commit, push.
