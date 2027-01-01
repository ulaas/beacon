# Beacon roadmap

Beacon is a terminal built on libghostty, with its own interface drawn on
winit and wgpu. Windows comes first; Linux runs, and macOS follows. It is open
source under the MIT licence; every dependency is permissively licensed and
every theme and shader is written for Beacon.

Version 1.0.1, December 2026.

## Done

### Terminal
- Focus mode fills the window with terminal panes. Toggle it with F11
  or enable it at launch in Appearance settings.
- Horizontal or vertical tabs with drag-and-drop reordering, a searchable
  tab list and direct pane selection from the workspace sidebar.
- A status bar with the current folder, terminal dimensions, split controls,
  font size and a shortcut back to live output.
- libghostty-vt 1.0 for the terminal itself; ConPTY for the shells on
  Windows, a pseudo-terminal from `openpty` on Linux.
- Tabs and split panes, resized by dragging, with inactive panes dimmed.
  A new tab or split opens in the directory of the focused pane.
- A menu on a right click of a tab: a name for it in place of the
  automatic one, a colour for its dot, from a few strong ones or from
  a band of every hue, and closing it. A middle click closes a tab too.
- On Windows a new shell starts with the environment variables as they
  are set now, not as they were when Beacon started.
- A vi mode (Ctrl+Shift+Space): a cursor moved by keys through the screen
  and its history, to select, search and copy. Output that comes meanwhile
  does not move the text in view.
- Scrollback search with a find bar that stays open, with its matches,
  while you type in the shell; and links opened with Ctrl+click (OSC 8
  links and plain web and mail addresses).
- Bash, zsh, fish, nushell, PowerShell and cmd report their directory,
  so Beacon knows where a pane is. Bash does on Windows too, as Git and
  MSYS2 bring it, and when it is asked to be a login shell (`bash -l`).
  Nushell's has not been run: it was written from its documentation.
- Bash, zsh, fish, PowerShell and cmd mark their prompts, and the view
  goes from one prompt to the next (Ctrl+Shift+PageUp and PageDown).
- Bell as a flash or a sound, cursor blink, padding.

### Sessions
- A daemon keeps shells alive when a window closes (protocol version 11).
- Each window is on a session of its own; sessions are listed, switched,
  renamed and ended from the title bar or the palette, with a question
  before one is ended. The list says of each what its shells run and
  where, and when it was left; any of them is renamed (F2) or ended
  (Delete) from its own row.
- `beacon --session <name>`, and `beacon ctl` to list, spawn, rename and
  end, with a question before a session is ended (`--yes` answers it).
- The list shows more of the session marked: each of its shells and the
  last lines of a screen.
- A session is shown by one window; asking for one on show brings its
  window forward.
- Next, previous and last session by key (Ctrl+Shift+], [ and L); detach
  as a command; a tab moved, with its shells, to another session.
- A shell that starts waiting in a session no window shows is announced
  in the windows that are open, with a mark on the session button.
- Layouts in the config file (`[[layout]]`): a session that starts with
  tabs of its own, each in its directory with its command. Settings has
  a Sessions page where they are made and changed.
- Each shell the daemon starts finds its pane in `BEACON_PANE` and its
  session in `BEACON_SESSION`, and `beacon ctl` in it talks to that daemon.
- A pane tells beside its status how far its program is (OSC 9;4), what
  it asked for attention with, and the exit code of its last command.
  A tab shows how far its work is; the status bar that of the focused
  pane, and the code of a command that failed until the next begins.
- A window that opens on a session knows at once what its panes do.
- `beacon ctl watch` tells how the sessions and panes are, a line of JSON
  each time that changes, with the processes of the windows that show
  each session; `beacon ctl focus` has the window that shows a pane go to
  it. Neither keeps the daemon running.
- PowerShell and cmd count as busy from the line entered at a prompt to
  the next prompt; they were taken for idle however long a command ran.
- After an upgrade, a window says when an earlier version's daemon still
  holds shells, and the palette or `beacon --end-sessions` ends them.

### Look
- Window opacity and Windows backdrops (Mica, Acrylic, Tabbed), changed
  while the window is open.
- Themes, with every window colour and the sixteen text colours editable.
- Colours given by another program in `theme.toml`, beside the settings.
- Custom shaders in Shadertoy-style GLSL, and thirty effects that come
  with Beacon (`shader-file = "builtin:<name>"`). Up to three at once,
  each applied to what the one before it draws.
- Interface text drawn with DirectWrite, with fallback fonts by language.
- Windows a window manager can tell apart: on Windows the terminal
  window has the class `BeaconTerminal` and the settings window
  `BeaconSettings`; on X11 the instance names are `beacon` and
  `beacon-settings`.
- Resizing a window no longer blinks: its surface is kept as large as the
  screen and is not remade.

### Settings
- Simple and Advanced views share one configuration. Search covers both
  views and accepts shortcuts and TOML keys.
- Settings in a window of its own, which keeps its size whatever the
  terminal window's, and writes the config file as you go: Appearance,
  Colours, Text, Terminal, Sessions, Agents, Profiles, Shortcuts, with
  search.
  `beacon --settings <page>` opens it with the window.
- The config file is reloaded when it changes.
- Profiles: whole sets of settings saved under a name, loaded, saved over
  and deleted; `beacon --profile <name>`; "Load profile" in the palette.
- Options set by a command-line flag are marked as such.
- The look of another terminal brought over from its settings file, on
  the Profiles page: colours, font and size, opacity, padding and the
  shortcuts set there for things Beacon does too, from
  Windows Terminal, Alacritty, Ghostty and kitty. What the settings
  were is kept as "Last settings". The colour schemes Windows Terminal
  comes with are known; a Ghostty theme kept in a file of its own is
  not read. The palette offers it too ("Import the look of ...").
