//! Function system data model: a `Function` is a named, ordered list of
//! `FnStep`s (an internal OpusDM command or an external/bash command). See
//! `docs/superpowers/specs/2026-09-28-function-editor-design.md`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Locally-unique identifier for a saved [`Function`].
pub type FunctionId = String;

/// Generate a `FunctionId` unique within this process's lifetime: a
/// nanosecond timestamp plus a monotonic counter, so two functions created
/// in the same nanosecond still get distinct ids.
fn new_function_id() -> FunctionId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("fn-{nanos:x}-{seq:x}")
}

/// A named, ordered list of steps a user can run from the Command Palette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Function {
    pub id: FunctionId,
    pub name: String,
    pub steps: Vec<FnStep>,
}

impl Function {
    /// A new, empty function with a fresh id.
    pub fn new(name: impl Into<String>) -> Self {
        Self { id: new_function_id(), name: name.into(), steps: Vec::new() }
    }
}

/// The stored value of a checked `ParamKind::Bool` parameter.
pub const BOOL_TRUE: &str = "true";

/// One step of a [`Function`]: either an OpusDM-internal command or an
/// external program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FnStep {
    /// Run an internal command; `args` holds the values for
    /// `schema::params_for(cmd)`.
    Internal { cmd: InternalCmd, args: InternalArgs },
    /// Run `argv[0]` with the rest as arguments. `cwd_source` selects the
    /// working directory: `true` = the SOURCE Lister's cwd, `false` = the
    /// DEST Lister's cwd (falling back to SOURCE if there is no DEST).
    External { argv: Vec<String>, cwd_source: bool },
}

/// The internal commands a Function step can run - the operations the hub's
/// job engine (and, for `Rename`, a direct `std::fs::rename`) already
/// perform today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InternalCmd {
    Copy,
    Move,
    Delete,
    MakeDir,
    NewFile,
    Rename,
    /// Copy every source under a name derived from `new_name` (`*` = the
    /// original name).
    CopyAs,
    /// Like `CopyAs`, but moving.
    MoveAs,
    /// Copy every source next to itself as `name.copy`.
    Duplicate,
    /// Navigate the SOURCE Lister to a directory; later steps run from it.
    ChangeDir,
    /// Open a new Lister, optionally on a given directory.
    NewLister,
    /// Install an image as the desktop background.
    SetBackground,
    /// Leave the SOURCE selection out on the desktop.
    LeaveOut,
    /// Remove the SOURCE selection from the desktop's left-out icons.
    PutAway,
    /// Hide every Lister, the panel and the dock; the desktop stays.
    Hide,
    /// Bring back what `Hide` hid.
    Reveal,
    /// `Hide` when the desktop is showing, `Reveal` when it is hidden.
    ToggleHide,
    /// Switch the window manager to the previous virtual desktop (wraps unless turned off in the settings).
    DesktopPrev,
    /// Switch the window manager to the next virtual desktop (wraps).
    DesktopNext,
    /// Open the Input window (mouse, touchpad, keyboard settings).
    OpenInputConfig,
    /// Open (or show) a button bank by name.
    OpenBank,
    /// Close a button bank by name.
    CloseBank,
    /// Open a bank that is closed or hidden, close one that is showing.
    ToggleBank,
    /// Hide a button bank's window without closing it.
    HideBank,
    /// Ask the user to confirm; the function stops unless they do.
    Confirm,
    /// Start an external program. By default the function does not wait for
    /// it; it can wait, and its output can go to a window.
    Run,
    /// Run a JavaScript script from `~/.config/opusdm/scripts` (see
    /// [`crate::scripts`]); the function waits for it.
    Script,
    /// Lock the screen (the controller arrives in a later task).
    Lock,
}

impl InternalCmd {
    /// Every internal command, in the order the editor offers them.
    pub const ALL: [InternalCmd; 28] = [
        InternalCmd::Copy,
        InternalCmd::Move,
        InternalCmd::Delete,
        InternalCmd::MakeDir,
        InternalCmd::NewFile,
        InternalCmd::Rename,
        InternalCmd::CopyAs,
        InternalCmd::MoveAs,
        InternalCmd::Duplicate,
        InternalCmd::ChangeDir,
        InternalCmd::NewLister,
        InternalCmd::SetBackground,
        InternalCmd::LeaveOut,
        InternalCmd::PutAway,
        InternalCmd::Hide,
        InternalCmd::Reveal,
        InternalCmd::ToggleHide,
        InternalCmd::DesktopPrev,
        InternalCmd::DesktopNext,
        InternalCmd::OpenInputConfig,
        InternalCmd::OpenBank,
        InternalCmd::CloseBank,
        InternalCmd::ToggleBank,
        InternalCmd::HideBank,
        InternalCmd::Confirm,
        InternalCmd::Run,
        InternalCmd::Script,
        InternalCmd::Lock,
    ];

