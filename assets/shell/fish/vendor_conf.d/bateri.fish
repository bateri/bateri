# bateri's LOCAL fish wrapper — a `vendor_conf.d` file.
#
# fish reads `vendor_conf.d` from every `XDG_DATA_DIRS` entry, before the
# user's `config.fish`, and we touch none of the user's files: the terminal put
# our directory first in `XDG_DATA_DIRS`, and the first thing this file does is
# take it out again, so child processes see the user's own value. The user's
# files and universal variables are read, never written (the `make audit` gate).
#
# CONTRACT (the setting side is `bt-shell-macos`'s `launch::integration_env`):
#   BATERI_FISH_DIR   the `XDG_DATA_DIRS` entry that is ours; taken out below.
#   BATERI_XDG_UNSET  `XDG_DATA_DIRS` was unset: the terminal wrote fish's own
#                     defaults after ours (fish computes the `vendor_conf.d`,
#                     `functions` and `completions` search paths from the
#                     variable at startup, and ours alone would have dropped
#                     `/usr/local/share/fish` and `/usr/share/fish` for the
#                     whole session), so "taking ours out" means unsetting it.
#   BATERI_DOCK       if `off`, there is no dock in this session. Absent means
#                     there is one, and then the PROMPT IS THE TERMINAL'S: it
#                     draws the input line in the dock from the cells fish
#                     painted, and what fish prints as the prompt is only the
#                     contract below. `off` leaves the user's prompt in place
#                     and adds the marks around it (the `"blocks"` setting).
#   BATERI_COMPLETE   if `off`, Tab's matches are listed by fish as they always were
#                     (`[shell] completion_list = false`). Absent: the terminal shows them.
#   BATERI_BIN, BATERI_SSH_INSTANCE, BATERI_SSH_CWD
#                     the `ssh` function's inputs, as in the zsh wrapper (the last one is no
#                     input any more; it is only taken out of the environment).
#
# All of them are ours, so they are taken out of the environment too
# (children have no use for them).

if set -q BATERI_FISH_DIR
    set -l __bateri_dirs (string split : -- "$XDG_DATA_DIRS")
    if set -l __bateri_at (contains -i -- $BATERI_FISH_DIR $__bateri_dirs)
        set -e __bateri_dirs[$__bateri_at]
    end
    if set -q BATERI_XDG_UNSET; or not set -q __bateri_dirs[1]
        set -e XDG_DATA_DIRS
    else
        set -gx XDG_DATA_DIRS (string join : -- $__bateri_dirs)
    end
    set -e BATERI_FISH_DIR
    set -e BATERI_XDG_UNSET
end

# Read before the interactive check, so a non-interactive fish does not pass
# them on.
set -g __bateri_bin ""
set -g __bateri_ssh_instance ""
set -q BATERI_BIN; and set __bateri_bin $BATERI_BIN
set -q BATERI_SSH_INSTANCE; and set __bateri_ssh_instance $BATERI_SSH_INSTANCE
set -e BATERI_BIN BATERI_SSH_INSTANCE BATERI_SSH_CWD
if test "$BATERI_DOCK" = off
    set -g __bateri_dock 0
else
    set -g __bateri_dock 1
end
set -g __bateri_list 1
test "$BATERI_COMPLETE" = off; and set -g __bateri_list 0
set -e BATERI_DOCK BATERI_COMPLETE

# A PROGRAM TO BRING BACK after a restart is `resume.fish`'s, shared with the server's
# wrapper: it takes `KABLO_RUN_FILE` out of the environment and runs the command at the first
# prompt. Without the file the shell is the user's.
set -l __bateri_resume_file (status dirname)/../resume.fish
if test -r $__bateri_resume_file
    source $__bateri_resume_file
end

status is-interactive; or return