- Minimum contrast (`[theme] minimum-contrast`, and Settings, Colours):
  text too close in colour to its background is made darker or lighter
  until it reads, whatever colours a program picked.
- The effects suit light themes: one drawn behind the text stains a
  light background with its colour where it lights a dark one.
- Shortcuts recorded in the dialog; a command palette.
- Ctrl+C copies what is selected and interrupts otherwise; Ctrl+V pastes.

### Finding faults
- A window that stops answering for five seconds writes a note of what
  it was doing, and on Windows a dump of its threads' stacks, to
  `%LOCALAPPDATA%\Beacon\hangs`. Nothing is sent anywhere.

### Agents
- Coding agents started in git worktrees of their own, in the directory
  of the focused pane, with their status in the tab and a notice when one
  ends.
- An MCP server over the daemon: list sessions and panes, spawn panes.
- A view of what each agent has changed since its branch began: files,
  lines added and removed, commits, and the difference itself to read
  (Ctrl+Shift+R).
- From that view, merging an agent's branch into the branch the main
  checkout is on (M), and removing an agent with its pane, worktree and
  branch (Delete). Each asks first and says what would be lost. A merge
  is refused while the main checkout has uncommitted changes, and one
  with conflicts is undone, leaving the main checkout as it was.
- A merge with conflicts then offers two ways on: the agent is asked, in
  its own pane, to merge the main branch into its own and settle them
  there; or the merge is started and left under way, with a tab on the
  main checkout to settle it in, after which Merge finishes or undoes it.
- That view reads again by itself when an agent stops working, and when
  agents come and go.

### Releases and updates
- A version tag builds and publishes a GitHub Release: an MSI installer
  for the current user and a zip for Windows, a tarball, .deb and .rpm
  for Linux, a disk image for macOS, each with its SHA-256 listed.
- Beacon looks for a newer release once a day (`[updates] check`), and
  "Update Beacon" in the palette downloads it, checks its SHA-256 and
  puts it in place: by swapping the program in a folder of the user's
  own, or by running the next installer. Copies a package manager owns
  are left to it.
- A website in `docs/`, published to GitHub Pages.

## Next

- Make a release and update to the next one on each system: the
  installers and the update in place have only run in CI and in tests.
- Try by hand what has only been tested by code and still pictures:
  session switching, the find bar, the vi mode, links, shader animation, loading a
  profile in a live window, shell integration with a real PowerShell
  profile, and with zsh and fish inside Beacon; going between prompts,
  and resizing a window whose shell marks them; the settings window,
  above all on Windows, where it has not been run at all.

### With gevrek

Decided on 2027-01-01. Beacon owns the shells, their sessions and what is
in them; gevrek, the window manager, owns the windows and shows what wants
the user. What gevrek needs it takes from `beacon ctl` and its JSON, which
serve any other program as well. The numbers are those of section 2f of
gevrek's roadmap.

- 1.1 to 1.3 (panes that know themselves, a richer status, `beacon ctl
  watch` and `focus`) are done: see Sessions, above.
- 4.1 (sessions brought back after a restart of the computer) is done: the
  daemon writes down the names, tabs, splits and directories of its
  sessions, and the next window on one starts new shells in them. Not yet
  seen over a real restart, only with the daemon ended at once.
- 4.2 (running shells kept through an update) is done: the daemon gives
  them to the one of the new version, with their screens, as they run
  (`beacon --take-over`, and by itself when a window of a new version
  finds an earlier daemon that no window is on). The daemons of 1.0.12
  and before cannot do it. Not yet seen in a real update.
- 4.3 (the session daemon on by default) is done. A window closed with
  nothing typed in it leaves no session behind.
- 5.3 (sessions of another machine, over SSH) is done: `beacon --host
  <machine>`, "Sessions of another machine" in the command palette, and
  `beacon ctl --host`. Tried with a script in the place of `ssh`; not yet
  over a network, nor with Windows on the far side, where its SSH server
  may end the daemon with the connection.
- 5.4 (a single pane in a window of its own, for a window manager to
  tile) is done: `beacon --pane <id>`, and "Move this pane to a window of
  its own" in the command palette.

## Later

- Code signing on Windows, so it does not ask before the first start
  (macOS releases are already notarized).
- macOS: it builds and is packaged, but has hardly been run. Native
  text (Core Text), translucency and blur still to come.
- Linux, which runs with the session daemon on a Unix socket and icons
  from a font built in: native text (FreeType with HarfBuzz) and
  sub-pixel text, blur behind a translucent window, and the
  attention sound.
- Find options (match case, whole words), once libghostty's search
  offers them: it matches letters in either case and has no other way.
- Images in the terminal (Kitty graphics), once libghostty offers them to
  embedders.
- More of the agent workspace: a view of a merge's conflicts in Beacon,
  with both sides of each to choose between.
- Importing more from other terminals: the themes Ghostty keeps outside
  its settings file.
- Packaged releases, with the licence texts of everything linked in.

## Known limits

- cmd does not tell the exit codes of its commands: its prompt has no
  way to say them.
- A line PowerShell or cmd asks more of (an unfinished block) counts as a
  running command until the next prompt.
- Links need Ctrl+Shift in programs that track the mouse.
- cmd's own `PROMPT` is replaced while "Follow the shell's directory" is on.
- A bash asked to be a login shell is started as one that is not, from
  a file that reads what a login shell reads: `shopt login_shell` says
  no there, and `logout` does not end it (`exit` does).
- Bash writes the terminal's size back as it gets a prompt ready, so a
  resize in that instant is lost on it until the next one.
- Shells held by an earlier version's daemon cannot be carried over to a
  new version: they can only be ended.