    /// The bank command this is, or `None` for every other command.
    pub fn bank_action(self) -> Option<crate::buttonbank::BankAction> {
        use crate::buttonbank::BankAction;
        match self {
            InternalCmd::OpenBank => Some(BankAction::Open),
            InternalCmd::CloseBank => Some(BankAction::Close),
            InternalCmd::ToggleBank => Some(BankAction::Toggle),
            InternalCmd::HideBank => Some(BankAction::Hide),
            _ => None,
        }
    }

    /// Human-readable label, used in the editor and in error/log messages.
    pub fn label(self) -> &'static str {
        match self {
            InternalCmd::Copy => "Copy",
            InternalCmd::Move => "Move",
            InternalCmd::Delete => "Delete",
            InternalCmd::MakeDir => "Make Directory",
            InternalCmd::NewFile => "New File",
            InternalCmd::Rename => "Rename",
            InternalCmd::CopyAs => "Copy As",
            InternalCmd::MoveAs => "Move As",
            InternalCmd::Duplicate => "Duplicate",
            InternalCmd::ChangeDir => "Change Directory",
            InternalCmd::NewLister => "New Lister",
            InternalCmd::SetBackground => "Set Background",
            InternalCmd::LeaveOut => "Leave Out",
            InternalCmd::PutAway => "Put Away",
            InternalCmd::Hide => "Hide",
            InternalCmd::Reveal => "Reveal",
            InternalCmd::ToggleHide => "Toggle Hide",
            InternalCmd::DesktopPrev => "Previous Desktop",
            InternalCmd::DesktopNext => "Next Desktop",
            InternalCmd::OpenInputConfig => "Input Settings",
            InternalCmd::OpenBank => "Open Bank",
            InternalCmd::CloseBank => "Close Bank",
            InternalCmd::ToggleBank => "Toggle Bank",
            InternalCmd::HideBank => "Hide Bank",
            InternalCmd::Confirm => "Confirm",
            InternalCmd::Run => "Run",
            InternalCmd::Script => "Run Script",
            InternalCmd::Lock => "Lock screen",
        }
    }
}

/// Values for an `Internal` step's parameters, keyed by
/// `schema::ParamSpec::key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InternalArgs(pub BTreeMap<String, String>);

impl InternalArgs {
    /// The stored value for `key`, if any.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    /// The [`JobOptions`](crate::JobOptions) these arguments describe. A
    /// blank `include_glob` means no filter.
    pub fn job_options(&self) -> crate::JobOptions {
        let glob = self.get(keys::INCLUDE_GLOB).map(str::trim).filter(|g| !g.is_empty());
        crate::JobOptions {
            update: self.flag(keys::UPDATE),
            newer: self.flag(keys::NEWER),
            move_when_same: self.flag(keys::MOVE_WHEN_SAME),
            quiet: false,
            include_glob: glob.map(String::from),
        }
    }

    /// Whether the checkbox parameter `key` is on (`"true"`).
    pub fn flag(&self, key: &str) -> bool {
        self.get(key) == Some(BOOL_TRUE)
    }
}

/// The keys of the `Internal` step parameters, as stored in
/// [`InternalArgs`] and declared in [`schema`].
pub mod keys {
    /// A folder or file path (`ChangeDir`, `NewLister`, `SetBackground`).
    pub const PATH: &str = "path";
    /// `ChangeDir`: open the folder in a new Lister.
    pub const NEW: &str = "new";
    /// `ChangeDir`: the path may be a file, open its folder and select it.
    pub const CONTAINER: &str = "container";
    /// `ChangeDir`: the view, `details` or `icons`.
    pub const MODE: &str = "mode";
    /// `SetBackground`: how the picture fits the screen.
    pub const FIT: &str = "fit";
    /// `Confirm`: the question to ask.
    pub const MESSAGE: &str = "message";
    /// Bank steps: the name of the button bank.
    pub const BANK: &str = "bank";
    /// `Rename`, `CopyAs`, `MoveAs`: the new name pattern.
    pub const NEW_NAME: &str = "new_name";
    /// `MakeDir`, `NewFile`: the name of the entry to create.
    pub const NAME: &str = "name";
    /// `Run`: the program and its arguments.
    pub const COMMAND: &str = "command";
    /// `Run`: wait for the program to finish.
    pub const WAIT: &str = "wait";
    /// `Run`: show the program's output in a window.
    pub const WINDOW: &str = "window";
    /// `Script`: the name of the script. `Run`: the flag set for inline
    /// bash commands, whose third word is a script passed as typed.
    pub const SCRIPT: &str = "script";
    /// `Script`: the unsaved code to run instead of a saved script (the
    /// script editor's Run).
    pub const CODE: &str = "code";
    /// `Script`: the arguments passed to the script.
    pub const ARGS: &str = "args";
    /// Job steps: only files matching this glob.
    pub const INCLUDE_GLOB: &str = "include_glob";
    /// Job steps: only files that already exist at the destination.
    pub const UPDATE: &str = "update";
    /// Job steps: only files missing or older at the destination.
    pub const NEWER: &str = "newer";
    /// `Copy`: move instead of copy on the same device.
    pub const MOVE_WHEN_SAME: &str = "move_when_same";
}

