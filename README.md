# Beacon

A terminal for Windows and Linux, built on
[libghostty](https://github.com/ghostty-org/ghostty) with an interface of
its own drawn on winit and wgpu. It keeps your shells running in sessions,
gives AI agents a workspace of their own, and can be dressed up with
shader effects.

**Website:** <https://ulaas.github.io/beacon/>

![Beacon with the aurora effect](assets/screenshots/aurora.png)

Beacon is developed fully with AI, with a hint of human taste.

Beacon is at version 1.0.18. Windows is where it is used and
tested most. Linux builds and runs, with parts still to come. macOS
builds, but has hardly been tried.

## What it does

- **Terminal.** Tabs and split panes, scrollback search, links opened with
  Ctrl+click, and going from one prompt to the next. Bash, zsh, fish,
  nushell, PowerShell and cmd tell Beacon where they are, so a new pane
  opens in the directory of the one you are in. A vi mode
  (Ctrl+Shift+Space) selects, searches and copies by keys.
- **Sessions.** A small daemon holds your shells when the window closes,
  and the next window brings them back. They run on through an update of
  Beacon, and after a restart of the computer their tabs, splits and
  directories are there again. "Keep shells running" switches it off.
  Sessions are named, listed, switched by key, and can start from a
  layout of tabs.
- **Agents.** Start a coding agent in a git worktree and branch of its
  own, see what each one is doing, read what it has changed, and merge
  its branch or remove it. An MCP server lets agents list sessions and
  open panes.
- **Look.** Eight themes, every colour changeable, translucent windows
  with Mica or acrylic behind them, and thirty built-in shader effects,
  with Ghostty and Shadertoy style GLSL files of your own beside them.
- **Settings.** A settings window that writes a plain TOML file as you
  go and keeps your comments, profiles of whole sets of settings, and
  importing the look and shortcuts of Windows Terminal, Alacritty,
  Ghostty or kitty.

`ROADMAP.md` lists what is done, what is next and what is known not to
work yet.

## Installing

Download the package for your system from the
[latest release](https://github.com/ulaas/beacon/releases/latest):

| System | Package |
|---|---|
| Windows x64 | `beacon-<version>-windows-x64.msi`, an installer for your user alone that needs no administrator rights; or the `.zip`, to run from any folder |
| Linux x86_64 | `beacon_<version>_amd64.deb` or `beacon-<version>-1.x86_64.rpm`; or the `.tar.gz`, to unpack anywhere |
| macOS (Apple silicon) | `beacon-<version>-macos-arm64.dmg`: open it and drag Beacon to Applications |

The macOS app is signed and notarized by Apple, so it opens without a
warning. The Windows packages are not code-signed yet: Windows asks once
before the first start ("More info", then "Run anyway").

Each release lists the SHA-256 of its files in `SHA256SUMS-<system>.txt`.

### Updates

Once a day Beacon asks GitHub whether a newer version is out. That is
one request, and it carries nothing about you. When there is one, a
notice says so. "Update Beacon" in the command palette (Ctrl+Shift+P)
then downloads it, checks it against the release's checksums, puts it
in place and starts it again. Copies installed by a Linux package
manager or built from source are left alone, and Beacon tells you how
to update them. The check can be turned off in Settings › Terminal, or
with `[updates] check = false`.

## Building

You need:

- Rust 1.96 or later
- Zig 0.17, which builds libghostty-vt

The source of libghostty-vt comes with the repository as two archives.
Unpack them once, where they are:

```sh
cd vendor/libghostty-vt
tar -xzf libghostty-vt-1.0.2.tar.gz
tar -xzf libghostty-vt-1.0.2-deps.tar.gz
```

Then, from the top of the repository:

```sh
cargo run --release              # build and start Beacon
cargo xtask install              # or build it and copy it to ~/.local/bin
cargo test --workspace           # the tests
```

The first build runs Zig on libghostty-vt, which takes a minute or two.

## Workspace

Press **F11** to toggle Focus mode. The terminal panes fill the window.
Press F11 again to restore the title bar, tabs, sidebar and status bar.
You can still open Find, Settings and the command palette by keyboard.

A program that says how far it is (most build tools and downloads that show
progress in the taskbar of Windows Terminal do) has that in its tab and in the
status bar. The status bar also says the exit code of a command that failed,
until the next one begins, where the shell tells it (cmd does not).

To start new windows in Focus mode, enable **Settings → Appearance →
Workspace → Launch in Focus mode**, or set `focus-mode = true` under
`[window]`. Change F11 in **Settings → Shortcuts → Focus mode**.

**Move this pane to a window of its own**, in the command palette, takes the
focused pane out of its window and opens one for it alone, in Focus mode, for
a window manager to place. What runs in it runs on. `beacon --pane <id>` does
the same for any pane `beacon ctl list` tells of. To bring the pane back,
choose **Move this tab to a session** in its window, which then closes.

**Sessions of another machine**, in the command palette, asks for a machine
as `ssh` knows it (`me@workshop`, or a name from your SSH config) and opens a
window on the sessions there; `beacon --host workshop` does the same, with
`--session <name>` for one of them. The shells run on that machine and stay
there when the window closes or the connection breaks; the window goes on with
them when the machine answers again. It needs Beacon of the same version on
both, and a login without a password (a key or an agent). Agents and the
review of their changes work on this computer only. `beacon ctl --host
workshop list` scripts the sessions there.

Drag a tab onto another tab to reorder them, and middle-click a tab to
close it. Click the panel icon at the
top left to move tabs into a sidebar. The active tab expands to show its
split panes. Click a pane to focus it, even when another pane is zoomed.
Small windows automatically fall back to a horizontal tab strip.

The status bar shows the focused terminal's size in columns and rows.
Click a reported folder path to copy it, or **Latest** to return from
scrollback. Use **Split Right**, **Split Down** and **Zoom** to arrange
panes. Click the font size between the minus and plus buttons to reset it.

Choose startup defaults in **Settings → Appearance → Workspace**. For one
launch, use `beacon --vertical-tabs` or `beacon --no-status-bar`.

## Commands and tabs

Press **Ctrl+Shift+P** to find a command by name or shortcut. For example,
try `split` or `Ctrl+Shift+T`. Use the arrow keys, Page Up, Page Down or
the mouse wheel to move through results. Enter runs the command. Esc closes
the palette.

Type **@** in the palette to search open tabs by name or number. When the
title bar runs out of room, click the **+N** count to open the same list.
To assign a shortcut, find **Tab list** in Settings under Shortcuts.

## Settings

Press Ctrl+, or click the gear in the title bar to open Settings.
**Simple** covers themes, effects, fonts, the shell, cursor, session
persistence and shortcuts. **Advanced** adds the full set of controls,
including colours, layouts, agents, profiles and imports. Beacon remembers
your mode until you close the terminal window.

Type or press Ctrl+F in either mode to search by name, shortcut or config key
(for example, `window.tab-opacity`). Press Esc to clear the search.
Changes save automatically to the same file in both modes.

The settings file location depends on your system.

| System | File |
|---|---|
| Windows | `%APPDATA%\Beacon\config.toml` |
| Linux | `~/.config/beacon/config.toml` |

`config.example.toml` describes every setting and every shortcut.

Another program can give Beacon its colours, without a change to your
settings: it writes `theme.toml` into the same folder, with what the
settings have under `[theme]` (and a `[palette]` table for the sixteen text
colours). They stand over the theme chosen, and single colours you set
yourself stand over them. Beacon takes them as soon as the file is written,
and its own theme again when the file is gone.

## Releasing

Raise the version in `Cargo.toml`, push, then tag the commit:

```sh
git tag v1.0.2 && git push origin v1.0.2
```

`.github/workflows/release.yml` waits for CI to pass on that commit,
builds the packages on Windows, Linux and macOS, and publishes them as
the release that copies of Beacon update to.

## Security

To report a security problem, see `SECURITY.md`.

## Licence

Beacon is under the MIT licence, in `LICENSE`.
`THIRD-PARTY-NOTICES.md` lists the work of others it contains.
