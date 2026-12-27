# OpusDM

**The Linux desktop that works like a file manager.**

A native Rust + GTK4 desktop for people who live in their files. Its file windows are modelled on
Directory Opus Magellan II for Amiga, and it comes with its own viewer, terminal, panel, dock and
tools. No Electron.

[Website](https://fsoft72.github.io/opusdm/) · [Install](#install) · [User guide](docs/usage.md) · [Releases](https://github.com/fsoft72/opusdm/releases)

![Two OpusDM file windows side by side, one marked SOURCE and one marked DEST, under the OpusDM panel](site/assets/img/hero.webp)

## SOURCE and DEST

A file manager does not have to be two fixed panes. Open as many windows (**Listers**) as you like:
the focused one is the **SOURCE**, the previous one is the **DEST**.

- `F5` copies, `F6` moves. No drag and drop needed.
- Pin a role to keep it while you work elsewhere.
- Lock several destinations and one copy feeds them all.

## What you get

| Area | Features |
|------|----------|
| Files | Batch rename with live preview, find and search inside files, directory compare, checksums, archives (ZIP, TAR, 7Z, RAR, ISO) open like folders |
| Remote and safety | FTP, FTPS and SFTP typed straight in the path bar, built-in encryption (XChaCha20-Poly1305 with Argon2id) |
| Automation | Functions (ordered steps behind buttons, hotkeys, menus and file types), global hotkeys, button banks, JavaScript scripts |
| Viewer | PDF, pictures, SVG, video, EPUB, CBZ/CBR, Markdown and source code, plus a Sidecar that follows your cursor in the file list |
| Terminal | Tabs, nested splits, drop-down mode, AI agent sidebar |
| Desktop | Panel with system monitor, dock, application menu, system tray, notifications, screen lock, screenshot tool, themes |

## Install

Native packages for Ubuntu, from a signed apt repository (**amd64**):

```bash
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSL https://fsoft72.github.io/opusdm/opusdm.gpg -o /etc/apt/keyrings/opusdm.gpg
echo "deb [signed-by=/etc/apt/keyrings/opusdm.gpg] https://fsoft72.github.io/opusdm stable main" | sudo tee /etc/apt/sources.list.d/opusdm.list
sudo apt update
sudo apt install opusdm
```

Then pick the OpusDM session at login. The native Wayland compositor is in the
`opusdm-compositor` package.

Other distributions have no package yet.

## Project status

OpusDM is young (version 0.x) and moves fast. The author uses it every day as their desktop. It
runs on X11 and on its own Wayland session; some features differ between the two (for example,
applets are X11 only). The [user guide](docs/usage.md) has the details.

## Build from source

You need Rust 1.92 or newer. The build dependencies for Ubuntu 26.04 are listed in
[`.github/workflows/release-deb.yml`](.github/workflows/release-deb.yml).

```bash
git clone https://github.com/fsoft72/opusdm.git
cd opusdm
scripts/build-deb.sh   # packages end up in target/deb/
```

To try it without touching your session, `./run-x11.sh` starts OpusDM in a nested X server
(Xephyr).

## Feedback

Bug reports and ideas are welcome in [Issues](https://github.com/fsoft72/opusdm/issues). Say which
distribution, version and session (X11 or Wayland) you use.

## License

[MIT](LICENSE).

OpusDM is an independent project, inspired by Directory Opus and not affiliated with its makers.