/// Per-`InternalCmd` parameter schema: which fields the editor must show,
/// and which are required before a `Function` can be saved.
pub mod schema {
    use super::InternalCmd;

    /// How a parameter's value should be edited and expanded.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ParamKind {
        /// Plain text, no placeholder expansion.
        Text,
        /// Checkbox.
        Bool,
        /// Text that may contain `{f}`/`{o}`/... placeholders, expanded at
        /// run time.
        PathTemplate,
        /// The name of a button bank, picked from the saved banks.
        Bank,
        /// The name of a JavaScript script, picked from the saved scripts.
        Script,
    }

    /// One configurable parameter of an [`InternalCmd`].
    #[derive(Debug, Clone, Copy)]
    pub struct ParamSpec {
        pub key: &'static str,
        pub label: &'static str,
        pub required: bool,
        pub kind: ParamKind,
    }

    /// Shared optional include filter of every job-backed command.
    const GLOB: ParamSpec = ParamSpec {
        key: super::keys::INCLUDE_GLOB,
        label: "Only files matching (e.g. *.rs;*.toml)",
        required: false,
        kind: ParamKind::Text,
    };
    const UPDATE: ParamSpec = ParamSpec {
        key: super::keys::UPDATE,
        label: "Only files that already exist at the destination",
        required: false,
        kind: ParamKind::Bool,
    };
    const NEWER: ParamSpec = ParamSpec {
        key: super::keys::NEWER,
        label: "Only files missing or older at the destination",
        required: false,
        kind: ParamKind::Bool,
    };
    const MOVE_WHEN_SAME: ParamSpec = ParamSpec {
        key: super::keys::MOVE_WHEN_SAME,
        label: "Move instead of copy on the same device",
        required: false,
        kind: ParamKind::Bool,
    };
    const NEW_NAME: ParamSpec = ParamSpec {
        key: super::keys::NEW_NAME,
        label: "New name (* = original name)",
        required: true,
        kind: ParamKind::PathTemplate,
    };

    /// The parameters the editor must offer for `cmd`, required ones first.
    pub fn params_for(cmd: InternalCmd) -> &'static [ParamSpec] {
        match cmd {
            InternalCmd::Copy => &[UPDATE, NEWER, MOVE_WHEN_SAME, GLOB],
            InternalCmd::Move => &[UPDATE, NEWER, GLOB],
            InternalCmd::Delete | InternalCmd::Duplicate => &[GLOB],
            InternalCmd::CopyAs => &[NEW_NAME, UPDATE, NEWER, GLOB],
            InternalCmd::MoveAs => &[NEW_NAME, UPDATE, NEWER, GLOB],
            InternalCmd::MakeDir => &[ParamSpec {
                key: super::keys::NAME,
                label: "Directory name",
                required: true,
                kind: ParamKind::Text,
            }],
            InternalCmd::NewFile => &[ParamSpec {
                key: super::keys::NAME,
                label: "File name",
                required: true,
                kind: ParamKind::Text,
            }],
            InternalCmd::Rename => &[ParamSpec {
                key: super::keys::NEW_NAME,
                label: "New name",
                required: true,
                kind: ParamKind::PathTemplate,
            }],
            InternalCmd::ChangeDir => &[
                ParamSpec {
                    key: super::keys::PATH,
                    label: "Directory (absolute, ~ or relative to the current one)",
                    required: true,
                    kind: ParamKind::PathTemplate,
                },
                ParamSpec { key: super::keys::NEW, label: "Open in a NEW Lister", required: false, kind: ParamKind::Bool },
                ParamSpec {
                    key: super::keys::CONTAINER,
                    label: "The path may be a file: open its folder and select it",
                    required: false,
                    kind: ParamKind::Bool,
                },
                ParamSpec { key: super::keys::MODE, label: "View: details or icons (empty = keep)", required: false, kind: ParamKind::Text },
            ],
            InternalCmd::NewLister => &[ParamSpec {
                key: super::keys::PATH,
                label: "Directory (absolute, ~ or relative to the current one; empty = default)",
                required: false,
                kind: ParamKind::PathTemplate,
            }],
            InternalCmd::LeaveOut
            | InternalCmd::PutAway
            | InternalCmd::Hide
            | InternalCmd::Reveal
            | InternalCmd::ToggleHide
            | InternalCmd::DesktopPrev
            | InternalCmd::DesktopNext
            | InternalCmd::Lock
            | InternalCmd::OpenInputConfig => &[],
            InternalCmd::OpenBank | InternalCmd::CloseBank | InternalCmd::ToggleBank | InternalCmd::HideBank => &[ParamSpec {
                key: super::keys::BANK,
                label: "Button bank",
                required: true,
                kind: ParamKind::Bank,
            }],
            InternalCmd::Run => &[
                ParamSpec {
                    key: super::keys::COMMAND,
                    label: "Program and arguments (quotes group words; {f}, {o}, ... allowed)",
                    required: true,
                    kind: ParamKind::PathTemplate,
                },
                ParamSpec { key: super::keys::WAIT, label: "Wait for it to finish (a failure stops the function)", required: false, kind: ParamKind::Bool },
                ParamSpec { key: super::keys::WINDOW, label: "Show its output in a window", required: false, kind: ParamKind::Bool },
            ],
            InternalCmd::Script => &[
                ParamSpec { key: super::keys::SCRIPT, label: "Script", required: true, kind: ParamKind::Script },
                ParamSpec {
                    key: super::keys::ARGS,
                    label: "Arguments (opus.args; {f}, {o}, ... allowed)",
                    required: false,
                    kind: ParamKind::PathTemplate,
                },
            ],
            InternalCmd::Confirm => &[ParamSpec {
                key: super::keys::MESSAGE,
                label: "Question to ask (may use {f}, {o}, ...)",
                required: true,
                kind: ParamKind::PathTemplate,
            }],
            InternalCmd::SetBackground => &[
                ParamSpec {
                    key: super::keys::PATH,
                    label: "Image or video file (png, jpg, webp, gif, mp4, mkv, webm, ...)",
                    required: true,
                    kind: ParamKind::PathTemplate,
                },
                ParamSpec {
                    key: super::keys::FIT,
                    label: "Fit: fill, fit, center or tile (empty = keep current)",
                    required: false,
                    kind: ParamKind::Text,
                },
            ],
        }
    }
}