# `bateri`, the agent's command, as the app wrote it to this Mac (`bin/bateri` under
# `~/.local/share/bateri/shell`, never `XDG_DATA_HOME`: the app's environment and a login shell's
# are not the same), on `PATH` once. This file is read before the user's `config.fish`, so it is
# done at the first prompt, after it; and with `set -g`, for this session only (`fish_add_path`
# would write a universal variable to the user's configuration). Where `[commands] level = "off"`
# the app does not write the command and there is nothing to add.
function __bateri_path --on-event fish_prompt
    functions -e __bateri_path
    set -l bt_bin $HOME/.local/share/bateri/shell/bin
    if test -x $bt_bin/bateri; and not contains -- $bt_bin $PATH
        set -gx PATH $bt_bin $PATH
    end
    # The programs bateri follows (`~/.local/share/bateri/apps/bin`, beside `shell`) go at the END
    # of `PATH`, once: unlike the agent's command they never stand in for a command the system or
    # the user has. The folder need not be there yet: the first shell of a first visit starts
    # before the first program is put in it, and an entry for a folder that is not there does no
    # harm.
    set -l bt_apps $HOME/.local/share/bateri/apps/bin
    if not contains -- $bt_apps $PATH
        set -gx PATH $PATH $bt_apps
    end
end

# The agents' function (`agents.fish`, one level above this directory, shared with the server's
# wrapper): it defines itself at the first prompt, after `config.fish`, so that a `claude` of the
# user's is seen and wins. Without the file the shell is the user's.
set -l __bateri_agents_file (status dirname)/../agents.fish
if test -r $__bateri_agents_file
    source $__bateri_agents_file 2>/dev/null
end

# The dock's prompt (`dock.fish`, one level above this directory, shared with the server's wrapper).
# Without the file the prompt is the user's, with the marks around it, as for `"blocks"`.
if test $__bateri_dock = 1
    set -l __bateri_dock_file (status dirname)/../dock.fish
    if test -r $__bateri_dock_file
        source $__bateri_dock_file
    else
        set -g __bateri_dock 0
    end
end

# The completion list (`complete.fish`, one level above this directory, shared with the server's
# wrapper): Tab's matches, shown by the terminal. It stands without a dock too. Without the file Tab
# is the user's.
if test $__bateri_list = 1
    set -l __bateri_list_file (status dirname)/../complete.fish
    test -r $__bateri_list_file; and source $__bateri_list_file
end

# "Has a command run since the last prompt": `D` is printed only after a
# command that really ran. An Enter on an empty line draws a new prompt but no
# command finished.
set -g __bateri_ran 0
# Block counter. Every prompt opens a block and its id enters both OSC 133
# (`bt_block=`) and the prompt's cells (OSC 8): the terminal reads which line a
# block started on from the grid on every frame, so it stays right after
# scrolling and reflow. The field is ours, not `aid`, which the spec reserves
# for a constant application id.
set -g __bateri_block 0
# The text of `fish_prompt` as we left it (see `__bateri_wrap`).
set -g __bateri_defn ""

# Before the prompt: the finished command's code (`D`) then the new block (`A`).
#
# THE BLOCK ADVANCES HERE AND NOWHERE ELSE. fish 4 erases a cancelled line in
# place and runs no prompt function; a syntax error leaves the line editable.
# Neither starts a new prompt, so neither starts a new block (a counter moved by
# `fish_cancel` would leave the book at N+1 while the grid's cached anchor
# still says N). The prompt function itself is no place either: fish runs it
# again without a command to redraw (a resize, `repaint`).
function __bateri_begin --on-event fish_prompt
    set -g __bateri_block (math $__bateri_block + 1)
    printf '\e]133;A;bt_block=%s\a' $__bateri_block
    if test $__bateri_dock = 1
        set -g __bateri_dock_anchor bateri://block/$__bateri_block
        __bateri_take
    else
        __bateri_wrap
    end
    __bateri_cwd
    if test $__bateri_dock = 1
        __bateri_branch
    end
    __bateri_ssh_arm
end

