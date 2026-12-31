# Pandora Launcher (PandoraFork)

A fast, native Minecraft launcher built with **Rust** and **GPUI** — no Electron or Tauri.

This repository (`PandoraFork`) is an actively maintained fork of [Moulberry/PandoraLauncher](https://github.com/Moulberry/PandoraLauncher) with expanded UI, customization, and quality-of-life features.

![Instance Page](screenshots/instance.png)

## Features

- **Instances & Sidebar**
  - Create, search, group, and import instances from other launchers.
  - Mark instances as favorites from the instance menu.
  - Configurable sidebar with toggleable **Recent Instances** and optional **Instances List** (**All** or **Favorites only**).
- **Mods & Content Browser**
  - Browse and install content directly from **Modrinth** and **CurseForge** with environment filters.
  - Lookup mod sources and manage multiple mod profiles per instance.
  - Mod deduplication via reflinks or hard links to save disk space.
- **Quickplay (Worlds & Servers)**
  - Manage singleplayer worlds (import, rename, delete, open folder, quick launch).
  - Manage multiplayer servers (add, edit, reorder, delete, ping, quick launch).
- **Skins & Capes**
  - Two-column layout with an interactive 3D preview (drag to rotate, scroll to zoom, yaw/pitch/animation sliders).
  - Full-body 3D skin thumbnails and 2D texture view toggle, plus Classic/Slim model switching.
  - Manage capes (including unequipping) and add skins from file, URL, or another player's username.
- **Screenshots & Live Logs**
  - In-launcher screenshot browser with cached thumbnails and safe deletion.
  - Uncapped live game output with automatic redaction of sensitive tokens.
- **Cross-Instance Syncing**
  - Sync options, saves, and other files across instances with sync reporting.
- **Customization**
  - Custom themes, fonts, and font sizes.
  - Static, GIF, and video backgrounds with fit mode, opacity, blur, and dim controls.
  - Per-surface styling for cards, sidebar, top bar, modals, dropdowns, and inputs.
- **Security & Architecture**
  - Optional sandboxing to restrict what mods can access.
  - Platform keyring credential storage.
  - Connects directly to official APIs — no third-party metadata servers.

## Downloads

Automated builds are published via GitHub Actions for:

- **Linux (`x86_64`)** — Portable binary & `.deb`
- **Windows (`x86_64`)** — Portable `.exe` & installer (`Setup.exe`)
- **macOS (`arm64`)** — Portable binary & `.dmg`

Check the [Releases](https://github.com/Eliasilyz/PandoraFork/releases) page for tagged releases and the rolling `canary` prerelease built from `master`.

## Building from Source

### Requirements

- [Rust](https://rustup.rs/) (stable, edition 2024)
- **Linux** system packages (Debian/Ubuntu):

```bash
sudo apt-get update && sudo apt-get install -y \
  libssl-dev libdbus-1-dev libx11-xcb1 libxkbcommon-x11-dev \
  pkg-config libseccomp-dev libfontconfig-dev libudev-dev
```

### Build

```bash
cargo build --release --locked
```

The compiled binary will be at `target/release/pandora_launcher` (`.exe` on Windows).

### Package (optional)

```bash
cargo install cargo-packager --locked
bash scripts/package.sh <os_name> <target>
# Example:
bash scripts/package.sh Windows-x86_64 x86_64-pc-windows-msvc
```

## Screenshots

| Modrinth Browser | File Syncing | Game Output |
| --- | --- | --- |
| ![Modrinth](screenshots/modrinth.png) | ![Syncing](screenshots/syncing.png) | ![Game Output](screenshots/gameoutput.png) |

## Community & Support

- **Bugs & feature requests**: Open an issue on [GitHub Issues](https://github.com/Eliasilyz/PandoraFork/issues).
- **Upstream project**: [Moulberry/PandoraLauncher](https://github.com/Moulberry/PandoraLauncher)
- **Discord (upstream)**: https://pandora.moulberry.com/discord

## Videos

- [Cross-instance file syncing](https://youtu.be/wb5EY2VsMKg)
- [Modpack management](https://youtu.be/cdRVqd7b2BQ)