/// One reason a `Function` cannot be saved yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub step_idx: usize,
    pub message: String,
}

/// Every required-parameter and empty-command problem in `function`, in
/// step order. Empty means the function can be saved.
pub fn validate(function: &Function) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    for (step_idx, step) in function.steps.iter().enumerate() {
        match step {
            FnStep::Internal { cmd, args } => {
                for p in schema::params_for(*cmd) {
                    let filled = args.get(p.key).map(|v| !v.trim().is_empty()).unwrap_or(false);
                    if p.required && !filled {
                        errors.push(ValidationError {
                            step_idx,
                            message: format!("{}: missing required parameter '{}'", cmd.label(), p.label),
                        });
                    }
                }
            }
            FnStep::External { argv, .. } => {
                let has_command = argv.first().map(|s| !s.trim().is_empty()).unwrap_or(false);
                if !has_command {
                    errors.push(ValidationError {
                        step_idx,
                        message: "External step: command is required".to_string(),
                    });
                }
            }
        }
    }
    errors
}

/// A Lister's current selection and working directory, as reported to the
/// hub for placeholder expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionCtx {
    pub paths: Vec<PathBuf>,
    pub cwd: PathBuf,
}

/// Why [`expand_text`] could not fully expand its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpandError {
    /// A non-optional `{df}`/`{dF}`/`{do}`/`{dO}` placeholder had no DEST
    /// selection to draw from. Carries the exact token (e.g. `"{df}"`).
    MissingDest(String),
}

/// A recognized placeholder code, parsed out of the text between `{` and
/// `}` (e.g. `"f"`, `"do"`, `"df!"`).
struct Token {
    /// Whether the code draws from `dest` (`d`-prefixed) or `source`.
    is_dest: bool,
    /// Whether it names full paths (`f`/`F`) or names only (`o`/`O`).
    is_path: bool,
    /// Whether a missing `dest` expands to nothing instead of failing.
    optional: bool,
}