# `D` closes the FINISHED block: the counter has not moved yet.
function __bateri_end --on-event fish_postexec
    set -l code $status
    if test $__bateri_ran = 1
        set -g __bateri_ran 0
        # The alternate screen a program that is over left on goes with it, its
        # kitty key stack first, before `D` (the zsh script says why). Not for one
        # that is only stopped: fish says 0 for a job ⌃Z stopped, so the job list
        # is asked — a builtin, through a pipe so that no job leaves `string`
        # reading the terminal. Any stopped job holds it back: a program that dies
        # while another waits stopped keeps its screen (a known limit).
        if not jobs 2>/dev/null | string match -qr '\tstopped\t'
            printf '\e[<4096u\e[?1049l'
        end
        printf '\e]133;D;%s;bt_block=%s\a' $code $__bateri_block
        # The input modes the command left on go with it (the zsh script says
        # why). fish drops a mouse report, but the terminal goes on sending
        # them instead of selecting. fish sets its own kitty flags at its
        # prompt, after this; it pushes none, so the pop takes only the dead
        # program's.
        printf '\e[?1000;1002;1003;1004;1005;1006;1016;2048l\e[<4096u'
        # So does the title it set (the zsh script says why). fish names the
        # window itself as it draws the prompt (`fish_title`), after this.
        printf '\e[23t'
    end
end

# The anchor of the block a program brought back is (`resume.fish`): no prompt is drawn in
# front of it to carry one.
function __bateri_resume_anchor
    printf '\e]8;;bateri://block/%s\a' $__bateri_block
end

# Right before a command runs: the line is finished (`8133;e`, with a dock), the
# anchor closes, output begins (`C`).
#
# The link stays open through the whole input line: every cell fish draws
# carries the id. Closing it here puts the command's output outside it, so the
# mark sits on the command's own line, not on its output.
#
# `e` is what hands the line from the dock back to the grid in one step. Enter
# has already moved the cursor down a row by the time this runs, and without it
# the dock would show the new, empty row until `C` arrives. fish's own `C`
# comes first and ours right after (measured), so `e` cannot wait for ours.
function __bateri_start --on-event fish_preexec
    set -g __bateri_ran 1
    if test $__bateri_dock = 1
        printf '\e]8133;e\a'
    end
    # The title as the command finds it, for `__bateri_end` to put back.
    printf '\e]8;;\a\e]133;C\a\e[22t'
end

# The prompt the terminal reads blocks from when there is no dock (`BATERI_DOCK`
# is `off`): the user's own, with an anchor in front and the end mark behind.
#
# The user's function is COPIED and the copy is what the wrapper calls; it is
# never erased first, so a copy that fails leaves the user's prompt exactly as it
# was. The wrapper is redefined whenever the definition in force is not the one
# we left, which is also how a theme that rewrites `fish_prompt` after
# `config.fish` (or `fish_config prompt choose`) is taken back at the next
# prompt. A user who erased the function has no prompt to wrap and gets none.
#
# The anchor is an id-carrying OSC 8 link laid over the prompt's cells, in the
# prompt's own text so a prompt fish draws again from its cache keeps it. It
# is a prefix: OSC 8 does not nest, so a prompt link of the user's replaces ours
# for the cells after it (a known limit, a stripe missing, not a wrong one).
#
# A KNOWN LIMIT: a handler of the user's on the same event that rewrites
# `fish_prompt` runs after ours, as fish runs the handlers in the order they
# were defined, and wins every prompt; those blocks have no anchor, so no
# stripe, not a wrong one.
#
# The user's prompt runs FIRST, in a command substitution, so it sees the
# `$status` and `$pipestatus` fish handed to the prompt; any command before it
# would overwrite both. The lines are joined back the way fish joins the lines
# of the output of a prompt function, so a trailing newline is dropped exactly
# as fish drops it.
function __bateri_wrap
    functions -q fish_prompt; or return
    set -l current (functions fish_prompt | string collect)
    test "$current" = "$__bateri_defn"; and return
    functions -e __bateri_user_prompt
    functions -c fish_prompt __bateri_user_prompt; or return
    function fish_prompt --description 'bateri: the prompt with the block marks'
        set -l lines (__bateri_user_prompt)
        printf '\e]8;;bateri://block/%s\a' $__bateri_block
        set -q lines[1]; and printf '%s' $lines[1]
        set -q lines[2]; and printf '\n%s' $lines[2..-1]
        printf '\e]133;B\a'
    end
    set -g __bateri_defn (functions fish_prompt | string collect)
end

