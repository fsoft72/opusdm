# OpusDM User Guide

OpusDM is a high-performance, dual-pane/multi-pane file manager for Linux inspired by the classic **Directory Opus**, built natively with Rust, GTK4, and an asynchronous Unix domain socket IPC hub architecture.

---

## 1. Core Architecture & Concepts

OpusDM is divided into two primary cooperating processes:

1. **`opusdm-hub`**: The background coordinator and centralized operations engine.
   - Manages global state, Lister window tracking, and background worker threads.
   - Executes filesystem operations asynchronously with non-blocking concurrency caps, progress tracking, conflict handling (overwrite/skip), and cancellation tokens.
   - Hosts a top-docked toolbar panel displaying active job progress, role indicators, and new window controls.
2. **`opusdm-lister`**: Individual file manager windows.
   - Lightweight, ultra-responsive GTK4 windows.
   - Communicates with the hub over a local Unix domain socket.
   - Can hold roles such as **SOURCE** or **DEST**, or operate as independent windows.

### The SOURCE / DEST Paradigm
Unlike conventional dual-pane managers locked into a single split window, OpusDM allows any number of Lister windows to be placed anywhere on your desktop:
- **SOURCE**: The active window from which files are read during Copy/Move operations.
- **DEST**: The destination window(s) into which files are written.
- **Pin / Lock Role**: Pinning a role ensures that changing window focus will not reassign SOURCE or DEST automatically.
- **Multi-Destination Fan-Out**: You can lock multiple DEST windows; clicking **Copy** will fan out copies to all locked destinations simultaneously.

---

## 2. Navigation & Interface

### Header Stat Bar
At the top of each Lister window:
- **D / F / B Counter**: Live counts of Directories, Files, and total Bytes in the current directory and active selection.
- **Role Badge**: Visual indicator of window role (`SOURCE` in green, `DEST` in red/amber, or `NONE`). Click the badge directly to cycle between roles.
- **Pin Button**: Locks the current role against focus-triggered changes.

### Main File View & Columns
The central view displays items sorted by directories first, with columns for:
- **Name**: File/folder name.
- **Size**: Formatted size (`B`, `K`, `M`, `G`, `T`). Directories show their count or calculated total size.
- **Date**: Last modification date and time.
- **User & Group**: File owner and group names.
- **Access**: Standard Unix permission bits (e.g., `rwxr-xr-x`).

Click any column header to sort ascending or descending.