/// Parse the text between `{` and `}` as one of the eight recognized
/// placeholder codes, each optionally suffixed with `!`. Returns `None` for
/// anything else, so the caller can leave an unrecognized `{...}` in the
/// output untouched rather than mistake it for a placeholder.
fn parse_token(inner: &str) -> Option<Token> {
    let (code, optional) = match inner.strip_suffix('!') {
        Some(rest) => (rest, true),
        None => (inner, false),
    };
    if !matches!(code, "df" | "dF" | "do" | "dO" | "f" | "F" | "o" | "O") {
        return None;
    }
    Some(Token { is_dest: code.starts_with('d'), is_path: code.ends_with('f') || code.ends_with('F'), optional })
}

/// The raw (unquoted) values a `Token` names: full paths for `f`/`F`, file
/// names for `o`/`O`. `Ok(None)` means an optional `d`-prefixed code with no
/// `dest` to draw from - the caller treats that as "expands to nothing".
fn resolve_token<'a>(
    token: &Token,
    source: &'a SelectionCtx,
    dest: Option<&'a SelectionCtx>,
    raw_for_error: &str,
) -> Result<Option<&'a [PathBuf]>, ExpandError> {
    let ctx = if token.is_dest {
        match dest {
            Some(d) => Some(d),
            None if token.optional => None,
            None => return Err(ExpandError::MissingDest(format!("{{{raw_for_error}}}"))),
        }
    } else {
        Some(source)
    };
    Ok(ctx.map(|c| c.paths.as_slice()))
}

fn path_strings(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|p| p.display().to_string()).collect()
}

fn name_strings(paths: &[PathBuf]) -> Vec<String> {
    paths.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect()
}

/// Substitute every `{f}` `{F}` `{o}` `{O}` `{df}` `{dF}` `{do}` `{dO}`
/// (each also accepted with a trailing `!`, e.g. `{df!}`) in `text` with a
/// single left-to-right pass: multiple matching paths/names are joined with
/// a plain space, and an unrecognized `{...}` (including one that came from
/// a *substituted* value, such as a filename that itself contains literal
/// `{f}` text) is copied through untouched rather than re-scanned. There is
/// no shell-quoting - `External` steps run their argv directly, never
/// through a shell, so quote characters here would just become literal
/// output; see [`expand_argv_element`] for the per-path expansion a whole
/// argv element made of one placeholder gets instead.
pub fn expand_text(text: &str, source: &SelectionCtx, dest: Option<&SelectionCtx>) -> Result<String, ExpandError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let inner = &after_open[..close];
        match parse_token(inner) {
            Some(token) => {
                let values = match resolve_token(&token, source, dest, inner)? {
                    Some(paths) if token.is_path => path_strings(paths),
                    Some(paths) => name_strings(paths),
                    None => Vec::new(),
                };
                out.push_str(&values.join(" "));
            }
            None => {
                out.push('{');
                out.push_str(inner);
                out.push('}');
            }
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The result of expanding one argv element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpandedArg {
    /// The element was exactly one placeholder naming a list (optionally
    /// `!`-suffixed): expands to zero or more raw, unquoted argv elements -
    /// one per selected path/name - rather than one joined string, since
    /// nothing downstream runs through a shell to split them back apart.
    Many(Vec<String>),
    /// Anything else (plain text, or a placeholder embedded in a larger
    /// string): plain [`expand_text`] expansion.
    One(String),
}

/// Expand one `External` step argv element. `text` trimmed is checked
/// against the eight placeholder forms first; only an exact whole-element
/// match gets the per-path [`ExpandedArg::Many`] treatment described there.
pub fn expand_argv_element(
    text: &str,
    source: &SelectionCtx,
    dest: Option<&SelectionCtx>,
) -> Result<ExpandedArg, ExpandError> {
    if let Some(inner) = text.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        if let Some(token) = parse_token(inner) {
            let values = match resolve_token(&token, source, dest, inner)? {
                Some(paths) if token.is_path => path_strings(paths),
                Some(paths) => name_strings(paths),
                None => Vec::new(),
            };
            return Ok(ExpandedArg::Many(values));
        }
    }
    Ok(ExpandedArg::One(expand_text(text, source, dest)?))
}

/// Path to `functions.json` under [`crate::settings::config_dir`].
pub fn functions_path() -> PathBuf {
    crate::settings::config_dir().join("functions.json")
}

/// Load every saved [`Function`], in on-disk order. A missing or malformed
/// file yields an empty list (same clean-first-run behavior as
/// [`crate::settings::load_json`]).
pub fn load_functions() -> Vec<Function> {
    crate::settings::load_json(&functions_path(), "opusdm", "functions")
}

