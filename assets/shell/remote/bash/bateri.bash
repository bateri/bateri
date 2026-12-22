# bateri's REMOTE bash wrapper — read as `$ENV` by `bash --posix -l`.
#
# WHY POSIX MODE: `--rcfile` is ignored by a login shell, and a login shell is
# what sshd would have started. In POSIX mode an interactive bash reads
# `$ENV` and no other startup file (kitty's method), so this file runs first,
# leaves POSIX mode and reads the login files itself — in bash's own order:
# `/etc/profile`, then the first readable of `~/.bash_profile`,
# `~/.bash_login`, `~/.profile`. The shell stays a real login shell: `logout`
# works and `~/.bash_logout` is read on exit. Before bash 4 the bootstrap
# starts it with `--rcfile` instead (`boot.sh`); this file is the same.
#
# THE USER'S FILES ARE READ AT THE TOP LEVEL, not from a function: `declare`
# and `local` inside a function are local, so `declare -x PATH=…` would be
# undone on return (the trap the zsh wrapper measured). They are
# read, never written (the `make audit` gate).

# `ENV` is ours only for this start: the user's own value comes back, and
# without one it goes, so child shells do not read this file. (Under
# `--rcfile`, before bash 4, the bootstrap left `ENV` as it was and saved it
# all the same, so the same lines put it back.) The history file the
# bootstrap named for POSIX mode is bash's default, not an export of the
# user's.
if [ -n "${BATERI_ENV+x}" ]; then
  ENV=$BATERI_ENV
  unset BATERI_ENV
else
  unset ENV
fi
# The blocks' parent: the local `ssh` block the bootstrap
# exported; ours, so out of the environment (the zsh wrapper's reason).
__bateri_rblock=${BATERI_RBLOCK-}
unset BATERI_RBLOCK
# The dock's tier is the Mac's `[shell] integration`: `off` there is `"blocks"` (no dock), anything
# else is the dock. It is READ, not taken out: it stays in the environment so that `bateri`, the
# agent's command, hands it to the terminals it opens (`bin/bateri`).
__bateri_dock=1
if [ "${BATERI_DOCK-}" = off ]; then
  __bateri_dock=0
fi
# Tab's list is the Mac's `[shell] completion_list`, read and left in the same way.
__bateri_list=1
if [ "${BATERI_COMPLETE-}" = off ]; then
  __bateri_list=0
fi
if [ "${BATERI_HISTFILE-}" = unexport ]; then
  export -n HISTFILE
fi
unset BATERI_HISTFILE
set +o posix

# A PROGRAM TO BRING BACK after a restart is `resume.bash`'s, shared with the Mac's own
# wrapper: it takes `KABLO_RUN_FILE` out of the environment here, before the user's files, and
# runs the command at the first prompt. Without the file the shell is the user's.
if [[ -r ${BASH_SOURCE[0]%/*}/resume.bash ]]; then
  . "${BASH_SOURCE[0]%/*}/resume.bash"
fi

if [ -r /etc/profile ]; then
  . /etc/profile
fi
for __bateri_login in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
  if [ -r "$__bateri_login" ]; then
    . "$__bateri_login"
    break
  fi
done
unset __bateri_login

# `bateri`, the agent's command (`bin/bateri`, beside the `bash` directory this
# file is in), on `PATH` once and after the user's login files have set theirs.
__bateri_bin=${BASH_SOURCE[0]%/bash/bateri.bash}/bin
if [ -x "$__bateri_bin/bateri" ]; then
  case ":$PATH:" in
    *":$__bateri_bin:"*) ;;
    *) PATH=$__bateri_bin:$PATH ;;
  esac
fi
# The programs bateri follows (`apps/bin`, beside the `shell` directory) go at the END of `PATH`,
# once, so none of them stands in for a command the server has. The folder need not be there yet:
# the first shell of a first visit starts before the first program is put in it, and an entry for
# a folder that is not there does no harm.
__bateri_apps=${__bateri_bin%/*/*}/apps/bin
case ":$PATH:" in
  *":$__bateri_apps:"*) ;;
  *) PATH=$PATH:$__bateri_apps ;;
esac
unset __bateri_bin __bateri_apps

