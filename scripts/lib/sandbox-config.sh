# Sandbox configuration shared by run-native.sh and scripts/native-vt-check.sh
# (sourced, not run): the built-in bindings of the sandbox compositor.json
# and the functions that make the private configuration copy, the Super+
# hotkey table and the sandbox compositor.json. Moved unchanged from
# run-native.sh.
#
# The caller sets LIVE_CONFIG_HOME (where the live configuration is read
# from, never written) before calling the functions; `jq` must be installed.
# _make_private_config ends the calling script (exit 1) when the copy is
# not safe.

# Built-in bindings of the sandbox compositor.json, as "name key" pairs: the
# host Openbox grabs every default of them (Alt+Tab, Alt+F4, Ctrl+Alt+Left,
# Super+F1, Super+d, Alt+space...), so each one gets Ctrl+Super (plus Shift or
# Alt where two would clash). Openbox matches the exact modifiers, so these
# combos reach the nested window. `quit` (Ctrl+Alt+BackSpace) is not grabbed
# by Openbox and keeps its default. Keep in sync with docs/WAYLAND-PORT.md.
SANDBOX_BUILTINS=(
    "switcher_next Ctrl+Super+Tab"
    "switcher_prev Ctrl+Shift+Super+Tab"
    "switcher_all Ctrl+Alt+Super+Tab"
    "close Ctrl+Super+F4"
    "desktop_left Ctrl+Super+Left"
    "desktop_right Ctrl+Super+Right"
    "desktop_1 Ctrl+Shift+Super+F1"
    "desktop_2 Ctrl+Shift+Super+F2"
    "desktop_3 Ctrl+Shift+Super+F3"
    "desktop_4 Ctrl+Shift+Super+F4"
    "send_left Ctrl+Shift+Super+Left"
    "send_right Ctrl+Shift+Super+Right"
    "show_desktop Ctrl+Super+d"
    "lower Ctrl+Super+Escape"
    "focus_left Ctrl+Alt+Super+Left"
    "focus_right Ctrl+Alt+Super+Right"
    "focus_up Ctrl+Alt+Super+Up"
    "focus_down Ctrl+Alt+Super+Down"
    "window_menu Super+Alt+space"
)

# Fills the folder $1 as a private XDG_CONFIG_HOME: `opusdm` is a copy of
# the live one (an empty folder when there is none), every other entry of
# the live config home is a symlink to it. The copy follows symlinks (a
# symlinked opusdm folder, symlinked files inside it): a link left in the
# copy would let the sandbox write the live file, so any link left (a
# dangling one cannot be copied either) ends the script with a message.
_make_private_config() {
    local dest="$1" entry name links
    if [ -d "$LIVE_CONFIG_HOME/opusdm" ]; then
        cp -RL --preserve=mode,timestamps "$LIVE_CONFIG_HOME/opusdm" "$dest/opusdm" \
            || { echo "Cannot copy $LIVE_CONFIG_HOME/opusdm (a dangling symlink in it?): the sandbox needs a full copy" >&2; exit 1; }
        [ ! -L "$dest/opusdm" ] || { echo "The copy $dest/opusdm is a symlink: the sandbox would write the live configuration" >&2; exit 1; }
        links="$(find "$dest/opusdm" -type l)"
        [ -z "$links" ] || { echo "The copy of the configuration still holds symlinks, the sandbox would write through them:" >&2; echo "$links" >&2; exit 1; }
    else
        echo "No $LIVE_CONFIG_HOME/opusdm: the sandbox hub starts from an empty configuration" >&2
        mkdir "$dest/opusdm"
    fi
    for entry in "$LIVE_CONFIG_HOME"/* "$LIVE_CONFIG_HOME"/.[!.]*; do
        [ -e "$entry" ] || [ -L "$entry" ] || continue
        name="$(basename "$entry")"
        [ "$name" = "opusdm" ] && continue
        ln -s "$entry" "$dest/$name"
    done
}

# Rewrites the hotkeys.json of the copy in $1 into the sandbox table: every
# global entry without Super gets `Super+` before its key name (the canonical
# order Ctrl, Alt, Shift, Super, key). Entries already using Super are kept
# and listed on stderr: the host may take them. Prints the table used.
_make_sandbox_hotkeys() {
    local file="$1/hotkeys.json" taken
    if [ ! -f "$file" ]; then
        echo "No hotkeys.json in the configuration: the hub writes its defaults (the real combos, not Super+)" >&2
        return 0
    fi
    taken="$(jq -r '.[] | select(.global == true) | select(.key | split("+") | .[:-1] | map(ascii_downcase) | any(. == "super")) | "  \(.key)  \(.function)"' "$file")" \
        || { echo "jq failed on $file (not valid JSON or not an array of hotkeys)" >&2; return 1; }
    jq 'map(if .global == true and ((.key | split("+") | .[:-1] | map(ascii_downcase) | any(. == "super")) | not)
            then .key |= (split("+") | .[:-1] + ["Super"] + .[-1:] | join("+"))
            else . end)' "$file" >"$file.new" \
        || { echo "jq failed writing the sandbox hotkey table from $file (not valid JSON or not an array of hotkeys)" >&2; return 1; }
    mv "$file.new" "$file"
    if [ -n "$taken" ]; then
        echo "These global hotkeys already use Super and may be taken by the host:" >&2
        echo "$taken" >&2
    fi
    echo "Sandbox global hotkeys (Super+ added; real combos are not bound here):"
    jq -r '.[] | select(.global == true) | "  \(.key)  \(.function)"' "$file"
}

# Writes the sandbox compositor.json to $1 from SANDBOX_BUILTINS and prints
# the table used.
_make_sandbox_compositor_config() {
    local file="$1" entry
    printf '%s\n' "${SANDBOX_BUILTINS[@]}" \
        | jq -R -s 'split("\n") | map(select(length > 0) | split(" ") | {(.[0]): .[1]}) | add' >"$file" \
        || { echo "jq failed writing the sandbox compositor.json $file" >&2; return 1; }
    echo "Sandbox built-in bindings (compositor.json; the host Openbox grabs the defaults):"
    for entry in "${SANDBOX_BUILTINS[@]}"; do
        printf '  %-24s %s\n' "${entry#* }" "${entry%% *}"
    done
    echo "  Ctrl+Alt+BackSpace       quit (default, not grabbed by Openbox)"
}

# Warns on stderr for every sandbox global hotkey (in the hotkeys.json $1)
# whose key equals a built-in of the compositor.json $2: the built-in wins,
# so that hotkey does nothing in the sandbox. Modifiers are compared in any
# order and case. Nothing to compare without a hotkeys.json.
_warn_hotkey_clashes() {
    local hotkeys="$1" builtins="$2" clashes
    [ -f "$hotkeys" ] || return 0
    clashes="$(jq -r --slurpfile b "$builtins" '
        def norm: split("+") | (.[:-1] | map(ascii_downcase) | sort) + .[-1:] | join("+");
        ($b[0] | to_entries | map({key: (.value | norm), value: .key}) | from_entries) as $taken
        | .[] | select(.global == true) | select($taken[.key | norm] != null)
        | "  \(.key)  \(.function) (the built-in \($taken[.key | norm]) wins)"' "$hotkeys")" \
        || { echo "jq failed comparing $hotkeys with $builtins" >&2; return 1; }
    [ -z "$clashes" ] && return 0
    echo "These sandbox global hotkeys use a key of a sandbox built-in and do nothing here:" >&2
    echo "$clashes" >&2
}
