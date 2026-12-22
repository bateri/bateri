# Settings

bateri's user settings live in a single TOML file, and color themes in
separate files. This document is the **single owner** of the keys, the theme
format, the defaults and what happens when a file is broken; its counterpart
in the code is `crates/bt-core/src/settings.rs` and `theme.rs` (parsing),
`crates/bt-shell-common/src/settings.rs` (reading and resolving the theme
name), `watch.rs` (watching the files), `zoom.rs` (temporary font size),
`crates/bt-shell-macos/src/menu.rs` (the View menu: theme choice and temporary
font size), `clipboard.rs` and the `ShellWake` of `app.rs`
(the OSC 52 slot, the hop to the main queue and the write to the clipboard),
`crates/bt-atlas/src/font.rs` (finding the font family),
`crates/bt-gpu/src/motion.rs` and `link.rs` (applying cursor motion and Reduce
Motion; the place where the three-valued setting comes down to a single `bool`
is `resolve_reduce_motion` in `crates/bt-shell-macos/src/app.rs`),
`crates/bt-gpu/src/scrollbar.rs` (the scroll bar: its sizes, timing, forms and
the track `"always"` reserves; the system's preference is resolved by
`resolve_scrollbar` in `crates/bt-shell-macos/src/app.rs`),
`crates/bt-gpu/src/frame.rs` and `shaders/edge.wgsl` (the content's top edge:
the strip `"fade"` keeps and how it fades; `"line"`'s line is
`crates/bt-shell-macos/src/split_view.rs`'s),
`crates/bt-shell-common/src/child.rs` (which shell runs, where the wrapper
script is), `shell_integration_env` in `crates/bt-shell-macos/src/app.rs`
(whether shell integration is set up, and with which environment),
`crates/bt-shell-common/src/jobs.rs` and `crates/bt-shell-macos/src/window.rs`
(close confirmation: what is running in the foreground, when to ask);
the script itself is in `assets/shell/zsh/`.

## Where the file lives

```
~/.config/bateri/settings.toml
```

If the file does not exist, everything runs with its default and no warning
appears. **bateri ▸ Settings…** (Cmd ,) opens the settings window; its **Open
settings.toml** button opens the file in an editor, creating it first if it
does not exist (see [Settings…](#settings-1)). Creating the directory and the
file by hand works too. The file may be a symbolic link to somewhere else (a
dotfiles repository); the link's target is read.

The app writes to this file from six places: **Open settings.toml** creates
the template when the file does not exist, choosing a theme from **View ▸
Theme ▸** writes the `[appearance] theme` line (see [View ▸ Theme
▸](#view--theme-)), choosing **View ▸ Tabs ▸ Top** or **Side** writes the
`[appearance] tab_position` line (see [View ▸ Tabs ▸](#view--tabs-)),
**Shell ▸ Mark “host” as ▸** and **Shell ▸ Set Up
bateri on “host”** write that host's entry in `[remote] hosts` (see
[`[remote]`](#remote)), the **settings window** writes the line of the
setting you changed, and [`bateri config`](#from-a-terminal-bateri-config)
writes or removes the line of the setting it names. No other line of an
existing file — comments, order, keys it does not recognize — is touched.

A change takes effect **the moment you save** — in the settings file and in
the file of the theme in use alike; the shell and the program inside it keep
running. The exceptions are both in [`[shell]`](#shell), for a shell that has
already been started: `integration` takes effect in the next session, and so
does turning `completion_list` on (turning it off works at once). It does
not matter how your editor saves (writing in place, truncating, a temporary
file moved over the original, writing to the target of a symbolic link). The
system's light/dark appearance is also followed live: while the theme is
`"system"` (the default), changing the appearance in System Settings changes
the window too.

What is watched is the `~/.config/bateri/` directory. If that directory **does
not exist at all** while the app is open, creating it from the shell does not
start the watch: changes are seen when the app is reopened or when a setting is
changed from the window (or Open settings.toml is pressed), and from then on
they are watched as you save. A directory the window creates is watched right
away.

### Settings…

The shortcut is Cmd `,` on a US-layout keyboard. macOS places menu shortcuts
according to the keyboard layout; on a Turkish Q keyboard the same key
carries a different letter, and the menu shows that letter instead. View ▸
Bigger also shows as `⌘:` on that layout.

bateri ▸ Settings… (Cmd ,) opens the settings window: a sidebar of pages on
the left and the chosen page on the right. A page is a few titled groups of
rows. A row has the setting's name, a line under it that says what the current
value does, and the control on the right; a unit (lines, pt, ×, seconds) stands
beside the control. A row that leans on another setting stays where it is,
dimmed, with the reason in place of its description ("Blink is Off." under
Blink speed); a row that means nothing at all is hidden, as Light and Dark are
while the theme is a theme of its own, and a group whose rows are all hidden
goes with them.

- **General** — reopening after quitting, keeping programs running, asking
  before closing, scrollback, and whether programs may copy to the clipboard.
- **Appearance** — the theme (with Light and Dark when it follows the system),
  minimum contrast, where text meets the tab bar, the scroll bar, and resizing
  a whole cell at a time.
- **Font** — the font, its size, line height, letter spacing and Bolder text,
  then an Options group for what the font offers: switches for Ligatures, Hide
  Secrets and Slashed Zero, each with a line of text drawn without and with the
  option, and the font's alternate letters as tiles of the letters they change
  (the first eight, the rest under Show All) that a click turns on or off. A
  tag in the file that the font does not have is named in orange under the
  tiles. A font with no options hides the group.
- **Tabs and Panes** — where the tabs sit, program icons and their colors, the
  running indicator, details under a tab, the split style, dimming the other
  panes and the focus frame.
- **Cursor** — shape, blink and its speed, corner radius, glow, and the cursor
  in an inactive window.
- **Motion** — Reduce motion, and the motion of a typed or deleted letter, the
  cursor, a shell starting and scrolling.
- **Sound & Haptics** — three switches: the trackpad's vibrations, sounds, and
  whether programs' views may use them (see [`[feedback]`](#feedback)).
- **Shell** — shell integration, what the dock shows (Python environment, Node
  version, listening ports) and what programs on this Mac may do with the
  `bateri` command.
- **Keyboard** — the shortcuts table (see [Settings… ▸
  Keyboard](#settings--keyboard)).
- **Servers**, after a gap — `[remote] integration` ("Set up shell integration
  on servers"; see [Remote shell integration](#remote-shell-integration)), the
  two keys of the load indicator (`stats`, `stats_interval`) and the three
  download keys of `[remote]`.
- **Apps**, under Servers — the programs bateri keeps up to date (see
  [`[apps]`](#apps) below): which of them opens a file or a folder you
  Command-click, the list of what it follows, and a field to add to it.

Choices that change how something looks are shown as pictures drawn in the
colours of the theme you have on screen (where the tabs sit, how split panes
are drawn, where text meets the tab bar, the cursor's shape, the cursor in an
inactive window and the running line on a tab); the other short choices are
pop-up menus, and the three that are a few words (Icon colors, Details under a
tab, Cursor motion) are segmented buttons. The Font list has the fonts that
come with bateri under "Included with bateri" and the rest under "On this
computer", each name in its own letters. Themes are a gallery of cards, each
drawn in the theme's own colours, under bateri, Dark, Light and Your themes:
Theme is Match System or One Theme, one theme is picked from the gallery, and
while Theme matches the system, Light offers the light themes and Dark the dark
ones (a theme of the other shade written in the file still shows, under
Chosen). The search field
above the pages looks through every row's name, what it says about its current
value and the names of its choices (a query with a `.` or `_` in it, such as
`font.size`, also looks at the key in the file); a click on a result opens its
page and lights the row for a moment.

Five pages open with an example above their rows, drawn by the same renderer
as a pane so that a choice shows as it will look: Appearance (the light and the
dark theme side by side while the theme follows the system, with "In use now"
under the one the system is in, and a program's faint line that Minimum
contrast lifts), Font, Cursor (this window and an inactive one), Shell (the
plain prompt, when shell integration is off) and Tabs and Panes (a small window
with the tab bar and two panes). An example is drawn while its page is open and
is left out where there is no GPU.

On folder rows Change… opens a folder picker (a folder under your home
directory is written as `~/…`). The window only writes to `settings.toml`; what
applies it to the screen is the same path that runs when you save the file, so
a change made from the window also takes effect at once.

- **When it writes:** pop-up menus and switches the moment you pick, sliders
  when released, number fields on Enter or when you leave the field (the
  stepper on every click). Input that is not accepted (letters, out of range)
  is not written, and the field goes back to the value in the file. Lowering
  `scrollback` trims the history at that moment — just as in the file (see
  [`[terminal]`](#terminal)).
- **It writes only the line you changed**, without comments; if the key is not
  in the file, it is added to its section. If the file does not exist, it is
  first created from the template below. Opening the window does not create
  the file.
- **When the file changes from outside, the window changes too** — a value you
  saved in the editor, a new theme you put in `themes/`.
- **Font options.** The Font page has an Options group with a switch for each
  option the selected font offers: Ligatures, Hide Secrets, the font's
  alternate letters and Slashed Zero (see [Font
  options](#font-options-ligatures-alternate-letters-and-hiding-secrets)). The
  list is the font's own, so it changes with the font and a font that offers
  none (Menlo) shows no group. A switch writes only its own lines under
  `[font.features."Family"]`; the choices of every family stay in the file when
  you change the font.
- **Bolder text.** The Font page has a Bolder text switch: the
  `[font] smoothing` key (see [`[font]`](#font)). It turns on the macOS
  thickening of the text, in the window and in the command palette alike.
- **A value that is not accepted** is shown in orange under its own row; the
  control shows the value currently in effect, and picking a new value fixes
  the row. A diagnostic that does not belong to a row (for example the retired
  `shell.prompt`) appears in the strip at the top of the window.
- **When the file cannot be parsed or read, the window locks:** all controls
  are disabled, the strip gives the reason with the same text as the title
  bar, and Open settings.toml becomes the default button (Enter). The window
  does not write to a broken file — the half-finished work in it is yours; the
  lock lifts once you fix and save it.
- **A file that cannot be written** (permissions) is reported in the strip,
  which offers Show in Finder, and in the title bar; the control goes back to
  the value in the file.
- Not shown in the window: the temporary font size (Cmd +/−; Size is the
  file's value) and settings that do not exist yet.

**Open settings.toml** opens the file: first with the app that opens `.toml`
files, otherwise with the default text editor (TextEdit on most machines). If
the file does not exist, it creates the directory and the file from the
template below. The template changes nothing: every key that has a default is
written with its default value, so changing a value in place and saving is
enough.

- It **does not touch** an existing file — even if it is broken, a symbolic
  link to somewhere else, or a link without a target.
- If the file cannot be created (no permission, `~/.config/bateri` is a file)
  or no app can open it, this is reported in the window's strip and in the
  title bar; in the second case the file's path is shown too.
- The values in the template are the defaults of the day it was created: if a
  later version changes a default, this file keeps the old value. Deleting the
  line returns the key to the current default.

### Settings… ▸ Keyboard

The Keyboard page lists every command of the menu bar with the shortcuts it
has, under the menu it is in, by the title and place the menu gives it. It
reads and writes the [`[keys]`](#keys-1) table.

- **Change a shortcut:** click it and press the new one. Esc gives up and ⌫
  takes the shortcut away (`""`). A command with none has **Add Shortcut**; a
  command can have two, and the second is added, or a shortcut removed, from
  the right-click menu of a shortcut. **Reset** puts the command back to its
  own shortcuts (the line leaves the file).
- **Find a command:** the search field looks in the title, the menu and the
  words the command palette finds it by (`pane` finds the splits). **All**,
  **Changed** (what differs from the default) and **No Shortcut** filter the
  list. **Find by Key** listens for a key and lists the commands that have it.
- **Keys that cost something are asked about.** A key that is another
  command's is taken from it with **Use Here** (the other command is left
  without it; the file gets both lines). A ⌃ key with no ⌘ goes to the program
  in the terminal (⌃R searches the history in a shell) and a ⌥ key with no ⌘
  types a character on most keyboards: **Assign Anyway** gives it knowing the
  program, or you, will no longer have it. A line-editing key (⌘⌫, ⌘←, ⌘→, ⌥⌫,
  ⌥←, ⌥→) is the same kind of question; the keys that are taken show crossed
  out under **Line editing — built in**.
- **Keys that are refused** have no button and the page keeps listening:
  the keys macOS keeps for itself (⌘Space, ⌃←, …) and a letter with no ⌘, ⌃ or
  ⌥, which would be typing. Function keys stand alone.
- **A modifier twice** is recorded by tapping it twice: the field says
  **⇧ once more…** after the first tap. ⇧ ⇧ and ⌥ ⌥ are given without a
  question, ⌃ ⌃ and ⌘ ⌘ ask because macOS can use them for Dictation, and fn fn
  is refused. A double press is another command's like any key is
  (**Use Here**). Find by Key does not look for one.
- **A family is one line.** For Select Tab ▸, Select Group ▸ and Select,
  Resize and Swap Split ▸, hold the modifiers you want and press one of the
  family's keys, a digit or an arrow: ⌥ and 1 make ⌥1…⌥9. Only the modifiers
  are written (`select_tab = "option"`). A family whose key is another
  command's is refused, and so is ⇧ on the digits of Select Tab and Select Group:
  ⇧1 types `!`, which the menu cannot tell from the digit.
- **Restore Defaults…** asks, then removes the shortcuts the file gives; its
  comments and its other settings stay.
- **A line can show a note under it**: a key two commands share in the file
  (the menu runs the first).
- Like the other pages it writes only the lines you change, and it follows the
  file when the file changes. When the file cannot be read the page lists the
  shortcuts but cannot change them. In the command palette, → on a command opens
  **Change Shortcut…**, which opens this page on that command, listening.

### From a terminal: `bateri config`

In a terminal of bateri on this computer, `bateri config` reads and changes
the same file, through the same writer as the settings window:

```
$ bateri config get split_style
cards
$ bateri config set split_style lines
appearance.split_style = "lines"  (was "cards")
$ bateri config set font.family Kode Mono
font.family = "Kode Mono"  (was not set)
$ bateri config list --changed
appearance.split_style = "lines"  (default "cards")
font.family            = "Kode Mono"  (default: not set)
$ bateri config reset split_style
appearance.split_style = "cards"  (the default)
$ bateri config path
/Users/you/.config/bateri/settings.toml
```

- **The settings are the template's**: every `key = value` line of the
  [template](#template), named `section.key` or by the key alone where one
  section has it (`split_style`, but `shell.integration` and
  `remote.integration`). `list` shows them all with their values,
  `list --changed` those not at their default, `list WORD` those whose name
  has the word. A string may be written bare (`Kode Mono`) or between double
  quotes.
- **A value bateri would not accept is not written**: `set` says why and
  exits 64. A change takes effect at once in every window, as a change in the
  settings window does.
- **`reset` removes the line**, so the setting is back to its default (a
  comment above it stays). `get` prints a value as a script reads it, a string
  without its quotes; a setting that is not set (`font.family`) exits 1.
- **What it does not change**: the lists and tables — `[remote] hosts`,
  `[apps] sources`, the shortcuts of [`[keys]`](#keys-1) and a font's
  `[font.features]` — are changed in Settings or in the file. Four settings
  are read but not changed by the command:
  `commands.level` (the reach of the `bateri` command itself),
  `remote.integration` (setting bateri up on a server without asking),
  `agents.claude_skill` (teaching Claude Code the command) and
  `hotkey_window.shortcut` (a key taken from every application). Settings
  changes them. This is not a lock — a program in a terminal can still edit the file —
  only the command leaving them to you.
- **Only this computer's terminals** use it. In a terminal on a server it says
  the settings are this computer's and exits 77. It needs bateri running, and
  the `bateri` command: with [`[commands] level = "off"`](#commands) there is
  none. A development copy's command changes the development copy's settings.

### Template

```toml
# bateri settings. Changes apply as soon as you save this file.
# A key you delete goes back to its default. Values are case-sensitive; one that
# is not understood leaves its key alone and says so under the title — except
# clipboard.osc52 and remote.integration, which turn off instead, and
# terminal.restore_windows, which falls to "layout".

[terminal]
# 0 to 100000. Lines of history kept above the screen.
scrollback = 10000
# "system" | "auto" | "always" | "never". The scroll bar at the right edge:
# system follows "Show scroll bars" in System Settings > Appearance, auto
# shows it while you scroll and fades it a second later, always keeps it on
# screen in a track of its own that the text makes room for, never hides it.
scrollbar = "system"
# "block" | "underline" | "beam". The cursor's default shape: block fills the
# cell, underline sits below it, beam stands at its left edge. Programs such as
# vim may ask for a different shape while they run; this is the shape when none
# is asked for.
cursor = "block"
# "auto" | "on" | "off". Whether the cursor blinks: auto blinks until a program
# asks it to stop (vim in normal mode does), on blinks whatever the program
# says, off never blinks. Blinking asks for two frames a second, so it is off
# unless you choose it; with it on, it stops on its own 15 seconds after the
# window last drew anything and comes back with the next output or keystroke.
cursor_blink = "off"
# 0.0 to 0.5. How round the cursor's corners are, as a fraction of the cell's
# height: 0 is a sharp rectangle, 0.5 rounds a block into a stadium. It scales
# with the font size, so a larger point size keeps the same look.
cursor_radius = 0.10
# 0.0 to 3.0. How strong the soft shadow around the cursor is: 0 turns it off,
# 1 is the designed amount. It scales both how far the shadow reaches and how
# dark it is, because those two are one feeling, not two.
cursor_glow = 1.0
# "hollow" | "solid". What the cursor does while the window is not focused:
# hollow empties it to an outline, solid leaves it as it is. Either way a
# blinking cursor stops blinking until the window is focused again.
cursor_unfocused = "hollow"
# 0.05 to 5.0. Half the blink period in seconds: the cursor stays lit this
# long, then dark this long. Shorter costs more frames — 0.25 asks for four a
# second — and 0.5 is a blink you notice without it tiring the eye.
cursor_blink_interval = 0.5
# "never" | "running" | "always". When closing a tab or window, or quitting,
# asks first: running asks only while a program other than the shell is in
# the foreground (vim, ssh, a build) and names it, always asks even at an idle
# prompt, never closes without asking. Typing exit never asks, and neither do
# programs left running in the background.
confirm_close = "running"
# "all" | "layout" | "off". What comes back when bateri opens again: all
# brings back the windows, tabs and splits, with each pane's scrollback after
# a quit or a restart; layout brings back the windows without the scrollback
# (nothing you saw is written to disk); off writes nothing and deletes what
# was saved. A pane whose program was kept running (keep_running) comes back
# with it under every value; the others start a new shell, or with off do not
# come back.
restore_windows = "all"
# "update" | "crash" | "quit". When the programs running in bateri (vim, a
# build, a session over ssh) outlive it: update keeps them only across an
# update, crash also when bateri crashes or is forced to quit, quit also when
# you quit it — then quitting asks nothing, and Quit and End Programs (⌥⌘Q)
# ends them. The next bateri takes them back with their screens and
# scrollback. Restarting the Mac or logging out ends them.
keep_running = "crash"

[appearance]
# "system" or a theme name. "system" follows the macOS light/dark appearance;
# any other value is a theme used in both — a file themes/NAME.toml next to
# this one, or a built-in theme: "bateri" or "ultraviolet" (dark),
# "bateri-light" or "linen" (light), or a well-known palette such as
# "catppuccin-mocha" or "nord" (the whole list is in View > Theme).
theme = "system"
# Theme names, used while theme = "system".
light_theme = "bateri-light"
dark_theme = "bateri"
# "fade" | "line" | "cut". Where the text meets the tab bar, or the frame
# of a split pane: fade thins a line scrolling up into a strip at least as
# tall as the left margin, so no letter is cut in half — at some window
# heights that costs one line; line cuts the text under a thin line in the
# divider's color; cut cuts it where the pane ends, as before.
content_edge = "fade"
# 1 to 21. The least contrast a program's text keeps against its own
# background: text colored closer than this — white text on a light theme — is
# drawn darker or lighter until it reads. Backgrounds keep their color, and
# box, block and Powerline characters are left as they are, since programs draw
# pictures with them. 1 turns it off; 4.5 and 7 are stricter.
minimum_contrast = 3.0
# true | false. Dims the panes of a split tab that don't have the focus under
# a veil of the theme's background. Off: every pane reads at full strength and
# the focused one is told by the card standing nearer and by the cursor.
dim_unfocused_splits = false
# true | false. Draws a 2 pt line in the theme's accent round the focused pane
# of a split tab. Off: the card standing nearer and the cursor tell it.
focus_frame = false
# "cards" | "lines". How a tab sets its panes apart: cards stand on a ground
# of their own with a gap round them, rounded and lit from above, one pane's
# too; lines lets the panes touch with one thin line between them, for the
# most room.
split_style = "cards"
# "off" | "smart" | "always". What a row of the side column says beyond its
# name: where its program stands (the folder and the git branch, or the
# server) and, while it asks for permission, what it asks. "smart" says it in
# Activity only, "always" in every row with a program to speak of.
tab_details = "smart"
# "strip" | "top_right". Where the capsules of minimized floating panes stand:
# "strip" in a row of their own under the splits, which slide up to make room
# for it; "top_right" over the tab's top right corner, under the first pane's
# bar, where the splits keep their size.
minimized_panes = "strip"
# true | false. Resizes a window a whole cell at a time while you drag its
# edge, so a lone pane's text keeps the same margin on both sides and the
# strip at its top its least height. Off: the window follows the pointer, and
# what the width leaves under a column stays inside the right margin.
resize_in_steps = false
# true | false. Shows the program a tab runs as an icon before its title: the
# program's mark on a tile, like an application's icon, with a line running
# round the tile's edge while a command runs; a split tab shows a deck of
# tiles. Off: no icon, only the small indicator a tab had before icons.
tab_icons = true
# "theme" | "brand". Whether the icon takes the theme's colors, or the program's
# own where it has a colored brand (Claude, Antigravity, Gemini, Qwen); the
# single-color ones and the kinds bateri draws itself stay as they are.
tab_icon_colors = "theme"
# "tail" | "tail_ring" | "breathe". How a tab says a command runs, in the line round
# its icon: a line with a fading tail going round, the same over a faint line that
# stands all the way round, or the whole line fading in and out where it stands.
tab_running = "tail"
# "top" | "side". Where a window's tabs sit: a bar along the top, in the title
# row, or a full-height column at the window's left edge, where the title row
# goes and the traffic lights sit at the column's head. One place for every
# window.
tab_position = "top"

[font]
# A family name as shown in Font Book. Without it bateri uses JetBrains Mono,
# which comes with the app. A character the family lacks is drawn from the
# system font chain when it fits one cell, and a symbol of the private use area
# (a git branch, a folder) from the symbol font that comes with the app; emoji,
# CJK and other wide glyphs stay as boxes.
# family = "Menlo"
# Greater than 0. Size in points.
size = 13
# 0.5 to 2. Line spacing as a multiple of the font's own: 1 is the font's own
# spacing, 1.4 is airy. Below 1 the rows tighten; letters are not clipped, their
# tails and accents overflow onto the neighbouring row.
line_height = 1.0
# 0.5 to 2. Letter spacing as a multiple of the font's own: 1 is the font's own
# spacing, 1.2 opens the columns a little. Letters keep their size and sit in
# the middle of the cell; below 1 they overflow onto the neighbouring column.
letter_spacing = 1.0
# true | false. Draws the text the way macOS thickens it (font smoothing), as
# Terminal.app does: heavier strokes. false is the outline's own weight.
# macOS only; the Linux build reads the value and draws as before.
smoothing = false
# OpenType features of a font, one table per family: the family's name (case
# does not matter; "" is the default font) and a `tag = true|false` line for
# each feature to change. `ss01` or `cv02` does another thing in every font,
# so a choice belongs to its family; a tag the font lacks changes nothing, and
# a feature left out stays as the font ships it.
# [font.features."JetBrains Mono"]
# calt = false

[clipboard]
# "copy" | "off". Lets programs in the terminal, also over ssh, copy text to
# the clipboard (OSC 52): copy allows it, off does not. They can never read it.
osc52 = "copy"

[motion]
# "snap" | "ease" | "spring". How the cursor travels between cells: spring
# glides and eases into place, ease glides for a fixed time, snap jumps there
# at once.
cursor_motion = "spring"
# "system" | "on" | "off". Whether to tone animations down to a short fade:
# system follows the macOS Reduce Motion setting, on and off decide it here.
reduce_motion = "system"
# "on" | "off". How scrolling back through history moves: on follows your
# fingers on a trackpad pixel by pixel, lets a flick coast to a stop, glides a
# mouse wheel notch and settles on a whole line when you let go; off moves
# line by line. Reduce Motion and cursor_motion = "snap" also move line by
# line.
smooth_scroll = "on"
# "on" | "off". Whether lists and text in a program's view, such as a file tree
# or an editor, are pulled past their ends and spring back, as macOS's own
# windows do. off stops them at the end, as the terminal's history does, and
# keeps their scroll bars from squeezing.
scroll_bounce = "off"
# "off" | "fade" | "rise" | "pop" | "extrude" | "heat" | "echo" | "drop" |
# "ink" | "squeeze". How a letter you type in the dock at the bottom of the
# window appears: fade brings it in from clear, rise slides it up into place,
# pop springs it out from small, extrude stretches it out from its left edge,
# heat starts it in the cursor color and cools it to its own, echo sends a
# faint copy of it rippling outward, drop lets it fall into place with a small
# bounce, ink fills it from the middle of its strokes outward, squeeze starts
# it narrow and tall and lets it spring into shape. off shows it at once.
keypress = "fade"
# "off" | "iris" | "undertow" | "echo" | "bleed" | "unravel" | "recede" |
# "sublime" | "shatter". How a letter you delete in the dock goes: iris closes
# a round shutter over it, undertow pulls it down toward the cursor, echo
# swells it outward like a ripple, bleed lets its ink spread thin, unravel
# slides it apart in strips, recede shrinks it away, sublime lets it drift up
# like vapor, shatter breaks it into falling pieces. off removes it at once.
# Pasting, history and deleting a whole word or line are instant. cursor_motion = "snap" turns both off; Reduce Motion
# keeps only a fade for typing.
erase = "recede"
# "off" | "type" | "dust" | "ripple". How the dock at the bottom of a new
# window or tab arrives. Until the shell shows its first prompt the dock waits
# empty, with no prompt mark, no cursor, no folder and no branch. type then
# lifts it a little, draws its lines from the left, pops the prompt mark in,
# types the folder and branch out and brings the cursor last. dust lets
# specks of dust drift around the dock while it waits, then draws them onto
# the top line, which is woven behind them.
# ripple lets the top line ripple faintly while it waits, then drops the
# prompt mark onto it and sends a ring out from where it lands. off shows the
# dock as it is, from the start. Pressing a key, or leaving the window, ends
# it at once; a change applies to windows and tabs opened afterwards.
# cursor_motion = "snap" turns it off; Reduce Motion keeps only a short fade.
dock_arrival = "ripple"

[shell]
# "auto" | "blocks" | "off". Whether bateri sets up the shell so it can report
# where prompts and commands begin and end. auto does it for shells bateri
# knows, and on those shells it also moves the line you type into the dock at
# the bottom of the window and draws the prompt itself. blocks keeps command
# blocks and marks but leaves the line and the prompt to your shell, the way a
# terminal normally works. off never sets anything up.
# Unlike every other key here, this one only takes effect in shells started
# after the change; shells already open keep what they were started with.
integration = "auto"
# true | false. Shows what Tab offers in a list at the cursor: type to narrow
# it, move with the arrows, Return or Tab puts the choice on the line, Esc
# closes it. false leaves the matches to your shell, which prints them under
# the line. A Tab you gave to something else (fzf-tab, a widget of your own)
# is never taken. Turning it off works at once; turning it on, in shells
# started after the change.
completion_list = true
# true | false. Shows the ports your programs listen on at the right of the
# dock's bottom line, like ↗ :3000 for a dev server, and lists them under
# Shell > Open Port. Click one to see them all, Command-click a port to open
# it in your browser. Every program started in the tab counts, in the
# background too; a container's ports and programs run with sudo don't show.
ports = true
# true | false. Starts the dock's bottom line with the Python environment you
# activated, the way activate shows it in front of a prompt: (.venv) 3.12 for
# a virtual environment, (ml) 3.11 for conda. conda's base shows when conda
# shows it in your prompt (its changeps1 setting).
python_env = true
# true | false. Shows the Node version that runs, after the branch, while you
# are in a Node project (a package.json, .nvmrc or .node-version here or above,
# up to the repository's root): node 22.11. It turns yellow when the project's
# .nvmrc or .node-version asks for another version.
node_version = true

[commands]
# "off" | "own" | "screen" | "full". What the bateri command may do from a
# program running on this Mac, an agent or you: "off" takes the command away
# (a program that runs it stops working), "own" lets it see and change this
# Mac's own panes and the windows, groups and tabs made of them only,
# "screen" everything bateri has open, other machines' panes included, and
# "full" also lets it start terminals on other machines and type into or read
# them. Other machines have a level of their own: a commands key in their
# [remote] hosts entry, written like integration below. Turning it off ends
# a program that is using the command here; "full" on a server lets that
# server run commands on this Mac and on your other machines if it is ever
# taken over (bateri runs them for it), and is not given to a pattern like
# prod-*, only to a host's exact name.
level = "own"

[agents]
# true | false. bateri's integration with Claude Code: it shows the last thing
# Claude Code said right under its tab's title, above its status and its folder,
# in the side column's Activity and in the tab list
# (where [appearance] tab_details shows details). It is told by a hook that
# only the Claude Code sessions started from a bateri terminal after the change
# get, for that session alone: nothing is written to Claude Code's own files.
# The terminal's shell (zsh, bash or fish; a server's too, once bateri has set
# its shell up there) starts it with the hook through its `claude` command.
# A `claude` function of your own, an alias that names the program by its path,
# a --settings you pass yourself and a Claude Code started from inside another
# one are left exactly as they are. A Claude Code that a program of yours or the
# `bateri` command starts in a terminal (`bateri split -- claude`) gets the hook too.
claude_integration = true
# true | false. Teaches Claude Code the `bateri` command: a skill that tells it
# how to open a pane beside itself, run something there and read what another
# pane shows. With it, Claude Code also starts a dev server or a watcher in a
# capsule you can open with a click, and opens a login it cannot answer in a
# floating pane for you to type in. The skill reaches only the Claude Code
# sessions started from a bateri terminal after the change, for that session
# alone: nothing is written to Claude Code's own files. It needs the `bateri`
# command ([commands] level is not "off"), and a Claude Code started from inside
# another one is left as it is.
claude_skill = false

[feedback]
# true | false. The trackpad vibrates: what a program's view asks for and what
# `bateri haptic` plays. A trackpad's motor is felt only while a finger is on its
# glass, and only the trackpad the finger is on vibrates. Turning it off ends a
# vibration that is playing.
haptics = true
# true | false. Sounds play, at the system's volume (nothing plays while
# it is muted): what a program's view asks for, in any tab or window, and what
# `bateri sound` plays. Turning it off ends the sounds that are playing.
sounds = true
# true | false. Programs may vibrate the trackpad and play sounds from their view.
# Off, only what you run yourself (`bateri haptic`, `bateri sound`) and what
# bateri plays of its own does, and what a program's view is playing ends. An
# agent that presses a button in a program's view is told what the program asked
# for, whatever this says.
apps = true

[remote]
# Colors the dock of an ssh or mosh session by the host it is on, so a
# production machine is never mistaken for another. A database client (psql,
# mysql, redis-cli, mongosh) is colored by its server's host the same way, and
# kubectl by its Kubernetes context.
# Each entry names a host pattern and a mark: "production" (red), "staging"
# (yellow), "development" (green), "none" (no mark), or a color like
# "#c678dd". In a pattern * stands for any run of characters and ? for one,
# ignoring case; a pattern without @ matches the host after any user@ (a
# context is always matched whole). The first entry that matches wins, so put
# exact names before wide patterns; "none" stops the search. Shell > Mark
# "host" as writes the entry for the host of the ssh tab, the database client
# or the Kubernetes context you are in.
# An entry may also carry commands = "off" | "own" | "screen" | "full", the
# level of the bateri command on that host (see [commands]), alone or with a
# mark.
# And profiles = false: a program that runs on a server has its browsers'
# sign-ins (cookies, local storage) kept at the server too, so that your other
# Macs open it signed in; the copy there is not encrypted and the account bateri
# uses on the server can read it. profiles = false keeps them on this Mac alone:
# the copy at that server is deleted and every Mac that connects leaves it be.
# hosts = [
#   { host = "prod-*", mark = "production" },
#   { host = "*.staging.example.com", mark = "staging" },
#   { host = "rasp", commands = "screen" },
#   { host = "shared-box", profiles = false },
# ]
hosts = []
# "auto" | "ask" | "off". Whether a plain ssh sets up shell integration on
# the server, so the folder (and later command blocks) follow you there too, and
# a terminal there keeps running when the connection drops. bateri writes a few
# small files under ~/.local/share/bateri on the server and never touches its
# rc files. "ask" asks the first time you reach a server from this Mac, once you
# have signed in: the row under the terminal offers Set Up (Enter) or Plain ssh
# (Esc), and Plain ssh keeps that server off for good; "auto" never asks; "off"
# never sets anything up. An entry of hosts decides for its own host:
# integration = true or false.
integration = "ask"
# Folders start with / or ~/.
# Where "Download to Downloads" puts a remote file or folder.
download_dir = "~/Downloads"
# "ask" | "keep_both" | "replace". What a download does when the name already
# exists: ask, keep both (the new one gets a number), or replace the old one.
download_conflict = "ask"
# true | false. Notify when a transfer ends while bateri is in the background.
download_notify = true
# "sparkline" | "numbers" | "alerts" | "off". The remote machine's load at
# the right of the ssh status bar (Linux servers): alerts nothing until a
# value passes its threshold, sparkline shows the last CPU samples and the
# numbers, numbers only the numbers, off nothing and no sampling. Disk joins
# past 85%.
stats = "alerts"
# Seconds between two samples, 2 to 60.
stats_interval = 3

[apps]
# Programs bateri keeps up to date for you, such as the textpen editor. Each
# entry says where a program publishes its releases: user/repo for a GitHub
# project (its latest release), or the full https:// address of an app.json.
# A program runs with your rights on this computer, so a program signed with a
# key you have not approved waits for your approval and is not downloaded.
# Remove in the Apps page of Settings takes the program off this computer at
# once; the servers keep their copies (bateri package remove takes one off).
# An entry taken out of this file by hand only leaves the list: the copy that
# runs here stays until bateri package remove.
sources = ["bateri/textpen"]
# The program that opens a file or a folder you Command-click in a terminal,
# in a floating pane, on the computer the path is on: the name of a program
# from the list above that opens files, or "" for none. Where the program is
# not installed, or with "", a path is not a link.
open_with = "textpen"
# The program that opens a web address you Command-click in a terminal, beside
# the terminal and on the computer the terminal is on: "browserpen", or "" for
# your own browser. Left out, the first click asks. Where browserpen is not
# installed, the address opens in your own browser.
# open_links_with = "browserpen"

[hotkey_window]
# A bateri window, with its tabs, that slides in from the edge of the screen on a
# shortcut, in any application, and goes away on the same shortcut. What runs in it
# keeps running while it is away. Settings > Hotkey Window records the shortcut.
# Window > Show Hotkey Window, the command palette and `bateri hotkey` open it too.
# A key with a modifier (ctrl, option or cmd; shift alone is not enough) such as
# "option+space", a function key (f1 to f20), or one modifier named alone, "option",
# for tapping it twice. "" is none.
shortcut = ""
# "top" | "bottom" | "left" | "right" | "center". The edge it slides in from; "center"
# opens it in the middle of the screen.
position = "top"
# How far in from the edge, in percent of the screen (10 to 100): its height at the top
# and at the bottom and in the center, its width at the left and at the right. Dragging
# an edge of the window writes it and span.
depth = 50
# How far along the edge, in percent of the screen (10 to 100): its width at the top,
# at the bottom and in the center, its height at the left and at the right.
span = 100
# "pointer" | "primary". The screen it opens on: the one the pointer is on, or the one
# with the menu bar.
screen = "pointer"
# "follow" | "stay". "follow" opens it in the Space in front, "stay" in the one it was
# opened in.
spaces = "follow"
# true | false. Hide it when another window or another application is clicked; Window >
# Pin Hotkey Window keeps it until you unpin it, the window closes or bateri quits.
hide_on_click_away = true
# true | false. Slide in and out; off, it appears and goes away at once. Reduce motion
# turns it off too. Where the way in is another screen, it fades in place instead.
animate = true

[keys]
# A command's shortcut, by the command's name (Settings > Keyboard lists them
# all). A name left out keeps the command's own shortcut, "" leaves it with
# none, and a list gives it two. Modifiers: ctrl, option, shift, cmd; the key
# comes last: a character, or left, right, up, down, tab, return, space,
# escape, backspace, delete, home, end, pageup, pagedown, f1 to f20, plus.
# A shortcut of only modifiers (select_tab = "option") sets the modifiers of
# every item of a family such as the tabs' digits. One modifier twice
# ("shift+shift") is that key tapped twice.
# copy_last_output = "shift+cmd+o"
# show_all_tabs = ""
# show_next_tab = ["shift+cmd+]", "ctrl+tab"]
# select_tab = "option"
# command_palette = ["shift+cmd+p", "shift+shift"]
```

A test ties this block to the template (`documented_template_is_the_template`).

### View ▸ Theme ▸

The menu is rebuilt every time it opens:

- **Match System** — `theme = "system"`: the theme follows the macOS
  appearance (`light_theme` / `dark_theme`).
- Built-in themes, by title, in three groups: bateri's own (`bateri`,
  `bateri Light`, `Linen`, `Ultraviolet`), then the [adapted palettes](#adapted-palettes) on a
  dark background, then those on a light one. The menu shows a palette's
  title (`Catppuccin Mocha`); the settings file takes its name
  (`catppuccin-mocha`).
- Every `{name}.toml` under `~/.config/bateri/themes/`, by its name. Putting a
  new file in the directory updates the menu the next time it opens. Files
  starting with a dot and `system.toml` are not listed; a file that shadows a
  built-in theme (`themes/bateri.toml`) is not listed separately, the built-in
  name's item selects it.

The checked item is the `theme` value in the settings file.

Choosing an item **writes the theme to the settings file** and applies it at
once, as if the file had been saved; the same theme comes back when the app is
reopened. The only thing written is the value of the `[appearance] theme`
line:

- Comments, blank lines, the order of keys, unrecognized keys and the comment
  next to the line stay where they are.
- `light_theme` and `dark_theme` do not change: picking a fixed theme and then
  going back to Match System brings back the light/dark pair.
- If there is no `[appearance]` section, it is added at the end of the file;
  if there is no `theme`, inside the section. An inline
  (`appearance = { … }`) or dotted (`appearance.theme = …`) spelling is
  preserved.
- If the file does not exist, it is first created [from the
  template](#template), then the line is written.
- If the file is a symbolic link, its **target** is written, and the link
  stays a link.
- Line endings are preserved: a file whose first line ends with a Windows line
  ending (CRLF) stays CRLF. If the last line has no line ending, one is added.

Cases where the file is **not written** — its contents stay as they are and
the title bar gives the reason (`…; the theme was not saved`):

- the file is invalid TOML or cannot be read (permissions, a symbolic link
  without a target);
- `appearance` is not a section (`appearance = 1`, `[[appearance]]`) or
  `theme` is a section (`[appearance.theme]`): writing over it would delete
  its contents.

The warning goes away with the next successful choice, or once the file is
saved readable and valid.

### View ▸ Tabs ▸

**Top** and **Side** set where the tabs of every window sit; the checked item
is the `tab_position` value in the settings file (see
[`[appearance]`](#appearance)). Choosing one **writes that line** and applies
it to the windows that are open at once, the way View ▸ Theme ▸ does for
`theme`: the tabs move between the title row and the column in place, and each
pane is resized once. Everything View ▸ Theme ▸ says about what is written
and what is not — comments and unrecognized keys stay, a missing section or key
is added, a symbolic link's target is written, a file that does not exist is
created from the [template](#template), an invalid or unreadable file is left
alone — holds here, with the title bar saying `…; the setting was not saved`.
The items are grey where there is no file to write.

The column's width is not a setting. Drag its right edge, the space between
the rows and the content, to make it anywhere from 136 to 400 pt wide; a
double click there brings it back to 200 pt. Each window keeps its own width,
a window opened from another starts with that one's, and the width is saved
with the windows when bateri restores them.

### Tab groups

A window's tabs can be gathered into named groups. At the side
(`tab_position = "side"`) a group is a header in the column — an arrow, its
name, and with the pointer over it a `+` — and its tabs stand under it; tabs
that are in no group stay at the top of the column with no header, and a
window with no group is the column it always was. In the title row the bar
shows one group at a time instead (see **In the title row** below).

- **Making one.** Right-click a tab ▸ **Move to New Group** (the first group)
  or **Move to Group ▸ New Group…**; Window ▸ **Move Tab to Group ▸ New
  Group…** does the same for the tab on screen; Shell ▸ **New Group** (⇧⌘N)
  opens a new tab in a group of its own. A group is named for the folder of
  its first tab — `~` is `home`, a remote tab gives its host, nothing to take
  is `Untitled`, and a name already taken gets ` 2` — and its name field is
  open on the header so you can type another.
- **Moving a tab.** Right-click ▸ **Move to Group ▸** a group (the tab's own is
  ticked and grey) or **Remove from Group**; Window ▸ **Move Tab to Group ▸**
  does it for the tab on screen. A group that loses its last tab goes. Undo
  Move takes any of these back, also after you typed a name in the field the
  new group opened with; renaming a group later is not part of a move and
  leaves nothing to undo.
- **The header.** A click closes the group or opens it again; a closed group
  shows how many tabs it holds and, if one of them has a question, a failure,
  or a finish you have not seen, a dot in that colour — a running command does
  not show — and the tab on screen stays listed under the header, so you do
  not lose where you are. The `+` opens a tab at the end of the group. A
  double click, or right-click ▸ **Rename Group…** (also Window ▸ **Rename
  Group…** for the group of the tab on screen), opens the name field; the
  header's menu also has **New Tab in Group**, **Ungroup** (the tabs stay,
  among the ungrouped) and **Close Group**, which asks the way Close Other
  Tabs does.
- **Keys.** ⌘T and New Tab at the head of the column open beside the tab on
  screen, in its group (a closed group opens); Shell ▸ **New Ungrouped Tab**
  opens among the ungrouped tabs. ⌘1–9 count the tabs as the column lists
  them — a closed group's hidden tabs take no number. ⌃⌘1–8 go to the nth
  group and ⌃⌘9 to the last, on the tab you were last on in it, opening it if
  it was closed; ⌃⌘0 goes to the ungrouped tabs, and opens a new one when
  there is none (Window ▸ **Select Group ▸**). Holding ⌃⌘ shows the keys on
  the headers.
- **In the title row.** The bar lists the tabs of the group on screen, or of
  the ungrouped tabs, and a button leads it: a stack and the group's name (the
  ungrouped tabs have the stack alone), and the tab's badge on its corner while
  some other group has a question, a failure or a finish you have not seen. Click it
  to list the window's groups — the ungrouped tabs first, the group on screen
  ticked, each with what it asks of you and its ⌃⌘ key, and **New Group** last;
  choose one to go to it (on the tab you were last on in it), Esc or a click
  elsewhere closes the list. A double click on the button opens the name field
  in its place and the tabs move aside for what you type; right-click ▸
  **Rename Group…**, **Ungroup** or **Close Group**. Moving the tab on screen
  into another group, or out of its group, leaves the window where it is, on
  the group's next tab; into a group of its own, or when it was the group's
  last tab, the window goes with it. ⌘1–9 count the tabs on the bar.
- **Picking several tabs.** In the column, ⇧-click picks the rows from the tab on
  screen to the one clicked, and ⌘-click adds a row to the picks or takes it
  out; the picked rows wear a quiet accent tone. The picks stay within one
  group (or the ungrouped tabs): a ⇧- or ⌘-click on a row of another group is a
  plain click, which opens that tab, and so is any click without ⇧ or ⌘. The
  tab on screen does not change while you pick, and a click in the terminal,
  or the tab on screen becoming another, lets the picks go. Right-click a
  picked row for what can be done to all of them: **Move N Tabs to Group ▸** a
  group or **New Group…** (one Undo Move takes it back), **Remove N Tabs from
  Group**, **Move N Tabs to New Window** (ungrouped, in the order they had)
  and **Close N Tabs…**. ⌘W is that last item: it closes the picked tabs, and
  asks **whatever runs in them** (see `confirm_close`).
- **Dragging.** In the column, press a row and pull: it slides, and the rows
  make room where it would stand — among the rows of a group, among the
  ungrouped tabs at the top, or at a group's border, where the pointer decides
  by the middle of the header: over its upper half the gap opens above the
  header, at the **end** of the group above, over its lower half under it, at the
  **head** of the group. Let go, it stays in the group it was shown in; onto a
  closed group's header it joins the group at its end. Pull picked rows and all
  of them go, drawn as a stack with their count, to a line that marks the place
  the same way. Over another window's column or title row a row or the picked
  rows land in the group they are let go on; over nothing but the desktop or a
  pane they become a window of their own, ungrouped, in the order they had. Pull
  a header and the group goes: between two groups to put them in order (the
  ungrouped tabs stay first), out of the window for a window of its own under
  the group's name, or onto another window, ` 2` after a name it has already. In
  the title row pull the group's button out of the bar for the same, and in the
  list under it a group's row to the line between two groups. A click on a
  header still opens and closes it; Esc while carrying a row, a header or a
  button takes the drag back (and in the list under the button, the row's pull).
  Undo Move takes any of them back (not when a window that held only what was
  carried closed with it). A window with no group slides the rows of its column
  as it always did.
- **Long names.** A tab's name in the title row or the column and a group
  button's name do not end in "…" where they do not fit: the last 22 pt fade
  out, and with the pointer resting on the name for a third of a second it
  slides along (about 40 pt a second) to show the rest, stays at its end and
  goes back in a quarter of a second when the pointer leaves. With Reduce Motion
  (`reduce_motion`, or the system's) nothing slides: the fade stays and
  hovering a tab shows its whole name as a tooltip (the button always does).
  Group headers, the group list and Show All Tabs keep their "…".
- **Elsewhere.** Show All Tabs lists every tab, a closed group's too. The
  groups are saved with the windows and come back with them
  (`restore_windows`); Merge All Windows brings every group with its tabs
  under its own name, ` 2` after one that is taken.

## If something goes wrong

The error appears in English in the window's title bar. With a single tab it
stands next to the title:

```
bateri – settings.toml: line 2: `terminal.scrollback` must be an integer, found a string; using 10000
```

With several tabs the title bar holds the tabs, so the error becomes a ⚠
button left of `+` (with the tabs at the side, in the column's bottom-left
corner): hover over it to read the text, click it to open the settings
window, which shows the file's state.

If there are several errors, the first one and the number of the rest are
shown (`(+2 more)`); all of them are also printed to standard error with the
prefix `bateri:`. The terminal opens in every case.

**In full screen** the title bar stays at the top of the screen, so the
error (or the ⚠) stays visible there too.

| at launch | result |
|---|---|
| no file | defaults, no warning |
| file cannot be read (permissions, non-UTF-8 content, not a regular file, a symbolic link without a target) | defaults, except `osc52` and `[remote] integration` are **off** and `restore_windows` is **`"layout"`**; warning |
| invalid TOML | **all** settings default, except `osc52` and `[remote] integration` are **off** and `restore_windows` is **`"layout"`**; the warning shows the line |
| a key's value is not accepted | only that key falls back to its default (or its limit; off for `osc52` and `[remote] integration`, `"layout"` for `restore_windows`), warning |
| unrecognized key or section | silently ignored |
| a `[keys]` name no command has | only that line is ignored, warning with the line |
| a `[keys]` shortcut that cannot be read | only that line is ignored: the command keeps the shortcut it had before the file was saved (its own at launch), warning with the line |
| a `[keys]` shortcut the command cannot take (modifiers alone for a command that is not a family, say) | only that line is ignored: the command keeps the shortcut it had before the file was saved (its own at launch), warning with the line |
| two commands with the same `[keys]` shortcut | both keep it, warning with the line; the menu runs the one that comes first in it |
| the chosen theme cannot be found | the built-in theme matching the appearance (`bateri` in dark, `bateri-light` in light), warning |
| the theme file cannot be read, is empty or is invalid TOML | the built-in theme matching the appearance, warning (a built-in theme with the same name is **not** used) |
| a color in the theme file is not accepted | only that color comes from the file's base (`bateri`, `bateri-light` or the shadowed built-in theme), warning |
| the font family cannot be found | the default font (JetBrains Mono), warning |
| the font family is not monospaced | the family is still used, warning |
| a `[font.features]` line that cannot be read (a tag that is not four letters or digits, a value that is not `true` or `false`) | only that line is ignored, warning |
| a `[font.features]` tag the font does not list | the choice does nothing, warning: `font "Obel Mono" has no feature "ss99"` |

The theme rule is the same when the appearance changes: if the new
appearance's theme cannot be used, the built-in theme matching that appearance
comes in — the window does not stay in the other appearance's theme.

**At the moment you save**, on the other hand, the rule protects your editing:
a half-finished save does not break the screen, a warning appears, and the
warning goes away when you fix and save the file.

| when saving | result |
|---|---|
| the settings file is invalid TOML or cannot be read | **no setting changes**, warning |
| the settings file was deleted or emptied | settings do not change, no warning; the defaults come when the app is reopened |
| a key's value is not accepted | that key **does not change**, warning; a `scrollback` above the ceiling comes down to the ceiling, an unaccepted `osc52` or `[remote] integration` **turns off**, `restore_windows` becomes **`"layout"`** |
| a key was deleted from the file | that key returns to its default |
| the chosen theme cannot be found, its file cannot be read, is empty or is invalid TOML | **the theme on screen stays**, warning |
| the font family cannot be found | the default font, warning; fixing the name and saving clears the warning |
| a `[font.features]` tag the font does not list | the choice stays in the file and does nothing, warning; fixing the tag and saving clears the warning |

When choosing a theme from the menu, if the file is invalid or cannot be read,
the file is **not written**; see [View ▸ Theme ▸](#view--theme-).

A deleted file not changing the settings is deliberate: many editors move the
old file aside for a moment while saving, or empty it first and then write it;
falling back to the defaults would make the window flash on every save and,
if `scrollback` had been raised, delete the extra history. A value that is not
accepted leaving its key alone is deliberate too: if saving `scrollback` as
text by mistake fell back to the default, the extra history would be deleted
at that moment.

"Invalid TOML" is wider than a syntax error: writing the same key twice, or a
number above TOML's integer limit (9 223 372 036 854 775 807), also makes the
whole file invalid.

An unrecognized key staying silent is deliberate: the current version should
not report the keys of later versions as errors.

`osc52` being outside the rule is deliberate too: when the file cannot be
read, or the value is misspelled (`"of"`), there is no telling whether you
turned it off, and while a wrong guess on the other keys is visible on screen,
here it is not — a remote program could write to the clipboard silently.
Falling to off can be undone: fixing the file and saving is enough.
`restore_windows` falls to `"layout"` by the same rule: the windows still come
back (the visible half), and the history is not written to disk (the
invisible half).

`keep_running` follows the ordinary rule — a value that is not understood is
`"crash"` at launch and leaves the value in effect when you save — and no
fallback ever makes it `"quit"`: had a typo made ⌘Q keep the programs, you
would believe they had ended.

## Keys

### `[terminal]`

```toml
[terminal]
scrollback = 10000
scrollbar = "system"
cursor = "block"
cursor_blink = "off"
cursor_radius = 0.10
cursor_glow = 1.0
cursor_unfocused = "hollow"
cursor_blink_interval = 0.5
confirm_close = "running"
restore_windows = "all"
keep_running = "crash"
```

| key | type | default | meaning |
|---|---|---|---|
| `scrollback` | integer, `0`–`100000` | `10000` | number of lines kept in history |
| `scrollbar` | `"system"` \| `"auto"` \| `"always"` \| `"never"` | `"system"` | when the scroll bar at the right edge shows |
| `cursor` | `"block"` \| `"underline"` \| `"beam"` | `"block"` | the cursor's **default** shape |
| `cursor_blink` | `"auto"` \| `"on"` \| `"off"` | `"off"` | whether the cursor blinks |
| `cursor_radius` | decimal, `0.0`–`0.5` | `0.10` | roundness of the cursor's corners, as a fraction of the cell's **height** |
| `cursor_glow` | decimal, `0.0`–`3.0` | `1.0` | strength of the shadow around the cursor; `0` turns it off |
| `cursor_unfocused` | `"hollow"` \| `"solid"` | `"hollow"` | the cursor while the window is not focused: `hollow` empties it, `solid` leaves it alone |
| `cursor_blink_interval` | decimal, `0.05`–`5.0` | `0.5` | **half** the blink period, in seconds |
| `confirm_close` | `"never"` \| `"running"` \| `"always"` | `"running"` | when to ask while closing a tab, a window or the app |
| `restore_windows` | `"all"` \| `"layout"` \| `"off"` | `"all"` | what comes back when bateri opens again |
| `keep_running` | `"update"` \| `"crash"` \| `"quit"` | `"crash"` | when the running programs outlive bateri |

- A value above `100000` becomes **`100000`** and gives a warning. The limit
  is alacritty's own setting limit (`MAX_SCROLLBACK_LINES`); it is not a
  measured memory budget.
- A negative or non-integer value (`"lots"`, `1.5`) falls back to the default
  and gives a warning.
- `0` is valid: no history is kept.
- When the value changes while the app is open, it applies **at once**:
  lowering it deletes the extra lines at that moment, and raising it later
  does not bring back what was deleted. In an editor that saves by itself as
  you type, an intermediate value (`100000` → `1`) is a save too.

`scrollbar` says when the scroll bar at the grid's right edge shows. It runs
from under the title bar to the top of the dock and is drawn only where there
is history to scroll: not in full-screen programs (vim, less) and not before
the first line has gone into history.

- `"system"` (the default) follows **Show scroll bars** in System Settings ▸
  Appearance, live: "When scrolling" behaves as `"auto"`, "Always" as
  `"always"`, and "Automatically based on mouse or trackpad" as whichever of
  the two macOS picks for the devices attached — plugging in a mouse can
  switch it while the window is open.
- `"auto"` shows a thin bar while you scroll — the trackpad or the wheel,
  ⌘PgUp/⌘PgDn/⌘Home/⌘End, Shift+PgUp, a jump to a search match — and fades
  it out about a second after the last scroll. Output arriving below never
  shows it, and while it waits to fade the window draws nothing.
- `"always"` keeps a wider bar on screen in a faint track of its own, and the
  text makes room for the track: it stops left of the track instead of at
  the dock's right margin, so nothing runs under the bar. The dock below
  stays full width. The track is
  kept in full-screen programs and before there is history too, empty, so a
  program never sees its window resized when it starts or exits.
- `"never"` never shows it.
- While a search (⌘F) is open the bar marks where its matches are in the
  whole history — short lines in the thumb's column, the current match's
  brighter; the wider bar keeps them in its track's right part. The current
  match is marked at once, the others once the search has counted the
  history; their colours come from the theme's `warning` (see
  [Themes](#themes)).
- The wider bar — with the pointer over its strip, and always under
  `"always"` — also marks every command in the whole history, in its track's
  left part and in the colours of the marks beside the commands (`success`,
  `error`, and `accent` for one still running). With the pointer on a mark a
  tip tells the command, its exit code, how long it ran and the time it
  started — what is known: a command restored from an earlier session shows
  its text alone. A click on a mark brings that command near the top of the
  window, two rows down.
- In every form, `"never"` too: when output arrives below a window you have
  scrolled up, a **Jump to latest** button at the bottom right, above the
  dock, says how many new lines came — roughly, once the history is full
  (`scrollback`). A click glides the window to the bottom (at once where
  `smooth_scroll` is off, see below); back at the bottom, however you got
  there, the button goes.
- It takes effect the moment you save. Moving to or from `"always"` resizes
  the grid by the track's width; in a split, the panes keep their
  proportions, and a pane already at its narrowest gives the track's columns
  up from its text.
- Reduce Motion makes the bar widen and narrow at once under the pointer;
  its appearing and fading stay, because they are not movement.
- In Settings it is Appearance ▸ "Scroll bar" — Follow System Settings, When
  scrolling, Always, Never; under Follow System Settings the line below says
  what the system's preference gives right now.

`cursor` only sets the **default**: the application in the terminal can
change the shape with DECSCUSR (`\e[5 q`) and that request is honored — if vim
asks for a beam in insert mode, you get a beam, and it goes back to a block on
the way out. The value here is the state when nobody asks for anything. An
unrecognized value (`"bar"`, `"Block"`) **does not change** the key and gives
a warning; it is case-sensitive. The thickness of the thin shapes comes from
the font's own underline metric, so when the size or the font changes, the
caret changes with it.

`cursor_blink` has three values because there are two separate questions:
`"auto"` **blinks and the application can stop it**, `"on"` always blinks,
`"off"` never blinks — the last two **override** what the application says.

In `"auto"`, the application's request **ends when it leaves the alternate
screen**: both the shape and the blinking of the cursor go back to the
`[terminal] cursor` + `cursor_blink` base. Without this, `"auto"` in practice
meant "until the first full-screen application", and the cause is not
DECSCUSR but terminfo: in `xterm-256color`,
`cnorm = \e[?12l\e[?25h`, that is, the "make the cursor normally visible"
command carries **inside it** private mode 12, which turns blinking off. vim,
less, man, htop — every program that sends `cnorm` kills blinking on exit and
nobody turns it back on (measured on 2026-09-20: a whole `vim -u NONE` session
is 160 bytes, contains `\e[?12h` and `\e[?12l`, and no DECSCUSR at all).

The base of `"auto"` is deliberately **on**: if it were off, since nothing asks
for blinking (neither zsh nor our wrapper sends DECSCUSR), on a plain prompt it
would be exactly the same as `"off"` and two of the three values could not be
told apart.

The default is `"off"`, and that is a product decision: a blinking cursor
keeps the window permanently busy (two frames a second), and this terminal's
main promise is drawing no frames at all while idle. When you turn it on, the
cost stays limited — if the window has drawn nothing for 15 seconds, blinking
**stops** and the cursor stays visible; it comes back with the first output or
keystroke. The timer looks at **drawing**, not at the keyboard: streaming
output such as `tail -f` keeps blinking alive.
With Reduce Motion on, blinking never starts: an accessibility setting does
not *add* animation.

`cursor_radius` and `cursor_glow` scale the cursor's **appearance**; they do
not define a new measure: the radius is a fraction of the cell's **height**,
and `cursor_glow` is a multiplier of the design's own shadow size — `1.0` is
the default look, `0` turns the shadow off. Both grow with the font size, so
Cmd +/− keeps the cursor in proportion. The shadow is **a single number**, not
spread and darkness separately: the two are one feeling, and given separately
they would allow meaningless states such as "a wide halo of nothing".

`cursor_unfocused` says what happens to the cursor while the window is not
focused: `"hollow"` empties it into an outline, `"solid"` leaves it alone. It
has **no effect** on blinking — in an unfocused window blinking always stops;
that is a separate signal.

`cursor_blink_interval` is **half** the blink period: the cursor stays lit
this long, and dark this long. The cost of shortening it is linear — `0.25`
asks for four frames a second — and the lower limit (`0.05`) caps it there. A
wrong value for this key is **not caught** by bateri's own smoke test: the
timed run never reads the settings file and blinking is off by default, so the
only protection is the accepted range itself.

**The cursor settings are also told to a program's native view.** The shape (`cursor`,
`"beam"` as the view's bar), whether it blinks and how often (`cursor_blink`,
`cursor_blink_interval`), `cursor_radius`, `cursor_glow`, `cursor_unfocused` and
`[motion] cursor_motion`, together with how thick the cursor's bar and line are drawn and the
rounding of a selection, are what a page of the view can read of how your terminal draws its
cursor (`cursor_blink = "auto"` is told as blinking, since a page has no program to ask).
bateri **only tells** it: a page that wants the editors in it to look like your cursor
asks for that, and a page that does not keeps its own editors as they are. Change a setting
and a page that is open is told, and reads it again. Reduce Motion is not a part of this: the
view's editor follows it by itself.

`confirm_close` says whether to ask before closing. The question is **one**
sheet for that tab on ⌘W and the tab bar's × button, for all of the window's
tabs on the red button and ⇧⌘W, for the other tabs on "Close Other Tabs", and
**one** alert for all windows on ⌘Q (including Dock ▸ Quit, logging out and
restarting); it lists the running programs by name; Return closes, Esc
cancels.

- `"running"` (the default) asks only while a program **other than** the shell
  is in the foreground: vim, `ssh`, Claude Code, an ongoing build. `ssh`
  counts, because closing also ends the remote session. At an empty prompt the
  tab closes without asking.
- `"always"` asks at an empty prompt too; `"never"` never asks.
- ⌘W over tabs picked together in the side column (⇧-click, ⌘-click) asks
  under `"running"` too, at an empty prompt: a row of tabs gone at once is
  asked about every time. `"never"` still never asks.
- Typing `exit` in the shell asks under **no** value: the one asking to close
  is the shell itself.
- Not counted: background jobs (`sleep 100 &` — zsh warns about those itself
  on `exit`), a loop running inside the shell itself, and a program that
  replaces the shell (`exec vim`). All three look as if the shell were idle.
- A pane that holds one program and no shell closes without asking, alone or
  with its tab (⌘W, the tab's ×): on this computer, a file you ⌘-click open
  and a program `bateri split`, `tab` or `window` starts (without
  `--keep-open`). The pane goes whenever its program quits, so closing it is
  quitting the program. The program is told its terminal went away, as when
  any terminal window closes, and editors keep their unsaved work then:
  textpen as a draft it offers back, vim in its swap file. Closing several
  tabs at once, a window of several tabs, or quitting asks about it as about
  any program, and so does closing it together with a pane that asks. On a
  server such a pane still asks, and offers to leave the program running.

The value is read at closing time, so it takes effect the moment you save.

`restore_windows` says what comes back when bateri is closed and reopened —
⌘Q, an update, logging out, restarting:

- `"all"` (the default) brings back the windows, the tabs (their group, order
  and selected tab), the splits (direction and ratio), the focused and the
  zoomed pane, each pane's directory and font size difference **and its
  history** with colors and formatting, with the success/error marks of
  finished commands (their durations do not come back).
- `"layout"` brings back the same layout without the history: nothing you saw
  on screen is written to disk. A history saved earlier with `"all"` is not
  shown either; it is deleted unread.
- `"off"` writes nothing and deletes the rest: bateri opens with a single
  empty window — or, when programs were kept running (`keep_running`), with
  the windows they are shown in.
- After ⌘Q, logging out and restarting, the shells are **new** — unless
  `keep_running` (below) kept their programs: running programs (vim, a build)
  end on closing, and the history that comes back is text only. The history
  is written only on a clean shutdown; the layout (windows, tabs, splits,
  directories) is also kept up to date on disk while bateri runs, without
  the history, so after a crash or a power cut the windows come back under
  every `keep_running` value: with their programs where they were kept, with
  new shells where nothing kept them. After a crash a kept program comes back
  with its screen, its history and the blocks of its commands as they were at
  the crash.
- **Updates are the exception**: on "Install and Relaunch" the shells and the
  running programs — vim, `npm run dev`, a session over ssh — **do not die**,
  they keep running in their terminals and the new version shows them again
  with their screens; the history is not written to disk on this path, the
  terminals keep it. This holds under every `restore_windows` value, `"off"`
  included: whether programs live on is `keep_running`'s to say, and every
  value of it covers updates. While a file transfer or a password prompt is in
  progress, the relaunch waits for them to finish ("Update waits for N
  transfers" on the status line; ⌘. cancels the transfer and lets the update
  proceed). A pane whose terminal is no longer there — its program ended while
  bateri was closed — comes back with a new shell, under its history with
  `"all"`, alone with `"layout"` (and with `"off"`, in the windows kept
  terminals are shown in; with no kept terminal `"off"` opens one empty window). A pane
  that showed a terminal on a server which is no longer kept says so in a dim
  line under its history.
- **A pane in ssh whose terminal did not survive** (the terminal was ended
  with bateri, or kablo could not be had for the tab) comes back with a local
  shell in its old local directory, and the connection's line (such as `ssh
  prod`) waits on the input line **ready but not run**: ⏎ connects. It does not
  connect by itself — after an update you do not want every pane asking for a
  password at the same time, or a production server being connected to without
  you touching it. A plain `ssh` that was running in a terminal that is kept
  is still running, and is shown again as it was.
- The saved state is under
  `~/Library/Application Support/bateri/session/dev.bateri.bateri/` (the
  directory is yours only, the files are `0600`) and is deleted as soon as it
  is read at launch. The history sits there as **plain text** — including a
  token or a password printed on screen — and the directory is in a place Time
  Machine backs up; a copy backed up while bateri was closed stays there. If
  you do not want that, use `"layout"`.
- If two copies of bateri are open at the same time, only the first one saves
  and restores.
- Holding **⇧** while bateri opens skips all of this: one empty window opens
  and nothing saved is read. When terminals are kept and waiting (`keep_running`,
  an update), that session is not saved either, so they and their windows come
  back at the next launch; otherwise from then on this session is the one that
  gets saved.
- If a launch crashes while it brings terminals back, hold ⇧ at the next one to
  get one empty window; the terminals are left as they are for a later launch.

`keep_running` says when the programs running in bateri — vim, `npm run
dev`, a session over ssh — outlive it. Each value includes the ones before
it:

- `"update"` keeps them only across "Install and Relaunch" (above); ⌘Q, a
  crash and a forced quit end them.
- `"crash"` (the default) also keeps them when bateri crashes or is forced to
  quit (Activity Monitor, `kill -9`): they keep running without a window and
  the next bateri takes them back into their windows, the same processes,
  with the screen and the history as they were at the crash and whatever the
  programs printed while bateri was closed below. ⌘Q still ends them, after
  the usual question. A full-screen program (vim, htop) is made to redraw
  at once when its terminal is shown again, so the screen is its own.
- `"quit"` also keeps them when you quit with ⌘Q, which then asks nothing:
  the programs run on with no window until bateri opens again, and then they
  come back with their screens. So that they are not forgotten, a quit that
  leaves a program running (not an idle shell) shows a macOS notification a
  moment after bateri is gone, naming them ("“vim” and “npm” keep running in
  the background…"); clicking it opens bateri, which brings them back. The
  notification needs permission, asked when you choose `"quit"` (or at the
  first launch that finds it); without it the reminder is the line under the
  setting in Settings. There is no notification when the Mac logs out or
  restarts — the programs end with it.
- With `"quit"`, holding ⌥ turns bateri ▸ Quit bateri into **Quit and End
  Programs** (⌥⌘Q): the quit that ends the programs, after the usual
  question (`confirm_close`), as ⌘Q does under the other values.
- A terminal on a server (an `ssh` to a server kablo is on, below) is a program
  like the others for this setting, and the quit's question counts the program
  in front of it ("“npm on rasp” is still running") only when the quit ends it.
  A lost connection and an update never end it; `"update"` ends it after a
  crash, at the next launch; `"crash"` and `"quit"` leave it running through a
  crash; ⌘Q ends it except under `"quit"`, and ⌥⌘Q always does. A server that
  cannot be reached when the terminal is to end is asked at the next
  connection to it.
- If bateri is not opened again, kept programs run until they finish, or
  until you log out or restart the Mac. While bateri is closed their output is
  still read, so a server that logs does not stall — a program that prints
  without end keeps using the CPU, and past a limit the oldest output is
  dropped (the screen then comes back from the terminal's own picture of it,
  with `scrollback` lines of history, and the blocks of older commands come back
  as plain text).
- Under every value, closing a pane, a tab or a window (⌘W, the red button)
  and typing `exit` end the programs as before — except a program on a server
  that you answer *Leave Running* to, and a terminal on a server that another
  of your Macs took — and restarting the Mac or logging out ends them.
- Every tab's shell runs in a terminal that kablo keeps on this Mac — kablo is
  bateri's companion program (one file under `~/.local/share/bateri/kablo/`, put there
  by bateri; nothing is installed system-wide and nothing needs root) — and
  bateri shows it. The terminals are what outlive bateri; no helper process of
  bateri's own is involved. A terminal costs memory in kablo for as long as it
  lives: its history is at most the last `scrollback` lines. Clearing the
  screen or the scrollback (⌘K, ⌥⌘K) forgets the history there too, so what you
  cleared does not come back after an update. A tab for which kablo cannot be had (the file cannot be
  written or does not start) is an ordinary terminal: it ends with bateri, and
  the quit asks about it as usual.
- A change applies when you save, without restarting bateri: the value in
  force when bateri quits — or, after a crash, when the next one starts —
  decides what becomes of the terminals.
- In Settings it is General ▸ "Keep programs running:" — Only during
  updates, Also after a crash, Also after quitting.

The section can also be written inline: `terminal = { scrollback = 5000 }`.
`[[terminal]]` (an array of sections) does not count as a section and gives a
warning.

### `[appearance]`

```toml
[appearance]
theme = "system"
light_theme = "bateri-light"
dark_theme = "bateri"
content_edge = "fade"
minimum_contrast = 3.0
dim_unfocused_splits = false
focus_frame = false
split_style = "cards"
tab_details = "smart"
minimized_panes = "strip"
resize_in_steps = false
tab_icons = true
tab_icon_colors = "theme"
tab_running = "tail"
tab_position = "top"
```

| key | type | default | meaning |
|---|---|---|---|
| `theme` | `"system"` or a theme name | `"system"` | the color theme to use |
| `light_theme` | theme name | `"bateri-light"` | the light appearance's theme while `theme = "system"` |
| `dark_theme` | theme name | `"bateri"` | the dark appearance's theme while `theme = "system"` |
| `content_edge` | `"fade"` \| `"line"` \| `"cut"` | `"fade"` | what the text does where it meets the tab bar, or the frame of a split pane |
| `minimum_contrast` | decimal, `1.0`–`21.0` | `3.0` | the least contrast ratio a program's text keeps against its background; `1` turns it off |
| `dim_unfocused_splits` | `true` \| `false` | `false` | dim the panes of a split tab that don't have the focus |
| `focus_frame` | `true` \| `false` | `false` | a 2 pt line in the accent round the focused pane of a split tab |
| `split_style` | `"cards"` \| `"lines"` | `"cards"` | how a tab sets its panes apart: cards on a ground, one pane's too, or panes divided by a line |
| `tab_details` | `"off"` \| `"smart"` \| `"always"` | `"smart"` | what a row of the side column says beyond its name: folder and branch (or server) and what a program asks |
| `minimized_panes` | `"strip"` \| `"top_right"` | `"strip"` | where the capsules of minimized floating panes stand: in a row of their own under the splits, which slide up to make room, or over the tab's top right corner under the first pane's bar |
| `resize_in_steps` | `true` \| `false` | `false` | resize a window a whole cell at a time while its edge is dragged |
| `tab_icons` | `true` \| `false` | `true` | show the program a tab runs as an icon on a tile before its title |
| `tab_icon_colors` | `"theme"` \| `"brand"` | `"theme"` | whether the icon uses the theme's colors only, or keeps the program's own color where it has one |
| `tab_running` | `"tail"` \| `"tail_ring"` \| `"breathe"` | `"tail"` | how a tab says a command runs, in the line round its icon: a fading tail going round, the same over a faint standing line, or the whole line fading in and out |
| `tab_position` | `"top"` \| `"side"` | `"top"` | where a window's tabs sit: a bar along the top, or a column at the left edge |

- `theme = "system"` leaves the theme to the macOS appearance: `light_theme`
  in light, `dark_theme` in dark. When the appearance changes, the theme
  changes at once.
- `theme = "{name}"` is a fixed theme independent of the appearance;
  `light_theme` and `dark_theme` are not read meanwhile but stay in place —
  going back to `"system"` brings the pair back.
- `"system"` is not a theme name: `themes/system.toml` cannot be chosen, and
  `light_theme`/`dark_theme` do not accept this value (they fall back to their
  own default and give a warning).
- A name is first looked up as `~/.config/bateri/themes/{name}.toml`,
  otherwise among the built-in themes: bateri's own `bateri` and
  `ultraviolet` (dark), `bateri-light` and `linen` (light), and the [adapted
  palettes](#adapted-palettes) (`catppuccin-mocha`, `nord`, …).
- A file with the same name **shadows** the built-in theme: a user who writes
  `themes/bateri.toml` sees their own file, not the built-in `bateri`.
- A name found nowhere falls back to the built-in theme matching the
  appearance (`bateri` in dark, `bateri-light` in light) and gives a warning;
  both at launch and when the appearance changes.
- An empty name or a name containing `/` (`"../x"`) is not accepted; it falls
  back to the key's default and gives a warning: themes are not read from
  outside the `themes/` directory.
- `content_edge = "fade"` keeps a strip at the top of every pane at least as
  tall as the left margin: a line scrolling up thins out in it instead of
  being cut through its letters, and lines from your history fade into it.
  The first line of a screen at rest always stands below the strip, fully
  readable; full screen programs such as vim leave it empty. At the window
  heights whose leftover is shorter than the margin, the pane shows one line
  fewer than with the other two values.
- `content_edge = "line"` cuts the text at the top as `"cut"` does, under a
  one-pixel line in the color of the split panes' frames, along the top of the
  window's panes (a split pane's own frame is that line). The line is drawn only
  where the panes meet the tab bar's edge: with `split_style = "lines"` and the
  tabs at the top. With panes as cards (`split_style = "cards"`, the default)
  or the tabs at the side it draws nothing, and `"line"` cuts the text as
  `"cut"` does; the settings window says so under the choice.
- `content_edge = "cut"` cuts the text where the pane ends, through a letter
  if it falls so — every line the height allows.
- Changing the value applies at once; between `"fade"` and the other two the
  panes may gain or lose a line, which the program running in them sees as a
  resize.
- `minimum_contrast` is a WCAG 2 contrast ratio. Text a program colors closer
  to its background than that — the white text of a program set up for a
  dark terminal, shown on a light theme, or `\e[37m` white on `bateri-light`
  (1.8:1) — is drawn darker or lighter until it reaches the ratio. This works
  on any color a program uses, including colors it gives directly
  (`\e[38;2;255;255;255m`) that no theme value reaches.
- Only the text moves: the background a program painted keeps its color, so a
  `\e[47m` bar stays light gray and the text on it is what changes. Dark text
  gets darker and light text lighter; text crosses to the other side only when
  its own side cannot reach the ratio — white on a light theme has nothing
  lighter to go to, so it becomes the gray that reads. Selected text is
  measured against the selection's color, and text inside a search match
  (⌘F) against the match's highlight.
- Box drawing, block, Braille and Powerline characters are left as they are:
  programs draw pictures and borders with them, and a half-block image or a
  faint indent guide would get seams or turn loud.
- It applies to the screen, to the history above it and to the command line
  in the dock. bateri's own text — the dock's bottom line, the tab bar — is
  in the theme's colors and is not changed, and neither is the answer to a
  program asking for the theme's colors (OSC 10/11).
- `3.0` lifts what cannot be read and leaves alone the colors the built-in
  themes chose: their light themes' colored bright tones stand at 3.5–4.2.
  `4.5` and `7.0` are WCAG's stricter levels for small text and also repaint
  some of a theme's own colors. `1.0` turns it off. A change applies at once.
- A program with a light theme of its own still looks best in it; many pick
  it by themselves from the background bateri reports (OSC 11) when their
  theme is set to automatic.
- Under `split_style = "cards"` every tab's panes are cards on a ground of
  their own, a tab with one pane too (a flat tone drawn from the theme, see
  [Themes](#themes)): an 8 pt gap round and between them, none under the tab
  bar and none beside the side column, corners rounded with the window's. No line
  draws a card: its top edge catches a light, a dark theme's card has a faint
  sheen under its top, and its shadow is tucked under its foot. The focused
  card stands nearer — a deeper shadow, and on a dark theme a warm light.
  Nothing is dimmed, so every pane reads at once. Every pane has a header
  over it, part of its card — a tab's only pane and a zoomed one too: the
  program's mark (a dot on its corner says what the pane reports), the
  pane's title — the focused pane's in full ink — and, under the pointer,
  Split Right, Split Down, Open in New Tab (beside other panes) and Close
  Split; a click on the header gives the pane the keyboard, and a drag on it
  carries the pane. Over a program's view the header says what the view is:
  the program's icon, where it runs, its name and the view's title, and
  Quit ⌃C. Going from one pane to two
  (and back) slides the panes into place in a fifth of a second — at once
  with Reduce Motion — and the program in each pane is resized once, not on
  every frame. A zoomed pane (Shift Cmd Return) is a card on its own, like a
  tab's only pane.
- `split_style = "lines"` lets the panes touch instead, with a one-pixel line
  in the divider's color between them, square corners and the plain
  background — the most room for text. The focused pane is then told by its
  cursor alone, or also by `dim_unfocused_splits` or `focus_frame`. It
  applies at once.
- `focus_frame = true` draws a 2 pt line in the theme's `accent` round the
  focused pane of a split tab, under either style (along the window's corner
  where a lined pane meets it); a tab with one pane has none. Off by default:
  a card standing nearer and the cursor tell the focused pane. Where the
  accent is too faint on the background, the line is drawn a little darker or
  lighter so it reads (see [Themes](#themes)).
- A tab's chip shows which program runs in it, before its title: Claude Code,
  Codex, OpenCode, Antigravity, Gemini CLI, Pi, Herdr, Cursor CLI, Copilot
  CLI, Qwen Code and Kimi CLI by their own marks, and a shell, a remote
  session, an editor, a language shell, a database client, a container tool, a
  monitor, a git tool, a task, a pager, a file manager and a root shell by
  marks bateri draws. The mark stands on a tile, like an application's icon,
  in its kind's color; while a command runs a line runs round the tile's edge,
  and a question, a tick, a dot or an arrow sits on its corner for a tab that
  waits, finished, failed or transfers. A tab of several panes shows a deck:
  the focused pane's program on the front tile, and a smaller tile behind it
  for each other pane, up to two, the front ones turned a little more than the
  ones behind. A badge grows from small onto the tile's corner, with a little
  spring, and shrinks away when it goes; one badge turning into another keeps
  its circle, and the line round a running tile fades in and out. A tick or a
  dot stays for 0.6 s after you look at the tab, then goes. A tab that
  transfers files fills its own ground from the left as the transfer goes; a
  transfer that ends while the tab is away leaves a tick or a dot on it, like
  a command's end. Hovering over a tab opens a summary card; for a split tab
  it holds a map of the panes, each in its place with its program's mark, its
  name and what it is doing, the focused one outlined — a press on a pane
  selects that tab and focuses that pane. With Reduce Motion on, the badges
  and the running line only fade. `tab_icons = false` shows no icon, only the
  small indicator a tab had before icons. `tab_icon_colors = "brand"` lets
  Claude Code, Antigravity, Gemini CLI and Qwen Code keep their own colors as
  the tile's ground; the others and the marks bateri draws stay in the
  theme's. Both apply at once, and the Show All Tabs list wears the same
  icons. In a terminal that a server keeps, the icon is of the program the
  server says is in front (Claude Code, vim, npm…); the server's shell at its
  prompt keeps the server's mark.
- `dim_unfocused_splits = true` brings back the veil over the panes that
  don't have the focus: the theme's background at 30% over their text, as
  other terminals do. It applies at once.
- The text keeps the dock's margins on both sides. A window's width is
  rarely a whole number of columns, so what is left under a column — up to
  one cell — sits after the last column, inside the right margin, and the
  top's strip grows by what is left under a row. `resize_in_steps = true`
  resizes the window a whole cell at a time while you drag its edge, as
  Terminal does: a tab with one pane then has the same margin on both sides
  and the strip at its top its least height, and the window snaps to that
  size as soon as you turn it on. It does not reach a split tab, full
  screen, a window tiled or filled by macOS, or the moment after ⌘+ or ⌘−:
  those keep the leftover inside the margin until the next drag.
- `tab_position = "top"` keeps the tabs in a bar in the title row. `"side"`
  puts them in a column 200 pt wide down the window's left edge, as tall as
  the window: the title row goes, the traffic lights sit at the head of the
  column and the panes start at the window's top. A row is a tab's chip stood
  upright — its icon, its title, an × on the right when the pointer is over it
  (⌘1–9 takes the place while ⌘ is held), a marked remote host's mark as a
  stripe at the left edge — and the same tick, dot, transfer fill and summary
  card, the card opening to the right of the row. The column's head holds,
  beside the traffic lights, the sidebar button and, at its right end, New
  Tab — plain glyphs that take a face only under the pointer — and the ⚠ of a
  settings problem stands in the column's bottom-left corner; a list longer
  than the window scrolls and fades at its ends, and Show All Tabs (⇧⌘\)
  opens its menu at the head of the list (the column has no button for it).
  The column is 184 pt wide at the least; the sidebar button, View ▸ **Hide
  Sidebar** or ⌃⌘S hides it, and the window's title row then holds the
  sidebar button, the tab's name in the middle and `+` on the right. While it
  hides, a question, a failure or an unseen finish in another tab shows as
  the tab's badge on the sidebar button's corner. The eye beside New Tab, View
  ▸ **Show Activity** or ⇧⌘A narrows the column to the tabs whose programs
  report what they do (Claude Code and the like), resting ones too: a line per
  program — its name and, under it, *Running · 4m*, *Asking*, *Finished*,
  *Failed* or *Idle* — and a tab with two programs shows two lines on one
  face. A click on a line goes to that program's pane, and ⌘1–9 count the
  programs, not the tabs. While a program asks, a command fails or one
  finishes unseen, counts stand at the end of the list — *2 Asking*, *1
  Failed*, *3 Finished*, at the column's foot when the list is long: a click
  goes to the tab that has waited longest, and the next at the next click;
  Window ▸ **Go to Waiting Tab** does the same (no key of its own; `[keys]`
  can give it one). A question counts until it is answered, a failure or a
  finish until you look at its tab. `tab_details` (View ▸ **Tab Details**, a right
  click on the column's empty part) adds under a program's line where it
  stands — the folder and the git branch, or the server — and, while it asks
  for permission, what it asks, cut at two lines: `"smart"` in Activity only,
  `"always"` in the plain list too, `"off"` nowhere. Each window keeps its own choices, and a restored
  session brings them back. The window
  moves by the column's empty space and beside the traffic lights, and a press
  on a pane's top line selects text as anywhere else. Rows are dragged as the
  tabs of the bar are: drag one to reorder, out of the column to tear it off
  into a window of its own, onto another window's column or bar to move it
  there. A pane carried by its header and dropped on a row joins that tab;
  dropped between two rows it opens a new tab. One place for every window; it applies
  at once, and `"top"` brings the bar back as it was. Under
  `split_style = "cards"` every tab's cards and the column stand on the ground
  together and the first card keeps its 8 pt from the column like its other
  sides; under `"lines"` the panes are set off from the column by a thin line
  in the divider's color.

### `[font]`

```toml
[font]
family = "Menlo"
size = 13
line_height = 0.9
letter_spacing = 1.0
smoothing = false
```

| key | type | default | meaning |
|---|---|---|---|
| `family` | text | none (JetBrains Mono) | font family |
| `size` | number, greater than `0` | `13` | size in points |
| `line_height` | number, `0.5` – `2` | `1.0` | line spacing multiplier |
| `letter_spacing` | number, `0.5` – `2` | `1.0` | letter spacing multiplier |
| `smoothing` | `true` or `false` | `false` | thicken the text the way macOS does (macOS only) |
| `features` | tables of `tag = true\|false`, one per family | none | OpenType feature choices |

- `family` is a **family name**, the name shown in Font Book (`"JetBrains
  Mono"`, `"Menlo"`); case does not matter. The PostScript name of a single
  face (`"Menlo-Regular"`) does not count as a family and gives a "not found"
  warning.
- If the family is not on the machine, the default font is used and the title
  bar says so: `font "Hack" not found; using JetBrains Mono`. Fixing the name and
  saving changes the font and clears the warning.
- **Nine fonts come with bateri:** JetBrains Mono, Fira Code, Cascadia Code,
  Monaspace Neon, Geist Mono, Maple Mono, IBM Plex Mono, Obel Mono and Kode
  Mono. They
  are loaded for bateri alone when it starts: they are in the Font list and
  `family = "Fira Code"` works on a Mac that has never had it installed, but
  they do not show up in Font Book or in any other app. **A copy you installed
  yourself comes first** — if a family of the same name is already on the Mac,
  bateri does not load its own and yours is what opens, with its version and
  its rules. Fira Code and Kode Mono have no italic design, so italic text in
  them is drawn in their regular face. Each family's license text lies beside its font files in
  the app, `bateri.app/Contents/Resources/fonts/`. A symbol font ships with
  them too; it is not in the list and is not meant to be chosen.
- **The default font is JetBrains Mono**, which comes with the app: with no
  `family` (or `family = ""`) that is what opens, and no warning is given. It
  is the font whose ligatures, `->` and `!=`, you see without choosing
  anything. Writing `family = "Menlo"` (or any family) changes it and nothing
  else; a file that already says so is untouched. Where the app's own fonts are
  not there — a copy of bateri run from a source tree without them — the
  default is the system's two-link chain instead: SF Mono, otherwise Menlo
  (SF Mono comes with Xcode and is not on every machine, so it gives no
  warning when it is missing).
- A family that is not monospaced (`"Helvetica"`) is **not rejected**, it
  gives a warning: `font "Helvetica" is not monospaced; text may not line up`.
  The cell width comes from the space character; letters wider than that are
  clipped to the cell. A font counts as monospaced when macOS flags it so or
  when the font itself says every glyph has the same width and has outlines of
  its own (a bitmap-only font does not count): that is how a monospaced font
  macOS does not flag, such as Obel Mono, is listed and opens without a
  warning.
- **A character the chosen font lacks comes from the system.** It is drawn
  from macOS's own font chain; you do not need to change your font or define
  a fallback list. The measure is the character's **ink**, what it actually
  paints: a glyph that fits its cell is drawn whole, a two-column character
  (`漢`, emoji) is drawn across its two cells, and one that is a little too
  large is drawn **shrunk** just enough to fit — an emoji in a single column
  comes out small rather than as a box. Past 2.2 times it would shrink to a
  dot, so it **stays a box**. This is deliberate: a half-drawn glyph would be
  a silent corruption; a box is a visible gap, that is, it tells you what
  could not be drawn.
- **Symbols come with the app too.** A character of the private use area that
  the chosen font lacks — the git branch `U+E0A0`, a folder, the powerline
  separators, the Material Design icons above `U+F0000` — is drawn from the
  Symbols Nerd Font Mono that comes with bateri, in one cell, whichever font
  you chose; it is tried before the system's chain, passes the same fit test
  and, where it has no glyph, the system's chain goes on as before. A font that
  carries these symbols itself (a Nerd Font) is never asked to give way: its
  own are drawn.
- The measure is the ink and not the **advance**, in both directions: a glyph
  that advances wider than the cell but paints inside it is drawn (the `⏺`
  some programs mark their steps with is one), and a glyph that advances
  narrow but paints wide is shrunk to fit or left a box, never clipped at the
  cell's edge.
  The promise is "a box, the whole glyph, or the glyph shrunk just enough to
  fit". The fit is measured across the cell; no character that passes it in
  today's font chain overflows the cell from top to bottom.
- **Box drawing, block and Braille characters are outside this**
  (`─ │ ┌ █ ▀ ▄ ⠋`): bateri draws them itself from the cell's measurements
  and never asks a font. A font's own glyph does not fill the cell
  completely, which would leave a thin strip between two blocks stacked on
  top of each other; drawn by bateri they join, and a spinner's Braille dots
  are never a box. The three diagonals (`╱ ╲ ╳`) are the exception: they come
  from the font.
- `family = ""`, or the key being absent, means the default font and gives no
  warning.
- **`smoothing = true` draws the text heavier**, the way macOS thickens it in
  Terminal.app. It is **off** by default, which is the outline's own weight.
  The setting is in Settings ▸ Font (Bolder text) and in
  the command palette (Bolder Text, a switch). It applies to the terminal's
  text — the grid, the history, the input line — and to the text bateri draws
  for its own views; colour glyphs (emoji) are drawn the same either way. The
  strokes get thicker inside the same cell, so a wide letter (`m`, `W`) keeps
  its place. **macOS only**: the Linux build reads the value and draws as
  before. A value that is not `true` or `false` falls back to the previous
  value and the title bar says so.
- `[font.features."Family"]` holds the OpenType feature choices of one family,
  one `tag = true` or `tag = false` line each (`ss01`, `cv02`, `calt`, `zero`).
  The family is matched without regard to case and `""` is the default font. A
  choice belongs to its family because a tag does another thing in every font
  (`ss01` is the stylistic set the designer numbered first). A feature that is
  not written stays as the font ships it. A tag is four letters or digits; a
  line that is not (`ss01 = "yes"`, `toolong = true`) is ignored and the title
  bar says which. What the options do and where they are offered is under
  [Font options](#font-options-ligatures-alternate-letters-and-hiding-secrets).
- `size` can be an integer or a decimal (`13`, `13.5`). Zero, a negative
  value, `nan`, `inf` or a non-number falls back to the default (`13` at
  launch, the current size when saving) and gives a warning.
- The size is multiplied by the screen's scale and **silently** clamped to the
  4–144 range: on a Retina screen (2×) the effective size you can write is
  2–72, on a normal screen 4–144; a value outside is drawn as the nearest
  limit. There is no warning, because the same value could be inside the limit
  on one screen and outside on another as the window moves between screens.
- `line_height` gives the line spacing **as a multiple of the font's own
  spacing**: `1.0` is exactly the spacing the font asks for, `1.4` is airy.
  The extra space is distributed **equally** above and below the line, so
  letters stay in the middle of the cell; the underline and strikethrough move
  down with them.
- **Below `1` the rows tighten, letters are not cut**: a letter is still drawn
  at the font's own size and the part that does not fit **overflows** onto the
  neighbouring row (as in iTerm2). The accents of `É Å Ñ` may touch the row
  above, the tails of `g j y` the row below. The lower limit is `0.5`; below
  that the overlap becomes unreadable. The upper limit is `2`, because as the
  cell grows, the number of characters that fit in the glyph atlas drops (the
  same budget as in the item below). A value outside the range falls back to
  the default and gives a warning.
- The overflow stays **within the same surface**: in the input line at the
  bottom of the window a letter overflows up to the top of the input area and
  does not leave it; at the edge of the window it is cut. Box and block lines
  (`─ │ █`) still fill the tightened cell from edge to edge, so the lines of
  `tree` stay joined.
- Line spacing applies **when you save**, like the font size; Cmd +/− changes
  the size, the multiplier stays where it is and scales with the new size.
- `letter_spacing` is the **horizontal twin** of `line_height`: it gives the
  cell width as a multiple of the font's own advance. `1.0` is the font's
  spacing, `1.2` opens the columns a little. The letter's size does not
  change; it sits **in the middle of the widened cell**; the columns open up.
  Since box and block lines (`─ │ █`) fill the cell from edge to edge, they
  stay joined in a wide cell too, a two-column character (`中`, emoji) sits in
  the middle of its two columns, and the context line at the bottom of the
  window opens up by the same ratio.
- **Below `1` the columns tighten, letters are not cut**: a letter keeps its
  size and the edges of wide letters such as `M` and `W` overflow onto the
  neighbouring column. The lower limit is `0.5`, the same as line spacing. The
  upper limit is `2`, the same atlas budget as line spacing; even with both
  multipliers at the top, the atlas holds all line and block characters. A
  value outside the range or a non-number falls back to the default (the
  current value when saving) and gives a warning.
- **Known limit:** at a very narrow letter spacing (below about `0.7`), a
  two-column character (`中`, emoji) is drawn **shrunk** instead of
  overflowing, because the box a character coming from the system has to fit
  in narrows along with the two columns.
- Letter spacing also applies **when you save**: the number of columns is
  recalculated and the shell receives the new size. Cmd +/− carries the
  multiplier, so at the new size the letters stay open by the same ratio.
- The font changes the moment you save: the window size stays the same, the
  number of columns and rows is recalculated for the new cell, and the shell
  and the program inside it (vim, less) receive the new size as if the window
  had been resized; long lines are rewrapped.
- In a family without bold and italic faces, that text is drawn with the
  regular face; this gives no warning (a line goes to standard error).
- **A program's view is set in the same font.** A program can show a web page in
  a pane; a page that uses the font the terminal gives it, rather than naming its
  own, gets `family`, and JetBrains Mono when there is none, as the grid does.
  The fonts that come with bateri reach the page too, on a Mac that never
  installed them; a family you installed yourself is the one the page uses, as
  in the grid. A page's font follows `family` the moment you save, and a `family`
  this Mac does not have falls to JetBrains Mono in the page as it does in the
  grid. Two things differ from the grid. Fira Code's italic: a page slants its regular
  face, where the grid draws it upright. The symbol font: the page does not get
  it, so an icon of the private use area is drawn from the system's fonts there,
  or not at all. `smoothing` and the font options do not reach a web page: the
  web engine draws it. A program's native page gets both for the text it sets
  in the terminal's font (see [Font
  options](#font-options-ligatures-alternate-letters-and-hiding-secrets)).

#### Font options: ligatures, alternate letters and hiding secrets

A font can carry rules that change how text is drawn: code fonts join `->`,
`!=` and `===` into one shape (ligatures), many have alternate letters and a
slashed zero, and Obel Mono Masked draws API keys and tokens as dots. bateri
runs the font's own rules, so what you see is what the font was designed to
show; a font that carries no rules (Menlo) is drawn character by character,
exactly as before. The options work on the terminal grid, the history above
it, the input line at the bottom, the effects of typing in it and the text a
program's native page sets in the terminal's font (an editor's lines, a
table's cells). They work on macOS; the Linux build draws every font as
before.

**Where the options are.** The selected font's options are in Settings ▸
Font (the Options group), in the command palette (type the
option's name; each is a switch and Return flips it without closing the list)
and in the file. The list comes from the font's own file: Menlo offers none,
JetBrains Mono offers Ligatures, its stylistic sets and Slashed Zero, Obel Mono
Masked offers Hide Secrets and its alternate letters.

- **Ligatures** (`calt` and `liga`) is **on** unless you turn it off: the font
  ships it on. Turning it off writes `calt = false` and `liga = false` (the
  ones the font lists); turning it on removes the lines.
- **Hide Secrets** is the stylistic set the font names "Mask secrets" (`ss01` in
  Obel Mono Masked) and is **off** until you turn it on.
- The font's other stylistic sets (`ss01`–`ss20`) and character variants
  (`cv01`–`cv99`) are listed under the names the font gives them
  (`Single-story a`) and under their tag when it names none (`cv03`), then
  **Slashed Zero** (`zero`). Turning one on writes `tag = true`; turning it off
  removes the line, which is the font's own default again.
- Any other feature — `frac`, `sups`, `salt`, `onum` — is not listed, but it
  works when written by hand in the file.

**The choice belongs to the font.** `ss01` is a different thing in every font,
so the choices are kept per family, under `[font.features."Family"]` (the
family is matched without regard to case; `""` is the default font), and
changing the font does not carry a choice to it. Switching Hide Secrets on
for Obel Mono Masked and then moving to JetBrains Mono leaves the Obel Mono
Masked line where it is.

```toml
[font]
family = "Obel Mono"

[font.features."Obel Mono"]
ss01 = true      # Hide Secrets
cv02 = true      # Single-story a

[font.features."JetBrains Mono"]
calt = false     # no ligatures
```

**A tag the font does not list.** A font's engine ignores a feature the font
does not have without a word, so a misspelled tag or one copied from another
font would silently do nothing. The title bar says it instead: `font "Obel
Mono" has no feature "ss99"`, one line for each such tag (the default font
goes by its name: `font "JetBrains Mono"`), and fixing the line clears it. The check reads the
font's glyph-substitution table, so a font without one (Menlo) lists no
feature and every tag written for it is reported. It is not given for a
family that cannot be found (the warning for that comes first).

**Ligatures** are drawn as one shape across the cells they cover: `->`, `!=`,
`===` and `<!--` in JetBrains Mono. Each cell keeps its own colour, selection
and search highlight, and at a letter spacing other than `1` the shape stays
whole across the cell edges. A ligature is not formed over a line break — a
`-` at the end of a row and a `>` at the start of the next stay two characters.
**The cursor
(and the caret in the input line) opens the ligature it is on**: both cells of
`->` show as the two characters while the cursor is on either of them, and the
shape forms again when it moves away. With `calt = false` they never form.

**Hide Secrets** replaces what the font recognises as a secret (an API key
such as `sk-ant-…`, a token after `OBEL_TOKEN=`) with dots **on the screen**.
It is not a safeguard: copying, selection, the shell's history, the files and
the program's own output keep the real text, and bateri's own text — tab
titles, summary cards, the palette, notifications — is not masked. What the
terminal does:

- a key the terminal wrapped onto the next row is masked in both rows, and so
  is one that starts above the first row on screen; the text before a row is
  read for up to a few hundred characters (256 characters of context, 16
  rows), and a key that starts further back is drawn as the font draws it
  alone;
- the context ends at a line break or a change of face: a key that starts in
  bold and continues in the regular face can stay open;
- blanks at the very end of a row the terminal wrapped are not part of the
  text the next row is read with, so a key split across a wrap by a trailing
  blank can still be masked;
- the font decides what is a secret: a format it does not know is not masked.

**Known limits.** The options reach the text bateri draws in the terminal's
font. In a program's native page each line of that text is shaped on its own:
a key the page wraps onto a second line is masked only as far as the font
recognises it within each line, and a change of the options shows at once. The
page's text in the system font keeps its own look, and a web view a program
opens is drawn by the web engine, which does not get the options. A shape the cells cannot hold — a character the font draws as several
glyphs, characters the font reorders, ink that reaches outside the cells it
stands for — is drawn as the plain characters.

#### Temporary font size: Cmd +, Cmd −, Cmd 0

**View ▸ Bigger** (Cmd +), **Smaller** (Cmd −) and **Actual Size** (Cmd 0)
change the font size **temporarily**: it is not written to the file and goes
away when the app closes.

- Each press is one point; the range is 4–72. A press at the end of the range
  does nothing, so holding the key down and then going back is visible at
  once. If the `size` in the file is outside the range, presses only work
  towards the range.
- **Actual Size** goes back to the `size` in the file.
- Changing `size` in the file and saving drops the temporary difference: the
  size you wrote is what you see. Changing `family` or any other key keeps the
  difference.

### `[clipboard]`

```toml
[clipboard]
osc52 = "copy"
```

| key | type | default | meaning |
|---|---|---|---|
| `osc52` | `"copy"` or `"off"` | `"copy"` | whether a program in the terminal, or the page of a program's view, can write to the clipboard |

- **OSC 52** is the sequence a program uses to write text to the clipboard
  through the terminal. Its best-known use is vim or tmux on a machine you
  reach over ssh: text copied there arrives in this Mac's clipboard, even
  though the remote machine has no access to the clipboard. `"copy"` allows
  this, `"off"` ignores the sequence.
- **The page of a program's view** (a `.pen`'s native page) is held to the
  same setting. With `"copy"` everything it copies reaches the clipboard,
  including a Copy button that waits for the program's answer. With `"off"`
  only a copy that is **your own act** gets through: Cmd-C or Cmd-X (in a text
  field of the page, or the Edit menu), your press, or your pick of a line in
  the page's own context menu. A copy the program sends, a page's reply to a
  message of its program, a plain key (a letter, an F-key), and a command the
  page bound to a key of its own (a pen's own shortcut) are ignored: of the
  keys, only Cmd-C and Cmd-X are your word for the clipboard. That holds for the
  Paste line of a menu too: it is on only in the menu a right-click opens, and
  greyed out in a menu a key opened (Shift-F10), because a key the page chose
  is not your word to read the clipboard.
- **A web view** (a program's view that is a web page) is not covered: the
  engine lets a page write the clipboard only in answer to your own click or
  key, and `osc52` does not reach it.
- The clipboard written is the **general clipboard**, the one Cmd-C writes. If
  a program sends many copies in a row, only the last one stays in the
  clipboard.
- **There is no read direction**, and no value turns one on: a program in the
  terminal cannot read the text in your clipboard. That is why there is no
  value such as `"paste"`.
- **The cost:** while it is `"copy"`, a program running in the background
  (remote ones included) or the page of a program's view can also write to the
  clipboard and replace what you copied. If you do not want that, use `"off"`:
  your own copies keep working, a program's do not.
- The sequence's target does not matter: a sequence that writes to the
  primary selection (`p`, `s`) also writes to the general clipboard. macOS has
  a single clipboard; in vim `*` and `+` are the same clipboard here, and
  Neovim sends `*` as `p`, so the copy of a Neovim set to `clipboard=unnamed`
  over ssh arrives too. Empty text does not clear the clipboard; it is
  ignored.
- There is no size limit on a copy. While the clipboard is being written, the
  window draws no new frame; with a very large copy this may be noticeable (at
  what size has not been measured).
- An unrecognized value (`"paste"`, `"Copy"`, `true`) and `[clipboard]` not
  being a section fall to **off** and give a warning — not to the default (on)
  as the other keys do; so does a settings file that cannot be read or is
  invalid at launch (see [If something goes wrong](#if-something-goes-wrong)).
- It takes effect the moment you save; there is no need to restart the
  running program.

### `[motion]`

```toml
[motion]
cursor_motion = "spring"
reduce_motion = "system"
smooth_scroll = "on"
scroll_bounce = "off"
keypress = "fade"
erase = "recede"
dock_arrival = "ripple"
```

| key | type | default | meaning |
|---|---|---|---|
| `cursor_motion` | `"snap"`, `"ease"` or `"spring"` | `"spring"` | how the cursor travels between cells |
| `reduce_motion` | `"system"`, `"on"` or `"off"` | `"system"` | whether animations are toned down |
| `smooth_scroll` | `"on"` or `"off"` | `"on"` | whether scrolling through history is smooth or line by line |
| `scroll_bounce` | `"on"` or `"off"` | `"off"` | whether lists and text in a program's view bounce at their ends |
| `keypress` | `"off"`, `"fade"`, `"rise"`, `"pop"`, `"extrude"`, `"heat"`, `"echo"`, `"drop"`, `"ink"` or `"squeeze"` | `"fade"` | how a letter typed in the dock arrives |
| `erase` | `"off"`, `"iris"`, `"undertow"`, `"echo"`, `"bleed"`, `"unravel"`, `"recede"`, `"sublime"` or `"shatter"` | `"recede"` | how a letter deleted in the dock goes |
| `dock_arrival` | `"off"`, `"type"`, `"dust"` or `"ripple"` | `"ripple"` | how the dock of a new window or tab arrives |

- **`"spring"`** — the cursor glides to its new place on a spring and settles
  as it slows down; it does not overshoot. A long jump takes a little longer
  than a short one.
- **`"ease"`** — the glide takes a **fixed** time, whatever the distance; it
  slows down towards the end and does not overshoot.
- **`"snap"`** — no glide, the cursor appears directly in the new cell and the
  content also moves into place at once. This is the way to turn motion off
  completely: the typing and deleting effects in the dock (`keypress`,
  `erase`) and the dock's arrival (`dock_arrival`) turn off too.
- The same style also drives **the content rising**: bateri anchors the
  content to the bottom of the window, so when a new line arrives, the history
  moves up and the cursor stays on its bottom row. What moves is the whole
  grid, not the cursor.
- **It keeps gliding after the window is full.** Once the screen is full and
  old lines start being pushed into history, new lines still glide in; lines
  leaving at the top stay visible until the glide ends. With very fast output
  that brings more than a screenful of lines in one frame, there is no glide;
  the newest lines appear at once.
- **Towards an area that would stay empty, it only glides upward.** When the
  content grows (a new line, a full-screen application such as `vim`/`less`
  opening), the grid **glides** up; when the content shrinks and would leave
  an **empty** area at the top (quitting that application, `clear` on a full
  screen, deleted lines), it settles into place **at once**. The reason is
  feel: flowing upward reads as content arriving, moving down reads as it
  falling.
- **Going back down glides too, if history fills the gap.** When a
  completion list closes and your older lines take its place, what moves down
  on screen is not empty space but history **arriving** from above — there
  the grid glides back. A screen you cleared on purpose with Ctrl-L or `clear`
  is outside this case: the history does not come back, so there is nothing to
  glide there.
- **The grid moving for other reasons does not glide either:** resizing the
  window, changing the font or the size. There, what moves is not the content
  but the window itself. Scrolling through history has its own setting:
  `smooth_scroll` (below).
- It takes effect the moment you save. If a cursor is gliding at that moment,
  `"snap"` finishes it at its target, and the other two styles take over the
  glide from where it is: the cursor never teleports on any style change.
- An unrecognized value (`"sprong"`, `"Spring"`, `true`) only affects this key
  (`"spring"` at launch, the style on screen when saving) and a warning
  appears.

`reduce_motion` says whether animations are toned down:

- **`"system"`** — follows macOS's System Settings ▸ Accessibility ▸ Display ▸
  Reduce Motion. Turning that setting on and off affects bateri without a
  restart.
- **`"on"`** — tones down even while the system setting is off, **`"off"`**
  does not tone down even while it is on. Neither reads the system at all.
- When toned down, the cursor does not glide: it appears in its new cell with
  **a short fade-in** (90 ms) and leaves no trace in its old cell. What is
  toned down is the glide itself, not the cursor's visibility.
- When toned down, the content rising **does not fade, it goes into place at
  once**: the whole screen fading in on every new line would be worse than the
  motion it is trying to tone down.
- The fade-in belongs to the motion **after a pause**: at normal typing speed,
  each letter shows the cursor in its new place with a short fade-in. When
  moves come more often than the length of the fade-in — while output streams
  or when typing very fast — the cursor stays fully opaque and moves to its
  new place quietly; otherwise a flicker faster than ten times a second would
  appear (with the old behavior the cursor disappeared entirely in streaming
  output).
- A letter typed in the dock **only fades in** (`"fade"`), whatever `keypress`
  is; a deleted letter goes at once, without an effect. The same rule as the
  cursor: what is toned down is the motion, not the confirmation of what you
  typed. `keypress = "off"` stays off.
- The dock's arrival (`dock_arrival`) is reduced to **a short fade-in** (about
  a tenth of a second): the dock, the prompt mark, the folder and branch and
  the cursor fade in together, with no rise and no lines drawn from the left.
  `dock_arrival = "off"` stays off.
- `cursor_motion = "snap"` sits **above** this: Reduce Motion does not *add* a
  fade-in for a user who has already turned motion off.
- It takes effect the moment you save. If a cursor is gliding at that moment,
  it is finished at its target — the cursor does not teleport when turning it
  on or off.
- An unrecognized value (`"yes"`, `"System"`, `true`) only affects this key.

`smooth_scroll` says how scrolling through history moves:

- **`"on"`** — when scrolling with a trackpad, the screen follows your finger
  **pixel by pixel** and half a line may show at the top; when you flick, it
  slows to a stop with macOS's momentum. When you lift your finger or the
  momentum ends, the screen **settles on the nearest line** with a short
  glide, so no half line is left in a resting window. A classic mouse wheel
  goes the same distance, but a notch does not jump; it moves with a short
  glide in the style of `cursor_motion`.
- **`"off"`** — line steps: every event scrolls by whole lines, with no
  animation. The same happens with Reduce Motion on and with
  `cursor_motion = "snap"` — scrolling does not *add* animation for someone
  who has turned motion off.
- It applies only while scrolling bateri's **own history**. In full-screen
  applications such as `vim` and `less` the wheel turns into arrow keys, and
  in applications that want the mouse (Claude Code, `htop`) into wheel
  reports, and both move by whole lines as before.
- If you use a tool that smooths scrolling itself (such as Mos), you can
  choose `"off"` so the two do not stack. How it behaves with such tools has
  not been measured.
- It takes effect the moment you save.
- An unrecognized value (`"yes"`, `"On"`, `true`) only affects this key.

`scroll_bounce` says what happens at the end of a list or a text that scrolls
in a **program's view** (a file tree, an editor, a table):

- **`"off"`** — it stops at the end, as the terminal's own history does. The
  scroll bar's knob keeps its length.
- **`"on"`** — a trackpad pulls it a little past the end while your fingers
  hold it, a flick carries it a little past the end, and it springs back, as
  the lists of macOS's own windows do. While it is pulled, its scroll bar's
  knob grows shorter.
- With Reduce Motion on it stops at the end whatever this says; in the
  settings window (Motion) the row appears disabled and says why.
- The terminal's history is not affected: it always stops at its ends.
- It takes effect the moment you save, in views that are open too.
- An unrecognized value (`"yes"`, `"On"`, `true`) only affects this key.

`keypress` and `erase` say how letters arrive and go in the **dock** at the
bottom of the window — the line where you type your command:

- **`keypress`** — a letter you type:
  - **`"fade"`** — fades in place from clear to full color.
  - **`"rise"`** — slides up into place from a little below the cell, fading
    in as it slides.
  - **`"pop"`** — starts small, grows a little past its size for a moment and
    settles.
  - **`"extrude"`** — stretches out from its left edge to the right.
  - **`"heat"`** — starts in the theme's cursor color (`cursor`) and cools to
    its own color. Emoji are not tinted; they only fade in.
  - **`"echo"`** — appears in place; a faint copy of it grows outward,
    spreading and fading.
  - **`"drop"`** — falls from above the cell, bounces slightly and settles
    into place.
  - **`"ink"`** — the core of its strokes shows first, then it fills as if the
    ink spread to the edges. On emoji it is a plain fade-in.
  - **`"squeeze"`** — starts narrow horizontally and tall vertically, and
    springs open to its own proportions.
  - **`"off"`** — appears at once.

  All of them finish in the same short time (close to a quarter of a second)
  and at the end the letter sits exactly where its static form is; emoji and
  wide characters (`漢`) move as a single piece.
- **`erase`** — a letter you delete with Backspace:
  - **`"iris"`** — a round shutter closes over it towards its center.
  - **`"undertow"`** — fades as it is pulled down and towards the cursor, as
    if caught in a current.
  - **`"echo"`** — spreads outward as it grows, and fades.
  - **`"bleed"`** — its ink spreads: it fades as its edges spread and thin
    out.
  - **`"unravel"`** — splits into horizontal strips, which slide sideways one
    after another from top to bottom and come apart.
  - **`"recede"`** — fades as it shrinks in place.
  - **`"sublime"`** — drifts up as if evaporating, fading as it opens and
    disperses.
  - **`"shatter"`** — breaks into pieces; the pieces scatter, turning
    slightly, fall and fade. The same letter does not break into the same
    pieces every time it is deleted.
  - **`"off"`** — disappears at once.

  If you delete from the middle of the line, the text to the right shifts at
  once as before, and the ghost fades beneath it.
- The effect is drawn above the cursor, in the letter's own color — after
  Backspace the cursor lands exactly where the deleted letter was, and the
  effect is not lost inside it. Effects that come from above or go upward
  (`drop`, `sublime`) may cross the dock's top line for a brief moment.
- The effects are for letters typed and deleted **one at a time**: pasting, a
  line from history (↑), completion and deleting a word or a line (⌥⌫,
  Ctrl-U) happen at once.
- While the line is in the grid rather than in the dock (while a command runs,
  with `[shell] integration = "blocks"`, multi-line input), there are no
  effects.
- `cursor_motion = "snap"` turns both off; Reduce Motion reduces typing to a
  fade-in and turns deleting off (above). In the settings window (Motion) the
  overridden row appears disabled and says why — `smooth_scroll` too. Under
  Reduce Motion the Keypress row stays enabled: turning it on or off still
  makes a difference there.
- It takes effect the moment you save; an effect in progress at that moment
  ends at once.
- An unrecognized value (`"bounce"`, `"Fade"`, `1`, `"dissolve"`) only affects
  its own key (the default at launch, the effect on screen when saving) and a
  warning appears.

`dock_arrival` says how the dock — the line at the bottom of the window where
you type your command — arrives in a **new window or tab**, in the time
between the shell starting and its first prompt (the longer a shell's startup
files take, the longer that is):

- **`"off"`** — the dock is there from the start, as it always was: the
  prompt mark and the cursor stand while the shell starts and the folder and
  branch fill in with the first prompt.
- **`"type"`** — nothing shows while the shell starts. At the first prompt the
  dock rises a little (about 10 points) as it fades in, its line and the folder
  row's tone are drawn from the left, the prompt mark pops in, the folder and branch type
  themselves out letter by letter and the cursor comes last.
- **`"dust"`** — specks of dust drift around the dock while the shell starts.
  At the first prompt they are drawn left to right onto the top line, which is
  woven behind them.
- **`"ripple"`** (the default) — the top line ripples faintly while the shell
  starts. At the first prompt the prompt mark drops onto it, a ring spreads
  from where it lands and fades, and the line settles flat.

The rules are the same for all of them:

- **Nothing is shown before the shell can say where it is.** The folder and
  branch come from the shell, so they never show before the first prompt; the
  prompt mark and the cursor are held back with them.
- **The first 180 ms are quiet.** Nothing moves before then; a shell that is
  faster does not get a waiting scene. `"dust"` plays `"type"`'s arrival in
  that case, since there is no dust to gather; `"ripple"` plays its own.
- **The wait is cut at 3 seconds.** A shell that has not given its first
  prompt by then gets the arrival anyway; the folder and branch fill in without
  animation when the prompt does come. The waiting motion itself stops after
  those 3 seconds.
- **The arrival takes at most a second**, and when it is over the window is
  idle again: no frame is drawn while nothing changes.
- **Pressing a key ends it at once**, and so does leaving the window or the tab,
  a full-screen program taking the dock away, and changing this setting,
  Reduce Motion or `cursor_motion`: the dock is simply as it would have been.
- **It plays only in the window you are looking at.** A tab opened in the
  background, or a window that is not the active one when the prompt comes,
  gets the dock as it is.
- **It plays only for a shell started in that window or tab.** A window that
  restores itself at launch starts new shells and plays it; one that is carried
  across an update with its programs running does not.
- Reduce Motion reduces it to a short fade (above); `cursor_motion = "snap"`
  turns it off. In the settings window (Motion) the row appears disabled under
  `"snap"` and says why.
- The dock of an `ssh` session is not part of this: the arrival is for the
  window's own shell, once.
- It takes effect the moment you save: a scene in progress ends at once, and the
  new choice plays in windows and tabs opened afterwards.
- An unrecognized value (`"fade"`, `"Ripple"`, `true`) only affects its own key
  (the default at launch, the choice on screen when saving) and a warning
  appears.

### `[shell]`

```toml
[shell]
integration = "auto"
completion_list = true
ports = true
python_env = true
node_version = true
```

| key | type | default | meaning |
|---|---|---|---|
| `integration` | `"auto"`, `"blocks"` or `"off"` | `"auto"` | whether to set up integration in the shell, and how much |
| `completion_list` | `true` or `false` | `true` | whether Tab's matches open in a [list at the cursor](#completion-list) |
| `ports` | `true` or `false` | `true` | whether the dock shows the ports the tab's programs listen on |
| `python_env` | `true` or `false` | `true` | whether the dock's bottom line starts with the active Python environment |
| `node_version` | `true` or `false` | `true` | whether the dock's bottom line shows the Node version in a Node project |

> **Retired key:** `[shell] prompt` is no longer read; `integration =
> "blocks"` replaced it. Leaving it in your file is harmless (no key is ever
> deleted) but you will see a warning — the reason is in [Getting your prompt
> back](#getting-your-prompt-back).

Integration lets the shell tell the terminal "the prompt started here, the
command ran here, it ended with this code". Today it exists for **zsh**,
**fish** and **bash** 4.4 or newer; in another shell, or an older bash, `"auto"`
does nothing either and the terminal works as it is.

- **`"auto"` (the default)** — if the shell is zsh, `ZDOTDIR` points to
  bateri's own directory. The files in that directory load **your** startup
  files, put `ZDOTDIR` back to its original value (or unset it) and add the
  marks to the shell's own hooks. Your command history (`HISTFILE`) also stays
  in its own directory. The **dock** opens too: the line you type moves to
  the bottom of the window and bateri draws the prompt.
- **fish** gets the same: the command blocks, the stripe, the duration
  counter, the working directory, the `ssh` integration and the dock. bateri's
  directory is put at the front of `XDG_DATA_DIRS`, where fish reads
  `vendor_conf.d` from, and the file in it takes the entry out of the variable
  again before your `config.fish` runs; nothing is written to your fish files.
  fish does not hand the terminal its line, so the dock reads the line fish
  *draws* — your typing in fish's own colors, its gray suggestion apart from
  what you typed — and bateri draws the prompt: your `fish_prompt`,
  `fish_right_prompt` and `fish_mode_prompt` are not shown (see [Getting your
  prompt back](#getting-your-prompt-back)), and one you define later is taken
  back at the next prompt. A `ssh` function of your own is left alone. What
  differs from zsh:
  - clicking in the dock moves the caret there when your fish is 4.1 or newer
    (those versions take a mouse click on the command line; with an older fish
    a click only selects). It is fish that moves the caret, so a click on the
    gray suggestion lands at the end of what you typed and does not accept it;
  - selecting text in the dock and then typing does not replace it (the
    selection drops and the key goes to fish);
  - a multi-line command with the caret on one of its upper lines shows the
    lines below the caret on the grid, not in the dock; with the caret on the
    last line (the usual case while typing) all of it is in the dock;
  - the history pager (Ctrl-R) is drawn by fish on the grid, above the dock,
    and the dock holds the line fish is previewing and the `search:` field
    under it; with `completion_list = false` Tab's matches are drawn there too;
  - `fish --no-config` reads no `vendor_conf.d`, so it gets no marks and no
    dock — the line you type stays in the grid.
- **bash** (4.4 or newer) gets the same: the command blocks, the stripe, the
  duration counter, the working directory, the `ssh` integration and the dock.
  bateri starts bash as a login shell in POSIX mode with `ENV` naming its own
  file; that file leaves POSIX mode and reads your login files itself, in
  bash's order (`/etc/profile`, then the first of `~/.bash_profile`,
  `~/.bash_login` and `~/.profile`), so `logout` and `~/.bash_logout` work,
  your history stays in `~/.bash_history`, and nothing is written to your
  bash files. Its hooks are put in after your files have run, so a prompt
  theme that rewrites `PS1` or `PROMPT_COMMAND` at startup does not take them
  away; one that is re-sourced later in the session (`source ~/.bashrc` typed
  by hand) can, and the marks stop until the next tab.
  bash does not hand the terminal its line, so the dock reads the line bash
  *draws* — what you type, in the colors your terminal uses — and bateri
  draws the prompt: your `PS1` and `PS2` are not shown (see [Getting your
  prompt back](#getting-your-prompt-back)), and a theme that sets `PS1` again
  at every prompt is taken back at the next one. A `ssh` function or alias of
  your own is left alone. What differs from zsh:
  - clicking in the dock moves the caret there, and selecting text and then
    typing or pressing delete replaces or removes it, as in zsh;
  - bash has no suggestions, so the dock shows only what you typed;
  - a command that continues on a second line (an open quote, a trailing
    `\`) shows all its lines in the dock, but the dock does not edit it:
    a click does nothing there and the keys go to bash as you type them;
  - in vi mode (`set -o vi`) a click in the dock moves the caret in both
    modes, but deleting a selection works only in insert mode;
  - while Ctrl-R searches the history the dock shows bash's own search line
    with its first two characters cut off, and goes back to your line when the
    search ends;
  - Ctrl-C leaves the line you had typed on the grid with `^C` after it, as
    bash does in any terminal.
  **macOS's own `/bin/bash` is version 3.2 and is left exactly as it is** —
  no marks, no dock, no change in how it starts. To have them, install a newer
  bash (for example `brew install bash`) and make it your login shell.
- **`"blocks"`** — the same setup, but **the input line stays yours**: the
  dock does not open, the line you type stays in the grid, and your prompt
  (p10k, starship, a `PS1` or `fish_prompt` you wrote by hand) shows as it is.
  Command blocks, marks and colors keep working.
- **`"off"`** — nothing is set up.
- **Your files are not written.** Not a single line is added to `.zshrc` or
  any other rc file; integration is just an environment variable, so turning
  it off leaves no trace.
- **Real** OSC 133 marks set up by another tool are read even while it is
  `"off"`: the key means "do not set up the wrapper", not "ignore the marks".
- When you move to a remote machine over a plain SSH, our script is not there and
  the marks do not come. This is not a fault; the terminal works in its usual
  state. A terminal the server keeps (see [Remote shell
  integration](#remote-shell-integration)) is set up by a script of ours on the
  server, and this key's choice goes with it: with `"blocks"` or `"off"` the
  server's shell keeps its own line and prompt.

**This key does not apply when you save, as the other keys do** — it is the
one exception. Integration is set up when the shell **starts**, and by the
time you save the file, the shell has already started: the value takes effect
**in the next session**, and the open window is not affected.

If the app does not open (if the window closes at once because of a broken
shell configuration), you can turn the key off **by hand**; you do not need
bateri at all. Start from another terminal.

Since integration is on by default, your settings file **may not exist at
all** — if you have never changed anything from the settings window and never
pressed Open settings.toml, it does not. Handle that case first; if the file
does not exist, a single command is enough and you do not need to read the
rest:

```sh
mkdir -p ~/.config/bateri
[ -e ~/.config/bateri/settings.toml ] || printf '[shell]\nintegration = "off"\n' \
  > ~/.config/bateri/settings.toml
```

If the file already exists, open it:

```sh
open -e ~/.config/bateri/settings.toml
```

If there is a `[shell]` section, set its `integration` line to `"off"`;
otherwise add two lines at the end of the file:

```toml
[shell]
integration = "off"
```

Do not write the section **twice**: TOML does not accept a repeated section
and the whole file becomes unreadable (the title bar says so).

- An unrecognized value (`"on"`, `"Auto"`, `false`) only affects this key
  (`"auto"` at launch) and a warning appears.

##### Getting your prompt back

Since the default is `"auto"`, anyone with a prompt set up **cannot see it**
after updating: `"auto"` hands the prompt over to the terminal and moves the
line you type into the dock. In fish that is `fish_prompt`,
`fish_right_prompt` and `fish_mode_prompt` all three; in bash it is `PS1` and
`PS2`. The way back is a single line:

```toml
[shell]
integration = "blocks"
```

If your file already has a `[shell]` section, add the line **inside it**; do
not write the section a second time (TOML does not accept a repeated section
and the whole file becomes unreadable). Then open a new window.

`"blocks"` **keeps** command blocks and marks — the only thing you lose is
the dock. `integration = "off"` also gives your prompt back, but out of
proportion: it turns integration off entirely, so it kills the blocks and the
marks too.

**The prompt and the dock are a single decision, and that is intentional.**
At one point there was a separate `prompt` key; it put **two prompts** on
screen (yours in the grid, the dock's at the bottom) and the cursor jumped
between them. Since saying "the prompt should be mine" already means "the line
should stay in the grid", the key was retired.

The handover happens in **zsh**, **fish** and **bash** 4.4 or newer. An older
bash, the far side of SSH and an `integration = "off"` session already show
your prompt as it is.

#### Completion list

When Tab has more than one match, they open in a list at the cursor instead of
being printed under the line. Your shell finds the matches (zsh's completion
system, fish's completions, bash's `complete` functions), so what your setup
completes is in the list. A single match goes straight on the line.

| key | what it does |
|---|---|
| any letter | narrows the list |
| ↑ and ↓, Ctrl-P and Ctrl-N, Shift-Tab | move; Page Up and Page Down move eight rows |
| Enter, Tab, →, or a click | puts the match on the line; nothing runs |
| Esc, Ctrl-G | closes the list; what you typed to narrow it goes on the line |
| Space | the same, with the space after it |
| Ctrl-W, Ctrl-U | empties the filter |
| Ctrl-C | gives the line up, as at the prompt |

A Tab you gave to something else (fzf-tab, a widget or a `bind` of your own) is
not taken, and inside tmux, screen or zellij Tab is the shell's. Where the list
cannot open, for example in a pane too small for it, the shell shows the matches
as before; so do bash and fish for a pattern (`*.txt`) and for a command that
goes on over several lines.

#### Listening ports

When a program started in the tab listens on a TCP port — a dev server
(`npm run dev`, `rails s`, `python -m http.server`), `kubectl port-forward`,
an `ssh -L` tunnel — the port shows at the right of the dock's bottom line:
`↗ :3000`. Several show side by side in order (`↗ :3000  :6006`); when the
line gets narrow they fold to the first and a count (`↗ :3000 +1`), then to
a count alone (`↗ 2`). A port number is never cut.

- **Click** the ports to list them: each with the program that listens and
  whether it is reachable from other machines (`all interfaces`) or only from
  this Mac. Choosing one opens it in your browser; hold Option to copy its
  address instead.
- **Command-click** a port to open `http://localhost:<port>` directly.
- **Shell ▸ Open Port** lists the same ports — also while a full-screen
  program (vim, an agent) hides the dock.

Every program started in the tab counts: the one in front, a job you sent to
the background with `&`, a program a script started, a server's worker that
does the listening. A port goes away when its program stops listening.

What does not show: a container's published ports (`docker run -p` — the
port belongs to Docker, not to the tab), a program started with `sudo` (its
sockets are another user's) and a service that detaches itself into the
background (`brew services`, `pm2`).

**In a terminal on a server the server's ports show too**, beside the ones on
this Mac: the ports the programs you start there listen on. A port shows
**green** when it opens from this Mac as it is — it listens on all of the
server's interfaces and this Mac reaches it (bateri tries one connection when
the port first shows). It shows **dim** when it does not: it listens only on
the server itself (`127.0.0.1`, a dev server's usual default), a firewall
keeps this Mac out, or the server sits behind a jump host. Opening a dim port
forwards it over the connection bateri keeps to the server — to the same port
number on this Mac when that is free — then opens `http://localhost:<port>`,
and the port turns green. The forward ends when the session on the server does. A
server whose administrator has forbidden forwarding (the file
`/etc/kablo/no-forwarding`) opens no port, and bateri says so when you try to
open one. This needs a terminal on the server (`[remote] integration`, below;
a plain `ssh` has none) and a Linux server; a port of a program started with
`sudo` or in a container on the server does not show.

Ports are looked up only when something happens in the tab — a command
starts or ends, or a program prints — never on a timer, so an idle tab costs
nothing. `ports = false` turns all of this off and the line shows what it
showed before.

#### Active environment

The dock draws the prompt itself, so the `(.venv)` that `activate` puts in
front of a prompt would be lost. The dock's bottom line shows it instead, in
the same place — first — and in the line's brightest tone:

```text
(.venv) 3.12  ~/Projects/api | main
```

- **A virtual environment** (`python -m venv`, virtualenv, uv, poetry) shows
  as its `activate` names it, with the version of its Python. It goes away at
  the next prompt after `deactivate`.
- **conda** shows what conda puts in front of your prompt: `(ml) 3.11`, and
  `(base)` too if conda shows it there. With `conda config --set changeps1
  false` conda puts nothing there, and nothing shows here either. A virtual
  environment activated inside a conda one shows both, `(.venv) (base) 3.12`.
- **Node** shows after the branch, only in a Node project — a `package.json`,
  `.nvmrc` or `.node-version` in the folder or above it, up to the
  repository's root (never your home folder itself): `node 22.11`, the
  version of the `node` the shell would run there. When the nearest `.nvmrc`
  or `.node-version` asks for a version that is not the one that runs, it
  shows in yellow with what is asked: `node 18.20 (.nvmrc 22)`. An alias
  there (`lts/*`) is not compared, and neither is `engines` in `package.json`.

The version is read from where Node is installed — nvm, fnm, n, mise, asdf,
Homebrew and the installer from nodejs.org all say it — and bateri never runs
`node` to ask: a project could put its own `node` on your `PATH`. A shim that
picks the version per folder (volta, or asdf's and mise's shims) does not say
it, so no version shows there.

On a narrow line the path shortens first, down to its last folder (`…/api`);
then the Node version goes, then the Python version, then the rest of the
path and the branch. The environment's name goes last, and no name or
version is ever cut. Over ssh the line shows the server (`host`), not your
Mac's environment. `python_env = false` and `node_version = false` turn each
part off at once, in every open tab; both are also in the settings window's
Shell page.

### `[commands]`

```toml
[commands]
level = "own"
```

| key | type | default | meaning |
|---|---|---|---|
| `level` | `"off"` \| `"own"` \| `"screen"` \| `"full"` | `"own"` | what the `bateri` command may do on this Mac, whoever runs it (an agent or you: the command cannot tell) |

The command is kablo's own (`kablo bateri VERB`); the file `bateri` that is on the `PATH` of a bateri terminal
(`~/.local/share/bateri/shell/bin/bateri`, on this Mac and on a server) is one line that starts it. The command asks
bateri on the Mac where a pane goes and what it may do; it does not know which machine it runs on until the Mac says so.

What each level allows, in the same four words for this Mac and for a server (a server's level is the
`commands` key of its `[remote]` `hosts` entry, below):

| level | sees | changes and closes | starts terminals on another machine, types into and reads them |
|---|---|---|---|
| `off` | the command does not exist on that machine | nothing | nothing |
| `own` | the panes of that machine, and the windows, groups and tabs that hold one | its own panes; a tab, group or window only when every pane in it is its own | no |
| `screen` | everything bateri has open, each pane named with its machine (`p9@prod`) | everything | no |
| `full` | as `screen` | as `screen` | yes |

`bateri view` (reading and operating the view a program shows in a pane, and a picture of it) follows the same
table: a pane of this machine is read and operated at `own`, `screen` and `full`, and a pane of another machine
(`p9@prod`) only at `full`; a request refused by the level ends the same way, with status 77. A program running on
a server reads and operates its own server's panes at that server's level, never another machine's.

`own` is a guard against accidents, not a security boundary. A command refused by the level ends with
status 77 and one line that names the level and the setting. **`off` ends what is using it:** the command is not
installed on that machine, and removed from it when it was, so a program that runs it stops working.
**`full` on a server is a risk:** if that server is ever taken over, whoever holds it can run commands on this Mac through
the window; give it to a host by its exact name (a pattern such as `prod-*` is read as `own` and the file gets a
warning).

This Mac's level is also the "Programs on this computer may" row in the settings window's Shell page and takes effect at
once. A server's level is read again at every request the window gets from it, so a change to `full`, `screen` or
`own` applies to the next command; what a change to or from `off` does to the installed command waits for that
server's next connection, which is when the command is installed or removed.

### `[feedback]`

```toml
[feedback]
haptics = true
sounds = true
apps = true
```

| key | type | default | meaning |
|---|---|---|---|
| `haptics` | `true` \| `false` | `true` | the trackpad vibrates: a program's view asks for it, and `bateri haptic NAME` plays a ready pattern |
| `sounds` | `true` \| `false` | `true` | sounds play: a program's view asks for them, and `bateri sound NAME` plays a ready sound |
| `apps` | `true` \| `false` | `true` | a program's view may vibrate and sound; off, only your own commands and what bateri plays of its own do |

A vibration is felt only while a finger is on a trackpad's glass, and only that trackpad vibrates; a sound plays
through this computer's speaker at the system's volume, and not at all while it is muted. A program's view that
asks for either is not asked for permission: the three keys are there for you to turn it off. They are read at once:
closing one ends what it no longer lets play (`apps` ends what a program's view plays, not a vibration or a sound you
started with the command). `stop` requests of a view always go through.

`bateri haptic NAME` and `bateri sound NAME` look at their own key only (`haptics`, `sounds`), because the command is
yours; when the key is off the command says so on one line and names it (`feedback.haptics`). What an agent learns of a
view it operates is not changed by any of the three: a view that asks to vibrate or to sound while an agent presses its
button is told to the agent in the answer, and never played.

### `[remote]`

```toml
[remote]
hosts = [
  { host = "prod-*", mark = "production" },
  { host = "*.staging.example.com", mark = "staging" },
  { host = "vm", mark = "#c678dd" },
  { host = "router*", integration = false },
  { host = "rasp", commands = "screen" },
]
integration = "ask"
```

| key | type | default | meaning |
|---|---|---|---|
| `hosts` | array of `{ host, mark, integration, commands, profiles }` | `[]` | marks for hosts: the dock's colors while ssh or mosh is on that host, a database client is connected to it, or kubectl works in that Kubernetes context; `commands` (`"off"` \| `"own"` \| `"screen"` \| `"full"`) is the level of the `bateri` command on that server ([`[commands]`](#commands)), `profiles` (`true` \| `false`) whether the server keeps a copy of the browser profiles of the programs that run on it, and an entry may carry either without a mark |
| `download_dir` | folder | `"~/Downloads"` | the target of "Download to Downloads" |
| `download_conflict` | `"ask"` \| `"keep_both"` \| `"replace"` | `"ask"` | if the same name exists at the target: ask, keep both (the new one gets a number) or overwrite |
| `download_notify` | `true` \| `false` | `true` | a transfer that ends while bateri is in the background sends a notification |
| `stats` | `"sparkline"` \| `"numbers"` \| `"alerts"` \| `"off"` | `"alerts"` | the style of the remote load indicator at the right of the ssh status bar; `alerts` draws nothing until a value passes its threshold; `off` turns the indicator and the sampling off |
| `stats_interval` | integer, seconds, `2`–`60` | `3` | time between two samples of the load indicator |
| `integration` | `true` \| `false` | `true` | a plain `ssh` sets up shell integration on the server (remote shell integration, below) |

**Everything bateri does on a server happens in a terminal the server keeps** (a
pane that shows one, below) **and in no other**: dropping a Finder file on the
pane to upload it, downloading a file, the load indicator, the
server's ports, the ⌘ check of a path in the output, and the
connection of its own that these ride on. The keys of this section that name
them (`download_*`, `stats`, `stats_interval`) apply there. A plain
`ssh` — `integration` off for the host, a server kablo
cannot be kept on, a call that runs a command, mosh — is the `ssh` you know and
nothing more: bateri puts nothing on that server and opens no connection to it,
the pane does not take a dropped file (a path from this Mac would mean nothing
to the server's shell), and the dock below keeps saying where you are.

While you are on a remote machine over ssh or mosh, the dock's context line
shows `host` and its top line is colored. `hosts` picks that color by host,
so you know from the color that you are on prod.

The same marks apply to **database clients**. While `psql`, `mysql` or
`mariadb`, `redis-cli` or `mongosh` waits at its prompt, a one-line guide in
the dock's place names the server it is connected to
(`postgres  app@db.prod:5432/main`, how to leave on the right); the first
entry matching the server's host colors that guide and the dock's top line,
so a production database is as red as a production machine. The host is the
server's name as you gave it — to an option (`-h db.prod`), in a connection
URI or string, or in `PGHOST` — without the user; libpq's `hostaddr` is
shown in its place, since that is where the client connects. A local socket
and `sqlite3`'s file have no host. The password, in whatever form you passed
it, is never shown. The guide names the server the client **was started
with**: connecting elsewhere from inside it (psql's `\c`, mysql's
`connect`, redis-cli's `CONNECT`) is not followed, so the color stays the
first server's until you quit.

They apply to **Kubernetes contexts** as well. While `kubectl exec -it`,
`kubectl run -it` or `kubectl debug -it` holds a shell in a pod, the guide
names the context, the namespace if you gave one, and the pod
(`k8s prod-eu · payments  pod/api-7f9c`); the first entry matching the
**context's name** colors it, so a production cluster is as red as a
production machine. The context is the one `--context` names, or else the
`current-context` of your kubeconfig (`--kubeconfig`, the files in
`KUBECONFIG` in order, or `.kube/config` in kubectl's `HOME`; only that one
line is read, and a kubeconfig whose `current-context` is written in another
form, such as JSON, leaves the context unnamed rather than guessed). A
context's name is matched **whole**: kubeadm's `kubernetes-admin@kubernetes`
is one name, not a user at a host, so the pattern `kubernetes` does not match
it — write the whole name, or a pattern such as `*@kubernetes`. When
`--cluster` or `--server` sends kubectl to another cluster than the context's,
the guide names no context and stays unmarked. A `docker`, `podman` or
`docker compose` shell in a container gets a guide too
(`container redis:alpine`), but it is not marked.

Since one list serves all three, **a wide pattern written for ssh colors
every database client and every context too**: `{ host = "*", mark =
"development" }` makes each `psql` and `kubectl` guide green as well. Put the
exact names you mean before it, or mark a host `"none"` to leave it out.

These guides are behavior, not settings — no key turns them on or off.
While a command runs that reads the keyboard itself, the dock steps aside;
for a program bateri knows it leaves a one-line guide in its place: an
interpreter's REPL (`Python 3.14.5 · venv  ~/proj/.venv/bin/python3`), a
database client or a container or pod shell (above), a **root shell**
(`sudo -i`, `sudo -s`, `su`) — `root  exit to leave`, always in the theme's
`error` (red), whatever `hosts` says — and a **nested shell**, one started
from the prompt or by a tool that opens one (`nested bash  exit to return`,
`nested poetry shell`; a tool that hands its place over to the shell
entirely leaves the shell's own name). A shell that runs a script or a
`-c` command is no nested session and gets no guide. While `sudo` asks for
your password, and while it runs anything other than a shell (`sudo make
install`), the dock stays as it is: what sudo does to the terminal says
nothing about the program under it. macOS does not let bateri read the
command line of a program running as root, so a script run with `sudo`
(`sudo ./install.sh`) shows the root line too while it runs.

- **`mark`**: `"production"` (the theme's `error`, red), `"staging"`
  (`warning`, yellow), `"development"` (`success`, green), `"none"` (no mark —
  the theme's `info`, cyan) or a color in the form `"#rrggbb"`. Named marks
  come from the theme's roles, so they read well in light and dark themes by
  themselves; a direct color does not change with the theme and nobody checks
  its legibility.
- **`host`** is a pattern: `*` is any run of characters (empty and dots
  included), `?` a single character; case does not matter. There is no
  `[a-z]` and no `{a,b}`.
- If the pattern has no `@`, it is compared with the part of the host **after
  the last `@`**: both `ssh deploy@prod` and `ssh prod` match the pattern
  `prod`. A pattern with an `@`, such as `root@*`, checks the user name too.
  A Kubernetes context is the exception: every pattern sees its whole name.
- The host is the name **you type** to `ssh` (`ssh prod` → `prod`, `ssh
  deploy@10.0.0.5` → `deploy@10.0.0.5`); the `HostName` of `~/.ssh/config` is
  not resolved. If you connect with an alias, write the pattern for the alias.
  A database client's host is the server's name alone (`psql -h db.prod -U
  app` → `db.prod`), so a pattern with `@` such as `root@*` never matches
  one; a Kubernetes context is matched whole, its `@` included (above). A
  libpq service file and MySQL's option files (`~/.my.cnf`) are not
  read, so a server named only there is not known and the guide stays
  unmarked; for the same reason `MYSQL_HOST` is used only with
  `mysql --no-defaults`, since an option file would override it.
- **The first match wins**, in the order of the array: write exact names
  before wide patterns. `"none"` ends the search there — that is the way to
  leave a single host caught by a glob unmarked.
- Instead of an inline array, a `[[remote.hosts]]` array of sections can be
  written too.
- **From the menu**: while in an ssh tab, or while a database client shows
  its server or kubectl its context in the guide, **Shell ▸ Mark “host” as
  ▸** Production / Staging / Development / None; the check mark is on the
  host's current mark (even if it comes from a pattern), and with none of them
  the item is grayed out. The choice is written to the file: if there is an
  entry for exactly that host, its mark changes in place; otherwise it is
  added at the **beginning** of the array (if a glob comes before it, the
  entry is moved to the beginning). **None** deletes that host's entry; if a
  pattern still catches it, it writes `mark = "none"` at the beginning. The
  pattern is the host without its `user@`, or a Kubernetes context's whole
  name. Comments and the array's formatting are not touched; if the file
  cannot be parsed or the list is broken, nothing is written.
- A marked remote host's tab carries a small dot in the mark's color next to
  its title while the tab bar is visible (a stripe at the left edge of its row
  with the tabs at the side); an unmarked remote tab has no dot. A database
  client's or a context's mark shows in its guide and the dock's top line
  only.
- It takes effect the moment you save, even while ssh, a database client or
  kubectl is running.
- **`integration`** (`true` \| `false`, optional): remote shell integration on
  that host (below). An entry may carry only `integration`
  (`{ host = "router*", integration = false }`); it then has no mark and takes
  no part in the search for a mark. The two keys are resolved separately, and
  in both **the first match** wins: for `mark`, the first entry carrying
  `mark`, for `integration`, the first entry carrying `integration` — so
  turning integration off for a host does not take away its color. Such an
  entry given a mark from the menu gets its `mark` in place; when the menu
  deletes an entry or moves it to the beginning, it carries `integration` over
  to the new entry.
- **`profiles`** (`true` \| `false`, optional, `true` when no entry says): whether
  the server keeps a copy of the browser profiles (cookies, local storage,
  IndexedDB) of a program that runs on it, so that every Mac you show the program
  on is signed in to the same pages. **The copy lies on the server unencrypted,
  readable by the account bateri connects as**, as `~/.ssh` and a `gh` token do:
  keep it only on a server you trust. `profiles = false` keeps a program's
  profiles on this Mac alone (`{ host = "shared-box", profiles = false }`; a
  pattern may say it too). **Turning it off** gives this Mac the server's last
  state of the profile it opens next, then deletes every profile copy at the
  server (`kablo profile off`) and leaves a mark there that it keeps none: every Mac
  that connects after this keeps its profiles to itself, one with the key on
  included. **The mark wins**: a Mac whose key is still `false` writes
  it again when it connects, and only a Mac whose key was turned from `false` to
  `true` takes the mark away (`kablo profile on`) and then gives the server its
  profile. Like `integration` it may stand alone and takes the first entry that says it.
  It is read when a page's profile is opened: **a page that is open keeps
  its profile in step until it is closed**, and a server turned off is told at
  the next page that opens. A server has more names than one (`box`, `box.lan`)
  and the entry may be for one: a name that says `false` is not overruled by
  another that says nothing, until bateri restarts or the entry that said it says
  `true`.
- **A broken entry** (an unknown `mark`, an entry without `host`, an entry
  carrying none of `mark`, `integration`, `commands` and `profiles`, an `integration`
  or `profiles` that is not `true`/`false`, an item that is not a table) rejects the **whole** list: at
  launch the list is empty, when saving the list on screen stays, and a
  warning appears; remote shell integration also **turns off**, because the
  prod marks and the `integration = false` entries have gone along with the
  list. Dropping only the broken entry could change the order and silently
  change a host's mark.

#### Remote shell integration

While `integration` is `"ask"` or `"auto"`, a plain `ssh` typed in the local zsh, fish or bash
opens a terminal that **the server keeps**: it runs under kablo, bateri's
companion program, which the first `ssh` to a server puts there (one file under
`~/.local/share/bateri/kablo/`; nothing is installed system-wide and nothing needs
root). The pane shows that terminal as if `ssh` had run in it, so you log in
the way you always did (the password, the second factor and the question
whether to trust the server's key are asked in the pane), the dock shows
`host`, and the directory (OSC 7) and then command blocks work remotely too.
The line you type at the server's prompt is in the dock, as in a local tab —
zsh, bash 4.4 or newer and fish: you click in it, select, edit it with ←, → and
⌫, paste with ⌘V, and the grid does not show the line twice. The dock's bottom
line stays what it was — `rasp  ~/app`, a short warning when the server's load
passes a threshold — with no branch, no environment and no permanent gauge.
Where you set `integration = "blocks"` (above), the server's shell keeps its own
line and prompt, the way a local one does. While a command runs on the server, or
in a full-screen program, the dock's line steps aside as it does locally.
Where the connection drops — a Wi-Fi that goes, a laptop that sleeps — the
terminal and what runs in it stay on the server, and the pane goes on from where
it was when the connection is back. A second `ssh` to the same account rides
the connection the first made and asks nothing. So do ⌘T and ⌘D in such a pane:
the new tab or split opens another terminal on the same server, in the folder
the pane is in, without asking for anything again. Closing the pane — ⌘W, the
tab's ×, the window's red button — ends its terminal on the server, and the
question before it names the program running there (“npm on rasp” is still
running) and offers *Leave Running* between *Cancel* and *Close*: the pane
closes and the terminal stays, with the program in it, in the server's card and
in ⌘P under *Running in the background*. (Closing several tabs or the window
offers it too, for every terminal on a server among them; the local panes close
as under *Close*.) A terminal left running is not ended by any later quit,
whatever `keep_running` says, or by a crash. A pane whose terminal another of your
Macs took (the paragraphs on *On other Macs*, below) is not asking anything:
closing it, or quitting bateri, ends nothing on the server. `exit` in the
terminal ends it too and returns to the local prompt. A
pane closed while the connection is down cannot reach the server: bateri writes
the request down and ends the terminal the next time it connects to that
server, before anything else.

A terminal on a server is a local terminal that does not die with the
connection, and `keep_running` (above) is what it follows: a lost connection, a
closed lid and an update never end it, at any value; ⌘Q ends it after the usual
question — except under `"quit"`, where ⌘Q leaves it running, asks nothing about
it and names it in the reminder ("“npm on rasp” keeps running in the
background…"), and ⌥⌘Q ends it; a crash leaves it running under `"crash"` and
`"quit"` and ends it under `"update"`, at the next launch. When bateri is opened
again — after an update, a crash, or the Mac restarting — every pane that showed
such a terminal shows it again, wherever it was kept: the pane connects the
way a lost connection is mended (a key, an agent or a saved password logs in by
itself, otherwise the line says `Needs your password · ⏎ log in`). A pane whose
terminal was ended, or is gone from the server, comes back as a shell with the
`ssh` line ready and a dim line saying so. bateri remembers which terminals it
keeps, and where, in `~/Library/Application Support/bateri/session/` beside the
saved windows; nothing secret is in it (no password, no key).

While the connection is down the pane shows the terminal's last screen under a
veil — the grid and the line you had typed in the dock — without the caret, and
the dock's bottom line stays clear and says what is going on: `rasp  Reconnecting… · ⏎ try now`. Keys are not sent — the
system beeps — except ⏎, which tries again at once instead of waiting out the
pause (1 s, 2 s, up to 30 s), and scrolling through the screen still works.
bateri also tries again the moment the Mac wakes up. A key or an agent signs in
by itself, and so does a password saved in the Keychain; a password nobody saved
(or a second factor) makes the line say `rasp  Needs your password · ⏎ log in`,
and nothing is tried until you press ⏎, which opens a sheet to log in
— one for the server, whichever of its panes you press ⏎ in; a second pane's ⏎
brings that sheet's tab forward. Logging in brings every terminal on the server
back; Cancel leaves them waiting, and ⏎ opens the sheet again. A server whose key
is not the one bateri trusted is not reconnected and asks nothing: the pane
returns to the local prompt and the terminal stays on the server. On the
server, bateri also
writes a few small files under `~/.local/share/bateri/shell/`; it does not touch
the server's rc files.

- **Three values.** `"ask"` (the default) asks the first time you reach a server
  from this Mac, `"auto"` sets every server up without asking, `"off"` never
  writes to a server. The login comes first, in the pane, as ssh always asks it
  (the server's key, a password). Then the row under the terminal asks, before
  anything is written to the server: *Set up bateri on prod? Terminals here keep
  running if the connection drops.* with **Plain ssh** (Esc) and **Set Up**
  (Enter); on a narrow row the second sentence goes first, then the keys' names,
  and the buttons stay. A key pressed before the row has been up for a moment does not
  answer it. *Set Up* puts bateri on the server and the row becomes its
  progress, with **Cancel** (Esc): Cancel stops it, takes back what was
  written (the folder, unless another of your Macs' kablo or terminals is in it:
  those are never cut) and forgets that bateri was there, so the next connection
  asks again; the connection goes on as plain `ssh`. Where nothing is asked
  (`auto`, a host whose entry says yes) the row shows the progress all the same
  and Cancel stops it for that connection; the next one sets the server up again. When it is done the row says so for a moment and the server's dock
  arrives. *Plain ssh* is remembered for that server — the `user@host:port` it
  is reached at, in bateri's own file and not in `settings.toml`, so another
  port or another user of the same address is asked on its own — and goes on
  with the plain `ssh` over the connection bateri made, so the password is not
  asked twice. That server is not asked about again; Shell ▸ Set Up bateri on
  “{host}” takes the answer back. There is no "always": for the other servers the
  answer is this setting. A server bateri has put its files on from this Mac is
  not asked about again, and neither is one whose entry says `integration =
  true` or one you chose Shell ▸ Set Up bateri on “{host}” for. That holds while
  bateri's folder is still there: once you are logged in bateri looks, and a
  server it was taken off since — from another computer, or through another
  port that leads to the same account — is asked about like a new one, before
  anything is written. The `bateri` command of a program does not put it back
  either. The exception is a server this Mac still keeps terminals on: bateri
  returns to those by itself, when it starts or when a lost connection comes
  back, and writes its files again if they are missing, because a program may
  still be running there. A production mark colors the dock and decides nothing else: a
  production host is asked about like the rest. A pane that has no row is not
  asked and no login is made for it: it is a plain `ssh`. Where there is no dock
  (`[shell] integration` is `"blocks"` or `"off"`, or the shell has no integration,
  such as bash before 4.4) one dim line is printed above the prompt, once for each server for as long as bateri runs:
  *bateri can keep terminals on rasp running: Shell ▸ Set Up bateri on “rasp”.*
  Nothing is written to the server. A pane opened for a program is told
  nothing.
- **The earlier `true` and `false`.** `integration = true` and `false`, which
  earlier versions wrote, are read as `"ask"` and `"off"`, and bateri writes
  the new value in their place in the file the first time it reads it (the
  comment above it too, when it is the template's own; one you changed stays).
  Nothing is written to a file that cannot be parsed or written; a `true` typed
  in by hand later is rewritten the same way.
- **On which host**: the value of the first matching entry in `hosts` that
  carries `integration` (`true` is a yes that asks nothing, `false` a no);
  without one, this key.
- **From the first connection**: bateri is put on the server by the first
  `ssh` once it has been allowed to (the row says so; where there is no row, a
  line above the prompt says so, once: "bateri is set up on …"), and
  the directory and command blocks arrive with it. The server is written down
  as one bateri has put its files on before the first of them is written, so one
  the setup fell over half way through is still found by what removes them
  (a Cancel takes them back, above). A server kablo cannot be kept
  on — a platform it is not built for (kablo runs on Linux and macOS, x86-64
  and ARM), a home directory that cannot be written, a login shell that does not
  run commands (a router, Windows) — gets a plain `ssh`: the pane shows the
  connection the way it always did, and bateri remembers the server and does not
  try again. A failure that may pass (the network went while kablo was being
  put there) is a plain `ssh` that one time and nothing is remembered. Leaving a
  server with `exit` returns to the local prompt and does not reopen the
  connection. An `ssh` opened inside a local tmux or screen is a plain one.
  The remembered servers and the servers bateri has written files to are kept
  in bateri's own file
  (`~/Library/Application Support/bateri/remote-hosts`), not in
  `settings.toml`; a server is identified by the `user@host:port` that
  `~/.ssh/config` resolves. A server remembered by mistake as "shell-less", or as
  one kablo cannot be kept on, is forgotten with Shell ▸ Set Up bateri on
  “{host}” (answering *Set Up* deletes both records, and the record that you
  removed bateri from the server or answered *Plain ssh* for it).
- **When bateri is updated**: the kablo on a server is the one in bateri's package,
  put beside the one that is there (a version never overwrites another). Every
  connection to a server — the first `ssh` of a run, and the first connection
  of a pane that comes back — looks at what the server keeps and tidies it,
  whether or not anything was written: the terminals running under an older
  release are renewed with the new one without ending a shell or a program
  (the ones bateri keeps, and the ones nobody has open; one somebody else has
  open renews itself, and one running a build for development or a newer
  release is left alone), the versions nothing runs from are removed, and a
  terminal bateri remembers that the server no longer has is forgotten. No
  terminal is ended. A renewal that cannot be made then (no connection, a
  password nobody saved) is made the next time the connection is made; until
  then the terminals keep running under the kablo they have, which the new one
  understands.
- **Always plain**: ssh with a remote command or non-interactive ssh (`ssh
  host command`, `-N`, `-T`, `-W`, a pipe), `scp`/`rsync`/`git`, mosh, and a host
  whose `~/.ssh/config` entry has `RemoteCommand`, `RequestTTY no` or
  `SessionType`.
- **A plain `ssh` is just ssh.** Whatever is plain — the lines above, a host
  `integration` is off for (a *no* to the question included), a server kablo
  cannot be kept on — gets no kept terminal, no command blocks and no remote dock, and none of
  what bateri does on a server either: no file drop (the pane refuses the file),
  no download, no load indicator, no ports, no ⌘ check of paths
  and no password kept in the Keychain for it; bateri opens no
  connection of its own to that host — except for Shell ▸ Remove bateri from
  “{host}”, which you start and confirm. The remote session is still detected, so
  the dock says `host`, colored by `hosts`, and the tab and the title name
  the server. Shell ▸ Set Up bateri on “{host}” is the way to get all of it
  back, from the next `ssh`.
- A value that is not accepted and a settings file that cannot be read **turn
  integration off** (like `osc52`): a wrong guess would mean writing to the
  server silently.
- The setting is read on every `ssh` at that moment; open windows do not wait.
- **From the settings window**: Servers ▸ **Set up shell integration on
  servers** (Auto, Ask first, Off) writes this key (`[remote] integration`);
  changing the file by hand changes the popup too.
- **From the menu**: while in an ssh tab, **Shell ▸ Set Up bateri on “host”**
  sets the server up the next time you connect to it, with `ssh` or in a new
  tab. It asks first and says when: *Set up bateri on “host”? The next time you
  connect to host, with ssh host or a new tab, bateri puts its folder there and
  that terminal keeps running if the connection drops. The terminal open now stays
  as it is.* (a plain `ssh`'s shell cannot be moved onto kablo while it runs).
  **Set Up** is a yes for that server — the `user@host:port` the tab's `ssh`
  reaches — and is kept in bateri's own file, not in `settings.toml`: another
  port or another user of the same address is still asked on its own. The
  settings are written only where they say no for the host (`integration =
  "off"`, or the host's entry says `false`), because that no is the host's and
  only the host's entry turns it; every server reached through that name is
  then set up without asking. There **Set Up** writes `integration = true` as
  that host's **own** decision: if
  there is an entry for exactly that host, its `integration` line is added or
  changed in place (its mark is not touched); otherwise, or if a pattern
  carrying `integration` comes before it, `{ host = "…", integration = true }`
  is added at the **beginning** of the array and the now ineffective
  `integration` of that host's remaining entries is removed (an entry carrying
  only that is deleted entirely, a marked one keeps its mark). The pattern is the
  host without its `user@`; comments and the array's formatting are not touched,
  and if the file cannot be parsed or the list is broken, nothing is written. It
  also forgets the records of a server taken for "shell-less" or for one kablo
  cannot be kept on, and of one you removed bateri from or answered *Plain ssh*
  for. The item can be used where the next connection would not set the server
  up: its `integration` is `off` or it is one of those four records, or `ask` has not been answered for
  it (whether or not bateri's files are on it). It is grayed out in a local tab and where the next `ssh` sets the
  server up anyway (`auto`, an entry that says yes, files bateri put there
  with `ask`, or a Set Up already chosen for it). Remove, below, does not depend on it: both can be usable at once.
  The next `ssh` sets the server up without asking and shows it in the row; an
  open connection stays as it is.
- **Taking bateri off a server**: while the pane has an `ssh` running, **Shell ▸
  Remove bateri from “host”** removes everything bateri put on that server. It
  can be used where this Mac has put bateri's files (the record that keeps
  *ask* from asking again), and is grayed out elsewhere and in a local tab. It
  always asks first: the question says how many terminals running on the server
  end with it — the server's own list, so a terminal another of your Macs
  started counts — and that bateri's folder there (`~/.local/share/bateri`, the
  one under `XDG_DATA_HOME` when that is set, and the folder kablo had before
  it moved in) goes, with the programs bateri installed in it. Nothing else on
  the server is touched. Then the terminals end, the folders are deleted, and
  this Mac forgets the server and remembers instead that you took bateri off
  it, so that no later `ssh` to it (`"auto"` and an entry that says yes
  included) puts it back; Shell ▸ Set Up bateri on “host” undoes that. The
  server is the `user@host:port` above and nothing wider: another port of the
  same address and another user of it keep bateri, and `settings.toml` is not
  written. (Two ports that lead to the same account of one machine share one
  folder there: the terminals started through either end with it, as the
  question counts, and the next `ssh` through the other port asks before it
  sets the server up again.) For this command bateri opens a
  connection of its own to the server — the one time it does in a plain `ssh`
  pane, and also in a pane that shows one of the server's terminals, since the
  kept connection is made of the terminals the command ends — and asks for the
  login in a sheet if it needs one. If this Mac cannot write down that bateri
  was removed, the sheet at the end says so, since the next `ssh` could set the
  server up again; choosing the command again writes it. Nothing is removed
  from a server whose terminals could not be listed, and a removal that fails
  half way forgets nothing here, so it can be made again.

#### Remote load indicator

While you are in a terminal on a Linux server (a plain `ssh` has none, above),
bateri measures that machine's load; the data comes from the helper ssh session
that file names use, and no new connection is opened. **The server is measured
once**, however many of its terminals are open: every pane that shows one is
drawn the same numbers, and the measuring stops when none of them is on screen
and touched (a covered tab, a window nobody uses for two minutes).

- **`stats`**: `"alerts"` (the default) draws nothing while the server is fine,
  and once a value is past its threshold only the values over it, at the right
  of the status bar, in every pane of that server; they go again when the
  server is back under. `"sparkline"` `cpu ▂▃▅▇▅▃▂▁ 23%  mem 61%` is the
  permanent gauge — the last eight CPU samples and the numbers; `"numbers"`
  `cpu 23%  mem 61%`; `"off"` no indicator and no sampling either. Disk (`/`)
  is added to every style only once it passes 85%.
- **Thresholds** are fixed: cpu 70%/90%, memory 80%/92%, disk 85%/95%. The
  labels, the graph and the numbers under the threshold are dim; a number over
  the threshold is the theme's `warning`, one over the second threshold its
  `error`, with a `▲` in front.
- **In a narrow window** the graph goes first, then only the worst value
  remains, then the indicator goes; if a value has passed its threshold, it
  takes priority over the path, and the path is shortened from the left with
  `…`. The host is never shortened. While a transfer is in progress, the
  indicator is hidden.
- **Clicking the server's name** — `rasp` at the left of the status bar,
  or the warning when there is one — opens the server's card: the host and its
  operating system, the CPU (with the number of cores) and the memory as a bar
  each, and the processes using the most CPU; while open, it refreshes on every
  sample. Under them are the terminals the server keeps that no pane of this Mac
  shows, and the ones another Mac has open (the next paragraphs). A second click, a click outside or Esc closes it
  (Esc does not go to the server).
- **`stats_interval`** is the number of seconds between two samples, an
  integer between `2` and `60`.
- It takes effect the moment you save. A value that is not accepted leaves
  that key at its default at launch and at the value on screen when saving,
  and a warning appears.

##### The terminals a server keeps

The card's second part is *Running in the background · N*: the terminals the
server keeps for you — one an agent started, one you started there with
`kablo new`, one a bateri that quit left running — that no tab of this Mac
shows. Terminals that are open in a tab are not listed; they are on screen.

- A row names the terminal (its label, else the program in front), the
  directory it is in and, at the right, how long a program has been in front
  (`running 12m 00s`) or since when the shell waits (`idle since 09:40`).
- **A click on a row opens the terminal in a new tab**, from where it was;
  the pointer on a row says so at its right (*Open in New Tab*), and ↑, ↓ and
  ⏎ do the same from the keyboard. Nothing that is open in a tab moves.
- ***Open All in New Tab***, in the heading, opens every terminal in the list
  together in one tab (two side by side, three with one tall, four as a grid,
  up to six; the rest in the next tab).
- **A right click offers *End Terminal***, which asks before it stops the
  program there. A terminal you left running (*Leave Running* in the question
  that closes a pane) waits here until you end it or open it again: quitting
  bateri does not end it, at any `keep_running`.
- The card lists six rows and says "and 3 more" for the rest; when nothing runs
  in the background it says so. ⌘P finds the same terminals.

A terminal that **another of your Macs has open** is not in that list. It is under
*On other Macs · N* in the card, below it, and on the server's page in ⌘P (→ on the
server's row), with the name of that Mac at the right of its row — the name you
gave the Mac in System Settings. A server tells who has a terminal open only if
its kablo is a recent one; with an older one every terminal stays under *Running in
the background* and opens beside whoever has it.

- **A click on a row, or ⏎ on it in ⌘P, moves the terminal here** (*Move Here*; the
  card writes under the section what that does): it opens in a new tab on this Mac,
  from where it was, and the pane on the other Mac goes dim. A terminal is live on
  one Mac at a time. ⌘P does not find these terminals from its root — only on the
  server's page — so a terminal in use on another Mac is never taken by accident.
- **The dimmed pane** keeps its last screen, takes no keys, and the line at its
  bottom says `rasp  Opened on MacBook · ⏎ bring back`: ⏎ takes the terminal back,
  from where the pane was, and the pane on the other Mac goes dim in turn. If the
  Mac that was using the terminal was asleep or offline when it was taken, it finds
  out when it connects again, and its pane comes back dimmed too instead of joining
  in. Closing a dimmed pane, or quitting bateri, ends nothing on the server.
- When the other Mac lets go of the terminal — it closed the pane with *Leave
  Running*, went to sleep, or quit bateri without ending it — the terminal is
  under *Running in the background* again.

#### Remote files: download

The three download keys are the settings for file names in a terminal on a
server (a plain `ssh` has none): downloading puts a permanent copy in
`download_dir`. A ⌘-click on such a name does not copy anything to this Mac: it
opens the file where it is, in the program `[apps] open_with` names (see
[`[apps]`](#apps)).

- **A folder** starts with `/` or `~/`; a relative path and `~user` are
  rejected.
- A value that is not accepted leaves that key at its default at launch and
  at the value on screen when saving, and a warning appears.
- **The keys of the old preview** (`preview_max_size`, `preview_read_only`,
  `preview_dir`, `preview_keep`, `preview_limit`) are not read any more. A file
  that still has them is read without a warning and the lines stay where they
  are. bateri no longer cleans the folder `preview_dir` named, and never deletes
  what is in it: the copies there are yours.

**Relative names need the server's OSC 7.** The name `backups` in `ls` output
is relative; which directory it is in is told by the OSC 7 the remote shell
prints. If it does not print one, bateri looks at the window title: the stock
`.bashrc` of Debian and Ubuntu sets the title to `user@host: directory` on
every prompt, and a directory in that form is used. If neither is there,
absolute (`/var/log/x`) and `~/…` paths still work, and with ⌘ held over a
relative name the label says why.
bateri does not write to the rc file on the server; a single line on the
server is enough to turn it on:

```sh
# ~/.bashrc
PROMPT_COMMAND='printf "\033]7;file://%s%s\007" "$HOSTNAME" "$PWD"'"${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
# ~/.zshrc
_bt_osc7() { printf '\033]7;file://%s%s\007' "$HOST" "$PWD"; }; precmd_functions+=(_bt_osc7)
```

### `[apps]`

```toml
[apps]
sources = ["bateri/textpen"]
open_with = "textpen"
# open_links_with = "browserpen"
```

| key | type | default | meaning |
|---|---|---|---|
| `sources` | array of strings | `["bateri/textpen"]` | where the programs bateri keeps up to date publish their releases; written, even as `[]`, the file's list is the list |
| `open_with` | string | `"textpen"` | the program that opens a file or a folder you Command-click in a terminal; `""` for none |
| `open_links_with` | string | not written | the program that opens a web address you Command-click in a terminal, beside it; `""` for your own browser. Not written, the first click asks |

An entry is `user/repo`, a GitHub project (bateri reads the `app.json` of its latest release), or a full
`https://…` or `file:///…` address of an `app.json`. An entry that is none of these is dropped with a warning and the
others stay; a `sources` that is not a list of strings keeps the list in use. A program that leaves the list has
its folder in bateri's own store deleted (the copies on this computer's machine folder and on the servers stay) — but not while the list has an entry that was
dropped, or was not accepted: a mistake in a typed address does not delete the program it was meant to be. The warning
stays until the line is mended, and the Apps page of Settings cannot add, review or remove anything until then (a
change it wrote would write the list without that entry).

**Open with.** Command-click on the path of a file or a folder in a terminal opens it in the program `open_with`
names, in a floating pane over the tab, on the computer the path is on: the program is started there with the
path (and `+LINE` before it, when the text said `path:line`) and the pane closes when it ends. Each click opens a
pane of its own. `open_with` is the name of a program bateri follows that says in its `app.json` that it opens files
(`opens`); where that program is not installed, or when the value is `""`, a path in that terminal is not a link: it is
not underlined and a click does nothing. A server whose `[commands] level` is `"off"` never says what it has installed,
so no path there is a link; that is the server's silence, and the click itself is the person's own act that the level does
not rule. A value that is not a program's name keeps the value in use, with a warning;
`ftp` and `mailto` addresses and the links a program writes (OSC 8) are links as ever, and nothing is handed to
another application on a click of a path; a web address is the next paragraph's.

**Links.** Command-click on a web address (`http`, `https`) in a terminal opens it in the program `open_links_with`
names, which is `"browserpen"`, beside the terminal and on the computer the terminal is on: a server's terminal opens it
in the browserpen of that server, shown in the pane here. If a browserpen of that machine is already open in a pane of the
same tab, the address becomes a new tab of it and that pane comes forward; if not, a floating pane starts a browserpen
with the address. With `""`, or where browserpen is not installed or the browser engine it shows pages with has not been
downloaded yet, the address opens in your own browser, as it did before; nothing waits for a check on the network. Where
the terminal is on a server that has no browserpen, a card over the pane asks whether to install it there and open the
address (Install and Open, ⌘Return) or to open it in your own browser (⌘Escape). Not written, `open_links_with` is not
decided: the first click on a web address asks, in a card over the pane and before anything opens, whether to open links
beside the terminal with browserpen, which downloads browserpen and the browser engine (the card says how large). Download
and Open (⌘Return) follows `bateri/browserpen`, writes `"browserpen"`, says how far the download has come and opens the
address in browserpen when it is there; Open in Your Browser (⌘Escape) writes `""`, opens the address in your own browser
and the card does not come again. While it downloads, Open in Your Browser Now opens the address at once and the download
goes on; a download that did not finish says why and has Try Again. A second click while the card is up opens in your own
browser. bateri asks only when it has read, as it checks the programs at launch, that both can be downloaded: with no
network, or no release of browserpen, the click opens in your own browser and bateri reads again later. With
`"browserpen"` written and the download unfinished (it failed, or its files were deleted) the next click opens in your
own browser and starts it again. Settings ▸ Apps ▸ Links shows the same choice and what a click does now. The context menu of a web address has Open in Your Browser besides
Open Link, whatever this says. A value that is not a program's name keeps the value in use, with a warning. A file
Command-clicked while a textpen of that machine is open in a pane of the same tab opens as a new tab of that textpen.

The program is started by itself, in the place of a shell: no shell reads the path, and the program reads none of
your shell's startup files. On this computer it is given what your shell has all the same, so that it finds the tools and
the settings it would find typed in a new tab: bateri asks your shell for its environment (as an interactive login shell,
at launch and again behind each such start) and adds it to the program's. So what the program gets is what a new tab
has, not what you changed by hand in the terminal you clicked in; a startup file you edited shows from the second click
after the edit; and when your shell gave no answer the program starts with what bateri's terminals were started with. The
values go to the program and nowhere else. On a server the program starts with what the server's terminals were started
with, and the server's shell is not asked.

**What bateri does with a source.** At launch and once a day it fetches the source's `app.json` and the signature
beside it (`app.json.sig`), and takes the newest release this version of bateri can open (a release lists the
protocol and the kinds of view it needs; one it cannot open waits for a bateri update, and an earlier one that opens is
used meanwhile). It downloads the program's file for this computer, checks its SHA-256 sum, and keeps it in
`~/Library/Application Support/bateri/apps/<name>/<version>/`. A folder is kept for the release in use, the one before
it, and anything newer than 30 days. A download that fails leaves what is there as it is, and tries again at the
next check; a check the network did not answer is made again after five minutes, then ten, and so on up to once an hour,
so a program arrives soon after the connection does.

**A key is approved once.** A release is signed with its author's key, and bateri compares the key with the
one it trusts for that name. The key of bateri's own programs comes with bateri. Any other program waits, with
nothing but its `app.json` downloaded, until its key is approved: the key is kept in
`~/Library/Application Support/bateri/apps/<name>/key` (one line, `ed25519:` and the key in base64), and every later
release must be signed with it — a release signed with another key is not downloaded and asks again. A program's name
belongs to the first source that uses it; `bateri`, `kablo` and `pencere` are never a program's name.

**Programs belong to the machine they run on.** On every machine, this computer included, the programs are in
`~/.local/share/bateri/apps`, and only kablo writes there: `<name>/<version>/<name>` is the program, and
`bin/<name>` a link to the release in use. bateri's shell integration adds `~/.local/share/bateri/apps/bin` to the
**end** of `PATH`, once, so a command you or the system already has under the same name is the one that runs. The
folder under `~/Library/Application Support/bateri/apps` above is bateri's own: what it fetched, to answer from. bateri
does not write to a machine, and goes to the internet for one only when that machine's kablo asks (`file://` sources
only for this computer; a server's must be a public `https` address; only bytes whose signature and sum hold are handed
over; at most a hundred trips in ten minutes for one machine).

**This computer** is brought what you follow without a question: bateri has this computer's kablo install each program
it does not have yet (`bateri package install`, with the key you approved). Newer releases of a program it has are the
machine's own updating, as on every machine: they arrive while bateri runs and at Check Now, unless `bateri package auto
off` turned that off here. A program with no file for this computer's kind (the grey dot) stays out.

**A server gets a program only when you ask it to**, in either of two ways. In a terminal on it, `bateri package
install textpen` (or `user/repo`, or the address of an `app.json`; a name is one bateri follows). Or the card: the first
time a terminal on a server shows its prompt, a card in the top right corner of the pane says *Programs you follow
aren't on dev-1* and lists the programs you follow, whose key you approved, that the server does not have and that their
author built for that server's kind of computer. Install (⌘Return, Shell ▸ Install Programs Here) brings the ones left
checked, one after the other, each with a ring, a dot or a triangle and the reason when it failed; the card goes by
itself when all are in, and stays with Try Again and Close when some are not. The ones you unchecked are told to that
server as not wanted there (`bateri package not-here`) before the rest comes; once it has been told, it does not ask about
them again. Not Here (⌘Escape, Shell ▸ Don't Install
Programs Here) tells that server none of them is wanted (`bateri package not-here`), and it does not ask about those
again. The card takes no key, so you keep typing; it is over the first pane of that server that has a prompt, once for a
server while bateri runs; it never comes on a server without shell integration or on this computer,
and ⌘Return and ⌘Escape do nothing without a card.

**`bateri package`**, in a terminal on a machine that has kablo and bateri's shell integration: `list` (what the machine
has, what stopped for a key, whether it updates on its own, and what it was told is not wanted), `install SOURCE`, `update [NAME [--trust KEY]]`, `remove NAME`, `auto on|off` (whether this machine
updates its programs on its own; on by default) and `not-here [NAME]…` (the programs this machine is not to be asked
about). `install`, `update` and the daily look need a bateri that is connected, and are not allowed on a machine whose
administrator forbade forwarding (`/etc/kablo/no-forwarding`). An unknown key is asked about at a terminal
(`Signed with ed25519:… Trust it? [y/N]`), and refused where nobody can be asked, unless `--trust KEY` names that very key
(`install` and `update NAME` alike).

**Updates are the machine's.** While you are connected to a machine that has a program, its kablo asks bateri once a
day, and at once at Check Now, whether there is a newer release, and takes it without a question; the release in use
stays until the new one is whole, and a program that is running keeps running. A release signed with a different key
than the one approved stops that program on that machine: the version there keeps running, one notification says so
(*textpen stopped updating on dev-1*), and `bateri package update textpen` shows both keys and asks. `auto off` stops
the updates of a machine; `bateri package update` there still looks when you ask. A server marked Production updates
like any other: the mark is a color.

**The Apps page** (Settings ▸ Apps) begins with Files, a single row, Open with, whose choices are the followed programs
that open files, and Nothing; when the program the file names is not among them the row says so in orange. Then
this list as rows, under Following, and a field under Add. A row has the
program's name and version, the source it came from, and at the right a mark and a trash can, with a button left of
the mark when the row has something to do. The mark is all the row says of its state: a green dot when the release in
use is the newest, a grey dot when the release has no file for this computer (its author has not built it for this kind of
computer), a turning ring while bateri reads the source, and a triangle when something needs you — orange for a
release that waits for a newer bateri (with Update bateri, the menu's Check for Updates…, in a bateri that updates
itself), for a key not yet approved, or for a check that failed, red when the key changed. A check that failed where a
later try may mend it — the network did not answer, a file arrived wrong, the disk was full — has Try Again, and bateri
also tries again by itself within the hour; one its author has to fix (a name taken or reserved, a signature or an
`app.json` that does not hold) has no button and says so. Hold the pointer on a mark for half a second and a tip says
what it means in one line and what will happen in a second (on a green dot, when bateri last checked); a screen reader
reads the same words. A name, a version or a source that does not fit its line fades at the end and is whole in its
tip.

*Check Now*, at the end of the Following title, checks the whole list at once instead of waiting for the day's check;
while it runs the button is a turning ring. When bateri could not start checking at all, every row is an orange
triangle and Check Now starts it again.

*Add.* Type `user/repo` or the address of an `app.json` and press Enter or Add. bateri reads the source first, and
writes nothing: if the program is signed with the key that comes with bateri it is added at once; any other program
asks, in a sheet that shows the name, the version, where it is from and the key that signed it, and says it runs on this
computer with your permissions and that a server gets it only when you ask it to. Follow (Enter) keeps the key and adds the
source to `[apps] sources`; Cancel (Esc) writes nothing and leaves what you typed in the field. A source that is not a
GitHub project or an address, one the list has, one with no `app.json` and one whose name is taken are said under
the field.

*Review.* A row that waits for a key, or whose key changed, has a Review button that opens the same sheet. For a
changed key it shows the approved key and the new one side by side; Cancel is the default (Enter and Esc), and Trust
New Key, in red, replaces the approved key. Until you decide, the release you have stays and updates stop.

*Remove.* The trash can on a row asks first (`Remove <name>?`), with Cancel as the default (Enter and Esc) and Remove in
red. Remove writes the list without the entry; the program is deleted from this computer at once, and the servers keep
their copies: take one off there with `bateri package remove`. Adding it again brings it back, and asks for its key
again unless it is signed with bateri's own.

**Taking a source out of the list by hand** deletes bateri's own folder of the program (what it downloaded and
checked) and touches no machine: the copy that runs on this computer, like the servers' copies, stays until
`bateri package remove` takes it off. Remove on the Apps page does take this computer's copy off.

### `[keys]`

```toml
[keys]
copy_last_output = "shift+cmd+o"
show_all_tabs = ""
show_next_tab = ["shift+cmd+]", "ctrl+tab"]
select_tab = "option"
```

The shortcut of a menu command, by the command's name. The name is fixed: the
command's title can change (it follows the language, the host a tab is on) and
its name does not. Change a shortcut in Settings ▸ Keyboard and the file shows
the command's name.

- **A name left out** keeps the command's own shortcut, so a file with no
  `[keys]` changes nothing. Deleting a line gives the command its own shortcut
  back.
- **`""`** leaves the command with no shortcut (`show_all_tabs = ""` leaves
  Show All Tabs without one, and the key goes to nothing: the terminal does not
  get it either). A list of **two** gives it two, and the menu shows the first.
  More than two is not accepted.
- **Every command of the menu bar has a name**, the menu's own order and the
  ones that have no shortcut today too, plus Edit ▸ Command History… and View ▸
  Themes…, which open the command palette on those pages. The entries of a list
  that changes — the themes, Open Port ▸, Move Split to Tab ▸ and the groups of
  Move Tab to Group ▸ — have none; the command palette finds all of them.
- **A change is at once**: the menu, the command palette's rows, the number a
  tab shows while its modifiers are held and the numbers of ⌘P follow the file
  as it is saved.
- **A shortcut** is the modifiers and the key, joined by `+`, modifiers first:
  `shift+cmd+o`, `ctrl+tab`, `cmd+left`, `f5`. The modifiers are `ctrl`,
  `option`, `shift` and `cmd`, in any order, one of each. The key is one
  character (`d`, `]`, `-`, `ş`) or a name: `left`, `right`, `up`, `down`,
  `tab`, `return`, `space`, `escape`, `backspace`, `delete`, `home`, `end`,
  `pageup`, `pagedown`, `f1` to `f20` and `plus` for the plus key, which
  would otherwise be the joiner. A symbol typed with Shift is the key plus
  `shift`: `shift+cmd+]`, never `cmd+}`. A key is the character it types, so on
  a keyboard that is not a US layout it is the character that layout types.
- **Only modifiers** (`select_tab = "option"`) is the shortcut of a family:
  Select Tab ▸, Select Group ▸ and Select, Resize and Swap Split ▸ are one
  line each, with the digits (tabs 1–9, groups 0–9) or the arrows fixed and the
  modifiers yours. Holding Select Tab's modifiers shows the tabs' numbers, and
  Select Group's the groups' (⌘ and ⌃⌘ unless you moved them).
  The digits of Select Tab and Select Group take no `shift` (⇧1 types `!`).
- **One modifier twice** (`shift+shift`, `ctrl+ctrl`, `option+option`,
  `cmd+cmd`) is that key tapped twice. No command has one until you give it, and
  it runs the command when the second tap ends, while bateri is the app in
  front. A tap is the key pressed and let go alone, in under 0.3 seconds; the
  second tap starts within the system's double-click interval of the first
  one's release. A key, a click or a scroll between the two, or another
  modifier, starts the count again, so the ⇧ of a capital letter never counts;
  the left and the right key are the same key. The menu bar cannot show a
  double press, so the command's row in Settings ▸ Keyboard says so, and the
  command palette shows it on the row; give the command a shortcut of a key too
  to see that one in the menu. `ctrl+ctrl` and `cmd+cmd` are keys macOS can start
  Dictation on, which Settings ▸ Keyboard asks about; a family (`select_tab`)
  cannot have one, since each of its items needs a key.
- **A line that cannot be read**, and a name no command has, is ignored on its
  own: the other lines are read as usual and the warning names the line. A
  command whose line cannot be read keeps the shortcut it had before you saved
  the file (its own when bateri has just started), so a typo does not undo a
  shortcut that was working. A shortcut that reads but that the command cannot
  take (the warning says why) is treated the same way.

The names, the comments and the keys bateri does not know stay where they are
when Settings ▸ Keyboard writes the file: it changes only the lines you change.

## Hotkey window

```toml
[hotkey_window]
shortcut = "option+space"
position = "top"
depth = 50
span = 100
```

A bateri window, with its tabs and splits, that slides in from the edge of the screen on one shortcut,
whatever application is in front, and goes away on the same shortcut. What runs in it keeps running while it is away:
a note in vim, an agent, a long `ssh`. It is a window like the others, with a tab row of its own; a click on the
Dock's icon while it is the only window opens a normal one.

It has **no shortcut until you record one**: Settings ▸ Hotkey Window takes the keys you press. Until then Window ▸
Show Hotkey Window, the command palette and `bateri hotkey` open it. A tap of the shortcut shows the window when
it is away and hides it when it has the keyboard; with the window shown but not in front of you (another bateri
window in front, or a pinned window while you are in another application), it brings it in front, and the application
you were in then is the one the next tap goes back to. A window that goes away because you clicked elsewhere, or
because `bateri hotkey hide` was run while it did not have the keyboard, brings no application forward.

| key | type | default | meaning |
|---|---|---|---|
| `shortcut` | string | `""` | what shows and hides the window from any application; `""` is none |
| `position` | `"top"` \| `"bottom"` \| `"left"` \| `"right"` \| `"center"` | `"top"` | the edge it slides in from; `"center"` opens it in the middle and slides it from the top |
| `depth` | 10 to 100 | `50` | how far in from the edge, in percent of the screen |
| `span` | 10 to 100 | `100` | how far along the edge, in percent of the screen |
| `screen` | `"pointer"` \| `"primary"` | `"pointer"` | the screen it opens on: the one the pointer is on, or the one with the menu bar |
| `spaces` | `"follow"` \| `"stay"` | `"follow"` | `"follow"` opens it in the Space in front and brings it along when you go to another Space while it is in sight (a pinned one is on every Space); `"stay"` opens it in the one it was opened in, and leaving that Space hides it |
| `hide_on_click_away` | `true` \| `false` | `true` | hide it when the focus leaves it for another window or another application |
| `animate` | `true` \| `false` | `true` | slide in and out; Reduce motion turns the slide off too; where the way in is another screen the window fades in place instead |

`depth` and `span` count from the edge the window comes from, so the same two numbers read the same on every edge:

| `position` | `depth` is its | `span` is its |
|---|---|---|
| `top`, `bottom` | height | width |
| `left`, `right` | width | height |
| `center` | height | width |

The sizes are shares of the screen's usable area, the menu bar and the Dock left out. Drag an edge of the window and
let go: the new shares are written to the file and the window settles back against the edge it comes from. A window
that is in sight stays on its own screen when a setting changes or an edge is dragged: `screen` chooses only where it
opens.

Settings ▸ Hotkey Window has a row for each key. Its **Show from any app** row listens when you click it: press the
keys (or tap a modifier twice), esc leaves it and ⌫ takes the shortcut away; the **Remove** button beside it does the
same, also while it listens, and is dimmed while there is no shortcut; the field and Remove stand in the same place
whatever the row says. While a field of Settings listens for a
shortcut (this row, or one of Settings ▸ Keyboard's) the shortcut is not held, so pressing the old one there records
it and does not show the window. A key that would be taken from every
application (a bare letter) is refused with the reason, macOS refusing the keys is said under the row, and so is a
change the settings file could not take.

- **The shortcut** is a chord with `ctrl`, `option` or `cmd` and a key (`option+space`, `shift+cmd+k`; `shift` alone
  is not enough, the key would be taken from every application), a function key from `f1` to `f20`, or one modifier
  named alone (`"option"`, the same as `"option+option"`) for tapping it twice. The window's own shortcut is in
  every application, so a `[keys]` line with the same keys is told so in Settings ▸ Keyboard.
- **Neither kind of shortcut asks for a permission.** A chord is the system's own key. A modifier tapped twice is
  heard from the modifier changes the system tells every application; nothing is asked for, in System Settings or
  anywhere, and it works in bateri's own windows and in every other application alike. The watch hears that a
  modifier changed, and asks the system how long ago the last key, click or scroll was: one that came after the first
  tap spoils the count (⌥e is not half of ⌥⌥). It reads no key's meaning and changes no event. Another application
  that holds the same keys can keep them: bateri tells you when macOS refuses them, not when another application
  is first.
- **`bateri config` does not write `shortcut`** (`set` and `reset` end with status 77, `get` and `list` read it).
  A program should not take a key from every application: that is the person's to set, in Settings.
- **Hiding.** The window goes away when you click another application or another bateri window, unless a sheet, the
  palette, Settings or a menu of bateri's own took the focus. Window ▸ Pin Hotkey Window keeps it in front until
  you unpin it, the window closes or you quit; `hide_on_click_away = false` is the same for good.
- **Spaces.** With `spaces = "follow"`, going to another desktop while the window is in sight does not hide it: it
  comes to the desktop you are on, with the keyboard. A window kept in sight — pinned, or with
  `hide_on_click_away = false` — is on every desktop instead, and the keyboard stays with the application you go
  to: what you type there does not land in the terminal. The application you were in is forgotten when the window
  comes along (it is on the desktop you left), so the next tap brings nobody forward. With `"stay"` the window stays on its desktop, and goes away when another application comes to the front, as it does anywhere.
- **Settings over the window.** While the window is in sight, bateri's Settings window stands over it, opened then or
  before, so the Hotkey Window page changes the window you can see; it is an ordinary window again once the window
  is gone.
- **The last tab closed** closes the window; the next tap opens a fresh one in your home folder, not pinned. The
  window is saved with the session and comes back hidden. **Move Tab to New Window** is open for the window's only
  tab, unlike a normal window's: the tab (with what runs in it) goes to a normal window of the size ⌘N gives, and the
  hotkey window, left with nothing, closes the same way.
- **Moving things in.** Window ▸ **Move Tab to Hotkey Window** and **Move Split to Hotkey Window** (also in a tab's
  right-click menu, **Move N Tabs to Hotkey Window** for picked tabs, **Move Group to Hotkey Window** in the palette)
  send the tab, split or group there, with what runs in it. The window slides in with the tab selected; when it is
  not there yet it is made around the tab, at the size and edge Settings give it, and no home shell is started. A
  tab dropped on its bar while it is in sight joins it as it would join any window (a click on another bateri window
  hides the window first, so that is a pinned window, or one with `hide_on_click_away = false`), and `bateri move … --window`
  names it by its number as it names any window. The window's own tabs have no such item (they are there), and
  Merge All Windows leaves it alone. Undo Move closes a hotkey window the move made and gives the tab back.
  **Drag the window's single title** out and the tab becomes a window of its own where you let go (or joins the
  bar of the window you let go on); Esc leaves it as it was. **Move Split to New Window** is open there with one
  tab of one split, as Move Tab to New Window is.
- **From outside bateri.** `bateri hotkey [toggle|show|hide|pin|unpin]` does what the shortcut does (none is
  `toggle`; `pin` shows the window and keeps it in front until `unpin` or until the window closes), from a terminal
  of this computer or from no terminal at all, so a launcher or a shortcut of another tool can run it by its full path,
  `~/.local/share/bateri/shell/bin/bateri hotkey`. Two limits: that folder is not on your `PATH`, and it is not
  written while `[commands] level` is `"off"`, which refuses the command too. A terminal on a server is refused: the
  screen is this computer's. `bateri ls` marks the window: `(hotkey)` after its number, and `"hotkey": true` in
  `--json`, on that window only.

## Themes

User themes live in this directory, one file per theme:

```
~/.config/bateri/themes/{name}.toml
```

The file's name (without `.toml`) is the theme's name, and that is what is
written in `[appearance] theme`. Warnings come with the file's name:

```
bateri – themes/paper.toml: line 3: `ansi.red` must be a color like "#rrggbb", found "red"; using #d16d6a
```

### Format

Twelve roles at the root, the 16 ANSI colors in the `[ansi]` section. A color
is text in the form `"#rrggbb"` (uppercase works too; no `#rgb` and no alpha).

| key | meaning |
|---|---|
| `background` | default background, the window's backdrop |
| `foreground` | default foreground; the scroll bar's thumb and its track, translucent |
| `dim` | default foreground written dim (SGR 2) |
| `accent` | accent; the mark of a **running** command, beside it and on the wide scroll bar; the focus frame (`focus_frame`) |
| `cursor` | the color of the cursor block |
| `selection` | the highlight of a mouse selection; selected text keeps its own color, and in an unfocused window the highlight fades towards the background |
| `search_match` | the highlight of all matches of a search through history (⌘F); text keeps its own color, and it fades in an unfocused window |
| `search_current` | the highlight of the current match — the one ⏎/⌘G shows; more prominent than `search_match`, and the selection is drawn above both |
| `success` | status: success; the mark of a command that ended with exit code zero, beside it and on the wide scroll bar |
| `error` | status: error; the mark of a command that ended with a non-zero exit code, beside it and on the wide scroll bar |
| `info` | status: info; a remote session — the host on the context line and the dock's top line |
| `warning` | status: warning; a remote host marked `staging` — the host on the context line and the dock's top line; the scroll bar's marks of search matches (⌘F), laid over the background at 55% |
| `[ansi]` `black` `red` `green` `yellow` `blue` `magenta` `cyan` `white` | ANSI 0–7 |
| `[ansi]` `bright_black` … `bright_white` | ANSI 8–15, in the same order; `bright_yellow` is also the scroll bar's mark of the current match when it stands out from the background more than `warning` does (otherwise `warning` itself is) |

- **Every key is optional.** A missing key comes from a built-in theme, the
  file's **base**; a two-line file that only changes the background is a valid
  theme.
- In a file that **shadows** a built-in theme (`themes/bateri-light.toml`), the
  base is that built-in theme itself. For a name that does not shadow one, the
  base follows the file's own `background`: `bateri-light` when it is light,
  `bateri` when it is dark or not written — so a light theme that leaves out
  `selection` or the search colors gets the light theme's, which read on it.
- **The rule has no exceptions**, not even `cursor`: in a file that only
  writes `accent`, the cursor stays the built-in theme's cursor. Whoever wants
  a separate cursor writes `cursor` — one key among more than twenty behaving
  differently would surprise more than it would help.
- A color that is not accepted (`"red"`, `"#12345"`, a number) takes the
  base's value and gives a warning;
  the other colors are still read.
- **An empty file** (or only whitespace) counts as unusable: many editors
  empty the file first while saving, and the window should not flash to the
  base in the middle of a save. When you save, the theme on screen stays; at
  launch the built-in theme matching the appearance comes in; both give a
  warning.
- An unrecognized key is silently ignored.
- **Dim text** (SGR 2) comes from two paths. If the default foreground is dim,
  the theme's `dim` color is used. Dimming named and 256-color text is a rule:
  the color moves a third of the way towards the theme's `background` — it
  darkens in a dark theme and lightens in a light theme. On a black
  background this is the same as the "two thirds of the color" rule of
  alacritty and vte.
- **The cards' ground** — under `split_style = "cards"`, the title row and
  the gaps round every tab's panes — is not a key either: it is drawn from
  the theme, one flat tone: the background a step toward the foreground (8%
  in a dark theme, so lighter; 4% in a light one, so darker).
- **The focus frame** (`focus_frame`) is drawn in `accent`. Where `accent` is
  too faint on the background to be seen as a line (a contrast below 3:1), the
  frame alone is drawn mixed toward black in a light theme, toward white in a
  dark one, just far enough to reach 3:1; the theme's `accent` itself does not
  change. Among the built-in themes only Everforest Light needs it.
- `dim`, `success`, `error` and `selection`, like every key, come from the
  base when missing. A file that shadows a built-in theme but changes its
  `background` from dark to light (or the other way) keeps that theme's
  other colors: if `dim` is not written, dim default text is drawn with the
  shadowed theme's gray; if `selection`, `search_match` or `search_current`
  are not written, they come in its tones, which may not read on the new
  background — such a file should write them. The same goes for `info` (a
  remote session's host and top line) and `warning` (a host marked
  `staging`).

### Embedded `bateri`

The shortest way to start a theme is to copy this and change it:

```toml
background = "#000000"
foreground = "#d8d9dd"
dim = "#909093"
accent = "#7a9cc6"
cursor = "#d9b063"
selection = "#283042"
search_match = "#3a3212"
search_current = "#503a0c"
success = "#8bb58b"
error = "#d16d6a"
info = "#79b3b3"
warning = "#d6b16a"

[ansi]
black = "#22252b"
red = "#d16d6a"
green = "#8bb58b"
yellow = "#d6b16a"
blue = "#7a9cc6"
magenta = "#b08ec0"
cyan = "#79b3b3"
white = "#c8c9cc"
bright_black = "#4a4e57"
bright_red = "#e58b88"
bright_green = "#a4cba4"
bright_yellow = "#e8c988"
bright_blue = "#9bb8dc"
bright_magenta = "#c9aad8"
bright_cyan = "#96caca"
bright_white = "#e6e7ea"
```

### Embedded `bateri-light`

The default for the light appearance. To stay legible on a light background,
yellow and cyan are in dark, saturated tones; white (`white`,
`bright_white`) keeps the meaning of its name and sits at the light end.

```toml
background = "#f5f6f8"
foreground = "#24262c"
dim = "#696b70"
accent = "#3d6aa8"
cursor = "#8a6512"
selection = "#dde6f3"
search_match = "#f9f1d2"
search_current = "#fee29a"
success = "#3b7a3b"
error = "#b5423d"
info = "#23787f"
warning = "#8f6a00"

[ansi]
black = "#2b2e35"
red = "#b5423d"
green = "#3b7a3b"
yellow = "#8f6a00"
blue = "#3a66a6"
magenta = "#8a4c9c"
cyan = "#23787f"
white = "#b9bbc1"
bright_black = "#70737b"
bright_red = "#c9504a"
bright_green = "#4a8f4a"
bright_yellow = "#a67c00"
bright_blue = "#4a78ba"
bright_magenta = "#9d5db0"
bright_cyan = "#2f8a92"
bright_white = "#dcdee3"
```

### Embedded `linen`

A warm light theme: warm ink on a cream background, with a burnt-orange
cursor and input mark. Not part of the light/dark pair; choose it from
**View ▸ Theme ▸** or with `theme = "linen"`. The ANSI colors are earth tones
and, like `bateri-light`'s, keep white at the light end.

```toml
background = "#f3efe7"
foreground = "#2a2520"
dim = "#6d6862"
accent = "#a95200"
cursor = "#a95200"
selection = "#efdfcf"
search_match = "#f2e9cc"
search_current = "#f6dca8"
success = "#4f7a32"
error = "#b23a32"
info = "#2d7672"
warning = "#8a6500"

[ansi]
black = "#2f2a25"
red = "#b23a32"
green = "#4f7a32"
yellow = "#8a6500"
blue = "#3b6488"
magenta = "#8d4f7f"
cyan = "#2d7672"
white = "#bdb5a8"
bright_black = "#766d63"
bright_red = "#c8503f"
bright_green = "#578535"
bright_yellow = "#977200"
bright_blue = "#4a76a0"
bright_magenta = "#a0608f"
bright_cyan = "#33847b"
bright_white = "#ddd6ca"
```

### Embedded `ultraviolet`

Vivid colors on a deep violet ground. Every colored entry reads well on the
ground (6.2:1 and up, the comment gray included), so text keeps its color
under the selection and the search highlights; the cursor is amber, apart
from the gold yellow. Pick it from **View ▸ Theme ▸** or with
`theme = "ultraviolet"`.

```toml
background = "#1b1433"
foreground = "#ece6ff"
dim = "#a6a0bb"
accent = "#8796ff"
cursor = "#ffb454"
selection = "#3d3272"
search_match = "#4a3b35"
search_current = "#584736"
success = "#5cf2a6"
error = "#ff6e8f"
info = "#4fe3ff"
warning = "#ffd23f"

[ansi]
black = "#2e2556"
red = "#ff6e8f"
green = "#5cf2a6"
yellow = "#ffd23f"
blue = "#8796ff"
magenta = "#d98aff"
cyan = "#4fe3ff"
white = "#cfc6ea"
bright_black = "#9d93cc"
bright_red = "#ff94ad"
bright_green = "#8dffc4"
bright_yellow = "#ffe57a"
bright_blue = "#adb7ff"
bright_magenta = "#e9b0ff"
bright_cyan = "#8bedff"
bright_white = "#ffffff"
```

Every block is tied to its built-in theme by a test
(`documented_blocks_are_the_embedded_themes`): if the built-in theme changes
and the block does not, the test fails.

### Adapted palettes

Well-known palettes from other projects, built in. Each keeps its authors'
colors — the sixteen ANSI colors, the background and the foreground exactly
as they made them; the values come from the
[iTerm2-Color-Schemes](https://github.com/mbadolato/iTerm2-Color-Schemes)
collection, which keeps one file per palette for many terminals. The roles a
terminal palette does not carry are drawn from it the way bateri's own themes
are made:

- `dim` is the foreground blended a third of the way into the background;
  `accent`, `success` and `error` are the palette's blue, green and red.
- `info`, `warning` and `cursor` are the palette's cyan, yellow and cursor;
  one that would not read on the background (3:1) is darkened on a light
  background, lightened on a dark one, just far enough — most need nothing,
  a light palette's yellow usually does.
- `selection` is the palette's own when it is a highlight. Many palettes give
  their foreground instead, for terminals that swap the colors of selected
  text — bateri keeps the text's color — and then the selection is the
  palette's blue laid lightly over the background, as strong as
  `bateri`'s (or `bateri-light`'s) selection.
- `search_match` and `search_current` are the palette's yellow laid over the
  background, as strong as the built-in themes' search highlights.

Text under the selection or a search match is held to `minimum_contrast`
against the highlight, so it stays readable whatever color it is.

To change one, write only the change: `themes/dracula.toml` with
`background = "#000000"` is Dracula on black, and every key it leaves out
comes from the built-in palette.

| name | title | from |
|---|---|---|
| `catppuccin-frappe` | Catppuccin Frappé | [Catppuccin](https://github.com/catppuccin/catppuccin) (MIT) |
| `catppuccin-latte` | Catppuccin Latte | [Catppuccin](https://github.com/catppuccin/catppuccin) (MIT) |
| `catppuccin-macchiato` | Catppuccin Macchiato | [Catppuccin](https://github.com/catppuccin/catppuccin) (MIT) |
| `catppuccin-mocha` | Catppuccin Mocha | [Catppuccin](https://github.com/catppuccin/catppuccin) (MIT) |
| `dracula` | Dracula | [Dracula](https://github.com/dracula/dracula-theme) (MIT) |
| `everforest-dark` | Everforest Dark | [Everforest](https://github.com/sainnhe/everforest) (MIT) |
| `everforest-light` | Everforest Light | [Everforest](https://github.com/sainnhe/everforest) (MIT) |
| `flexoki-dark` | Flexoki Dark | [Flexoki](https://github.com/kepano/flexoki) (MIT) |
| `flexoki-light` | Flexoki Light | [Flexoki](https://github.com/kepano/flexoki) (MIT) |
| `github-dark` | GitHub Dark | [GitHub Theme](https://github.com/primer/github-vscode-theme) (MIT) |
| `github-light` | GitHub Light | [GitHub Theme](https://github.com/primer/github-vscode-theme) (MIT) |
| `gruvbox-dark` | Gruvbox Dark | [Gruvbox](https://github.com/morhetz/gruvbox) (MIT) |
| `gruvbox-light` | Gruvbox Light | [Gruvbox](https://github.com/morhetz/gruvbox) (MIT) |
| `kanagawa-wave` | Kanagawa Wave | [Kanagawa](https://github.com/rebelot/kanagawa.nvim) (MIT) |
| `night-owl` | Night Owl | [Night Owl](https://github.com/sdras/night-owl-vscode-theme) (MIT) |
| `nord` | Nord | [Nord](https://github.com/nordtheme/nord) (MIT) |
| `one-dark` | One Dark | [One Dark](https://github.com/atom/one-dark-syntax) (MIT) |
| `rose-pine` | Rosé Pine | [Rosé Pine](https://github.com/rose-pine/rose-pine-theme) (MIT) |
| `rose-pine-dawn` | Rosé Pine Dawn | [Rosé Pine](https://github.com/rose-pine/rose-pine-theme) (MIT) |
| `rose-pine-moon` | Rosé Pine Moon | [Rosé Pine](https://github.com/rose-pine/rose-pine-theme) (MIT) |
| `solarized-dark` | Solarized Dark | [Solarized](https://github.com/altercation/solarized) (MIT) |
| `solarized-light` | Solarized Light | [Solarized](https://github.com/altercation/solarized) (MIT) |
| `tokyo-night` | Tokyo Night | [Tokyo Night](https://github.com/folke/tokyonight.nvim) (Apache-2.0) |
| `tokyo-night-day` | Tokyo Night Day | [Tokyo Night](https://github.com/folke/tokyonight.nvim) (Apache-2.0) |