# The agents' function (`agents.bash`, beside this file, shared with the Mac's own wrapper), after
# the user's login files: a `claude` function of theirs is seen and wins. Without the file, or if
# it fails, the shell is the user's.
__bateri_agents_file=${BASH_SOURCE[0]%/*}/agents.bash
if [[ -r $__bateri_agents_file ]]; then
  . "$__bateri_agents_file" 2> /dev/null
fi
unset __bateri_agents_file

# Reports the working directory with OSC 7, per prompt (from `__bateri_precmd`).
#
# THE AUTHORITY IS THE SERVER'S NAME (the zsh wrapper's reason): a foreign
# authority reaches bateri's remote slot even before the remote probe lands.
__bateri_cwd() {
  local REPLY
  __bateri_percent "$PWD"
  printf '\033]7;file://%s%s\007' "$HOSTNAME" "$REPLY"
}

# Percent-encodes `$1` (RFC 3986's unreserved set + `/`) into `REPLY`, byte by
# byte: `LC_ALL=C` makes every element a byte and `'c` its value — masked,
# because bash 3.2 sign-extends a byte above 0x7F (`ğ` would read as
# `%FFFFFFFFFFFFFFC4`).
__bateri_percent() {
  local LC_ALL=C s=$1 out= c i n
  for (( i = 0; i < ${#s}; i++ )); do
    c=${s:i:1}
    case $c in
      [A-Za-z0-9/._~-]) out+=$c ;;
      *)
        printf -v n '%d' "'$c"
        printf -v c '%%%02X' $(( n & 255 ))
        out+=$c
        ;;
    esac
  done
  REPLY=$out
}

# The command blocks on the server: the zsh wrapper's `D`/`A`/`C`
# with our remote field, `bt_remote=<P>.<S>.<n>` (`P` the local `ssh` block,
# `S` this shell's pid — two shells under one `ssh` command line are two
# trails — and `n` its counter) — never `bt_block=`, which bateri reads as the local
# shell's. WITHOUT A DOCK (`BATERI_DOCK=off`, the Mac's `"blocks"`) the anchor is printed and the
# user's `PS1` is not touched, no `B`. WITH ONE the prompt is the terminal's, as on the Mac
# (`dock.bash`): the anchor, the `B` and the dock's events all carry the same identity.
#
# THE CLOSING NEEDS `PS0` (bash 4.4): the only hook between reading a command
# and running it without a `DEBUG` trap (which is the user's). Before 4.4
# there is nothing to close the anchor with, and an anchor left open would
# run over every output row — so no block marks at all there. `PS0` is
# expanded in this shell, and an arithmetic subscript is how it sets the
# "a command ran" flag without printing (`${…[…]-}`: empty even under
# `set -u`); an empty line reads no command and prints no `PS0`, so it
# closes no block — zsh's `preexec` rule.
#
# A KNOWN LIMIT: a `PROMPT_COMMAND` of the user's runs after ours and its
# output carries the anchor (ours must run first to read `$?`); the mark then
# sits on that output's row.
__bateri_block=0
__bateri_ran=0
# A stopped command's statuses, with this server's signal numbers (the local wrapper's reason).
__bateri_stopped=
for __bateri_signal in $(kill -l TSTP STOP TTIN TTOU 2> /dev/null); do
  __bateri_stopped+=" $((128 + __bateri_signal))"
done
unset __bateri_signal
__bateri_blocks=
if [[ $__bateri_rblock =~ ^[0-9]+$ ]] &&
  (( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404 )); then
  __bateri_blocks=1
  __bateri_rshell=$__bateri_rblock.$$
  # The dock needs the blocks (its events carry the same identity) and its functions, the file
  # beside this one (`dock.bash`, shared with the Mac's own wrapper); without either the shell
  # is as it is without a dock.
  __bateri_dock_file=${BASH_SOURCE[0]%/*}/dock.bash
  if (( __bateri_dock )) && [[ -r $__bateri_dock_file ]]; then
    . "$__bateri_dock_file"
  else
    __bateri_dock=0
  fi
  unset __bateri_dock_file
  # The completion list's functions (`complete.bash`, beside this file, shared with the Mac's own
  # wrapper). A request carries the blocks' identity too; it stands without a dock.
  __bateri_list_file=${BASH_SOURCE[0]%/*}/complete.bash
  if (( __bateri_list )) && [[ -r $__bateri_list_file ]]; then
    . "$__bateri_list_file"
  else
    __bateri_list=0
  fi
  unset __bateri_list_file
  # With a dock the line is handed back to the grid first (`8133;e`): Enter has already moved
  # the caret down a row by the time `PS0` is printed, and until `e` arrives the dock would show
  # the new, empty row (the local wrapper says so at length).
  __bateri_ps0_end=
  if (( __bateri_dock )); then
    __bateri_ps0_end='\e]8133;bt_remote=${__bateri_rshell}.${__bateri_block};e\a'
  fi
  PS0='${__bateri_none[__bateri_ran=1]-}'$__bateri_ps0_end'\e]8;;\a\e]133;C;bt_remote=${__bateri_rshell}.${__bateri_block}\a\e[22t'"${PS0-}"
  unset __bateri_ps0_end
else
  __bateri_dock=0 __bateri_list=0
fi

# Before the prompt: the directory, the finished command's `D`, the next
# prompt's `A` and its anchor. The status of the command that ran is kept: a
# `PROMPT_COMMAND` after ours may read `$?`.
__bateri_precmd() {
  local status=$?
  __bateri_cwd
  if [[ -n $__bateri_blocks ]]; then
    if (( __bateri_ran )); then
      __bateri_ran=0
      # The screen a program that is over left on, before `D` (the local wrapper's reasons).
      [[ " $__bateri_stopped " == *" $status "* ]] || printf '\033[<4096u\033[?1049l'
      printf '\033]133;D;%s;bt_remote=%s.%s\007' "$status" "$__bateri_rshell" "$__bateri_block"
      # The input modes the command left on go with it, and the title it set (the local
      # wrapper's reasons).
      printf '\033[?1000;1002;1003;1004;1005;1006;1016;2048l\033[<4096u\033[23t'
    fi
    __bateri_block=$(( __bateri_block + 1 ))
    printf '\033]133;A;bt_remote=%s.%s\007' "$__bateri_rshell" "$__bateri_block"
    # With a dock the anchor is in the prompt itself (`__bateri_prompt`), so that a prompt readline
    # draws again keeps it.
    if (( ! __bateri_dock )); then
      printf '\033]8;;bateri://rblock/%s.%s\007' "$__bateri_rshell" "$__bateri_block"
      (( __bateri_list )) && __bateri_complete_arm
    fi
  fi
  return $status
}

if (( __bateri_dock )); then
  # The prompt is the terminal's: `dock.bash` sets it, with this shell's identity, at every
  # prompt, LAST in `PROMPT_COMMAND` (a theme's entries come before it, and it sees what they wrote).
  __bateri_prompt() {
    local status=$?
    __bateri_dock_ps1 "bateri://rblock/$__bateri_rshell.$__bateri_block" "$__bateri_rshell.$__bateri_block"
    (( __bateri_list )) && __bateri_complete_arm
    return $status
  }
  __bateri_hook_prompt_command
else
  # First, so `$?` is still the command's when it runs; appended to whatever the
  # user's files set (a bash 5.1 array keeps its other elements).
  PROMPT_COMMAND="__bateri_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
fi

# A program brought back is a block of its own (`resume.bash`): the anchor on the line that
# names it, the line handed back to the grid where there is a dock, and what `PS0` prints in
# front of a command. Without blocks it is only the line.
__bateri_resume_open() {
  if [[ -z $__bateri_blocks ]]; then
    printf '%s\n' "$1"
    return
  fi
  printf '\033]8;;bateri://rblock/%s.%s\007%s\n' "$__bateri_rshell" "$__bateri_block" "$1"
  if (( __bateri_dock )); then
    printf '\033]8133;bt_remote=%s.%s;e\007' "$__bateri_rshell" "$__bateri_block"
  fi
  printf '\033]8;;\a\033]133;C;bt_remote=%s.%s\007\033[22t' "$__bateri_rshell" "$__bateri_block"
  __bateri_ran=1
}
if declare -F __bateri_resume_arm > /dev/null; then
  __bateri_resume_arm
fi
