# Default Apps page Implementation Plan

**Goal:** a Settings > Advanced page that makes OpusDM Viewer the default app per group of types.

**Architecture:** one new module `crates/theme-config/src/default_apps.rs` with pure helpers, an
`Associations` trait (GIO in production, a fake in tests) and an `EmbeddedTool` page.

**Spec:** `docs/superpowers/specs/2026-12-29-default-apps-design.md`

## Global Constraints

- English code and comments, no em dash, doc comments on every function.
- Failures are logged with `opusdm_ipc::err_log!`, never silent.
- Signal closures own strong clones of what they use (no `Weak`, no cycle with their own button).

## Review Focus

- Viewer entry missing or not on PATH: message shown, button disabled.
- One type failing does not stop the others; the count says so.
- Nothing checked: nothing written.
- Unchecked group never written.
- The page still works after it was left and picked again.

### Task 1: module, page, wiring

**Files:** create `crates/theme-config/src/default_apps.rs`; modify `advanced.rs` (entry after
"File Types"), `main.rs` (`mod default_apps;`), `Cargo.toml` (`gio-unix.workspace = true`),
`CHANGES.md`.

**Interfaces:**
- `enum Group { Images, Video, Documents, Text }`
- `fn _group_mimes(mimes: &[String]) -> Vec<(Group, Vec<String>)>` (display order, empty groups left out)
- `fn _now_text(names: &[Option<String>]) -> String` (distinct names in order, `none` for none)
- `trait Associations { types() -> Option<Vec<String>>; current(mime) -> Option<String>; set(mime) -> Result<(), String> }`
- `fn _page(apps: Rc<dyn Associations>) -> gtk::Box`
- `pub fn embedded(window: &gtk::Window) -> Rc<dyn EmbeddedTool>` (never dirty)

- [ ] Write the tests (grouping, "now:" text, GTK: click sets only checked groups, twice,
      after main context iterations; missing entry disables the button)
- [ ] See them fail, implement, see them pass
- [ ] `cargo test` and `cargo clippy` of the crate
- [ ] Run the real Settings with a scratch `XDG_CONFIG_HOME`
- [ ] Commit and push