### Action Toolbar
- **Copy (`c`)**: Copies selected items from SOURCE to DEST.
- **Move (`m`)**: Moves selected items from SOURCE to DEST.
- **Delete (`Del`)**: Prompts for confirmation and moves the selected items to the trash (freedesktop.org trash: `~/.local/share/Trash` for files on the home disk, `.Trash-<uid>` at the top of other disks, so file managers can restore them). **`Shift+Del`** prompts and deletes them permanently, without the trash. On the button row the Delete button does the same: left click moves to the trash, right click deletes permanently. The row menu **Delete...** still deletes permanently. Remote folders have no trash: use `Shift+Del` there.
- **Show Trash** (Command Palette): a window listing what is in the trash (the home trash and the trash of every mounted disk), newest first, with the name, the original folder and the deletion date (click a header to sort by it). Select rows as in the Lister (click, Ctrl / Shift click, Ctrl+A), then **Restore** puts them back where they were (the folder is created again if it is gone; an existing file there is never overwritten, the item stays in the trash and an error is shown), **Restore To...** asks for a folder (the Lister's current one is proposed, `~` works) and puts them there under their original names, also on another disk, **Delete** (or `Del`) removes them permanently after a confirmation, **Empty Trash...** removes everything after a confirmation.
- **MakeDir (`Ctrl+N`)**: Prompts to create a new directory in current view.
- **NewFile (`Ctrl+Shift+N`)**: Creates a new blank file.
- **Rename (`F2`)**: 
  - If a single item is selected: opens an inline prompt to rename it.
  - If multiple items are selected: opens the **Batch Renamer**.
- **Hidden Files Toggle (`Ctrl+H`)**: Toggles visibility of dotfiles (`.git`, `.config`, etc.).
- **Terminal Drawer (`>_` / `F4`)**: Drops down the embedded console drawer.

### Bottom Navigation
- **Home (`~`)**: Jumps to user's home directory.
- **Parent (`..` / `Backspace`)**: Navigates to parent directory (or up one level within a virtual archive).
- **Path Bar**: Editable path field (`Ctrl+L` focuses it with the whole path selected). Press `Enter` to navigate directly to any path or virtual archive. While you type an absolute local path the bar suggests the folder that completes it as selected text (`/r` shows `/ramdisk/`): `Tab` accepts it and stays in the bar, `Enter` accepts it and goes to that folder, keep typing to ignore it.

---

## 3. Advanced Features

### 3.1 Instant Fuzzy Finder (`/` or `Ctrl+F`)
Filter file listings in real time with subsequence fuzzy matching and glob patterns:
- Press `/` or `Ctrl+F` to reveal the inline filter bar.
- Type any partial characters (e.g., `cfg` matches `config.rs`).
- Supports glob wildcards such as `*.png`, `test_?.*`.
- Displays real-time match counters (e.g., `12/150`).
- Press **`Enter`** to focus and select the first match in the list.
- Press **`Esc`** at any time to immediately close the filter bar and restore the full directory listing.

### 3.2 Command Palette HUD (`Ctrl+P` or `Ctrl+Shift+P`)
A modal HUD dialog providing keyboard-driven access to all OpusDM commands:
- Search through commands by typing partial names.
- Navigate commands using **Up / Down** arrow keys and press **Enter** to execute.
- Includes quick selection tools (*Invert Selection*, *Select by Pattern*, *Deselect All*), filesystem operations, directory comparison, checksum calculations, and role configuration.
- Press **`Esc`** to dismiss.

### 3.3 Open in Viewer (`F3`)
Select files and folders and press **`F3`** (or right click a row, **Open in Viewer**) to open them
in `opusdm-viewer` (pictures, PDF, Markdown, source texts and videos; a folder brings its files in
as a gallery, see 3.28). Entries inside an archive or on a remote server cannot be opened there: the
Lister says so in its status line. With nothing selected **`F3`** says *nothing selected*. The old
Quick Look preview window (and its `👁` button and **Space** key) is gone; folder sizes are on the
row menu (**Checksums & Dimensioni cartelle**).

**Sidecar (`Shift+F3`)**: opens an `opusdm-viewer` that follows this Lister (palette: **Toggle
Sidecar Viewer**). Every time the selection changes (or the cursor row, when nothing is selected) the
Sidecar shows it: walk the list with the arrows and each picture appears in turn. Several selected
files become a gallery with the thumbnail strip; a folder shows its files. A file the viewer does not
know (an archive, a disk image), or an entry inside an archive or on a server, shows *Nothing to
show*. The Sidecar window keeps its size; the content fits into it. The Lister takes the keyboard back
right after opening it. **`Del`** (trash) or **`Shift+Del`** (permanent) with a Sidecar open acts only on the file the Sidecar shows (after
a confirmation) and moves on to the next one, in the Lister and in the Sidecar; when the Sidecar shows
nothing, **`Del`** deletes the selection as usual. **`Shift+F3`** again, or closing the Lister, closes the Sidecar; closing the
Sidecar window yourself is fine too.

### 3.4 Quake-Style Dropdown Terminal Drawer (`F4` or `` ` ``)
An embedded console drawer located directly at the bottom of the Lister:
- Press **`F4`** or the backtick/tilde key (`` ` `` / `~`) to slide the terminal open or closed.
- Runs commands asynchronously via the user's `$SHELL` without blocking the GTK UI.
- Command history navigation using **Up / Down** arrow keys.
- **Bi-directional Directory Sync**:
  - Typing `cd <dir>` in the terminal drawer updates the terminal and **automatically commands the Lister to navigate to that directory**.
  - Navigating in the Lister automatically updates the terminal's working directory (`$CWD`) and prompt.
- **External Launcher**: Click the "External" button in the drawer header to spawn a full detached terminal emulator (`xterm`) at the current directory.

### 3.5 Virtual Archive Filesystem (`.zip`, `.tar`, `.tgz`, `.7z`, `.rar`, `.iso`, ...)
Browse and extract archives as if they were native folders:
- **Double-click** any supported archive (`.zip`, `.tar`, `.tar.gz`, `.tar.bz2`, `.tar.xz`, `.tar.zst`, `.tar.lz4`, `.7z`, `.rar`, `.iso`, `.cpio`) to step inside it. Archives are read with libarchive, no external `zip`, `tar` or `7z` program is needed.
- Seamlessly navigate subdirectories within the archive.
- Breadcrumb paths are represented as `archive.zip#sub/dir`.
- Press **Parent** (`Backspace`) to navigate up through archive folders and back out to the filesystem.
- **Selective Extraction**: Select files or directories inside an archive and click **Copy** (`c`)—OpusDM extracts them into a staging area and queues a hub transfer directly into the DEST Lister!

### 3.6 Powerful Batch Renamer (`F2` on multi-selection)
Bulk renaming with real-time preview and conflict detection:
- Select multiple files and press **`F2`** (or select "Batch Rename" in the Command Palette).
- **Search & Replace**: Plain text matching or full regular expressions with group capture (`$1`, `$2`).
- **Prefix & Suffix**: Append or prepend text while preserving the file extension.
- **Sequential Numbering**: Automatic zero-padded numbering (e.g., `_001`, `_002`) with configurable start, step, and digit padding.
- **Case Transformations**: Convert to `lowercase`, `UPPERCASE`, `Title Case`, `snake_case`, or `kebab-case`.
- **Live Preview Table**: Side-by-side view of `Original Name ➜ New Name`. Conflicting or duplicate target names are highlighted in bold red with an alert.
- **Atomic Execution**: Renames items on disk and reloads the Lister instantly.

### 3.7 Visual Directory Compare & Sync
Compare two folders and identify divergences:
- Open the Command Palette (`Ctrl+P`) and choose **"Compare / Sync Directories (Visual Diff)..."**.
- Compares the current Lister directory against a target directory.
- Categorizes all items:
  - **Only in A (New)**
  - **Only in B**
  - **Newer in A / Newer in B**
  - **Different Size**
  - **Identical**
- Click **"Select Differences in Lister"** to automatically select all new and modified files in the current view for quick synchronization or copying.

### 3.8 On-The-Fly Checksum Calculator
Generate file hashes on demand:
- Select one or more files and choose **"Calculate Checksums"** in the Command Palette.
- Computes **SHA-256** and **MD5** hashes in streaming background threads.
- Copy individual hashes to the clipboard with one click.

### 3.9 Fast Recursive Folder Sizing (`Space` on Directories)
- Select any directory in the Lister and press **`Space`** (or choose "Calculate Directory Sizes" in the palette).
- Recursively traverses the directory tree in background threads.
- Replaces the directory's size column with the computed total (e.g., `3.4 GB`) and flashes the overall size in the status bar.

### 3.10 Real-Time Auto-Refresh (inotify)
The open directory is watched with Linux `inotify`, so the list follows what happens on disk:
- A download finishing, an editor saving, a `git checkout` or a build writing output all show up
  within a few hundred milliseconds - no manual `Ctrl+R`.
- Bursts are coalesced: a build that writes thousands of files reloads the list once, not once per
  file.
- An active filter survives the refresh, caret position included, so a reload never eats what you
  are typing.
- Virtual archive paths are not watched (there is nothing on disk to watch).
- Turn it off with **"Auto-refresh the list when the directory changes"** under **BEHAVIOUR** in
  Settings.

### 3.10b Status bar format
The line at the top of every Lister is built from the **Status bar format** field under
**BEHAVIOUR** in Settings (`status_format` in `settings.json`). Codes: `%d` `%f` `%b` are the
total directories, files and bytes; `%D` `%F` `%B` the same for the selection; `%s` the number of
selected entries; `%p` the current path; `%%` a percent sign. The default is
`D: [%D/%d]  F: [%F/%f]  B: [%B/%b]`; an empty field means the default.

### 3.10c Lister formats and Show/Hide patterns
Open **Lister Format...** from the command palette (`Ctrl+P`).
- **Columns**: tick the ones to show, move them with **Up** / **Down** (Name can move but not be removed). **Sort by** and **Reverse** choose the order, **Separation** puts directories first, last or mixed with the files.
- **Show only** / **Hide** are pattern lists for *files* (directories are always listed): `*` and `?`, separated by `,` or `;`, and `!pattern` excludes (`*.rs,!test*`). **Hide** wins over **Show**.
- **Free space gauge** adds a used-space bar to the top status bar.
- **Use** applies the format to the current directory until you leave it. **Save (this directory)**, **Save (with subdirectories)** and **Save as default** store it in `~/.config/opusdm/formats.json`; every Lister picks the change up at once. Entering a directory applies its own format, else the nearest parent saved with subdirectories, else the default, else the built-in one. **Remove saved format** deletes this directory's entry, **Reset** refills the dialog with the built-in format.
- **Set Show Pattern...** and **Set Hide Pattern...** (palette) edit just the pattern and save it where the current format came from (a new entry for this directory when nothing was saved). An empty answer clears it.
- Clicking a column header still sorts on the spot, but only **Save** keeps it.

### 3.10d Directory cache, history and Cache List
- Each Lister remembers the directories it read recently (20 by default; **Directory cache size** under **BEHAVIOUR** in Settings, 0 turns it off). Going back to one shows its list at once, and the disk is read again in the background: if something changed the list updates without losing your selection. `Ctrl+R` always reads the disk.
- Next to the path bar, **back** and **forward** buttons and a **history** drop-down list the directories you visited in this Lister (newest first, the current one in bold). `Alt+Left` and `Alt+Right` do the same from the keyboard. Going somewhere new after stepping back drops the entries you stepped back over. The history keeps 50 entries and is not saved between sessions.
- **Cache List...** (command palette) shows the cached directories of every Lister. Double click an entry to raise the Lister that holds it and show the directory there; **Open here** opens the selected directory in the Lister you are in; **Free all caches** empties every Lister's cache (also available on its own as **Free Caches**).

### 3.10e Advanced Select
**Advanced Select...** (command palette) selects or deselects the listed entries by several criteria at once. Every filled-in field must hold; empty fields are ignored.
- **Name**: the same pattern lists as Show / Hide (`*.rs, *.toml`, `!test*` excludes).
- **Size at least / at most**: `512K`, `1M`, `2G`. A size limit never matches a directory.
- **Modified after / before**: `30m`, `12h`, `7d`, `2w` (that long ago) or `YYYY-MM-DD [HH:MM[:SS]]` in local time; a bare date means midnight.
- **Type**: files and directories, files only, or directories only.
- **Select** adds the matching entries to the selection, **Deselect** removes them. Entries hidden by the filter bar or a Show / Hide pattern are not touched. A wrong value is reported next to the field and the requester stays open. `+` and `-` keep working as the quick single-pattern versions.

### 3.10f Viewer and slideshow
`F3` opens the selection in `opusdm-viewer` (3.3). For reading in the Lister's own Viewer, select one or more files and use the command palette (`Ctrl+P`):
- **Read (SmartRead)** picks the mode: pictures by extension, ANSI art for `.ans` / `.diz` / `.asc` files or when the first 4 KiB hold a colour escape sequence, text for readable files, hex for everything else. **Read as Text**, **Read as ANSI** and **Read as Hex** force a mode.
- The Viewer pages through the selected files (directories are skipped; with nothing selected it opens the file under the cursor). Keys: `n` / `p` next / previous file (wrapping), `t` `a` `x` `s` switch to Text / ANSI / Hex / Smart, `Ctrl+F` opens the search bar, `Esc` closes the search bar and then the window.
- **Search**: type to highlight every match (case-insensitive) with a `3/17` counter; `Enter` / `F3` jump to the next match, `Shift+Enter` / `Shift+F3` to the previous, both wrapping around. In hex mode the search runs on the dump text.
- ANSI mode decodes CP437 and understands the colour, bold and cursor-forward sequences; the SAUCE record after a `Ctrl+Z` byte is not shown.
- Text and ANSI show up to the first 16 MiB of a file, hex the first 1 MiB; the header says "showing the first N" when a file is cut.
- **Show (image slideshow)** takes the pictures among the selected files. `Left` / `Right` move, `Delete` (or `m`) marks or unmarks the current picture (`MARKED` and a counter show in the header). Closing the window asks "Delete N marked file(s)?"; nothing is removed unless you answer Delete.

### 3.10g Find Files and Search in Files
**Find Files...** and **Search in Files...** (command palette) open the same **Find** dialog; they only differ in where the cursor starts.
- **Name**: file name patterns, the same as Show / Hide (`*.log, *.rs`, `!test*` excludes). Empty matches every name.
- **Contains**: text to look for inside files. Empty means a search by name only (folders that match the name are listed too); filled, only files whose name matches and whose content holds the text are listed, as `path:LINE  text`, with the number of matches when there are several.
- **Folder** starts as the Lister's folder. Hidden names (starting with `.`) are skipped with everything below them unless **Include hidden** is on, symbolic links are not followed, and binary files (a NUL byte in the first 8 KiB, such as PDF, audio, video or office files) are skipped unless **Include binary files** is on; then they are read and searched as text, which finds markers like `%PDF` but is slower on big trees. Text is searched in the first 16 MiB of each file; a search stops at 5000 results.
- Results appear while the search runs; **Stop** or closing the dialog cancels it. The status line ends with how many entries were scanned and how many could not be read.
- **Show in folder** takes the Lister to the folder that holds the selected result and selects it. **View** opens the file in the Viewer, on the first match of the text. Double click does View for content results and Show in folder for name results.

### 3.10h File Types
On the first start (when `filetypes.json` does not exist) OpusDM creates it with two types, **Audio file** (mp3, flac, ogg, oga, opus, wav, m4a, aac, wma, mka) and **Video file** (mp4, mkv, webm, avi, mov, m4v, mpg, mpeg, wmv, flv, ogv). A double click runs `opusdm-player` on the file and Open With adds the same player in a loop. Four more types, **Image file**, **PDF file**, **Markdown file** and **Source file**, open pictures, PDF documents, Markdown texts and source / plain texts with `opusdm-viewer`. After that the file is yours: nothing is added back, so a type you delete stays deleted (delete `filetypes.json` to get the defaults again).

**Edit File Types...** (command palette) edits the list kept in `~/.config/opusdm/filetypes.json`. The first type (top to bottom) whose rule matches a file wins; use the arrows to reorder.
- **Match**: one or more conditions combined with "all of" or "any of": file name patterns, bytes at an offset (hex, e.g. `89 50 4E 47`), text in the first N bytes, size range (`10K`, `4M`) and modified-time range (`7d`, `2026-01-01`). Content is read from the first 64 KiB of the file.
- **Actions**: what runs on a **double click** (instead of the default application: a saved function, a bash command or a program, see 3.13) and the entries listed in **Open With** in the right-click menu of matching files. The function works on the double clicked or right-clicked file, which becomes the only selected row. Folders and archives keep their usual behaviour; a file with no matching type opens with the default application as before.
- **Drop** is stored in `filetypes.json` but not wired to drag and drop yet.
- **Filetype Creator (from selected file)...** opens the editor with a new type derived from the selected file: `*.ext` for a file with an extension, its first bytes for a binary file without one, the exact name otherwise.
- Changes apply at once to every Lister; Save is disabled while a type has a problem (shown under the form). A nested rule written by hand in the JSON is shown read-only and kept as it is.

**Conflicts inside functions.** When a Copy or Move step finds a name already at the destination, the Lister that started the function shows the usual Overwrite / Skip / Overwrite All / Skip All / Cancel requester and the step goes on with the answer. A function started with no Lister to ask (a script event or a Shutdown hook) skips the existing entry. Delete steps never conflict.

### 3.10i FTP, FTPS and SFTP
Type `sftp://user@host[:port]/path`, `ftp://...` or `ftps://...` in the path bar (or use **FTP / SFTP Address Book...** in the palette) to browse a server like a folder. Backspace, the parent button and double click work as usual.
- **Address book** (`~/.config/opusdm/ftp.json`): name, protocol, host, port, user, start folder, FTP passive mode and, for FTPS, certificate verification. **Connect** opens the site; the box at the top opens any address.
- **Passwords** are asked when needed and kept in memory only. SFTP tries your ssh-agent and `~/.ssh/id_*` keys first. FTP without a user logs in as anonymous.
- **Host keys** (SFTP) are checked against `~/.config/opusdm/known_hosts.json`. A new host shows its SHA-256 fingerprint and asks before connecting; a changed key is refused.
- **Copy**, **Move** and **Delete** work with a remote folder as source, as DEST, or both (two servers). Remote to local downloads, local to remote uploads, remote to remote goes through a scratch folder in the system temp directory (cleaned afterwards; stale ones older than a day are removed). **New Folder** and **New File** work in a remote folder too. A Move deletes its sources only after the copy succeeded.
- A small window shows the file being transferred and has **Cancel** (closing it cancels too). When some targets already exist you are asked to Overwrite, Skip the existing ones or Cancel; folders merge, and with Overwrite nested files are replaced.
- Double click on a remote file downloads it and opens it with the default application.
- Not available on remote folders: Rename, Duplicate, permissions, timestamps, links and Join/Split. **FTP Quit** closes every connection.

### 3.10j Encrypt and Decrypt
**Encrypt...** and **Decrypt...** (command palette) ask for a password and write into the DEST Lister (or this folder when there is no DEST).
- Encrypt writes `name.enc` for every selected file; folders keep their tree. Decrypt turns `name.enc` back into `name` (a file not ending in `.enc` becomes `name.dec`). Existing files are never overwritten.
- Right click on a file also offers **Encrypt...**, and **Decrypt...** on `.enc` files. They apply to the selection when the clicked file is selected, otherwise to that file.
- Format: XChaCha20-Poly1305 in 64 KiB chunks, key from the password with Argon2id and a random salt per file. Tampering, truncation and a wrong password are detected; a failed file leaves nothing behind and the rest still run. **There is no password recovery.**
- The password travels from the Lister to the hub over the local socket, in memory only; it is never written to disk or to logs.

### 3.10k Confirm step
The **Confirm** command asks a yes / no question inside a function; the function stops there unless the user confirms. The question may use the usual codes (`{o}`, `{f}`, ...). A function started with no Lister to ask (script events) stops at a Confirm step.

### 3.10l Busy indicator
While a function started from a Lister (palette, hotkey, user menu, filetype action) is running, a spinner with "Running a function..." (or "Running N functions...") appears next to the message line at the bottom of that Lister. It goes away when the function finishes or fails. Functions started elsewhere (button banks, script events, the Test button of Manage Functions) do not show it.

### 3.10m Command Line
**Command Line...** (command palette) runs one line:
- `!ls -l {f}` runs a shell command in the SOURCE folder.
- An internal command with arguments: `MakeDir backup`, `cd ~/Documents`, `CopyAs new_name=*.bak`, `Copy newer`. Names are not case sensitive and spaces, `_` and `-` are ignored (`make-directory` works); `cd`, `md`, `mkdir` and `mv` are short names. A word without `name=` fills the first parameter not named, a checkbox is turned on by its name (`newer`) or `newer=yes`, and quotes group words. The codes `{f}`, `{o}` and so on work as in functions.
- The name of a saved function runs it.
Errors (unknown command, missing or extra parameter) show in the prompt; the last line is offered again next time.

### 3.10n Change Directory options
The **Change Directory** command has three optional parameters:
- **Open in a NEW Lister** opens a new Lister at the folder instead of moving the SOURCE one.
- **The path may be a file** opens the file's folder and selects the file in the SOURCE Lister.
- **View** (`details` or `icons`) switches the SOURCE Lister's view. These last two do not apply to a NEW Lister.
Later steps of the function run from the folder either way.

### 3.10o Root and Parent variants
Palette (Navigation): **Go to Root**, **Open Parent in NEW Lister** and **Open Root in NEW Lister**. The root is `/` for a local folder, the archive's top for a folder inside an archive, and the server's `/` for a remote folder. The parent button and Backspace now also step out of archive folders properly (inner folder, then the archive's top, then the folder that holds the archive).

### 3.10p Directory sizes: reuse and force
Calculating directory sizes (`Space` on a folder, the context menu, or **Calculate Directory Sizes**) now remembers each result. Asking again shows the remembered sizes at once and only calculates the folders not seen yet; the sizes also stay when the folder is reloaded. **Calculate Directory Sizes (force rescan)** drops the remembered sizes of the folders it works on and measures them again. The memory is cleared after any Copy / Move / Delete job and by **Free Caches**.

### 3.10q Run step
The **Run** command starts an external program from a function. The command line is split like a shell line (quotes group words) and may use the codes `{f}`, `{o}`, ... It runs in the SOURCE folder.
- By default the function does not wait: the step ends as soon as the program started and its output is dropped.
- **Wait for it to finish** makes the step wait; a non-zero exit stops the function. Its output goes to the function log, like an External step.
- **Show its output in a window** opens a text window on the Lister that started the function, filled as the program prints and left open after it ends (with the exit code). It works with or without Wait. A function started by a script event has no Lister, so it gets no window.

### 3.10r Bookmarks
Bookmarks give a name to a folder, like an Amiga assign. **Add Bookmark for This Folder...** (palette, Navigation) names the current folder; **Bookmarks...** lists, adds, edits, deletes and goes to them. Names use letters, digits, `_` and `-` (not `ftp`, `ftps`, `sftp`). In the path bar, `docs:` goes to the bookmark's folder and `docs:sub/dir` to a folder below it (`..` is refused). They live in `~/.config/opusdm/bookmarks.json`.

### 3.10s View Font
**View Font...** (palette, Tools) previews the fonts installed on the system: pick a family from the searchable list, set the size and Bold / Italic, and edit the sample text to try your own. The window is not modal, so it can stay open while you work.

### 3.11 Theme Presets & File Icons
Open **Settings** on the hub toolbar; the **THEME** section at the top drives the whole look.
- **Preset dropdown**: one click fills every colour at once.
  - `Default (light)` - the original white list with a green SOURCE and pink DEST badge.
  - `Amiga Workbench 1.3` - deep blue ground with white and amber text.
  - `Directory Opus 4/5 Classic` - grey panels with navy accents.
  - `Cyberpunk / Tokyo Night` - neon cyan and pink on dark slate.
  - `Monochrome Phosphor (green)` and `(amber)` - vintage CRT terminal looks.
- Editing any colour by hand afterwards is fine; the stored preset then reads `custom`.
- **SELECTION** colours are now configurable too, instead of following the GTK theme.
- **File type icons**: images from the active theme (Breeze Dark is always installed and is the
  default). No Nerd Font is needed.
- **Type indicators**: appends an `ls -F` style character to each name - `/` directory,
  `*` executable, `@` symlink, `=` socket, `|` fifo.
- **Monospace file list**: renders every column in the system monospace font.
- **Apply theme colours to the whole window**: extends the file colours to the toolbar and
  navigation chrome. Leave it off to keep your system GTK theme around the list.

Settings live in `~/.config/opusdm/settings.json` and are pushed to every open Lister the moment
you press Save. A settings file written by an older build still loads: missing keys fall back to
their defaults.

### 3.12 Desktop Configuration
Right-click the desktop and pick **Desktop -> Settings** to open **opus-desktop-config**, a small
standalone window. The background has its own **Desktop Background** tab in Settings:
- **Desktop Background**: a list of backgrounds the desktop shows in turn. **Add file...** adds
  pictures and videos (several at once), **Add color** adds a flat colour, **Add gradient** adds a
  two colour gradient with an angle in degrees, and **Add from theme...** adds one of the
  wallpapers of the active theme. Each row has move up, move down and remove buttons; pictures and
  videos have a fit mode (`Fill`, `Fit`, `Center`, `Tile`; a video only `Fill` and `Fit`). Pictures
  and videos can be mixed freely. **Interval (s)** is how long each entry stays on screen (5 to
  86400, default 300), **Fade (ms)** is the cross-fade between two entries (0 to 10000, default
  1000, never more than half the interval) and **Shuffle** picks a random order instead of the
  list order. A video shorter than the interval plays again and again until the interval ends, a
  longer one is cut; videos are always silent. With one entry nothing rotates. An entry that
  cannot be shown (file removed, video that does not play) is skipped, and with none left the
  desktop shows the default colour. While full screen windows hide every monitor, the video
  pauses and the interval stops counting; both go on when the desktop shows again. An older
  single background becomes a list of one entry.
- **Icon grid**: the icon size and the grid spacing, each with `S` / `M` / `L` preset buttons and a
  free spin box.
- **Desktop folder**: override which directory the desktop shows. Empty means the default
  (`$XDG_DESKTOP_DIR`, then `~/Desktop`). **Reset to default** clears the override.
- **Startup apps**: the programs started with the session. Each row has the command (program and
  arguments, quotes group them, like an `exec:` hotkey), **Browse...** to pick a program, **Wait
  (s)** (0 to 600, default 0) and **Remove**; **Add** appends a row. The wait is counted from the
  start of the hub and the rows are independent, so two apps with a wait of 10 both start after 10
  seconds. Rows with an empty command are dropped on save. The apps start only when the hub
  starts: saving the settings does not launch them again. A command that cannot be started is
  logged and the other apps still start.

The **Windows** tab sets the transparency of the windows, drawn by the compositor (picom, not
Openbox, which has no such setting): **Enable window transparency** is the master switch (off means
every window is opaque, the two values are kept), **Inactive windows** (default 88%) and **Active
window** (default 100%) go from 20% to 100%. The change is live: the hub rewrites
`~/.config/opusdm/picom.conf` from the base config of the install (`$OPUSDM_PICOM_BASE`) and makes
picom reload it. A session started before this feature (picom running on the base config) needs a
new login, or a restart of picom with `--config ~/.config/opusdm/picom.conf`, to follow the tab.

The same tab has **Snap windows dragged to the screen edges** (on by default), which works like the
edge tiling of KDE and applies to every window, not only the OpusDM ones. While you drag a window by
its title bar (or with Alt), moving the pointer within 20 px of a screen edge shows a translucent
preview of where the window will go, and releasing the button puts it there:

- top edge: maximized
- the four corners: a quarter of the screen
- left or right edge: the middle third of the edge is the half screen, the upper third is the half
  width and one third of the height at the top, the lower third the same at the bottom
- bottom edge between the corners: nothing

The preview follows the monitor under the pointer and leaves out the panel and the dock. Dragging a
snapped window away (more than 8 px) gives it back the size it had before the snap, under the
pointer, as KDE does; snapping it again keeps that first size. Limits: the preview needs a
compositor (picom), without one the snap still works but nothing is shown; windows of fixed size,
docks and the desktop are never snapped; on several monitors the panel offset is the one of the
whole work area (`_NET_WORKAREA`), so it is applied to every monitor.

**Apply** sends the change to the running hub, which repaints the desktop immediately; **Save** does
the same and closes. When no hub is running the settings are written to
`~/.config/opusdm/desktop.json` and take effect the next time the hub starts. Icon positions of the
Desktop folder are not saved; only left-out icons (see 3.21) remember where they were dragged.

---

**Desktop icons work like files in a lister.** Right-click a Desktop icon for the menu of a lister file: **Copy / Move (Source -> Dest)**, **Rename...**, **Delete...**, **Change Permissions...**, the **Open With** entries of its file type, **Open with...**, **Compress...**, **Extract archive / here**, **Encrypt... / Decrypt...**, **Open in Viewer** and **Set as Desktop Background**, after the Desktop's own **Open**, **Put Away** (left-out icons), **Cut** and **Copy**. Copy / Move go to the current folder of the DEST lister; with no DEST lister a message says so. Click an icon, then the lister keys work on the Desktop selection: `F2` rename, `F3` viewer, `F5` copy and `F6` move to DEST, `Delete` moves to the trash (after a question), `Shift+Delete` deletes for good, `Ctrl+C` / `Ctrl+X` / `Ctrl+V` clipboard (shared with the listers), `Ctrl+N` new folder, `Ctrl+Shift+N` new file. A program group icon keeps its own menu. Program groups are never part of a key action.

### 3.13 User Hotkeys

Any saved function (see Manage Functions) can be bound to a key. Open the
Command Palette and choose **Edit Hotkeys...** (or the **Hotkeys** entry in the **Advanced** tab of OpusDM Settings, which opens it on the right of the list). Each row has a key (click it,
then press the combination; Escape cancels), what to run (a saved **Function**,
a **Bash** command or an **Exec** program, see below) and a
**Global** check box. Rules:

- A user hotkey wins over a built-in binding; the editor notes when it does.
- Two hotkeys cannot share a key, whatever their Global flag: the row shows an
  error and Save stays disabled.
- While a text field has focus, a user hotkey only fires if it has Ctrl, Alt
  or Super, or is a function key, so a plain letter never steals a character.
- A **Global** hotkey works while any window has focus. It needs at least one
  of Ctrl, Alt or Super. On X11 it uses a key grab; a key another program
  already owns cannot be grabbed and is logged. On Wayland no program may
  grab keys: under the OpusDM native session the hub sends the global
  hotkeys to the compositor (`hotkeys/set` on its private IPC) and the
  compositor reports each press back to the hub, which runs the function. Under
  other Wayland compositors the global hotkeys do not work (the hub logs it).
  `opusdm-hub --run FUNCTION` also works from any script or keybind of your own.
- A global hotkey runs the function on the current SOURCE lister's selection;
  with no lister open the selection is empty.

**What a hotkey can run.** Each row has a kind selector:

- **Function**: a saved function, as before.
- **Bash**: a command line run by `bash -c`, so pipes, `&&` and variables work. Tick **Show output** to see its output in a window. The files selected in the SOURCE lister arrive as the positional parameters, so use `"$@"` (for example `bash:xdg-open "$@"`). The `{f}`-style placeholders of Manage Functions are not substituted inside a bash command: a file name pasted into a script would be run as shell code. Output windows of a global hotkey open on the SOURCE lister.
- **Exec**: a program and its arguments, started directly with no shell (quotes group words, a backslash escapes the next character). **Browse...** picks the program. It is meant for graphical programs, for example a global `Ctrl+Alt+t` that opens a terminal.
- **Internal**: one of OpusDM's internal commands, picked from a drop-down (Copy, Make Directory, Next Desktop, ...). Commands with parameters show an arguments box, written as on the command line: `new_name=*.bak`, or just `backup` for the first parameter. The same kind selector appears in the user menu, script events, button banks and file types.

A Bash or Exec hotkey runs in the SOURCE lister's folder, or in your home folder when no lister is open. A command that cannot run (empty, unbalanced quotes, a program that is not installed) is flagged on its row and Save stays disabled. The same three choices (saved Function, Bash, Exec) are offered wherever a function can be picked: the user menu, script events, button banks and file type actions. A Bash command always receives the SOURCE selection as `"$@"`.

**Find Key...** (Command Palette) asks for a key combination and tells you
what it does: a function, an inline command, a built-in command, or nothing.

Bindings are stored in `~/.config/opusdm/hotkeys.json`.

**Default global hotkeys.** A new installation has these; change or remove them like any other
hotkey.

| Shortcut | Action |
| :--- | :--- |
| **`Alt+1`** / **`Alt+2`** | Previous / next virtual desktop |
| **`Ctrl+\`** | New terminal window (see 3.35) |
| **`Ctrl+1`** | Show or hide the drop-down terminal (see 3.35) |
| **`Ctrl+Shift+Space`** | Run window (see 3.25) |
| **`Ctrl+Print`** | Screenshot (see 3.26) |
| **`Ctrl+Shift+L`** | Lock the screen (see 3.43) |

While `Ctrl+1` is a global hotkey, other programs no longer receive it: for example it no longer
opens the first tab in Chrome or the first editor group in VS Code.

### 3.14 User Menu

The **Menu** drop-down in the lister button row shows your own menu. Choose
**Edit User Menu...** at the bottom of it (or the Command Palette entry of the
same name) to add entries (each runs a saved function, a bash command or a program; see 3.13), submenus and
separators, rename and reorder them. Changes show up in every open lister
without a restart, and an entry whose function was deleted disappears from
the menu (the editor marks it). Stored in `~/.config/opusdm/usermenu.json`.

### 3.15 Script Events

**Edit Script Events...** (Command Palette) runs saved functions on system
events: `Startup`, `Shutdown` (the hub waits up to 10 seconds for these to
finish), `Lister opened`, `Lister closed`, and double clicks on the desktop
background with the primary, middle and right buttons. Functions started by an
event run without a lister asking for them: they use the current SOURCE
lister's selection, or an empty selection in your home directory. Each binding can also run a bash command or a program instead of a saved function (see 3.13); the output window of a "Show output" command opens on the SOURCE lister. A bash or exec `Shutdown` hook is waited for like any other.

To stop a hook that opens a lister from looping, an event is ignored while its
previous run is still going and never fires twice within 2 seconds. Stored in
`~/.config/opusdm/scripts.json`.

### 3.16 Copy and Move Variants, Recursive Filter

Command Palette entries next to Copy and Move:

- **Copy As... / Move As...** send the selection to the DEST lister under new
  names. In the dialog `*` stands for the original name (`*.bak` turns `a.txt`
  into `a.txt.bak`), a pattern without `*` only works for one entry, and a live
  preview shows every result before you confirm.
- **Duplicate Selected Items** copies each entry next to itself as `name.copy`,
  then `name.copy2`, and so on.
- **Copy (newer only)** copies only files that are missing at the destination
  or newer than the destination copy.

In the Function Editor the internal `Copy` and `Move` commands also offer
"only files that already exist at the destination" (UPDATE), "only files
missing or older" (NEWER) and, for `Copy`, "move instead of copy on the same
device"; `Copy As`, `Move As` and `Duplicate` are internal commands too. Every
Copy, Move, Delete, As and Duplicate step takes an optional filter such as
`*.rs;*.toml`.

**Recursive filter** (Theme Config, Behaviour): when on, a Copy, Move or Delete
that involves a directory first asks for a file pattern. Only matching files
are affected, directories are always walked, and a directory with no matching
file is not created at the destination. A filtered Move deletes only the files
it copied. Leave the pattern empty to process everything, Cancel to drop the
job.

### 3.17 Permissions and Timestamps

- **Change Permissions...** shows an rwx grid for owner, group and other with a
  synchronised octal field, starting from the first selected entry's mode.
  "Apply recursively" walks directories; files get the chosen mode and
  directories also get `x` wherever `r` is set, so they stay traversable.
  Symbolic links are skipped. Changing the owner is not supported.
- **Set Timestamp...** sets the access and modification time of the selection
  to a local `YYYY-MM-DD HH:MM:SS` value ("Now" fills in the current time);
  "Apply to contents of directories" recurses. A symbolic link gets the time
  itself, its target is left alone.

With the recursive filter on (see 3.16), a recursive run asks for a pattern
first and then changes only matching files, never directories.

### 3.18 Links, Join and Split

- **Make Link...** creates a symbolic or hard link to every selected entry in
  the DEST lister. The name pattern works like Copy As (`*` = original name).
  An existing target is reported and never overwritten; hard links to
  directories and across devices are refused by the system and reported.
- **Join Files...** concatenates the selection, in the order it is listed,
  into one new file. The name starts as the first part without its `.001`
  suffix. An existing file is never overwritten.
- **Split File...** cuts the selected file into parts of a given size
  (`512K`, `4M`, `1G`, powers of 1024) named `file.001`, `file.002`, ... If the
  parts already exist nothing is written. Join and Split write into the DEST
  lister, or the current directory when there is none.

### 3.19 Check Fit and Reselect

- **Check Fit (Source -> Dest free space)...** sizes the selection (regular
  files, recursively, symbolic links not followed) and compares it with the
  space available to you at the DEST lister's directory. The requester says
  whether everything fits, or what percentage does, with both sizes.
- **Reselect** (`Ctrl+Shift+A`) selects again the entries of the last
  selection that a job (Copy, Move, Delete, ...) or Deselect All / Esc cleared,
  as long as they are still listed. `Ctrl+A` still selects everything.

### 3.20 Change Directory and Set Background (function steps)

Two internal commands of the Function Editor act on the desktop instead of on files:

- **Change Directory** navigates the SOURCE lister to a folder. Its **Directory** field takes an
  absolute path, `~` (your home) or a path relative to the folder the lister is in, and may hold the
  usual placeholders (`{f}`, `{o}`, ...). The folder must exist, otherwise the step fails and the
  function stops. It also moves the working directory of every later step: after
  `Change Directory  ~/Projects`, a `Make Directory` step creates its folder in `~/Projects` and an
  external program with "run in the SOURCE folder" starts there.
- **New Lister** opens a new lister window. The optional **Directory** field takes the same kind of
  path as **Change Directory** (it must be an existing folder, otherwise the step fails); empty
  opens the lister on its default folder. It does not move the working directory of later steps.
  CLI word: `NewLister` (or `new-lister`).
- **Set Background** makes a picture or a video the one desktop background, replacing the whole
  list (the interval, fade and shuffle settings stay). **Image or video file** takes the same
  kind of path (`png`, `jpg`, `jpeg`, `webp`, `bmp`, `gif`, `mp4`, `mkv`, `webm`, `avi`, `mov`,
  `m4v` or `ogv`); the optional **Fit** is `fill`, `fit`,
  `center` or `tile` (case does not matter), and empty keeps the fit already set in Settings. The
  change is applied at once and saved in `settings.json`. A wrong extension, a missing file or an
  unknown fit stops the step and leaves the background as it was.

To run either from the Command Palette, save a function that contains the step, for example
`Set Background` with `{f}` as the image. Right-clicking an image or video file in a lister also offers
**Set as Desktop Background** directly (not for names that contain a `{`).

### 3.21 Leave Out (icons on the desktop)

Any file or folder can sit on the desktop as a permanent icon with a small arrow badge, wherever it really lives:
- Right-click it in a lister and choose **Leave Out on Desktop**. If the clicked entry is part of the selection, the whole selection is left out.
- Or use the **Leave Out** and **Put Away** steps of the Function Editor on the SOURCE selection, so they can be bound to a hotkey.
- **Put Away** is also in the context menu of a left-out icon on the desktop. It only removes the icon; the file is never touched.

Drag a left-out icon to place it: the position is remembered across restarts (icons of the Desktop folder itself are still auto-arranged). A left-out entry whose file disappeared (deleted, or its disk not mounted) shows as a broken icon and stays until you put it away; the desktop only notices a change outside the Desktop folder the next time it reloads (for instance with **Desktop -> Rearrange icons**). The icon menu of a left-out icon offers Open, Put Away, Copy and the lister items that do not change the file (Copy to DEST, Compress, Open in Viewer, ...), but not Cut, Rename, Move or Delete, since those would act on the real file somewhere else: do them from a lister. For the same reason `F2`, `F6`, `Delete`, `Shift+Delete` and `Ctrl+X` skip left-out icons. Double click opens a folder in a new lister and a file with its default application. Left-out icons appear on the primary monitor only. Stored in `~/.config/opusdm/leftout.json`.

### 3.22 Program Groups

A group gathers programs, files or folders under one desktop icon.
- Right-click the desktop and choose **New Group...**, then type a name (names must be unique, upper and lower case do not count). The group appears as a folder icon with a small group badge; drag it wherever you like, the position is remembered.
- Drag files or applications from a lister (or the desktop) onto the group icon to add them. Something already in the group is skipped.
- Double click the icon to open the group window. Double click a member to start it: a folder opens in a lister, a `.desktop` file starts that application, a binary or a `#!` script that is executable runs, anything else opens with its default application (the exec bit alone is not trusted: on vfat or SMB mounts every file has it). A launch that fails shows a message. You can also drop files on the open window, and right-click a member and choose **Remove from Group**.
- The icon menu offers **Open**, **Rename Group...** and **Delete Group...**. Deleting a group never touches the files in it. A member whose file disappeared shows as a broken icon until you remove it.

Each group is stored in `~/.config/opusdm/groups/<name>.json`. Groups appear on the primary monitor only.

### 3.23 Hide and Reveal

**Hide All** in the desktop context menu minimizes every lister and hides the panel, the dock and the group windows, leaving only the desktop; the same menu entry now reads **Reveal** and brings everything back. A lister you had already minimized yourself stays minimized after a reveal. Opening a new lister while hidden (**New Lister**) reveals everything too. After a reveal the lister that was the SOURCE is raised again, so SOURCE and DEST stay as they were. A `Hide` step in a `Startup` script also hides the first lister OpusDM opens.

To do it from the keyboard, make a function with the **Hide**, **Reveal** or **Toggle Hide** step (Manage Functions) and bind it in **Edit Hotkeys...** with **Global** ticked: the hotkey then works from any window and toggles the desktop. Not persisted: OpusDM always starts revealed.

### 3.24 Button Banks

A button bank is a small floating window of buttons. Each button has a label
and/or an icon and up to three actions: one for the left, one for the right
and one for the middle mouse button. Each is a saved Function, a bash command or a program (see 3.13), or nothing. Bank windows do not appear in the window
list or the pager.

- **Manage banks:** "Button Banks..." in the desktop menu or in the Command
  Palette. The manager lists the banks (New, Edit, Delete, Open, Close Bank).
- **Edit a bank:** the preview on the left shows the buttons; click one to
  select it. Add, Insert (before the selection), Delete, Copy, Paste, Up and
  Down work on the selected button. The form sets its label, icon file and the
  three Functions, and the bank's name, orientation (Horizontal fills rows,
  Vertical fills columns), columns and Borderless. Save is disabled while
  something is invalid; the reason is shown under the form.
- **Commands:** the Function steps `Open Bank`, `Close Bank`, `Toggle Bank` and
  `Hide Bank` take a bank name, so a hotkey, a user menu entry or a script event
  can drive a bank. `Hide Bank` hides the window but keeps the bank open.
- **Restore:** a bank that was open when the hub quit opens again at the same
  position at the next start. `Hide All` hides the bank windows too.
- **Files:** one JSON file per bank in `~/.config/opusdm/buttons/`. A file that
  cannot be read is copied to `<name>.json.bak` and left alone.

### 3.25 Run Window (`opusdm-run`)

A small "Run..." window that opens at the top of the screen, right under the
hub bar, to start a program by typing its name.

- **Open it:** bind a hotkey to the program `opusdm-run`. In Edit Hotkeys press
  the key, choose **Exec** and type `opusdm-run`; tick **Global** (with Ctrl,
  Alt or Super) to open it from anywhere. Pressing the key again closes it. In
  an OpusDM session the binaries are on `PATH`; otherwise type the full path.
- **Suggestions:** as you type, a list shows up to eight matches. *Applications*
  are every installed app (the apps of the OpusDM menu first, then the ones
  installed after the menu was made); *Commands* are the programs found on `PATH`
  (a program an app runs shows that app's icon). The best
  match comes first: exact name, name start, start of a word, anywhere in the
  name, then the generic name, keywords and program name.
- **Run:** **Up / Down** move through the list, **Enter** (or a click) runs the
  selected row. With no suggestion, **Enter** runs what you typed as a command
  (`bash`, `kitty --class x`): quotes group words, there is no shell, so use
  `bash -c "a | b"` for pipes. Text after a command name is passed as its
  arguments. A program that cannot start is reported in red under the input.
- **Close:** **Esc**, a click outside the window, or running something.

### 3.26 Screenshot (`opusdm-shot`)

A screenshot tool: it freezes the screen, you drag the area to keep, edit it a
little and save it.

- **Open it:** bind a hotkey to the program `opusdm-shot` (Edit Hotkeys, choose
  **Exec**, tick **Global** to use it from anywhere). Only the primary monitor
  is captured.
- **Select the area:** the screen is frozen and dimmed. Drag a rectangle (the
  size is shown next to it) and release. The rectangle stays: drag any of its
  four sides (or two at once on a corner; the cursor changes over a side) to
  resize it, drag outside it to draw a new one, press **Enter** to keep it. A
  click or a selection under 4 x 4 pixels is ignored; **Esc** quits with no
  screenshot.
- **Edit:** the editor has four tools: **Select** (click an annotation to select
  it, drag to move it, **Delete** removes it), **Line**, **Arrow** (drag; hold
  **Shift** to lock the angle to 15 degrees) and **Text** (click, type, **Enter**
  adds a line, **Esc** or a click elsewhere finishes; click a text again with the
  Text tool to edit it). Colour (6 swatches) and size (S, M, L: stroke 2, 4, 8 px,
  text 16, 24, 40 px) apply to what you draw next and to the selected annotation.
  **Ctrl+Z** undoes, **Ctrl+Shift+Z** (or **Ctrl+Y**) redoes. The defaults are red
  and M.
- **Save:** opens a requester with the **File name** (proposed as
  `YYYYMMDD-HHMMSS`, editable), the **Format** (**PNG** lossless, **JPG** or
  **WebP** with a quality slider 1-100, default 90; WebP also has a
  **Lossless** switch) and the **Size** of the saved image: **Width** and
  **Height** in pixels (default: the image after the crop, up to 400 %).
  Changing one recalculates the other, so the aspect ratio is kept. Its
  **Save** (or Enter in the name) opens the file dialog of the system with the
  name and the format filter filled in; **Cancel** or **Esc** go back to the
  editor. In the file dialog the extension you type decides the format; with no
  or an unknown extension the format of the requester is appended. The format,
  quality and lossless switch are offered again at the next Save of the same
  window. The window closes after a successful save; an error is shown under
  the image and nothing is lost.
- **Delay (s):** in the bottom bar, 0 to 60 seconds to wait before the next
  capture (saved when the window closes).
- **Copy:** puts the image on the clipboard. The window stays open, because
  without a clipboard manager the image would vanish with the process.

### 3.27 Media Player (`opusdm-player`)

Plays one audio or video file in a small window.

- **Open it:** run `opusdm-player <file or URL>` (add `--loop` to start again at
  the end). In a Lister a double click on an audio or video file opens it, and
  **Open With** offers it in a loop: the first time OpusDM starts it creates the
  file types **Audio file** and **Video file** for that (see 3.10h). They are
  ordinary types: edit or delete them in **Edit File Types...**.
- **Video:** the frames fill the window. A double click (or **F**) toggles full
  screen; in full screen the control bar shows again for two seconds when the
  pointer moves, and **Esc** leaves it.
- **Audio only:** the window shows the cover (or an icon), the title, artist and
  album found in the file tags.
- **Control bar:** play / pause, the seek slider with the current and total time,
  a mute button with the volume slider, and a loop button. Dragging the slider
  seeks to the nearest key frame while you drag and exactly where you release.
- **Keys:** **Space** play / pause, **Left** / **Right** go back / forward 5
  seconds, **Up** / **Down** change the volume, **M** mute, **F** full screen, **Q** quit.
- **Errors:** a file that cannot be played (missing codec, damaged file) is
  shown in a requester and the program exits with status 1.
- **Requires** GStreamer: `gstreamer1.0-gtk4` (the video sink),
  `gstreamer1.0-plugins-good`, `gstreamer1.0-plugins-bad` and
  `gstreamer1.0-libav` for the codecs. To build, also `libgstreamer1.0-dev` and
  `libgstreamer-plugins-base1.0-dev`.

### 3.28 Image, PDF, Markdown, Source and Video Viewer (`opusdm-viewer`)

Shows pictures, PDF documents, Markdown texts, source / plain texts and videos: the files and folders named on the command line.

Pictures are decoded by the gdk-pixbuf loaders installed on the system. PNG and JPEG are
built in; **WebP** needs the `webp-pixbuf-loader` package (`sudo apt install webp-pixbuf-loader`),
otherwise a `.webp` file fails with *Couldn't recognize the image file format*. The same loader serves the
Lister preview, the Icon View thumbnails and the background picker.

- **Open it:** run `opusdm-viewer <file or folder>...`. In a Lister a double click on a
  picture or a PDF opens it: the first time OpusDM starts it creates the file types
  **Image file** and **PDF file** for that (see 3.10h; an older `filetypes.json` has no
  **PDF file**, add it with **Edit File Types...**, glob `*.pdf`, double click
  `exec:opusdm-viewer {f}`). **F3** in a Lister opens the selection here (see 3.3).
  The **gallery** is what the command line names, in the order given:
  - a **file** is shown as it is (even with an extension the viewer does not know: one that
    starts with `#!` or holds text is shown as source, anything else is tried as a picture); a single
    file is shown alone, without the thumbnail strip;
  - several files show only those files, not the rest of their folders;
  - a **folder** brings every picture, PDF, Markdown text, source text and video it holds (not hidden files, not sub
    folders), in natural order (`img2` before `img10`).
  Files and folders can be mixed; a file named twice is shown once and the first one opens.
  A name that does not exist stops the viewer with status 1, as does a command line with
  nothing to show.
- **Pictures:** the picture starts fitted to the window (never enlarged). **+** / **-** or the
  mouse wheel zoom (5% to 1600%) around the mouse pointer: the point under it stays in place
  (with the pointer outside the picture, around the middle of the window). Dragging moves a
  zoomed picture, **0** fits the window,
  **1** shows it at 100%, **r** / **R** rotate it right / left (the file is not changed).
  **.** switches between smooth scaling (the default) and sharp pixels, handy when zoomed in
  on pixel art; the info bar says `pixels` while it is on, and the choice stays for the
  next pictures.
- **Markdown texts** (`.md`, `.markdown`): shown rendered in a read-only text view: headings,
  bold, italic, strikethrough, inline code, code blocks, bullet / numbered / task lists, quotes,
  rules, links, **tables** (drawn as a box with the columns aligned as the file says, wide characters counted as two columns, bold header)
  and **pictures** inline (files, relative to the folder of the file, scaled down to 800 pixels;
  a picture on the web or one that cannot be read shows as `[image: alt]`). Raw HTML is not shown.
  **Ctrl+F** opens the search bar like on a PDF: every match is tinted yellow and the current one
  orange, with `3/17` next to the field; **Enter** / **F3** go to the next match, **Shift+Enter** /
  **Shift+F3** to the previous one (wrapping around), **Esc** clears the search. The case is
  ignored; the text of a picture is not searched. The **Dark** switch next to the search field
  makes the document dark or light without changing the window (it starts as the window is, and
  is not remembered). The two zoom buttons before it make the text smaller or bigger, 10% a press
  from 50% to 300%; the size is kept for the other texts of the gallery, shown in the info bar
  when it is not 100%, and not remembered. On a PDF the same buttons zoom the page like **-** /
  **+**. Code blocks with a language (` ```rust `, ` ```py `, ` ```sh `...) are
  syntax coloured like the source texts below. The arrows Up / Down, **Page Up** / **Page Down**, **Home** / **End**
  and the mouse wheel scroll; **Left** / **Right**, **Space**, **n** and **p** move to the other
  files; text can be selected and copied with **Ctrl+C**. A click on a link opens it with the
  desktop (a relative path from the folder of the file; `#anchor` links do nothing). A new
  `filetypes.json` has a **Markdown file** type (`*.md;*.markdown`); an older one needs it added
  with **Edit File Types...**, double click `exec:opusdm-viewer {f}`. Files over 8 MiB are not shown.
- **Source and plain texts** (`.rs`, `.c`, `.py`, `.js`, `.ts`, `.sh`, `.json`, `.toml`, `.yaml`,
  `.html`, `.css`, `.sql`, `.txt`, `.log` and many more, plus `Makefile`, `Dockerfile`,
  `Containerfile`, `justfile`, `PKGBUILD`): shown read-only in a monospace font without wrapping,
  with line numbers on the left (**l** hides / shows them) and syntax colours. The language is
  found from a `#!` first line (`#!/usr/bin/env python3`, `#!/bin/bash`), then from the file name
  and extension, then from the first line (`<?xml`); a text with none is shown plain. The text shows
  at once and is coloured in the background 500 lines at a time, so a big file can be read while the
  rest is coloured; a line over 16 KiB (minified files) stops the colouring there. The info bar
  shows the language and the line count. Search (**Ctrl+F**), the zoom buttons (line numbers follow), the **Dark** switch, scrolling,
  moving to the other files and copying work as for Markdown. A new `filetypes.json` has a
  **Source file** type for these extensions and names; an older one needs it added with
  **Edit File Types...**. Files over 8 MiB are not shown.
- **PDF documents:** one page at a time, shown like a picture (zoom, drag, rotate as above).
  The **mouse wheel** scrolls the page; going on past its bottom shows the next page from
  its top, going on past its top shows the previous page from its bottom, so the pages read
  like one long picture (a page that fits the window turns on every notch). **Ctrl+wheel**
  zooms around the pointer.
  **Right** / **Down** / **Page Down** go to the next page, **Left** / **Up** / **Page Up** to
  the previous one, **Home** / **End** to the first / last one (on a PDF the arrows turn pages:
  **Space**, **n** and **p** move to the other files); zoom and rotation stay when the page changes. The page is drawn at 144 dpi, so
  100% means twice the PDF size and zooming far in gets soft. The thumbnail is the first page.
  A bar over the page holds:
  - **Pages** (or **F9**): opens and closes the page panel on the left, one thumbnail per page
    (made in the background once the panel opens); a click goes to that page.
  - **<** / **>** next to it: previous / next page, shown from its top (greyed on the first /
    last page).
  - The **search field** (**Ctrl+F**): every match in the document is tinted yellow, the
    current one orange, with `3/17` next to the field. **Enter** / **F3** or the down arrow go to
    the next match (turning the page when needed), **Shift+Enter** / **Shift+F3** or the up arrow
    to the previous one; **Esc** clears the search. While the field has the focus the keys go to
    it. The case is ignored. Text drawn as pictures (scanned pages) cannot be found.
  - **Links:** over a link the pointer becomes a hand and a tooltip says where it goes; a click
    goes to the page (links inside the document) or opens the address with the default
    application (web, mail).
  Text cannot be selected, and password protected files are not supported.
- **Moving:** **Right**, **Space** or **n** go to the next file, **Left** or **p** to the
  previous one (on a PDF the arrows turn pages, use **Space**, **n** and **p**); the gallery
  wraps around. Click a thumbnail in the strip to jump to it.
- **Videos:** the video starts playing. **Space** plays / pauses and **Left** / **Right** seek
  5 seconds back / forward; **Up** / **Down** change the volume, **m** mutes, and **n** and **p** still move through the
  gallery. The bar is the one of the player (play, seek slider, time, mute, volume), without Loop.
- **Slideshow:** **s** starts and stops it. Pictures and PDF files (their page on screen) stay
  4 seconds; a video plays to its end first.
- **Full screen:** **f** or a double click. The strip, the info bar and the video bar are
  hidden; **Esc** leaves it. **Esc** or **q** otherwise close the window.
- **Delete:** **Del** asks and moves the file to the trash. When there is no trash for that
  file system a second question offers to delete it permanently.
- **Thumbnail menu:** a right click on a thumbnail of the strip opens a menu for that file, which
  does not have to be the one on screen: **Copy path** (the full path, on the clipboard), **Open
  folder in Lister** (a new Lister on its folder; needs a running hub, otherwise a message says so),
  **Trash** (asks first, as **Del**) and **Delete permanently** (asks first). When the file on screen
  is not the one removed, it stays as it is, with its zoom.
- **Info bar:** file name, position in the gallery (when there is more than one file), page
  (PDF), size and zoom.
- **Errors:** a picture, PDF or video that cannot be loaded shows the reason in the window and the
  keys keep working; a bad command line exits with status 1. GIFs show their first frame.
- **Requires** the GStreamer packages of 3.27 for videos.

### 3.28b The Advanced tab of Settings

The **Advanced** tab of OpusDM Settings has a list on the left and the picked tool on the right:
**Hotkeys**, **File Types**, **Input** and **Network**. Each tool keeps its own **Save** and **Revert**
buttons. When you pick another entry, or close Settings, while the tool on screen has changes that are
not saved, a question asks **Save** (save and apply), **Discard** (put the previous values back) or
**Cancel** (stay). Under the list, **Manage Functions**, **Scripts (JavaScript)**, **Button Banks**,
**Apps**, **Screens** and **Edit Applets** (the Applet Browser, see 3.41) open their own windows. The tools also run on their own as before
(`opusdm-lister --edit-hotkeys`, `--edit-filetypes`, `opusdm-input-config`, `opusdm-network-manager`).

**Default Apps** makes OpusDM Viewer the default application of the files it can show. Each group
(Images, Video, PDF/comics/books, Text and Markdown) opens to one check box per type, with its MIME
type and current application. The group box checks or unchecks all of them. **Set as default**
changes only the checked types; there is no undo. Text and Markdown starts unchecked.

### 3.29 Input Settings (`opusdm-input-config`)

Sets the mouse, the touchpad and the keyboard. Every change takes effect **at once**, while the
window is open, so you can try it.

- **Open it:** the **Input** entry in the **Advanced** tab of OpusDM Settings (Desktop menu > **Desktop** > **Settings**; it opens on the right of the list), the internal
  command **Input Settings** (CLI word `input-settings`, usable in any function or hotkey), or run
  `opusdm-input-config`.
- **Mouse** tab (every mouse): pointer speed (-1 to 1), flat acceleration (no acceleration curve),
  left handed (swap the buttons), natural scrolling.
- **Touchpad** tab (every touchpad): pointer speed, tap to click, natural scrolling, disable while
  typing. With no touchpad the tab says so and is greyed out.
- **Keyboard** tab: up to 4 layouts, each with its variant (the drop-downs have a search field),
  **Add layout** / **Remove**, the key that switches layout (the `grp:` options of XKB), the repeat
  delay (100 to 2000 ms) and the repeat rate (1 to 100 per second). Other XKB options you already
  have (for example `caps:escape`) are kept.
- **Save** keeps the values in `~/.config/opusdm/input.json` and closes the window. Closing it any
  other way (**Cancel**, **Esc**, the window's close button) puts back the values that were active
  when it opened. Nothing is restored if the process is killed.
- **At login** the hub applies `input.json` and applies it again when a mouse, touchpad or
  keyboard is plugged in or removed (it looks every 3 seconds; X resets the keymap when a keyboard
  is plugged in). With no file the system is left alone. A missing `xinput` is logged by the hub.
- **Wayland:** under the OpusDM native session the settings are sent to the compositor, which
  applies them. The hub saves `input.json`, and the compositor applies it again at every start and
  when a pointer device is plugged in. Other Wayland compositors keep their own input settings: the window
  only says so.
- **Limits:** with no display the window only says so. The double
  click time is not an X setting and is not offered. There are no per-device settings: one group
  for all mice and one for all touchpads.
- **Requires** `xinput`, `setxkbmap` and `xset` (packages `xinput`, `x11-xkb-utils`,
  `x11-xserver-utils`). A missing tool greys out its tab and the window names the package.

### 3.30 Apps Editor (`opusdm-apps-editor`)

Edits the application menu of the panel and the `.desktop` entries in it, like the KDE menu editor.

- **Open it:** the **Apps** button of OpusDM Settings (Desktop menu > **Desktop** > **Settings**), or run
  `opusdm-apps-editor`.
- **Tree (left):** the folders and apps of `~/.config/opusdm/menu.json`. **New Submenu...** and
  **New Item** add next to the selection (inside it when it is a folder), **Up** / **Down** move it
  within its folder, **Delete** removes it from the menu, **Remove Missing...** removes (after a
  confirmation) every entry marked "(not installed)" and keeps the submenus, **Reset...** rebuilds the
  menu from the installed apps. Drag a row onto an app to put it before that app, onto a folder to put it inside.
- **Properties (right):** name, comment, command, icon (theme name or image file, **Browse...**),
  work path and **Run in terminal**. A folder only has a name.
- **Where it is written:** changing a system app writes a copy with the same id in
  `~/.local/share/applications/`, which wins over the system file; other keys of the file are
  kept. **New Item** creates `opusdm-<name>.desktop` there. **Delete** of such an entry also removes
  its file on Save. System files are never touched or deleted.
- **Save** writes the files and `menu.json` (a new item needs a command). Closing with unsaved
  changes asks first. The panel menu re-reads `menu.json` every time it opens.

### 3.31 Device notifier (panel)

Like the KDE Device Notifier: removable disks and USB sticks show up in the panel, and a popup
offers to mount a device when it is plugged in.

- **Icon:** a small drive on the right side of the panel, just before the CPU and network monitors
  (primary bar only). It is hidden while no removable device is present.
- **Drop-down (click the icon):** one row per volume with its label, size and mount point.
  **Mount** mounts it; **Open** opens the mount point in a new Lister; **Unmount** unmounts it;
  **Eject** (once per drive) unmounts every volume of the drive, then ejects and powers it off when
  the drive supports it. A spinner replaces the buttons while an operation runs, and a failure
  (for example *Device is busy*) shows as one red line for 5 seconds.
- **Popup:** when a device is plugged in a small window appears in the screen corner next to the
  panel with **Mount**, **Mount and open** and **Ignore**. It closes by itself after 10 seconds,
  and when the device is mounted or unplugged. Devices already present when OpusDM starts, and
  devices that are already mounted, do not pop up.
- **Where it mounts:** through udisks2, so under `/media/<user>/<label>`, with no password and no
  `sudo`. Needs the `udisks2` service.
- **Which devices:** volumes with a filesystem on a removable or USB drive that udisks2 does not
  call a system or hidden device. Root, `/boot`, swap, loop devices and internal disks never show.
  Encrypted (LUKS) volumes are not unlocked.

### 3.32 Audio tray (panel)

Like the KDE Audio Volume applet: volume, mute and default device of the sound output and input.

- **Icon:** a speaker on the right side of the panel, next to the device notifier and before the CPU
  and network monitors (primary bar only). It shows a cross when muted, and one, two or three waves
  as the volume of the default output grows. The tooltip shows the percentage, or *Muted*. It is
  hidden while the sound server is not reachable.
- **Popover (click the icon):** an **Output** and an **Input** section. Each lists its devices (a
  check mark on the default one; click a device to make it the default), with a **Mute** button and a
  volume slider for the default device. A volume raised above 100% by another tool shows its real
  percentage and the slider rests at the top; the panel itself never goes above 100%. A failure
  shows as one red line for 5 seconds.
- **Right click the icon:** switches the sound off for the whole system (mutes the default output;
  the icon shows the cross), and on again with a second right click.
- **Live:** changes made by other tools (a keyboard volume key, `pavucontrol`, plugging in a USB
  headset) show up at once; the slider does not jump while you drag it.
- **Needs:** PulseAudio, or PipeWire with `pipewire-pulse`. If the server is missing the icon stays
  hidden and the panel tries again every 30 seconds.
- **Not included:** volume per application, profiles and ports, mouse wheel and middle click on the icon.
- **Balance:** setting the volume applies one value to every channel, so a left/right balance set
  elsewhere is flattened.

### 3.33 Network tray (panel)

Like the KDE Networks applet: Wi-Fi and Ethernet switches, the list of the Wi-Fi networks in range
and the VPN connections.

- **Icon:** on the right side of the panel, after the audio tray (primary bar only; the device,
  audio and network buttons sit close together). It shows a plug when Ethernet is connected, Wi-Fi
  arcs (one to three, by signal) when connected to a network, and dimmed arcs with a slash when
  nothing is connected. A small lock over the icon means a VPN is up. The tooltip says what is
  connected (and *VPN: name* while a VPN is up). It is hidden while NetworkManager is not reachable.
- **Popover (click the icon):** an **Ethernet** and a **Wi-Fi** switch (a row is hidden when the
  machine has no such device; the Ethernet switch is greyed out without a cable), then the networks
  sorted by signal, the connected one first with a check mark and a lock on protected ones. The
  list is scanned again each time the popover opens.
- **Click a network:** a saved or open network connects at once; the connected one disconnects; a
  new protected network asks for the password in a small window (the eye shows it) and saves the
  connection in NetworkManager. A wrong password removes the new connection again. While it
  connects the popover says *Connecting to ...*; a failure shows as one red line for 5 seconds.
- **Ethernet switch:** *off* disconnects the device and NetworkManager does not reconnect it by
  itself; *on* connects with the best saved connection.
- **VPN:** a row with a switch for each WireGuard and OpenVPN connection (the section is hidden when
  there is none); the connected one has a check mark. An OpenVPN connection set to ask for its
  password at every connect opens the password window first; the password is used for that connect
  only and never saved. A failure shows as a red line.
- **Configure connections...** at the bottom opens **Network Connections** (`opusdm-network-manager`,
  section 3.37).
- **Needs:** NetworkManager on the system bus. Without it the icon stays hidden and the panel tries
  again every 30 seconds.
- **Not included here:** hotspot, WEP and enterprise (802.1X) networks (clicking one shows a
  message). IP settings, hidden networks and new VPNs are set in Network Connections.

### 3.34 Screens (`opusdm-screen`)

Arranges the monitors, like the Display Configuration of KDE Plasma.

- **Open it:** the **Screens** button of OpusDM Settings (Desktop menu > **Desktop** > **Settings**), or run
  `opusdm-screen`. `opusdm-screen --demo` opens it on two made up monitors and never touches the
  real screens (useful to try the window).
- **Canvas:** one rectangle per monitor that is on. Drag one to move it; it snaps to the edges of
  the others (touching or lined up, within 12 pixels of the canvas). Click one to select it. A
  stripe on top marks the primary monitor. Duplicated monitors share one rectangle and one label.
- **Buttons on top:** **Extend** (all monitors on at their preferred resolution, side by side in
  their current order), **Duplicate** (all monitors on at the largest resolution they all have,
  same picture; it says so when they have none in common) and **Only NAME** (that monitor on and
  primary, the others off).
- **Panel (selected monitor):** the monitor list, **Enabled**, **Resolution**, **Refresh rate**
  (*Automatic* lets `xrandr` choose), **Rotation**, **Scale** and **Primary monitor**. The scale is
  the `xrandr --scale` factor: 2.00x draws the desktop twice as large and shrinks it to the screen
  (things look smaller), 0.50x the opposite. A monitor turned on goes to the right of the others.
  At least one monitor must stay on.
- **Apply** sends the whole layout in one `xrandr` call, then asks **Keep these display settings?**
  with a 15 second countdown. **Keep** confirms; **Revert**, the countdown reaching zero or closing
  the window put the previous layout back. Positions are moved so the top left monitor is at 0,0.
- **Remember for these monitors** (on by default): **Keep** also saves the layout in
  `~/.config/opusdm/screens.json`, keyed by the EDID ids of the connected monitors. The same
  monitors on other ports are recognized.
- **Reset** drops the edits; **Detect monitors** reads the monitors again.
- **At login and on hot plug** the hub applies the saved layout for the monitors that are connected
  (it listens to RandR events and waits 0.5 s for them to settle). A set of monitors with no saved
  layout is left alone, a layout already in place is not applied again, and a change you make by
  hand while the monitors stay the same is never undone.
- **Wayland:** under the OpusDM native session the compositor sets the monitors and reapplies the
  saved layout on hot plug; there is no primary monitor, so that option is hidden. Other Wayland
  compositors are not supported: the window says so.
- **Limits:** with no display the window only says so. No gamma,
  night light or per-monitor wallpaper. Duplicate does not scale a picture to fit. Overlapping
  monitors are allowed (that is how Duplicate works) but are not reported.
- **Requires** `xrandr` (package `x11-xserver-utils`).

### 3.35 Terminal (`opusdm-terminal`)

A terminal emulator built on VTE (the same engine as the Lister terminal drawer), with tabs and
split panes in the style of Terminator.

- **Open it:** the default global hotkey **`Ctrl+\`**, the **External** button of the Lister
  terminal drawer (opens in the Lister folder), or run `opusdm-terminal`. Options:
  `-d DIR` (start in DIR), `-e "COMMAND"` (run COMMAND through the shell), `-x PROGRAM ARGS...`
  (run PROGRAM with the remaining arguments). Every launch opens its own window, except
  `--drop-down` (see **Drop-down terminal** below).
- **Split:** **Split Vertically** (`Ctrl+Shift+E`) puts a new terminal beside the current one,
  **Split Horizontally** (`Ctrl+Shift+O`) below it. Splits nest; drag the handle between two panes
  to resize them. The new shell starts in the directory of the pane it was split from. The focused
  pane of a split tab has a blue outline. `Ctrl+Shift+W` (or typing `exit`) closes a pane; its
  neighbour takes the space, and the last pane closes the tab.
- **Tabs:** `Ctrl+Shift+T` opens one, `Ctrl+Page Down` / `Ctrl+Page Up` switch, the tab bar shows
  from the second tab on (tabs can be reordered by dragging). `Ctrl+Shift+I` opens a new window.
- **Focus:** `Alt+Arrows` moves to the pane in that direction, `Ctrl+Shift+N` / `Ctrl+Shift+P` to
  the next / previous one.
- **Drag and drop:** files and folders dropped from a Lister (or from the desktop with
  **Ctrl+drag**, see section 5) are typed at the prompt as shell-quoted paths followed by a space,
  e.g. `'/home/me/my file.txt' `. Nothing is copied or moved.
- **Links:** web addresses (`http`, `https`, `ftp`, `file`, `www.`) and e-mail addresses are
  underlined under the pointer; **Ctrl+click** opens them with the default application. Explicit
  hyperlinks printed by programs (OSC 8) work too. The right-click menu offers **Open Link** and
  **Copy Link**.
- **Export:** **Export Contents...** (`Ctrl+Shift+S` or right-click menu) saves the whole text of
  the pane, scrollback included, to a text file (proposed name `terminal-DATE-TIME.txt` in the
  directory of the shell).
- **Other keys:** `Ctrl+Shift+C` / `Ctrl+Shift+V` copy and paste, `Ctrl+Shift+A` select all,
  `Ctrl++` / `Ctrl+-` / `Ctrl+0` zoom, `Ctrl+Shift+G` reset and clear, `Ctrl+,` Preferences.
- **Preferences** (right-click menu or `Ctrl+,`), four tabs:
  - **General:** font, cursor shape and blinking, bold in bright colours, audible bell and
    **Scrollback lines** (default 2000, **0 = unlimited**).
  - **Theme:** the theme selector and its colours: text, background, cursor, text under the
    cursor, selection, selected text (the last four can be left to the terminal with **Default**)
    and the 16 palette colours (normal row, bright row). Every change is previewed at once.
    **Reset** puts the colours of the selected theme back. **Export as New Theme...** asks a name
    and writes the colours as a user theme (`~/.config/opusdm/terminal-themes/<name>.json`,
    asking before replacing an existing file), then selects it. Pressing **Save** with edited
    colours that were not exported offers **Export...** or **Discard**.
  - **Hotkeys:** one row per action. **Grab...** opens "Press a key combination": press the keys
    and they are written in the field (Escape cancels, so Escape cannot be bound; a letter or digit
    needs Ctrl, Alt or Super, otherwise it would be taken away from the shell). The field can also
    be typed in GTK syntax such as `<Ctrl><Shift>e`; empty disables the hotkey. Saving refuses an
    invalid hotkey and two actions on the same keys.
  - **Agent:** which server the AI agent sidebar starts (see **AI agent** below): **Claude Code**,
    **pi** or **Custom**. **Command** and **Arguments** can be edited only for **Custom**
    (arguments are separated by spaces, quotes are not interpreted); for the other two they show
    what runs, for example `npx -y @agentclientprotocol/claude-agent-acp@latest`.

  The options of **General** and **Theme** are previewed at once on all open terminals of that window's
  process, so a theme or a font can be tried before deciding. **Save** keeps them and writes
  `~/.config/opusdm/terminal.json`; **Cancel** (or closing the window) puts the saved ones back.
- **AI agent:** `Ctrl+Shift+Y` (or **Toggle AI Agent** in the right-click menu; the key can be
  changed under **Hotkeys**) opens a sidebar on the right of the window where you chat with an AI
  coding agent that speaks the Agent Client Protocol (ACP). It is off until you open it: a window
  that never opens the sidebar starts nothing.
  - **Width:** the column has a fixed width (380 px at first) that never changes by itself: not
    when you open and close it, not when the answers get long. Drag its left edge (a thin strip
    that highlights under the pointer) to make it wider or narrower, between 200 and 1200 px; the
    new width (the one you see, so never more than the window shows) is saved in `terminal.json` (`agent.sidebar_width`, the other options are left as they are) and used at the next run. It is
    limited only when the window is too narrow to show it (the terminal keeps at least 200 px,
    and the column never gets narrower than 200 px): the saved width is not changed then, and it
    is back in full when the window is wide enough again. A window cannot be made narrower than
    the column plus a few pixels: narrow the column first.
  - **Server:** chosen in **Preferences > Agent**: **Claude Code** (default) or **pi**, both started
    with `npx`, so they need **Node.js** and a network connection at the first start, or
    **Custom**, any ACP server you give as a command and arguments. A change applies the next
    time the agent is started: after an error or when the server ended, press **Restart** in the
    sidebar to start it again with the new choice. A running session is never restarted by saving
    Preferences.
  - **Model and effort:** under the status line, two dropdowns choose the model and the effort
    (thinking level) of the session. They show only what the server offers through ACP (its
    `configOptions` of category `model` and `thought_level`): a server that offers neither shows
    no dropdown, and one that offers only the model shows only that one (Claude Code drops the
    effort for a model without effort levels, so the effort dropdown may come and go when you
    change the model). The names are the server's own (for example "Default (recommended)",
    "Opus", "High" for Claude Code, "anthropic/Claude Sonnet 4.5" or "Thinking: medium" for pi);
    the tooltip repeats the name with its description. They can be used only while the agent is
    ready and not answering: while the server starts they are hidden, and while an answer runs they
    are disabled. Picking a value asks the server to change it; the dropdown then shows what the
    server answers. When the server refuses, an error row says why and the dropdown goes back to
    the value in use (the session goes on). The last value you picked (once the server shows it in
    use) is saved in `terminal.json` (`agent.model` and `agent.effort`, only these fields are
    written, the width and the other options are left as they are) and applied again at the next
    start or Restart, when the server offers it and the agent is idle; a saved value the server
    does not offer (for example a Claude model after switching to pi) is ignored and the server's
    default stays. A change made by the server itself (for example a `/model` command) is shown
    but not saved. The dropdowns share the row and are cut with `...`, so they never widen the
    column; the list opens at its natural width. This was NOT run with the real servers: it was
    written from the sources of claude-agent-acp 0.113.0 and 0.73.0 and pi-acp 0.0.35 and tested
    only with a mock server that sends their shapes.
  - **It works in your terminal:** the agent uses the terminal of this window that had the focus
    last (else the first one of the current tab). Its commands are typed at your prompt and run
    there, visibly, in your own shell, so `cd`, variables and aliases persist like commands you
    typed yourself. Each one appears in the sidebar as a `$ command` row with its state and exit
    code. The command is drawn in a monospace font (a command of several lines shows its first
    line and `...`). Two small buttons sit at the right of the row: **copy** puts the whole
    command, exactly as the agent sent it, in the clipboard (the button says "copied" for a
    second), and **show** opens a popup with the whole command in a monospace font (it scrolls
    when long; Escape or a click outside closes it). The buttons never widen the column: a long
    command is cut with `...` in the row. A command the terminal refuses (too long, or with a
    control character) gets only an error row, with no buttons; when a command fails, the error
    row shows it in a monospace font.
  - **Commands the agent runs by itself:** real servers (Claude Code and pi through their ACP
    adapters) usually do not ask this terminal to run commands: they run their shell commands in
    their own hidden process and only announce them in the sidebar as ordinary tool rows. The rows
    of those commands get the same monospace font and the same **copy** and **show** buttons as
    soon as the command is known (the first row of Claude Code says only "Terminal", and pi's says
    only "bash", until the real command arrives; the buttons then appear on that same row, once).
    While the server may still be writing the command (pi sends it in the title, piece by piece),
    **copy** stays disabled with the tooltip "The command is still being written"; it works when
    the command is final (the call completed, or the server sent the command as the call's
    input). These commands run in the agent's own process, NOT in your terminal: you do not see
    them typed at your prompt, and your shell's `cd`, variables and aliases are not involved. Only
    an agent that asks this terminal to run a command (the ACP `terminal/create` request) runs it
    in the active shell, as described above. The server's own commands are not checked by this
    terminal, so **copy** is also disabled (tooltip "The command contains control characters and
    cannot be copied") for a command with control characters (an escape sequence, a carriage
    return, a bell and the like; tab and newline are fine), and **show** displays such a command
    with each of those characters replaced by a visible replacement mark. Other tool rows
    (reading, editing, searching) are unchanged. This was NOT run with the real servers: it was
    written from the wire format of claude-agent-acp 0.113.0 and 0.73.0 and pi-acp 0.0.34 (read
    from their installed sources) and tested only with a mock server that sends those shapes.
  - **Claude Code runs its commands in your terminal:** with the Claude Code server the agent
    gets a tool, `run_in_terminal`, served by a small helper (`opusdm-terminal --agent-mcp`) that
    talks to this window over a private socket in `$XDG_RUNTIME_DIR` (removed when the window
    closes). The agent's own `Bash` tool is disabled, so its shell commands are typed at the
    prompt of the target terminal, like the commands of any other agent that uses `terminal/create`,
    with one row (with **copy** and **show**) per command. The permission question shows the
    command (`Run in terminal: <command>`). pi and **Custom** servers are unchanged (no helper, no
    socket). If the tool does not start, the sidebar restarts the session once without it and shows
    an error row; the agent then falls back to its own `Bash` (in its hidden process). A prompt typed
    before that restart is not sent again. Things to know: the permission option **don't ask
    again** makes Claude Code write a project-wide allow rule to `.claude/settings.local.json`,
    and that rule also bypasses your own `Bash(...)` rules; commands are not run in the background;
    and a command that does not end (a server, `tail -f`) keeps the prompt of the pane busy until you
    press **Stop** in the sidebar. This was NOT run with the real Claude Code in a live session: it
    was tested with a mock and the real adapter's MCP startup was only probed.
  - **Permission questions:** the title of a permission question is shown as the server
    sent it (not monospace).
  - **Working directory:** the agent is told to work only in the directory of the active
    shell (the terminal it uses) and to stop and ask you before it reads, writes or runs anything
    outside it (`..`, `~`, `/etc` or any other path outside). With **Claude Code** the rule is
    added to its system prompt (the standard Claude Code prompt is kept); with **pi** and
    **Custom** servers it is sent, as a block marked `[OpusDM rules]`, in front of the first
    message of each session (again after **Restart**). Before a message, a line
    `Active shell directory: <path>` tells the agent where the shell is, on the first message and
    whenever the directory changed since the last one (`unknown` when it cannot be read, or when
    the directory name holds a control character such as a newline). None of this is shown in
    the chat: the chat shows only what you typed. This is an instruction to the model, not an
    enforcement: a model can ignore it, and the permission question stays the real guard. How
    the real Claude Code and pi servers follow it has not been checked yet.
    The agent's own file reads and writes (the ACP file tools) follow the same directory: they
    work only inside the directory of the active shell. The directory they use is updated when
    you send a prompt and when a command of the agent ends, so a `cd` run by the agent is
    followed within the same turn, and a `cd` you type yourself is followed at the next of those
    two moments (not while a turn runs without either). A file outside it is refused, and the
    agent is told the current directory and to ask you before working outside it. So after a
    `cd` into a subdirectory, files of the parent directory are no longer reachable by these
    tools (on purpose). When the directory is not known, or its name holds a control character,
    the last directory is kept (never anything wider). The other side of this: a `cd /` or
    `cd ~` (typed by you, or an agent command you approved) opens these file tools to the whole
    filesystem or the whole home folder with no further question; the permission question for
    that `cd` is the only guard. Shell commands run in your shell, where you see them; the
    permission question for commands stays the real guard. The real Claude Code and pi servers
    were not checked with these ACP file tools: Claude Code may use its own file tools instead,
    and those do not go through this directory check at all.
  - **Answers:** the agent's answers are rendered as Markdown, like in the viewer (headings,
    bold, italic, code with colours, tables, lists, quotes, links), updated while they stream.
    You can select their text with the mouse and copy it with Ctrl+C or the right-click menu. A long code
    line or a wide table scrolls sideways inside its answer instead of widening the sidebar.
    A very long answer (over 256 KiB) is no longer redrawn while it streams: the text shown so
    far stays, and the whole answer appears when it ends.
    Pictures are never loaded: only their description is shown, as `[image: ...]`. HTML tags
    are dropped, never interpreted. A link shows its target when the pointer rests on it, and
    opens on a click only for `http`, `https` and `mailto` (through the default handler of the
    desktop); a `mailto` link that asks to attach a file (`?attach=`) and any other link do
    nothing and are logged. The agent's reasoning, your messages
    and the tool rows stay plain text.
  - **Send / Stop:** one button next to the input. When no answer runs it reads **Send** and does exactly what Enter does (it is active only when the input holds some text); while an answer runs it reads **Stop**.
  - **Stop** (the button while an answer runs) ends the agent's current turn: the sidebar asks the server to cancel (ACP
    `session/cancel`). It does not touch the terminal itself: a command still running gets Ctrl+C
    only if the server then asks to kill it. If it does not, the
    command keeps running in front of you and you can press Ctrl+C yourself.
  - **Permission:** whether you are asked before a command runs or a file is written is decided by
    the server, not by the terminal. When the server asks, the sidebar shows its options (such as
    **Allow** and **Reject**) plus **Allow always for this session** (which answers its later
    questions with "allow" until the agent is restarted) and **Deny** when the server offers no
    refusal. A server set to allow everything, or with its own allow-list (for example the
    permission settings of Claude Code), types its commands with no question: you only see the
    `$ command` row appear. To run with a stricter mode, configure the server itself (for
    **Custom**, through its command and arguments).
  - **Files:** the agent may read and write only inside the directory it was started in (the
    directory of the target terminal at start), and only regular UTF-8 text files of at most
    8 MiB. FIFOs, devices, directories and larger files are refused with an error; a symbolic
    link is followed for reading only when it stays inside that directory, and never written
    through.
  - **Limits:**
    - the shell must be bash, zsh or fish style, with a line editor;
    - the output of full-screen programs (`vim`, `top`, ...) is not captured;
    - a command with control characters (other than tab and newline) or bidirectional override
      characters is refused;
    - the agent waits up to 60 seconds for a free prompt (not busy, nothing typed on the line);
    - a command that continues on a second line (an open quote, a trailing backslash, the `>`
      continuation prompt) is not detected as finished.
  - **Logs:** the terminal writes problems, always, and traces when `OPUSDM_DEBUG=1`, as
    `[opusdm-terminal:PID] ...` lines on its standard error, wherever that goes for the way the
    terminal was started. Errors also appear in the sidebar. A command normally shows up in the
    log only as its length and first 40 characters, and prompts are normally not logged (the
    drop-down terminal started by its hotkey writes to its own file, see below). On a few
    rare error paths (the session already gone when an event or a sidebar action arrives, nobody
    reading the sidebar output) the whole text of that event or action, which can hold a prompt,
    a command or agent text, is written to standard error; with `OPUSDM_DEBUG=1` an event of a
    replaced session is also traced whole.
- **Themes:** separate from the Lister and desktop themes. Built in: OpusDM Dark (default), Tango
  Dark, Tango Light, Solarized Dark, Solarized Light, Dracula, Gruvbox Dark, Nord, One Dark and
  Classic Amiga. Add your own as one JSON file per theme in `~/.config/opusdm/terminal-themes/`
  (the **Themes Folder** button of Preferences opens it in a Lister; outside an OpusDM session,
  where no hub runs, in the system's default folder application); a theme with the name of a built-in one
  replaces it:

  ```json
  {
    "name": "My Theme",
    "foreground": "#d0d0d0",
    "background": "#101010",
    "cursor": "#ffffff",
    "cursor_foreground": "#101010",
    "selection": "#404060",
    "selection_foreground": null,
    "palette": ["#000000", "#cc0000", "#4e9a06", "#c4a000", "#3465a4", "#75507b", "#06989a", "#d3d7cf",
                "#555753", "#ef2929", "#8ae234", "#fce94f", "#729fcf", "#ad7fa8", "#34e2e2", "#eeeeec"]
  }
  ```

  `cursor`, `cursor_foreground`, `selection` and `selection_foreground` are optional; the palette
  needs exactly 16 colours (`#rgb` or `#rrggbb`). A file with an error is skipped (the reason is
  written to the log).

#### Drop-down terminal

One terminal that is always the same and comes down from the top of the screen. Press
**`Ctrl+1`** to show it, press again to hide it. Hiding it stops nothing: the shells and the
programs in them go on, and they are there the next time.

- **What it is:** the terminal described above, with the same tabs, split panes, AI agent sidebar,
  themes, keys and Preferences. It has the full width of the monitor under the pointer and half
  its height, stays clear of a top panel, is not in the task list and slides down and up (with no
  compositor, or with animations off, it appears and disappears at once). Under X11 it comes to
  the virtual desktop you are on. **New Window** (`Ctrl+Shift+I`) opens a normal terminal window,
  which stays when the drop-down hides.
- **Closing:** `exit` in the last shell hides the window, and the next press opens a new shell in
  your home folder. `Alt+F4` only hides it, and the shells go on. Closing a pane or a tab with
  `Ctrl+Shift+W` does not end its shell, nor a program running in it: they go on, out of sight,
  until the drop-down process ends. Use `exit` to end a shell.
- **Focus:** it hides when it loses the focus. Its own dialogs (Preferences, Export,
  confirmations) do not hide it. To keep it open, untick **Hide the drop-down terminal when it
  loses the focus** in **Preferences > General** (ticked by default). Do it in the Preferences of
  the drop-down itself: another terminal is another program, and a change saved there counts for
  the drop-down only from its next start.
- **The hotkey:** it is the function `builtin-drop-down-terminal` ("Drop-down terminal"), changed
  in **Edit Hotkeys...** like any other (see 3.13). To remove it, delete only the hotkey and keep
  the function: if you delete both, both come back at the next hub start (while `Ctrl+1` is
  free). An existing configuration gets the hotkey once, only if `Ctrl+1` is free. From a script:
  `opusdm-terminal --drop-down` (it cannot be combined with `-d`, `-e` or `-x`).
- **Under X11:** holding the hotkey longer than the key repeat delay (about 660 ms by default)
  counts as a second press. `Alt+drag` can move or resize the window; the next show puts it
  back. A switch of virtual desktop hides it; with the focus option off it stays on its desktop,
  and the next press brings it to the current one.
- **In the native session:** it is shown over a fullscreen window while it has the focus; with
  the focus option off, a fullscreen window that you click covers it (press once to hide it, once
  more to show it). While one of its dialogs is open, the other windows cover the drop-down. A
  notification already on screen is covered when it opens. A switch to a virtual desktop with a
  window on it gives the focus to that window, so the drop-down hides (with the focus option off
  it stays open); on an empty desktop it stays open and keeps the keyboard. A click on the panel
  counts as losing the focus. A Wayland compositor without the layer shell shows it as a normal
  window.
- **It stays running:** the first press after login starts it, and it stays in memory. After an
  update of OpusDM it keeps running the old version until your next login, or until you end it
  (for example `pkill -f 'opusdm-terminal --drop-down'`), which ends its shells too and
  closes the windows opened from it with **New Window**, with their shells. A terminal
  that has been open since before the update does not know the focus option: when it saves
  `terminal.json` the option is lost and is on again.
- **Log:** problems of the drop-down started by the hotkey are written to
  `~/.local/state/opusdm/drop-down.log`.

### 3.36 Password dialog for administrator rights (`opusdm-polkit`)

Programs that need administrator rights through polkit (`pkexec`, Synaptic, GParted, disk and
network tools) ask for the password in an OpusDM dialog.

- **Started by:** the hub, once at login. A second copy exits at once, so restarting the hub is safe.
- **The dialog:** what the program wants to do, the user who authenticates (a choice when several
  users are administrators, you first), the prompt PAM asks (usually **Password:**) and a
  **Details** section with the polkit action. **Authenticate** or Enter sends the answer,
  **Cancel** or Escape refuses. A wrong password keeps the dialog open for another try.
- **Where:** centered above every window; on Wayland it holds the keyboard while it is open.
- **Not working?** Another polkit agent may already be registered for the session (for example one
  added to Startup Apps): `opusdm-polkit` then logs "polkitd refused the agent" and exits.

### 3.37 Network Connections (`opusdm-network-manager`)

Lists and edits the NetworkManager connections, like the Connections page of KDE Plasma System
Settings: Wi-Fi, Ethernet, WireGuard and OpenVPN, with their IPv4 and IPv6 settings. VPN files can
be imported.

- **Open it:** **Configure connections...** at the bottom of the network tray, the **Network**
  entry in the **Advanced** tab of OpusDM Settings, or run `opusdm-network-manager`. A second launch
  only raises the open window.
- **List (left):** every connection, grouped as Ethernet, Wi-Fi, VPN and Other, with
  *Connected* / *Connecting...* next to the active ones; the search field filters by name. The
  list follows NetworkManager: changes made elsewhere show up at once.
- **Editor (right):** the name and the tabs **General** (connect automatically, priority, the
  device to use or, for WireGuard, the interface name, and for Wi-Fi and Ethernet a VPN to start
  with the connection), then **Wi-Fi** (network name, mode, hidden network, security: none,
  WPA/WPA2 or WPA3 Personal, password), **Ethernet** (cloned MAC address, MTU), **WireGuard**
  (private key with **Generate** and the public key to copy, listen port, MTU, the peers with
  public key, endpoint `host:port`, allowed IPs, preshared key and keepalive) or **OpenVPN**
  (gateway, authentication: certificates, password, password with certificates or static key,
  the certificate and key files, the user name and password, *Ask for the password at every
  connect*; **Advanced...** has port, TCP, device type, MTU, compression, cipher, HMAC, server name
  check, TLS auth and TLS crypt), and **IPv4** / **IPv6** (method: automatic, manual, link-local,
  shared or disabled; addresses with their prefix, gateway, DNS servers separated by commas, *Use
  only these DNS servers*, and *Never use as the default route*, for a VPN *Use only for
  resources on its network*).
- **Save** is active when something changed and nothing is wrong: a wrong field is outlined in
  red and its tooltip (and the one of Save) says why. **Revert** drops the changes. Choosing
  another connection, adding one or closing the window with unsaved changes asks **Save**,
  **Discard** or **Cancel**. Settings this program does not show are kept as they are.
- **Connect / Disconnect** brings the selected connection up or down (save the changes first). An
  OpenVPN connection that asks for its password asks for it here too.
- **+** asks the kind (Ethernet, Wi-Fi, WireGuard, OpenVPN) and opens a new connection, not saved
  until **Save**. **-** deletes the selected connection after asking, with its saved passwords
  and imported files.
- **Import...** reads a WireGuard `.conf` (wg-quick format: addresses, DNS, keys, port, MTU,
  firewall mark, peers) or an OpenVPN `.ovpn` (remotes, port and protocol, device, certificate and
  key files or inline `<ca>`, `<cert>`, `<key>`, `<tls-auth>`, `<tls-crypt>`, `<secret>` blocks,
  `auth-user-pass`, PKCS#12, cipher, HMAC, compression, server checks, MTU, ping and renegotiation)
  and opens the result as a new connection to check and save. A line above the editor lists what
  was left out (for example `route-nopull`, `PostUp`). Inline blocks become files in
  `~/.local/share/opusdm/vpn/<connection id>/`, readable only by you, written when you save.
- **Passwords and keys** (Wi-Fi password, WireGuard private and preshared keys, OpenVPN password and
  key password) are kept in the `login` keyring, with the same entries `nm-applet` writes, never in
  the NetworkManager files. The panel answers NetworkManager when it needs them; the program does it
  too while it is open, so a connection started from it works without the panel. A VPN key that the
  server refuses is kept: change it in the editor.
- **Other** connections (bridges, loopback, VPN types other than WireGuard and OpenVPN such as
  OpenConnect or PPTP) are listed and can be connected, disconnected or deleted, not edited. Wi-Fi
  with enterprise (802.1X) or WEP security keeps its security settings untouched.
- **Needs:** NetworkManager; for OpenVPN the `network-manager-openvpn` package. WireGuard is built
  into NetworkManager. Changing a connection shared by all users may ask for the administrator
  password.

### 3.38 Notifications (`opusdm-notify` and the panel bell)

Programs that send desktop notifications (browsers and web apps such as WhatsApp Web, mail
clients, `notify-send`) show them as small popups, and the panel keeps a history of them.

- **Started by:** the hub, once at login. A second copy exits at once, so restarting the hub is safe.
  If another notification server already runs (dunst, Plasma), `opusdm-notify` leaves it alone and
  exits.
- **Popups:** stacked from the top right corner of the monitor under the mouse pointer, at most 5
  at once (the others wait their turn). Each shows the picture or the app icon, the app name, the
  time, the title, the text (bold, italic, underline and links kept) and the app's buttons.
  - **Click** runs the app's main action (a browser opens the chat or the page) and closes it.
  - **Right click** or **×** dismisses it.
  - It closes by itself after 6 seconds (3 for low urgency; the app may ask for another time).
    The timer pauses while the mouse is over it. **Critical** ones (red border) stay until closed.
  - An app that updates its notification (a chat with new messages) updates the popup in place.
- **Panel bell** (right end of the panel): a red badge counts the notifications you have not seen
  yet (`9+` above nine). **Click** opens the history, newest first: click an entry to run its
  action; its **×** button removes it and the button below mutes (or unmutes) its app;
  **Clear all** empties the list. Opening the history marks everything as seen. The history keeps the last 100
  notifications for the session (it is not saved to disk). A popup that timed out stays in the
  history; dismissing it removes it.
- **Do not disturb:** the switch at the top of the history, or a **middle click** on the bell. No
  popups (critical ones still show), everything still goes to the history. The bell is struck
  through while it is on. **Muted** apps behave the same way on their own.
- **Settings:** `~/.config/opusdm/notifications.json`. `corner` is `top-right` (default),
  `top-left`, `bottom-right` or `bottom-left`; `timeout_ms` is the popup time (1000 to 60000);
  `dnd` and `mute` (a list of app names) are written by the bell. Restart `opusdm-notify` (or the
  hub) after editing the file by hand.
- **Not working?** `notify-send -A` (buttons) does not work on Ubuntu with any server: its AppArmor
  profile lets `notify-send` call only `Notify`. Browsers are not affected.

### 3.39 JavaScript Scripts

Scripts are JavaScript files in `~/.config/opusdm/scripts` (one `<name>.js` each), run by the hub with the Boa engine. Open the **Scripts** window from the palette (**Scripts (JavaScript)...**) or from the Settings window (Advanced tab).

- **Scripts window**: the list (name and the script's first `//` comment), a filter, and **New...**, **Edit...** (or double click), **Run**, **Rename...**, **Duplicate**, **Delete**, **Show Folder**. The output of a run appears in the Output pane. Scripts changed by hand in the folder show up on their own.
- **Editor**: JavaScript colouring, line numbers, a reference panel (double click inserts the entry). **Ctrl+S** saves, **F5** or **Ctrl+Enter** runs the text as it is in the editor (no need to save) with the Arguments field as `opus.args`. **Tab** / **Shift+Tab** indent, **Enter** keeps the indentation, **Ctrl+/** comments lines. An error is shown in red and its line is marked.
- **Running a script from elsewhere**: the **Run Script** step of the Function Editor (with optional Arguments, `{f}`, `{o}`, ... allowed), the **Script** kind of the Hotkeys, User Menu, Script Events, Button Banks and File Types editors (`script:<name>`), or the Command Line (`Script backup`).

Everything is synchronous: a call returns when the hub is done. Relative paths are relative to the SOURCE folder, `~` is home.

```js
// Copy the selection to ~/backup/<date>, only newer files.
const src = opus.source;
if (!src || src.selected.length === 0) throw new Error("select something first");
const target = opus.path.join(opus.home, "backup", new Date().toISOString().slice(0, 10));
opus.fs.mkdir(target);
opus.command("Copy", { files: src.selected, to: target, newer: true });
opus.log(`copied ${src.selected.length} item(s) to ${target}`);
```

| API | What it does |
|---|---|
| `opus.source`, `opus.dest`, `opus.listers` | The Listers: `path`, `selected`, `selectedNames`, `role`, `go(dir)`, `files(pattern)`, `refresh()` |
| `opus.command(name, params)` | Any internal command (`Copy`, `MoveAs`, `MakeDir`, `ChangeDir`, ...); `files` replaces the selection, `to` the DEST folder. `opus.commands` lists them with their parameters |
| `opus.runFunction(name)`, `opus.runScript(name, args)` | A saved Function, another script |
| `opus.run(cmd, {wait, window})`, `opus.exec(prog, args)`, `opus.shell(script)` | Programs; `exec` / `shell` return `{code, stdout, stderr}` |
| `opus.log(...)`, `console.log(...)`, `opus.confirm(msg)`, `opus.sleep(ms)` | Output, a yes / no question, a pause |
| `opus.alert(msg)` | A modal dialog with one OK button; the script waits until it is closed |
| `opus.notify(title, {body, icon, timeout, urgency})` | A desktop notification (`timeout` in ms, 0 stays; `urgency`: `low`, `normal`, `critical`); returns its id |
| `opus.fs.*`, `opus.path.*` | Files (`read`, `write`, `append`, `list`, `stat`, `exists`, `isDir`, `mkdir`) and path helpers |
| `opus.http.get(url, {headers, timeoutMs})` | An HTTP or HTTPS GET; returns `{status, ok, headers, body}` (synchronous here, a Promise in applets). `timeoutMs` above 120000 (2 minutes) is clamped to it. A failed request throws |
| `opus.newLister`, `setBackground`, `leaveOut`, `hide`, `reveal`, `desktop.next()`, `bank.toggle(name)` | Desktop shortcuts |

The full reference is in the editor's panel and in `docs/superpowers/specs/2026-10-15-javascript-scripting-design.md`.

### 3.40 Clipboard manager (panel)

A clipboard icon in the tray group of the panel (primary bar, next to the device icon) remembers
the texts you copied lately.

- **History:** the last 20 texts copied with Ctrl+C (the system clipboard; the mouse selection is
  not kept), newest first. Copying a text already in the list moves it to the top. Blank texts and
  texts over 64 KB are not remembered. Images and file lists are not kept.
- **Popover:** click the icon. Type in the search box to filter (case insensitive). Click an entry
  to put it back on the clipboard, then paste it with Ctrl+V. Pointing at an entry (or moving the
  keyboard focus onto it) shows its whole text, with line breaks, in the pane under the list (the
  first 4000 characters of a very long text). The `x` button forgets one entry,
  "Clear history" forgets all (the clipboard keeps its content).
- **Passwords:** a copy marked by a password manager (`x-kde-passwordManagerHint`, as KeePassXC and
  Bitwarden do) is never remembered. The history lives in memory only and is empty after a hub
  restart.
- **Wayland:** the panel can only see a copy while OpusDM has the focus there, so the history may miss
  texts copied in other apps. X11 sees every copy.

### 3.41 Applets (`opusdm-applets` and `opusdm-applet-browser`)

Applets are small JavaScript tools that sit on the desktop: a clock, a news feed, anything you write.
They run in their own process, `opusdm-applets`, which the hub starts at login and restarts if it
crashes (a few times, then it stays down and the log says so). A broken or looping applet can stop
the other applets, never the hub, the Listers or the global hotkeys. **X11 only**: on Wayland the
process does not run, and the Applet Browser says "The applets process is not running".

- **Where they live:** one folder per applet, `~/.config/opusdm/applets/<id>/`. The folder name is the
  id. It holds `applet.json` (the manifest), `main.js` (the script) and any file the applet uses
  (images, in `assets/` or wherever it likes). OpusDM never writes into this folder.
- **What OpusDM remembers:** `~/.local/state/opusdm/applets/<id>.json`, with `enabled`, the position
  (`x`, `y`), the size (`width`, `height`) and the `settings` values. A new folder has no state file,
  so the applet is **disabled** until you switch it on in the Applet Browser.
- **Sample applets:** the repository has three in `applets/`: `weather-clock` (an analog clock with the
  weather of a city, from Open-Meteo) and `site-news` (the latest titles of an RSS or Atom feed;
  click a title to open it). Install one by copying its folder:
  `cp -r applets/weather-clock ~/.config/opusdm/applets/`, then enable it in the Applet Browser.
  `site-news` starts with an empty feed URL: set it with the gear (see edit mode).
  The third, `fatto-tasks`, shows the open tasks of a board of a Fatto instance, read only: two
  dropdowns (workspace, board), a Refresh button and the list of the cards that are not in DONE;
  a click on a task opens a detail window (code, title, column, assignees, due date, tags,
  description, checklists, and **Open in Fatto**). Set **Fatto URL** (default
  `https://fatto.os3.services`) and **API key** (`fatto_...`, created in Fatto at `/apikeys`) with
  the gear. The key is saved in clear in `~/.local/state/opusdm/applets/fatto-tasks.json`. It talks
  to the `POST /api/mcp-kanban` endpoint of Fatto, the only route an API key opens.

**The Applet Browser** opens from the **last** entry of the desktop right-click menu, **Edit Applets**,
or from **Settings > Advanced > Edit Applets**. Opening it again raises the window already open. One
row per applet: name, version, description, an **enabled** switch, three icon buttons (hover for the
name) and the applet's last error in red. The buttons are **Reload** (the circular arrow: reads
`main.js` again after you edited it; there is no file watch), **Export** (the arrow into a tray) and
**Delete** (the bin). At the top, the **Edit mode** switch, **Import** and **Refresh** (looks for new
folders).

**Sharing an applet.** **Export** asks where to save and writes `<id>.tar.gz` with the applet folder
only (manifest, scripts, assets): its settings and position stay on your machine. **Import** asks for
a `.tar.gz`, checks it (one applet folder, a valid `applet.json`, the entry script, safe paths, at most
64 MB unpacked), then asks you to confirm and lists the **permissions the archive requests**: Network
access (`net`), Read and write files (`fs`), Run commands (`exec`). An applet can do all of that with
your rights, so import only applets you trust. Nothing is copied before you confirm. The applet is
added **disabled**; switch it on when you want it. Importing an applet with the same folder name asks
first, then replaces it (and reloads it if it was running; its settings and position are kept).
**Delete** asks first, closes the applet if it is running and removes its folder from
`~/.config/opusdm/applets`; this cannot be undone. Its settings and position are kept, so importing
the same applet again finds them.

**Moving and resizing:**

- **Alt + left drag** moves an applet (done by Openbox, as for any window). **Alt + right drag** resizes
  an applet whose manifest says `"resizable": true`. The new place and size are saved.
- **Edit mode** (the switch in the Applet Browser): every applet gets a dashed border and, top right,
  a **drag handle** (drag it to move the applet, no Alt needed) and a **gear** that opens the applet's
  settings window (generated from the manifest; **Apply** saves the values and the running applet
  gets them at once). Outside edit mode the handle and the gear are not drawn and not clickable. Edit
  mode is not saved: after a restart it is off.
- **Closing** an applet window (Alt+F4) **disables** the applet; switch it on again in the browser.

**The manifest, `applet.json`:**

```json
{
    "name": "Weather Clock",
    "version": "1.0",
    "description": "An analog clock with the weather of a city (Open-Meteo).",
    "entry": "main.js",
    "window": { "width": 260, "height": 320, "minWidth": 200, "minHeight": 160, "resizable": false, "transparent": true },
    "settings": [
        { "key": "city", "type": "string", "label": "City", "default": "Rome" },
        { "key": "units", "type": "choice", "label": "Units", "default": "C", "choices": ["C", "F"] }
    ],
    "permissions": ["net"]
}
```

- `name` is required; `version` and `description` are shown in the browser; `entry` is the script,
  `main.js` by default (a relative path inside the folder).
- `window`: `width` and `height` (default 300 x 200), `minWidth` / `minHeight` (default 50, never more
  than the size), `resizable` and `transparent` (default `false`). With `"transparent": true` the window
  paints no background of its own, so what the applet does not draw shows the desktop; this needs a
  compositor (for example picom), without one the window background is black or grey.
- `settings`: one row each in the settings window. `type` is `string`, `number`, `bool` or `choice`
  (with `choices`); `key`, `label` and `default` (the value before the user changes it, of the same
  type) are required.
- `permissions`: `net`, `fs`, `exec`. They are declared only, not enforced (yet).
- A manifest that does not parse, or a script that throws, is shown inside the applet window and in
  the log.

**The `opus` object of an applet.** The script runs once at start; after that it lives through timers,
promises and widget handlers. It is the same Boa engine as the Lister scripts (3.39), with this
surface:

| API | What it does |
|---|---|
| `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval` | Timers, as in a browser |
| `console.log/info/debug/warn/error`, `opus.log(...)` | Lines in the log (`error` also shows in the applet window) |
| `opus.http.get(url, {headers, timeoutMs})` | A **Promise** of `{status, ok, headers, body}`. `http` and `https` only, 15 s default timeout (a `timeoutMs` above 120000, 2 minutes, is clamped to it), at most 8 MB. Rejects on a network error. (In Lister scripts the same call is synchronous.) |
| `opus.http.post(url, {headers, body, timeoutMs})` | Like `get`, sending `body` (a string, sent as is: set `Content-Type` in `headers` yourself). Applets only, not Lister scripts |
| `opus.notify(title, {body, icon, timeout, urgency})` | A desktop notification; a **Promise** of its id |
| `opus.fs.exists(path)`, `opus.fs.readText(path)`, `opus.fs.list(path)` | Read-only files; `list` gives `{name, path, isFile, isDir, size}` sorted by name |
| `opus.applet.id`, `.dir`, `.name`, `.settings` | Who the applet is, its folder, its current settings (frozen) |
| `opus.applet.onSettings(fn)` | `fn(settings)` runs when the user applies new settings (`null` removes it) |
| `opus.applet.open(url)` | Opens an `http`, `https` or `file` URL with the default program |
| `opus.applet.assetPath(rel)`, `opus.applet.readAsset(rel)` | The absolute path or the text of a file in the applet folder |
| `opus.ui.show(tree)`, `opus.ui.update(id, props)`, `opus.ui.redraw(canvasId)` | Show a widget tree, change props of the node `id`, paint a canvas again |
| `opus.ui.openWindow({title, width, height, tree, onClose})` | Opens a secondary window (default 400 x 300, the applet name as title) with its own widget tree and returns `{ id, update(nodeId, props), close() }`. Ids are scoped to the window, so `opus.ui.update` of the main window is not affected. `onClose()` runs when the user closes the window and when `close()` is called, once. At most 8 windows are open at once (a ninth throws), a `canvas` is not supported in them, and `update` of a closed window is ignored with a warning. Disabling or reloading the applet closes them all |

**Widgets.** A tree is plain objects: `{ type, id?, class?, visible?, hexpand?, halign?, ...props }`, functions as handlers.
`hexpand: true` makes the widget take the free horizontal room of its box; `halign` (`"start"`, `"center"`,
`"end"`, `"fill"`) places it in the room it gets. A button at the right end of a row:
`{ type: "button", icon: "view-refresh-symbolic", hexpand: true, halign: "end", ... }`. `class`, `visible`,
`hexpand` and `halign` can also be changed with `opus.ui.update`.

| `type` | Props |
|---|---|
| `box` | `orientation` (`"vertical"`, default, or `"horizontal"`), `spacing`, `padding` (margin around the box, pixels, default 0), `children` |
| `label` | `text` |
| `button` | `label`, or `icon` (a theme icon name such as `view-refresh-symbolic`, not both), `tooltip`, `onClick()`. An update of `label` or `icon` replaces what the button shows |
| `entry` | `text`, `onChange(text)` |
| `switch` | `active`, `onToggle(active)` |
| `list` | `items`: `[{ text, onClick() }]`, a row runs its `onClick` when activated; `scroll` (default `false`): the list sits in a vertical scrolled window that fills the room it gets, so many rows scroll instead of growing the window |
| `dropdown` | `items` (array of strings), `selected` (index into `items`, nothing selected when missing), `onChange(index)` |
| `image` | `path` (from `opus.applet.assetPath`), `width`, `height` |
| `canvas` | `width`, `height`, `draw(ctx)` |

`opus.ui.update(id, { items, selected })` changes a `dropdown`: setting `items` clears the selection unless `selected` is given in the same update, and, as for `entry` and `switch`, an update never calls `onChange`; only the user's choice does.

An `entry`'s `onChange` runs on every change of the text, and may see an intermediate empty string:
GTK replaces a whole text with a delete and then an insert (for example a paste over the selected
text). A text set by `opus.ui.update` does not call `onChange`, nor does a state set on a `switch`.

**Canvas.** `draw(ctx)` gets a Canvas 2D style `ctx` and must draw synchronously (what is drawn after
an `await` is lost). Call `opus.ui.redraw(id)` to paint again, for example from a `setInterval`.
Supported: `save`, `restore`, `translate`, `rotate`, `scale`, `beginPath`, `closePath`, `moveTo`,
`lineTo`, `arc`, `rect`, `fill`, `stroke`, `fillRect`, `strokeRect`, `clearRect`, `fillText`,
`strokeText`, `drawImage(path, x, y, w?, h?)`, `createLinearGradient`, `createRadialGradient` (with
`addColorStop`), and the properties `fillStyle`, `strokeStyle`, `lineWidth`, `lineCap`, `globalAlpha`,
`font`, `textAlign`, `textBaseline`, `width`, `height`. **Not supported:** `measureText`, `lineJoin`,
clipping (`clip`), and anything not in this list.

```js
// A digital clock: one label, updated every second.
const now = () => new Date().toLocaleTimeString();
opus.ui.show({ type: "box", spacing: 4, children: [
    { type: "label", id: "time", text: now() },
    { type: "button", label: "Hello", onClick: () => opus.log("hello from", opus.applet.name) },
] });
setInterval(() => opus.ui.update("time", { text: now() }), 1000);
```

### 3.42 Keyring watch (`opusdm-keyring-watch`)

Programs keep their saved passwords in the desktop keyring (Secret Service, gnome-keyring on a normal
OpusDM install). When the keyring is locked or not running they "forget" their passwords and nothing
says why. `opusdm-keyring-watch` is a small process that the hub starts at login (X11 and Wayland) and
restarts if it crashes. It stays invisible while the keyring is fine. Every 30 seconds (the first check
20 seconds after login) it looks at the keyring behind the `default` alias and, if there is a `login`
keyring that is a different one, at that too. After two bad checks in a row it shows a **tray icon**
(a lock) and one **notification** with the reason in plain words; the icon goes away by itself after
one good check. If the reason changes the notification is shown again.

The tray menu starts with the reason (a disabled line), then:

- **Unlock:** asks the keyring to unlock; the keyring shows its own prompt (only when it is locked).
- **Unlock with password...:** a small OpusDM window: type your login password, it goes to
  the running keyring daemon through its control socket (`$XDG_RUNTIME_DIR/keyring/control`, the way the
  login does it) and nowhere else (never in a file, a log, an argument or the clipboard); no process is
  started to unlock. A wrong password is reported and the window stays open. gnome-keyring only.
  The daemon unlocks the `login` keyring; when the `default` keyring (the one apps use) is another one
  and still locked, it is unlocked too without a prompt (works when it has no password of its own).
  If it stays locked the window says so: make `login` the default keyring (Seahorse) or use Unlock.
- **Test:** writes an item, reads it back, compares and deletes it, and tells the result (only when the
  keyring is locked or fine; it never leaves the item behind).
- **Restart gnome-keyring...:** asks the password, stops other wallets (`ksecretd`, `kwalletd5`,
  `kwalletd6`), restarts the `gnome-keyring-daemon.service` user unit and unlocks again. Programs
  using the keyring lose their open session. gnome-keyring only.
- **Check now:** runs the check at once.

Without a tray, `opusdm-keyring-watch --unlock` opens the password window directly. For the keyring to be
unlocked by the login itself the system needs the PAM module (`libpam-gnome-keyring` on Debian and
Ubuntu) and the login password must be the one of the `login` keyring.

### 3.43 Screen lock (`opusdm-lock`)
The screen locks on **Ctrl+Shift+L**, after 10 minutes without input, before a suspend (lid close
or any suspend) and on `loginctl lock-session`. The lock screen shows the darkened wallpaper, the
time and date, your name and a password field. The password is your login password.

- **Dim:** 30 seconds before the lock (at 9:30 by default) the screen dims; any input undims it
  without a password. Under X11 the dim works only on a laptop backlight; with an external
  monitor only, nothing dims (logged once). In the native session the compositor draws the dim.
- **Monitors off:** after 30 seconds without input on the lock screen the monitors turn off; any
  input turns them on again. On an external monitor under X11 this is DPMS, not the backlight.
- **Busy screens:** a video player or browser playing video, and anything that inhibits the screen
  saver (`org.freedesktop.ScreenSaver` or Wayland idle-inhibit), keeps the screen from dimming or
  locking on idle. The hotkey and the suspend lock still work. The hub serves
  `org.freedesktop.ScreenSaver`: when the hub restarts, the inhibitors that programs held are
  dropped, and the screen can dim and lock on idle again until each program inhibits again (most
  players do it at the next video or when playback resumes).
- **Wrong passwords:** after 3 wrong ones you wait 5 seconds, doubling up to 60 seconds.
- **Change the times:** Settings, Behavior: dim after, lock after (0 = never on idle), lock before
  suspend, monitors off after. Press Save; the hub applies them at once.
- **Change the hotkey:** it is the function `builtin-lock` in the hotkeys settings, like any
  other hotkey. An existing `hotkeys.json` gets Ctrl+Shift+L once at the first start, only when
  the key is free; if you removed or moved the hotkey, it is not added again as long as the
  `builtin-lock` function exists. If you delete both the function and the hotkey, both come back
  at every hub start (while Ctrl+Shift+L is free): to drop the hotkey, delete only the hotkey
  and keep the function.
- **PAM:** the password is checked by the PAM service `opusdm-lock`, the file
  `/etc/pam.d/opusdm-lock` (`@include common-auth` and `common-account`), installed by
  `install.sh` and by the `opusdm` .deb. It is not a conffile: every install or upgrade replaces
  it with the shipped one, so local edits to it are lost. If the file is missing the locker uses the `login`
  service and logs it. If `/etc/nologin` exists, `login` refuses everybody, so every password
  looks wrong: remove the file or install `opusdm-lock`.
- **Not locked, not hidden:** the lock hides the desktop, not what runs. Programs keep running
  (music keeps playing, downloads go on); other VTs and SSH logins are separate sessions; in the
  native session Ctrl+Alt+Fn switches VT while locked. Notifications are held, not shown, and
  are in the history after the unlock. A screen share or a window cast is frozen while locked.
  The lock protects against people at the keyboard, not against programs already running as you.
- **X11 limits:** if the locker crashes the desktop shows for a moment until the hub restarts
  it (the native session stays black). A window that raises itself faster than every 50 ms can
  show above the locker for an instant. The dim needs a laptop backlight; an external
  monitor only turns off (DPMS).

---

## 4. Keyboard Shortcuts Reference

Every binding below works whenever the file list has the focus. While you are typing in the filter
bar, the path bar or the terminal drawer, typing is just text - only `Esc`, `F1`-`F12` and
the `Ctrl` chords stay active.

### Navigation

| Shortcut | Action |
| :--- | :--- |
| **`Enter`** | Enter the directory, step into the archive, or open the file |
| **`Backspace`** | Go to the parent directory |
| **`~`** | Go to user home directory (`$HOME`) |
| **`Ins`** | Toggle the selection of the cursor row, then step down |
| **`Tab`** | Jump to the Lister holding the opposite role (SOURCE <-> DEST) |
| **`Alt+Left`** / **`Alt+Right`** | Back / forward in this Lister's history |
| *type a name* | Type-to-find, see below |

### Type-to-find

Typing a letter, a digit, `.` or `_` over the file list opens a small search: the cursor jumps to
the first entry whose name starts with what you typed (case is ignored), and the status line shows
`Find: car`. Once it is open any printable character is accepted (`my-file`), `Backspace` deletes
one, `Esc` closes it, and it closes by itself after 1.5 s of inactivity. A character that matches
nothing is ignored. `Enter`, the arrows and the function keys close it and then do their usual job.
There are no single-letter commands in OpusDM.

### Everything else

| Shortcut | Action |
| :--- | :--- |
| **`/`** or **`Ctrl+F`** | Open inline Fuzzy File Filter |
| **`Esc`** | Close filter bar, close terminal drawer, or deselect all items |
| **`Ctrl+P`** / **`Ctrl+Shift+P`** | Open Command Palette HUD |
| **`F3`** | Open the selection in `opusdm-viewer` |
| **`F4`** or **`` ` ``** | Toggle Quake-style dropdown terminal drawer |
| **`F5`** | Copy selected items from SOURCE to DEST |
| **`F6`** | Move selected items from SOURCE to DEST |
| **`Del`** | Move selected items to the trash |
| **`Shift+Del`** | Delete selected items permanently |
| **`F2`** | Rename single item / Open Batch Renamer on multiple items |
| **`Ctrl+N`** | Create new directory |
| **`Ctrl+Shift+N`** | Create new blank file |
| **`Ctrl+A`** | Select all items |
| **`Ctrl+Shift+A`** | Reselect the previous selection |
| **`*`** | Invert current selection |
| **`+`** | Select files matching glob pattern (e.g., `*.rs`) |
| **`-`** | Deselect files matching glob pattern |
| **`Ctrl+H`** | Toggle hidden files (dotfiles) |
| **`Ctrl+R`** | Reload current directory |

---

## 5. Drag & Drop Operations

OpusDM supports full Drag & Drop interactions complying with the standard `text/uri-list` specification:
- Drag files between any Lister windows.
- Standard drop executes a **Copy** operation.
- Holding **Shift** while dropping executes a **Move** operation.
- You can also drag files out of or into external applications (text editors, file managers, desktop environments).
- On the desktop a plain drag moves an icon; **Ctrl+drag** carries the files (the icon under the
  pointer plus the selected ones) to another window instead: a Lister, `opusdm-terminal` (the paths
  are typed at the prompt) or an external application.
