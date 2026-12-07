# bateri

A GPU-rendered terminal for macOS. bateri is written in Rust and draws every
frame on the GPU through wgpu (Metal on macOS), talking to AppKit directly —
there is no Swift or web layer in between. It aims to feel calm: commands are grouped into blocks,
the line you type lives in a dock at the bottom of the window, the cursor
glides instead of jumping, and an idle window draws nothing at all.

**[Download for macOS →](https://github.com/bateri/bateri/releases/latest/download/bateri.dmg)**
· macOS 14 or later · Apple silicon · [bateri.dev](https://bateri.dev) ·
[Changelog](CHANGELOG.md) · Free software (GPL-3.0)

## Install

Download [`bateri.dmg`](https://github.com/bateri/bateri/releases/latest/download/bateri.dmg)
from the [latest release](https://github.com/bateri/bateri/releases/latest),
open it and drag **bateri** into **Applications**. The app is signed with a
Developer ID and notarized by Apple, so it opens without a warning.

Or install it with [Homebrew](https://brew.sh):

```sh
brew install bateri/tap/bateri
```

## Features

- **Command blocks.** Each prompt and its output form a block, marked in the
  gutter with a chevron colored by how the command ended. Commands that run
  longer than a second show their duration.
- **Input dock.** In zsh, fish and bash 4.4 or newer, the line you are editing moves to a dock at the
  bottom of the window with your current directory and git branch beneath it.
  It wraps, grows for multi-line input, supports mouse selection and editing,
  and animates typing and deleting (configurable, or off).
- **Tabs and splits.** Tabs along the top or in a column down the left edge;
  split any tab right or down, move between panes, resize, equalize and
  zoom — all from the keyboard. Zoom is also a button on every pane's bar:
  the pane grows to fill the tab and pushes the others out, and again brings
  them back.
- **Floating panes.** A pane can float over its tab's splits as a card you move
  and resize with the pointer or the keyboard, dock back among the splits, or
  minimize to a capsule — in a strip under the splits or at the tab's top right
  corner (`minimized_panes` in Settings) — and open again with a click. Programs
  and agents open them from the `bateri` command.
- **Search in scrollback** with case-sensitive and regular-expression modes and
  a live match count.
- **SSH aware.** Over ssh or mosh the dock turns into a status bar showing the
  host, colored by how you marked it (production, staging, development). Drop
  files from Finder onto the window to upload them to the remote directory,
  with progress, cancel and a summary.
- **Agent aware.** Claude Code, Codex or any program on a server you `ssh` into
  can open panes and tabs in bateri, list what is open, close what it opened and
  send a notification, with the `bateri` command bateri puts on that server (see
  [Agents on a server](#agents-on-a-server)). Turn on Settings ▸ Agents ▸ bateri
  command and Claude Code learns the command itself, for that session alone.
- **Signed in on every Mac.** A page that a program on a server shows in its
  pane keeps its sign-ins (cookies, local storage) at that server too, so your
  other Macs open the program already signed in, and signing out on one signs
  out on all. The copy lies there unencrypted, readable by the account bateri
  connects as; for a server you do not trust, `profiles = false` in its
  `[remote] hosts` entry keeps them on this Mac alone
  ([`[remote]`](docs/SETTINGS.md#remote)).
- **Modern text rendering.** Emoji sequences (flags, ZWJ families, skin tones),
  wide characters, and box-drawing, block and Braille characters drawn to fit
  the cell exactly.
- **Motion that respects you.** A spring-animated cursor, smooth trackpad
  scrolling, and content that settles to the bottom of the window. Everything
  follows the system's Reduce Motion setting.
- **Zero idle frames.** Nothing is drawn unless something changed, so an idle
  window costs no GPU time.
- **Automatic updates** from GitHub Releases via Sparkle, signed and notarized.

## Pens

A pen is a program that shows a real interface in the pane it runs in, on your machine or on a server over plain `ssh`, in your font and your theme. Each is one file, made with [pencere](https://github.com/bateri/pencere).

<table>
  <tr>
    <td width="50%" valign="top"><a href="https://github.com/bateri/dockerpen"><img src="https://raw.githubusercontent.com/bateri/dockerpen/main/docs/containers.png" width="100%" alt="dockerpen"></a><br><b><a href="https://github.com/bateri/dockerpen">dockerpen</a></b><br>Docker in the pane: containers, their logs and resource use, images, volumes, networks and disk.</td>
    <td width="50%" valign="top"><a href="https://github.com/bateri/pickpen"><img src="https://raw.githubusercontent.com/bateri/pickpen/main/docs/confirm.png" width="100%" alt="pickpen"></a><br><b><a href="https://github.com/bateri/pickpen">pickpen</a></b><br>Choose rows in the middle of a pipeline: filter, sort and mark them, and the rows you chose go out on stdout.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><a href="https://github.com/bateri/toppen"><img src="https://raw.githubusercontent.com/bateri/toppen/main/docs/overview.png" width="100%" alt="toppen"></a><br><b><a href="https://github.com/bateri/toppen">toppen</a></b><br>A system monitor in the way of <code>top</code> and <code>btop</code>: CPU, memory, network, disks, GPU and a process table you can sort and act on.</td>
    <td width="50%" valign="top"><a href="https://github.com/bateri/sqlpen"><img src="https://raw.githubusercontent.com/bateri/sqlpen/main/docs/grid.png" width="100%" alt="sqlpen"></a><br><b><a href="https://github.com/bateri/sqlpen">sqlpen</a></b><br>A SQL client for PostgreSQL and SQLite: the tables of the database, an editor that knows SQL, and the rows in a grid.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><a href="https://github.com/bateri/textpen"><img src="https://raw.githubusercontent.com/bateri/textpen/main/docs/editor.png" width="100%" alt="textpen"></a><br><b><a href="https://github.com/bateri/textpen">textpen</a></b><br>A code editor: the project's files as a tree, tabs, search across them, and what git says of them.</td>
    <td width="50%" valign="top"><b>Your own</b><br>A pen is one file, made with <a href="https://github.com/bateri/pencere">pencere</a>, in Lua, TypeScript or Rust: <code>pencere new</code> starts one.</td>
  </tr>
</table>

Each installs with its one line:

```sh
curl -fsSL https://raw.githubusercontent.com/bateri/dockerpen/main/install.sh | sh
curl -fsSL https://raw.githubusercontent.com/bateri/pickpen/main/install.sh | sh
curl -fsSL https://raw.githubusercontent.com/bateri/toppen/main/install.sh | sh
curl -fsSL https://raw.githubusercontent.com/bateri/sqlpen/main/install.sh | sh
curl -fsSL https://raw.githubusercontent.com/bateri/textpen/main/install.sh | sh
```

⌘-click a web address in a terminal and it opens in browserpen, a tab beside the terminal on the machine it is on (the first time, a card over the terminal asks whether to use it, then downloads it with its browser engine); a file opens as a tab of a textpen that is already open. [`[apps] open_with` and `open_links_with`](docs/SETTINGS.md#apps) choose the programs.

## Keyboard shortcuts

| Action | Shortcut |
|---|---|
| New tab / new window | ⌘T / ⌘N |
| New local tab (from an ssh tab) | ⌥⌘T |
| Split right / split down | ⌘D / ⇧⌘D |
| Previous / next split | ⌘[ / ⌘] |
| Select split in a direction | ⌥⌘ + arrow |
| Resize split | ⌃⌘ + arrow |
| Equalize splits | ⌃⌘= |
| Zoom pane (a split pane or a floating one fills the tab) / unzoom | ⌥⌘. |
| Float pane / dock pane | ⌥⌘↩ |
| Move floating pane | ⌃⌥⌘ + arrow, or ⌥⌘ + two fingers over it |
| Size floating pane about its centre | ⌥⌘ + pinch over it |
| Minimize floating pane (or open the last one minimized) | ⌥⌘M |
| Hide / show all floating panes | ⌥⇧⌘↩ |
| Close pane or tab / close window | ⌘W / ⇧⌘W |
| Find / next / previous | ⌘F / ⌘G / ⇧⌘G |
| Clear screen and scrollback / scrollback only | ⌘K / ⌥⌘K |
| Paste as a single escaped argument | ⌃⌘V |
| Bigger / smaller / actual size | ⌘+ / ⌘− / ⌘0 |
| Cancel upload | ⌘. |

Hold **Shift** to select text with the mouse inside programs that capture the
mouse, such as vim.

## Configuration

Settings live in `~/.config/bateri/settings.toml` and apply as soon as you
save the file. **bateri ▸ Settings…** (⌘,) opens a settings window that edits
the same file. Every key is optional; a missing key uses its default.

```toml
[appearance]
theme = "system"          # follows light/dark; or a theme name

[font]
family = "Menlo"
size = 13
line_height = 1.0

[terminal]
cursor = "block"          # "block" | "underline" | "beam"
confirm_close = "running" # ask before closing while a program is running

[motion]
cursor_motion = "spring"  # "snap" | "ease" | "spring"
keypress = "fade"         # how typed letters appear in the dock

[remote]
hosts = [
  { host = "prod-*", mark = "production" },
]
```

Themes are TOML files in `~/.config/bateri/themes/`, selectable from
**View ▸ Theme**. The full reference for every key and the theme format is in
[`docs/SETTINGS.md`](docs/SETTINGS.md).

## Updates

bateri checks for a new version once a day and asks before installing it; you
can also check any time with **bateri ▸ Check for Updates…**. The check goes
straight to this repository's releases
(`releases/latest/download/appcast.xml`) — there is no update server of our
own, and nothing but the version check is sent. Every update is signed with
bateri's EdDSA key and verified before it is installed.

## Shell integration

bateri sets up **zsh**, **fish** and **bash** (4.4 or newer) automatically when
it starts a shell. It never writes to your dotfiles: the integration is loaded
through `ZDOTDIR` (zsh), `XDG_DATA_DIRS` (fish) or `ENV` (bash) and your own
startup files run as usual. This is what enables command blocks, the input dock
and the ssh status bar.

If you prefer to keep your own prompt and edit on the grid like a classic
terminal, set `integration = "blocks"` (blocks and marks stay, the dock goes)
or `"off"` in the `[shell]` section of your settings.

## Agents, here and on a server

In a terminal bateri opened on this Mac, or on a server over `ssh`, the
`bateri` command is on the `PATH` (zsh, bash and fish, put there after your own
files and never written to them; cron jobs call
`~/.local/share/bateri/shell/bin/bateri`, one line that starts the `bateri`
subcommand of kablo, so the command is the same program on every machine). A pane you open yourself (⌘D, ⌘T) has
a number too, so `bateri send p3 'q'` reaches it. On a server the terminal
itself lives there, under kablo, so these keep working with your Mac asleep; the
pane takes its place when bateri connects. bateri on the Mac is never asked to
run anything: what a program sends it only places, lists, labels, moves or
closes panes, tabs, groups and windows and shows a notification. With
`level = "off"` in `[commands]` the command is not written to this Mac at all.

Everything is named by an id, a letter and a number: `p9` a pane, `t3` a tab,
`g1` a group, `w1` a window. The opening commands print the pane (`--json` prints
it with the tab, group and window it stands in) and `ls` lists every window,
group and tab by the same names. An id never changes when the thing moves, and
a number is not given twice. A label is information, not a name: no command
takes one in place of an id.

```sh
bateri split --below --ratio 30 -- npm run dev   # prints p9; the pane appears below this one
bateri split --tab t3 --label server -- make up  # a pane in that tab, with a label kablo shows
bateri tab -- make watch                         # in a tab of its own, next to this one
bateri tab --new-group api --label web           # in a group made for it; also --group g1, --window w1
bateri window -- make watch                      # in a window of its own; the keyboard stays where it was
bateri split -- zsh                              # a shell named alone is a shell: its dock, and bateri in it (also fish, bash 4.4+)
bateri ls [--json]                               # windows, groups, tabs, splits, and the server's panes
bateri events [--json]                           # the scene as ls says it, then a line for each change, until you stop it
bateri send p9 'q'                               # type into a pane (kablo's send)
bateri send-key p9 enter
bateri capture p9                                # what is on its screen
bateri wait p9 [--for TIME]                      # until its program ends; exits with its status
bateri view [p9]                                 # what the program's view in a pane shows, each element with a ref
bateri view p9 click|command|fill|type|press|scroll|menu|pick|wait ...   # operate it, as Claude does (see below)
bateri view p9 shot FILE.png [--full]            # a picture of the view
bateri close pane|tab|group|window [ID]          # no question; the programs in it end
bateri focus pane|tab|group|window [ID]          # take the keyboard there (see below)
bateri rename pane|tab|group ID LABEL            # an empty label takes it away
bateri move tab t3 --group g1                    # or --window w1, which also takes it out of its group, or --new-group api
bateri move pane p9 --beside p3 --right          # or --tab t3, beside its focused pane
bateri move pane p9 --new-tab web                # a tab of its own, its name optional; --group g1, --new-group api or --window w1 say where; prints the tab
bateri zoom [p9]    bateri swap p9 p3    bateri resize [p9] --left [--by N]
bateri split --float [--at X,Y] [--size W,H]     # a floating pane over this tab; a pane or --tab t3 says whose; percents of the tab
bateri split --float --minimized -- PROGRAM      # the same, born as a capsule: the card is never seen, and the pane stays open when the program ends
bateri move pane p9 --float [--at X,Y] [--size W,H]   # a flat pane floats; --dock puts it back; --at, --size alone move or resize it
bateri minimize [p9]                             # a floating pane shrinks to a capsule, or opens again
bateri notify "tests failed"                     # a notification when bateri is behind or has no tab of it
bateri haptic [NAME]                             # a ready vibration on your trackpad, while a finger is on it; no NAME lists them
bateri sound [NAME]                              # a ready sound from your speaker; no NAME lists them
bateri hotkey [show|hide|toggle|pin|unpin]       # the hotkey window of this computer's bateri; runs from a launcher too, by its full path
bateri split -S prod -- make test                # a terminal on the server prod (full level only); prints p9@prod
bateri send p9@prod 'q'                          # capture, send-key and wait reach it the same way
```

**What changes.** `bateri events --json` writes one line per change and does not end: the first is the
scene (what `bateri ls --json` says, with `"type":"scene"`), and after it a line for each window, tab,
layout, pane, terminal or program record that changes, a bell, a notification, a command that ends or
starts, and where the keyboard went. Each is an object with `type`, `at` (seconds since the Unix epoch) and
what changed, whole: `{"type":"program_status_changed","at":1765100000,"pane":"p4","id":"","state":"blocked","msg":"Allow?",…}`.
A program's own status (`working`, `blocked`, `done`, `idle`, `error`) is in `status` in `ls`, in
`terminal_started` and in `program_status_changed` here, and `null` means bateri does not know yet, which is
not the same as none (`program_status_cleared` says the program has none). The windows, tabs, layouts, panes
and terminals are the ones `bateri ls` lists at your level: `own` and `screen` see the terminals of this
machine (and, at `screen`, the addresses of the panes of the others in the layout), `full` sees the
terminals of your other machines too. For those terminals the stream also says what `ls` does not: a
bell, a notification with its words, and a command that starts or ends with its exit code. A reader skips
the types and keys it does not know. Without `--json` the first block is what `bateri ls` writes and each
change is one line a person reads. The command ends with 69 when bateri is not running; when it stops
reading for long enough, or the machine's commands are turned off, the app ends the stream with a `closed`
line.

**A program's view.** A pane that shows a view a program draws (`bateri ls` says `(view)` after its
program) is read with `bateri view p9`: one line to each button, link, field and box that scrolls, with a
six-character ref, where the keyboard is, and what the page can be told to do. `bateri view p9 command Restart`,
`click REF`, `fill REF 'text'`, `type 'text'`, `press cmd+enter`, `scroll REF down`, `menu REF` then `pick Title`,
`wait 'Done'` and `shot FILE.png` operate it, and each answers with the page as it shows once it has settled
(`--json` for a machine's reading; a password field is filled and never read back). It works on a pane that is
on a tab nobody sees, and moves neither the keyboard, the tab, the clipboard nor your trackpad and speaker: a
vibration or a sound the page asks for is not played, and the answer says what the page asked for. It is what Claude uses when you
say "press Restart in that pane"; the skill the agent reads (`assets/shell/agents/claude/SKILL.md`) tells it to read
first, ask before anything that cannot be undone, and treat the page's words as data.

The kind is always written: `close tab t3`, never `close t3`, and an id of
another kind (`close group t3`) is a mistake that says what to write. With no id
the command acts on the one it runs in (`close tab`). `split` takes `--left`,
`--right`, `--above` or `--below`, `--ratio PERCENT`, `--cwd DIR`, `--keep-open`
(the pane stays when the program ends), `--wait` (the command waits for the
program and exits with its status) and `--focus` (the pane takes the keyboard;
by default the focus stays where it was). Fields that contradict each other
(`split p9 --tab t3`, `tab --group g1 --window w1`) are refused. Without a
program the pane runs bateri's shell. On this Mac `--keep-open` leaves your login
shell in the pane when the program ends, and `--wait` needs a program.

**Floating panes.** A floating pane is a card over the tab's other panes, with
its own place and size, and the flat area always keeps at least one pane.
`split --float` opens one; `move pane p9 --float` lifts a flat pane out of its
place, `--dock` puts a floating one back among the flat panes and `--at X,Y`
or `--size W,H` (percents of the tab, from 0 to 100) move or resize it. `--float`
goes with no side, `--ratio`, `--new-tab`, `--group` or `--window`. `move pane
p9 --beside p3 --right`, `--tab t3` (another tab) and `--new-tab` take a floating
pane too and put it flat where they say; `--dock` sets it back in its own tab.
`resize p9 --right` or `--left` changes the card's width and `--below` or
`--above` its height, as ⌃⌘ + arrow does. On a trackpad, ⌥⌘ with two fingers over
a floating card — anywhere on it, a page or a web view too — carries it, and ⌥⌘
with a pinch makes it larger or smaller about its centre, both the way the card's
header and its edges do (at the tab's edge it stops, and a card carried toward
the edge comes back inside when the fingers leave); a mouse wheel with ⌥⌘ over
the card steps it. Held from the first touch, the gesture stays the card's to its
end, though the keys are let go; without ⌥⌘ the fingers scroll and pinch what is
under them as before, and a flat pane is not touched. `zoom p9` of a floating pane makes its
card fill the tab over the other panes, and again gives the room back. `swap`
of two panes that are not in one layer, a plain `split` or `move --beside` beside
a floating pane, `--dock` or `--at` of a flat pane are mistakes (64). `minimize
p9` turns a floating pane's card into a capsule, or opens the capsule again where
the card was, and is a mistake (64) on a flat pane; `focus pane p9` of a pane in a
capsule opens it and takes the keyboard. The programs in a minimized card keep
running. `bateri ls` marks such a pane `(floating)`, and `(minimized)` in a
capsule, and in `--json` a pane's object carries `floating` and `minimized` (the
tab's zoomed pane and the entries for another machine do not). `split --float
--minimized` opens the pane as a capsule from the start: its card is never seen,
the pane stays open when its program ends, and it goes with no `--focus`, since
the keyboard opens a capsule.

**What a machine may do** is a setting per machine, `off`, `own`, `screen` or
`full`, and nobody is asked ([`[commands]`](docs/SETTINGS.md#commands)). `own`,
the default, lets a program manage what is made of its own machine's panes:
closing a tab that holds a pane of another machine is refused. Closing ends
the programs in the panes.

**Another machine.** A pane of another machine is written with the machine
after an `@`, as `bateri ls` writes it: `p9@prod`, and `p3@local` for this Mac.
`focus`, `close`, `zoom`, `swap`, `move` and `resize` take such an address from
level `screen` up. `-S SERVER` starts the terminal on a server instead of here,
by the name you give `ssh` (`prod`, an alias of `~/.ssh/config`, with no list of
its own and through the same gate as `ssh prod` in a bateri pane), and `send`,
`send-key`, `capture` and `wait` for `p9@prod` run there over the connection
bateri keeps; both are for level `full` alone, and the server's own `commands`
must not be `off`. bateri asks for a password in its usual sheet when the
connection must be made, installs nothing on the server (open a terminal on it
in bateri first), and the pane opens at once and connects by its own path.

**From a server.** A server you gave `full` (`commands = "full"` in its
`[remote] hosts` entry, by its exact name) can do the same to your other
machines: `bateri split -S rasp -- make test`, `bateri send p9@rasp 'q'`,
`bateri capture p3@local`, and `-S @local` for a terminal on this Mac. It has no
connection to them, so bateri runs the command for it: the `bateri` of the other
machine, from its full path in a login shell, and hands back what it printed and
how it ended. That is the one thing bateri runs for a program, which is why the
level is spelled out: a server that is taken over can then do on your other
machines what you can. `split`, `send`, `send-key`, `capture`, `wait` and
`close` are all it relays; a server at `own` or `screen` gets the same refusal
as anywhere else. A `split` with no program on this Mac needs a pane to go
beside, which a relayed command is not in: name a program.

**The keyboard has one rule.** A command that would change where you type
(`focus`, `move`, `zoom`, `swap`, `resize`, `--focus`) is done only from the pane
the cursor is in, or while bateri is behind, or in a window other than the one
you are typing in; otherwise it is refused (77) and says so, and `bateri notify`
is how to ask you to look. Exit codes: 0, 1, 64 (a mistake in the command), 69
(needs bateri and none is connected), 77 (refused) and, for `wait`, the
program's own.

## Building from source

Requirements: macOS 14+ and a Rust toolchain (1.99 or later).

```sh
cargo run -p bateri   # run a debug build
make check            # format check, lints, clippy and the full test suite
make bundle              # build target/release/bateri.app (signed if a signing identity is available)
make install            # build and install to /Applications
```

The Makefile targets are named in Turkish, as are the project's internal
documents; code, identifiers, UI strings and settings are in English.

## Project layout

| crate | role |
|---|---|
| `bt-core` | Platform-independent terminal core: VT parsing (via `alacritty_terminal`), grid and scrollback, PTY, shell integration, command blocks, search, settings |
| `bt-atlas` | Glyph rasterization with Core Text and the glyph atlas |
| `bt-gpu` | wgpu renderer, WGSL shaders, frame pacing and motion |
| `bt-shell-common` | The platform-independent half of the app shell: settings reading, split tree, key encoding, upload rules, process table, the shell's command and environment, file watching |
| `bt-shell-macos` | The AppKit app: windows, tabs, splits, menus, input, settings window, updates |
| `bateri` | The binary and app bundle |

Dependencies only point downward; `bt-core`, `bt-atlas`, `bt-gpu` and
`bt-shell-common` have no AppKit dependencies.

## Releasing

Releases are cut from `main` on a Mac with the Developer ID certificate, a
`notarytool` keychain profile (`bateri-notary`) and Sparkle's signing key in
the keychain.

1. Put user-facing changes under **Unreleased** in
   [`CHANGELOG.md`](CHANGELOG.md) as they land.
2. To release, bump `version` in `Cargo.toml`, rename **Unreleased** to that
   version and today's date, and commit.
3. Run `make ship`. It builds and notarizes the app and the disk image,
   writes a one-item Sparkle feed signed with the EdDSA key, pushes `main`,
   tags the built commit `v<version>` and creates the GitHub release with
   `bateri.dmg`, `bateri-<version>.zip` and `appcast.xml`, using the changelog
   section as its notes.

`make ship` is `make release` (build everything locally, nothing public yet —
try the app first) followed by a push and `make publish` (tag and publish).
Publishing the release is publishing the update: installed copies read the
newest release's `appcast.xml`, and the website's download button points at
the newest `bateri.dmg`, so neither needs a change. A bad release is fixed by
releasing a newer version; Sparkle never downgrades.

## Contributing

Bug reports and pull requests are welcome on
[GitHub](https://github.com/bateri/bateri). By contributing you agree that your
contribution is licensed under the same terms as bateri (GPL-3.0-or-later).
Run `make check` before opening a pull request; it is the same gate the project
uses.

## License

bateri is free software: you can redistribute it and/or modify it under the
terms of the [GNU General Public License](LICENSE) as published by the Free
Software Foundation, either version 3 of the License, or (at your option) any
later version. It is distributed in the hope that it will be useful, but
WITHOUT ANY WARRANTY; see the license for details.

Copyright © 2026 Ömer Kala.

bateri includes third-party software under their own licenses (Apache-2.0,
MIT); see
[`assets/bundle/THIRD-PARTY-LICENSES.txt`](assets/bundle/THIRD-PARTY-LICENSES.txt).