/// Save the full list of functions, replacing whatever was there.
pub fn save_functions(functions: &[Function]) -> std::io::Result<()> {
    crate::settings::save_json(&functions_path(), functions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn new_function_gets_a_non_empty_unique_id() {
        let a = Function::new("Copy and notify");
        let b = Function::new("Copy and notify");
        assert!(!a.id.is_empty());
        assert_ne!(a.id, b.id);
        assert_eq!(a.name, "Copy and notify");
        assert!(a.steps.is_empty());
    }

    #[test]
    fn function_serde_roundtrips() {
        let f = Function {
            id: "fn-1".into(),
            name: "Copy and notify".into(),
            steps: vec![
                FnStep::Internal { cmd: InternalCmd::Copy, args: InternalArgs::default() },
                FnStep::External { argv: vec!["notify-send".into(), "done".into(), "{o}".into()], cwd_source: true },
            ],
        };
        let json = serde_json::to_string(&f).unwrap();
        assert_eq!(serde_json::from_str::<Function>(&json).unwrap(), f);
    }

    #[test]
    fn makedir_and_newfile_and_rename_require_their_name_param() {
        for cmd in [InternalCmd::MakeDir, InternalCmd::NewFile] {
            let specs = schema::params_for(cmd);
            assert!(specs.iter().any(|p| p.key == "name" && p.required));
        }
        let specs = schema::params_for(InternalCmd::Rename);
        assert!(specs.iter().any(|p| p.key == "new_name" && p.required));
    }

    #[test]
    fn copy_move_delete_params_are_all_optional() {
        for cmd in [InternalCmd::Copy, InternalCmd::Move, InternalCmd::Delete, InternalCmd::Duplicate] {
            assert!(schema::params_for(cmd).iter().all(|p| !p.required), "{cmd:?}");
        }
    }

    #[test]
    fn as_commands_require_a_new_name() {
        for cmd in [InternalCmd::CopyAs, InternalCmd::MoveAs] {
            assert!(schema::params_for(cmd).iter().any(|p| p.key == "new_name" && p.required));
        }
    }

    #[test]
    fn args_map_onto_job_options() {
        let mut map = BTreeMap::new();
        map.insert("newer".to_string(), BOOL_TRUE.to_string());
        map.insert("update".to_string(), String::new());
        map.insert("include_glob".to_string(), " *.rs ".to_string());
        let opts = InternalArgs(map).job_options();
        assert!(opts.newer && !opts.update && !opts.move_when_same);
        assert_eq!(opts.include_glob.as_deref(), Some("*.rs"));
        assert_eq!(InternalArgs::default().job_options(), crate::JobOptions::default());
    }

    #[test]
    fn validate_flags_missing_required_internal_param() {
        let f = Function {
            id: "fn-1".into(),
            name: "n".into(),
            steps: vec![FnStep::Internal { cmd: InternalCmd::MakeDir, args: InternalArgs::default() }],
        };
        let errors = validate(&f);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].step_idx, 0);
    }

    #[test]
    fn validate_accepts_internal_step_with_required_param_filled() {
        let mut args = BTreeMap::new();
        args.insert("name".to_string(), "new_dir".to_string());
        let f = Function {
            id: "fn-1".into(),
            name: "n".into(),
            steps: vec![FnStep::Internal { cmd: InternalCmd::MakeDir, args: InternalArgs(args) }],
        };
        assert!(validate(&f).is_empty());
    }

    #[test]
    fn validate_flags_external_step_with_empty_argv() {
        let f = Function {
            id: "fn-1".into(),
            name: "n".into(),
            steps: vec![FnStep::External { argv: vec![], cwd_source: true }],
        };
        assert_eq!(validate(&f).len(), 1);
    }

    #[test]
    fn validate_accepts_a_step_free_function() {
        let f = Function { id: "fn-1".into(), name: "n".into(), steps: vec![] };
        assert!(validate(&f).is_empty());
    }

    fn ctx(paths: &[&str], cwd: &str) -> SelectionCtx {
        SelectionCtx { paths: paths.iter().map(PathBuf::from).collect(), cwd: PathBuf::from(cwd) }
    }

    #[test]
    fn f_embedded_in_text_expands_to_space_joined_raw_absolute_paths() {
        // No shell quoting: External steps run their argv directly, never
        // through a shell, so quote characters here would just become part
        // of the literal string. This embedded form only produces one
        // output string; `{f}` as a *whole* argv element is expanded
        // per-path instead (see `expand_argv_element` tests below).
        let src = ctx(&["/home/x/a.txt", "/home/x/b c.txt"], "/home/x");
        let out = expand_text("paths: {f}", &src, None).unwrap();
        assert_eq!(out, "paths: /home/x/a.txt /home/x/b c.txt");
    }

    #[test]
    fn o_embedded_in_text_expands_to_space_joined_raw_basenames() {
        let src = ctx(&["/home/x/a.txt", "/home/x/b c.txt"], "/home/x");
        let out = expand_text("notify-send done {o}", &src, None).unwrap();
        assert_eq!(out, "notify-send done a.txt b c.txt");
    }

    #[test]
    fn a_filename_containing_literal_placeholder_text_is_not_re_expanded() {
        // Regression for a real shell-injection-shaped bug: expansion must
        // be a single left-to-right pass over the *original* text. A
        // multi-pass implementation that re-scans its own output after
        // substituting one placeholder would expand a filename like
        // `;touch PWNED;{f}` a second time once it lands in `out`.
        let src = ctx(&["/home/x/;touch PWNED;{f}"], "/home/x");
        let out = expand_text("ls {f}", &src, None).unwrap();
        assert_eq!(out, "ls /home/x/;touch PWNED;{f}");
    }

    #[test]
    fn uppercase_variants_behave_like_their_lowercase_pair() {
        let src = ctx(&["/home/x/a.txt"], "/home/x");
        assert_eq!(expand_text("{F}", &src, None).unwrap(), expand_text("{f}", &src, None).unwrap());
        assert_eq!(expand_text("{O}", &src, None).unwrap(), expand_text("{o}", &src, None).unwrap());
    }

    #[test]
    fn df_and_do_pull_from_dest() {
        let src = ctx(&["/home/x/a.txt"], "/home/x");
        let dst = ctx(&["/home/y/z.txt"], "/home/y");
        assert_eq!(expand_text("{df}", &src, Some(&dst)).unwrap(), "/home/y/z.txt");
        assert_eq!(expand_text("{do}", &src, Some(&dst)).unwrap(), "z.txt");
    }

    #[test]
    fn missing_dest_fails_a_required_dest_placeholder() {
        let src = ctx(&["/home/x/a.txt"], "/home/x");
        let err = expand_text("{df}", &src, None).unwrap_err();
        assert!(matches!(err, ExpandError::MissingDest(t) if t == "{df}"));
    }

    #[test]
    fn optional_dest_placeholder_expands_empty_without_a_dest() {
        let src = ctx(&["/home/x/a.txt"], "/home/x");
        assert_eq!(expand_text("[{df!}]", &src, None).unwrap(), "[]");
    }

    #[test]
    fn empty_selection_expands_to_empty_string_even_without_bang() {
        let src = ctx(&[], "/home/x");
        assert_eq!(expand_text("[{f}]", &src, None).unwrap(), "[]");
    }

    #[test]
    fn text_with_no_placeholders_is_unchanged() {
        let src = ctx(&["/home/x/a.txt"], "/home/x");
        assert_eq!(expand_text("notify-send hello", &src, None).unwrap(), "notify-send hello");
    }

    #[test]
    fn whole_token_f_expands_to_one_argv_element_per_selected_path() {
        let src = ctx(&["/home/x/a.txt", "/home/x/b c.txt"], "/home/x");
        let out = expand_argv_element("{f}", &src, None).unwrap();
        assert_eq!(
            out,
            ExpandedArg::Many(vec!["/home/x/a.txt".to_string(), "/home/x/b c.txt".to_string()])
        );
    }

    #[test]
    fn whole_token_o_expands_to_one_argv_element_per_selected_name() {
        let src = ctx(&["/home/x/a.txt", "/home/x/b c.txt"], "/home/x");
        let out = expand_argv_element("{o}", &src, None).unwrap();
        assert_eq!(out, ExpandedArg::Many(vec!["a.txt".to_string(), "b c.txt".to_string()]));
    }

    #[test]
    fn whole_token_on_empty_selection_expands_to_zero_argv_elements() {
        let src = ctx(&[], "/home/x");
        assert_eq!(expand_argv_element("{f}", &src, None).unwrap(), ExpandedArg::Many(vec![]));
    }

    #[test]
    fn non_whole_token_text_still_expands_as_one_joined_element() {
        let src = ctx(&["/home/x/a.txt", "/home/x/b.txt"], "/home/x");
        let out = expand_argv_element("hi {o}", &src, None).unwrap();
        assert_eq!(out, ExpandedArg::One("hi a.txt b.txt".to_string()));
    }

    #[test]
    fn plain_argv_element_with_no_placeholder_passes_through() {
        let src = ctx(&[], "/home/x");
        let out = expand_argv_element("notify-send", &src, None).unwrap();
        assert_eq!(out, ExpandedArg::One("notify-send".to_string()));
    }

    #[test]
    fn functions_path_is_under_config_dir() {
        assert_eq!(functions_path(), crate::settings::config_dir().join("functions.json"));
    }

    #[test]
    fn load_functions_missing_file_is_empty() {
        let _guard = ENV_LOCK.lock().unwrap();
        let td = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", td.path());
        assert!(load_functions().is_empty());
    }

    #[test]
    fn save_and_load_functions_roundtrips() {
        let _guard = ENV_LOCK.lock().unwrap();
        let td = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", td.path());
        let f = Function::new("Copy and notify");
        save_functions(std::slice::from_ref(&f)).unwrap();
        let loaded = load_functions();
        assert_eq!(loaded, vec![f]);
    }

    #[test]
    fn set_background_schema_has_a_required_path_and_an_optional_fit() {
        let params = schema::params_for(InternalCmd::SetBackground);
        assert_eq!(params.len(), 2);
        assert_eq!((params[0].key, params[0].required), ("path", true));
        assert_eq!((params[1].key, params[1].required), ("fit", false));
        assert_eq!(InternalCmd::SetBackground.label(), "Set Background");
    }

    #[test]
    fn set_background_step_survives_a_json_roundtrip() {
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), "{f}".to_string());
        let step = FnStep::Internal { cmd: InternalCmd::SetBackground, args: InternalArgs(args) };
        let json = serde_json::to_string(&step).unwrap();
        assert_eq!(serde_json::from_str::<FnStep>(&json).unwrap(), step);
    }

    #[test]
    fn leave_out_and_put_away_have_labels_and_no_parameters() {
        assert_eq!(InternalCmd::LeaveOut.label(), "Leave Out");
        assert_eq!(InternalCmd::PutAway.label(), "Put Away");
        assert!(schema::params_for(InternalCmd::LeaveOut).is_empty());
        assert!(schema::params_for(InternalCmd::PutAway).is_empty());
        for cmd in [InternalCmd::LeaveOut, InternalCmd::PutAway] {
            let step = FnStep::Internal { cmd, args: InternalArgs::default() };
            let json = serde_json::to_string(&step).unwrap();
            assert_eq!(serde_json::from_str::<FnStep>(&json).unwrap(), step);
        }
    }

    #[test]
    fn internal_lock_has_a_label() {
        assert_eq!(InternalCmd::Lock.label(), "Lock screen");
        assert!(InternalCmd::ALL.contains(&InternalCmd::Lock));
        assert!(schema::params_for(InternalCmd::Lock).is_empty());
        let step = FnStep::Internal { cmd: InternalCmd::Lock, args: InternalArgs::default() };
        let json = serde_json::to_string(&step).unwrap();
        assert_eq!(serde_json::from_str::<FnStep>(&json).unwrap(), step);
    }

    #[test]
    fn hide_commands_have_labels_and_no_parameters() {
        for (cmd, label) in [
            (InternalCmd::Hide, "Hide"),
            (InternalCmd::Reveal, "Reveal"),
            (InternalCmd::ToggleHide, "Toggle Hide"),
            (InternalCmd::DesktopPrev, "Previous Desktop"),
            (InternalCmd::DesktopNext, "Next Desktop"),
            (InternalCmd::OpenInputConfig, "Input Settings"),
        ] {
            assert_eq!(cmd.label(), label);
            assert!(schema::params_for(cmd).is_empty());
            let step = FnStep::Internal { cmd, args: InternalArgs::default() };
            let json = serde_json::to_string(&step).unwrap();
            assert_eq!(serde_json::from_str::<FnStep>(&json).unwrap(), step);
        }
    }

    #[test]
    fn bank_commands_need_a_bank_name_and_map_to_actions() {
        use crate::buttonbank::BankAction;
        for (cmd, label, action) in [
            (InternalCmd::OpenBank, "Open Bank", BankAction::Open),
            (InternalCmd::CloseBank, "Close Bank", BankAction::Close),
            (InternalCmd::ToggleBank, "Toggle Bank", BankAction::Toggle),
            (InternalCmd::HideBank, "Hide Bank", BankAction::Hide),
        ] {
            assert_eq!(cmd.label(), label);
            assert_eq!(cmd.bank_action(), Some(action));
            let params = schema::params_for(cmd);
            assert_eq!(params.len(), 1);
            assert_eq!(params[0].key, "bank");
            assert!(params[0].required);
            assert_eq!(params[0].kind, schema::ParamKind::Bank);
            let step = FnStep::Internal { cmd, args: InternalArgs::default() };
            let json = serde_json::to_string(&step).unwrap();
            assert_eq!(serde_json::from_str::<FnStep>(&json).unwrap(), step);
            let f = Function { id: "x".into(), name: "n".into(), steps: vec![step] };
            assert_eq!(validate(&f).len(), 1, "an empty bank name must not validate");
        }
        assert_eq!(InternalCmd::Copy.bank_action(), None);
    }
}
