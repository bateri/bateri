//! bt-shell-common — the shell layer's platform-independent half.
//!
//! The modules here decide how the terminal application behaves without
//! touching a UI toolkit: the settings file and its diagnostics (`settings`,
//! `notices`), the split layout tree (`split`), a window's tabs — their order,
//! selection, ⌘1…⌘9, where the tab strip's parts sit and which indicator a
//! tab shows (`tabs`), how the tabs are gathered into named groups and what
//! that does to opening, closing, numbering and selecting them (`groups`), the grid a pane's pixels make (`grid`), what a move of panes and tabs between tabs and windows
//! comes to (`moves`), what Undo Move takes back (`undo`), temporary
//! font size (`zoom`), how far full screen's title strip pushes the content down (`full_screen`), the mouse gesture ledger (`gesture`), shell quoting
//! (`quote`), key encoding (`keys`), what a ⌘-clicked link resolves to and
//! what opening it does (`links`), the remote upload rules, processes and the
//! two-way transfer queue (`upload`), the folder on a server that what is pasted or dropped for
//! the program in front goes to, for its path to be pasted (`paste_folder`), the download's stream (`download`), the
//! rules of downloading a remote file (`remote_files`), its
//! helper ssh session (`remote_helper`), the remote host's load sampling (`remote_stats`), which
//! ssh connection a remote job rides on and the askpass wire (`ssh_route`), the host names of
//! `~/.ssh/config` (`ssh_hosts`), whether
//! the user's `ssh` gets the remote shell integration (`ssh_wrap`), the folder bateri keeps on
//! the machine a program runs on for the bytes of a file to cross through (`stage`), what an
//! outside process may ask about one pane's focus (`focus`), the saved
//! session layout and its file (`restore`), the holders of the
//! bateri before kablo, ended once (`retired_holders`), the
//! process table (`jobs`), which program reads the keyboard and its guide
//! bar (`program`), the active Python environment and Node version the dock
//! shows (`environment`), the drawing that stands for a program in a tab (`icon`),
//! the shell's birth (`child`), file watching (`watch`), the client of a kablo
//! server's bridge — terminals that keep running on the server when the connection
//! drops, as a state machine with no transport of its own (`kablo`) — the pipe that
//! shows one in a pane (`hold`) and the command
//! palette's rules — its rows, matching, pages, preview and the settings it can change
//! (`palette`), what an agent on a server asks of bateri: the message, where the pane it
//! opened lands and what `ls` tells (`agent`), the files a program's views are made of,
//! kept on disk by their digest (`view_store`), the strip the application keeps over
//! such a view (`view_strip`), a page of the UI kit shown in a pane — the engine's draw list on the
//! renderer, in the pane's theme and font (`native_view`) — and what the view asks of the person — the access it
//! declared and the links it opens — with what is remembered of the answer (`view_ask`), and the
//! browser element's helper — what is installed and when, the profiles' keys, the proxy its
//! requests go through and the helper's life (`browser`).
//!
//! **The boundary:** no AppKit, Foundation, Quartz or notification centre —
//! whatever needs the toolkit stays in the platform shell (`bt-shell-macos` on
//! macOS). Where a module needs an operating system service, its body is
//! behind `cfg(target_os = …)` and named as such (`jobs::SystemTable`, `watch`);
//! the only macOS-specific dependencies are `dispatch2`, for `watch`'s vnode
//! sources, and `browser-ipc`, the browser helper's conversation, for `browser::helper`.
//! Values the toolkit reads (the system's language and region) come
//! in as arguments (`child::locale_env`).
//!
//! **Layer:** `bateri → bt-shell-{macos,linux} → bt-shell-common → bt-gpu →
//! {bt-atlas, bt-core}`; nothing here depends upward (`make audit` checks it).

pub mod agent;
pub mod apps;
pub mod browser;
pub mod card_gesture;
pub mod child;
pub mod clock;
pub mod complete;
pub mod config_command;
pub mod digest;
pub mod download;
pub mod environment;
pub mod floating;
pub mod focus;
pub mod font_options;
pub mod full_screen;
pub mod gesture;
pub mod grid;
pub mod groups;
pub mod hold;
pub mod hotkey;
pub mod icon;
pub mod ids;
pub mod jobs;
pub mod kablo;
pub mod keys;
pub mod links;
pub mod moves;
pub mod native_view;
pub mod notices;
pub mod open_with;
#[cfg(test)]
mod outward_contract;
pub mod overview;
pub mod palette;
pub mod paste_folder;
pub mod port_forward;
pub mod ports;
pub mod program;
pub mod quote;
pub mod remote_files;
pub mod remote_helper;
pub mod remote_stats;
pub mod restore;
pub mod retired_holders;
pub mod server_card;
pub mod settings;
pub mod shortcuts;
pub mod split;
pub mod ssh_hosts;
pub mod ssh_route;
#[cfg(test)]
mod ssh_spawners;
pub mod ssh_wrap;
pub mod stage;
pub mod tabs;
pub mod tool_hold;
pub mod undo;
pub mod upload;
pub mod view_ask;
pub mod view_icon;
pub mod view_store;
pub mod view_strip;
// Bodies exist for macOS and Linux only; elsewhere the module is absent
// rather than half-present (a `Notify` without a `Watch`).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod watch;
pub mod web_links;
pub mod zoom;