# Reports the working directory with OSC 7. The authority is empty
# (`file:///…`): the terminal's gate counts a named host as foreign, and an
# empty one cannot go stale when the machine is renamed. fish prints its own
# report too, with the host's name, where it recognises the terminal; ours is
# there for the fish versions that do not.
function __bateri_cwd
    printf '\e]7;file://%s\a' (string escape --style=url -- $PWD)
end

# Sends the git branch through the dock's channel; empty if it is not a
# repository. A single `git` fork in the usual case, per prompt. The
# environment report rides after it (`__bateri_env_fields`).
function __bateri_branch
    set -l ref (command git rev-parse --abbrev-ref HEAD 2>/dev/null)
    # `HEAD` is the answer of a detached HEAD, not a branch name: the short SHA.
    if test "$ref" = HEAD
        set ref (command git rev-parse --short HEAD 2>/dev/null)
    end
    set -l branch (printf %s "$ref" | command base64 | string join '')
    __bateri_env_fields
    printf '\e]8133;b;%s%s\a' "$branch" "$__bateri_env_wire"
end

# The environment the dock's context row shows, as five more `8133;b` fields:
# `VIRTUAL_ENV`, `VIRTUAL_ENV_PROMPT`, `CONDA_PREFIX`, `CONDA_PROMPT_MODIFIER`
# and the `node` fish would run, each base64, empty when unset — the zsh
# wrapper's report. The terminal reads the files they name and runs nothing;
# the prompt fish draws is ours, so the name `activate.fish` puts in front of
# the user's is not on screen.
#
# ENCODED ONLY WHEN SOMETHING CHANGED: each field is a `base64` fork, and the
# values change only at an `activate`, a `conda activate` or a `nvm use`.
# `command -s` is fish's own lookup, no fork. An empty field is an empty
# element, not a missing one, so the fields keep their places.
function __bateri_env_fields
    set -l node (command -s node)
    set -l fields "$VIRTUAL_ENV" "$VIRTUAL_ENV_PROMPT" "$CONDA_PREFIX" "$CONDA_PROMPT_MODIFIER" "$node"
    set -l raw (string join \x1f -- $fields)
    if set -q __bateri_env_wire; and test "$raw" = "$__bateri_env_raw"
        return
    end
    set -l out
    for field in $fields
        if test -n "$field"
            set -a out (printf %s "$field" | command base64 | string join '')
        else
            set -a out ''
        end
    end
    set -g __bateri_env_raw "$raw"
    set -g __bateri_env_wire (string join '' -- ';'$out)
end

# The `ssh` function, defined at the first prompt — after `config.fish` — so a
# `ssh` function or alias of the user's is seen and wins (a known limit: theirs
# bypasses the integration). Only with the binary's path.
function __bateri_ssh_arm
    set -q __bateri_ssh_armed; and return
    set -g __bateri_ssh_armed 1
    test -n "$__bateri_bin"; or return
    functions -q ssh; and return
    function ssh --description 'bateri: ssh through the remote integration'
        __bateri_ssh $argv
    end
end

# Runs the user's `ssh`: as a terminal kept on the server when bateri says so,
# else plain `command ssh $argv`. The zsh wrapper's, in what it does:
# `bateri ssh-hold -- <args…>` stands in the `ssh`'s place, asks the running
# bateri for the terminal and only carries bytes; every decision (which call is
# interactive, the settings, `ssh -G`, whether the server can keep a terminal,
# the password and the server's key — asked on this terminal by ssh itself) is
# the binary's, and whatever it cannot do before a terminal is shown, it
# replaces itself with the plain `ssh` with the arguments as typed. Plain
# without asking when it could not work: stdin and stdout must be terminals,
# there is the binary and the directory of bateri's sockets, and no local
# multiplexer. `BATERI_SSH_INSTANCE` is set for the one command only (`env`):
# the shell erased it at startup.
function __bateri_ssh
    if set -q TMUX; or set -q STY; or not isatty stdin; or not isatty stdout
        command ssh $argv
        return
    end
    if not test -x "$__bateri_bin"; or test -z "$__bateri_ssh_instance"
        command ssh $argv
        return
    end
    env BATERI_SSH_INSTANCE=$__bateri_ssh_instance $__bateri_bin ssh-hold -- $argv
end
