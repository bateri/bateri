# bateri's remote bootstrap — POSIX sh, run on the SERVER.
#
# HOW IT GETS THERE: the local `ssh` function runs `bateri ssh-hold`, and a
# new terminal kablo keeps on the server runs `sh -c '<one-liner>' bateri-boot
# <P> <nonce> <version> <tab>` as its program (`bt-shell-common::ssh_wrap`;
# before kablo the same words were the remote command of a wrapped `ssh -t`, run
# through the user's login shell — `$SHELL -c`, which may be fish or csh — and
# `exec`ed into `sh`). The one-liner decodes this file (base64, with the
# decoders' fallback chain) and `eval`s it. This file is therefore free of the
# one-liner's quoting limits; the one-liner is built in Rust, next to the rule
# that keeps it readable by every login shell.
#
# THE FIRST LINE IS A MAGIC LINE: the one-liner runs only a decoded text that
# starts with it — a `base64` that ignored `-d` and printed garbage is never
# `eval`ed. `ssh_wrap` prepends it, together with `bt_cwd`, the starting
# directory, when the session has one.
#
# THE FILES ARE NOT WRITTEN HERE. The shells' files (and this one, for the
# terminals an agent opens) are written to the server over the ssh connection
# the user made, by the call that looks for kablo (`kablo::install::ensure`),
# before the terminal starts: they are too many bytes for the one argument this
# text travels in (Linux takes 128 KiB for one). This text finds them in place
# (step 3), and a shell whose files are not there gets a plain login shell and
# the reason.
#
# WHAT IT DOES, IN ORDER:
#   0. says it runs: `ESC ] 8133 ; i ; up ; {nonce} BEL`, the
#      attempt's nonce from `$2` (`ssh_wrap::remote_command`), before the motd
#      and before every fault — the proof that the server's login shell ran
#      our command, so bateri learns the server as `posix` (the pane matches
#      the nonce against the wrapped argv's). A nonce that is not lowercase
#      hex is not printed (the one-liner's quoting rule: nothing from the
#      command line goes into a sequence unchecked). The one-liner's decode
#      fallback, which never reaches this file, prints the same mark itself.
#      Then the terminal's identity (`LC_TERMINAL`, `LC_TERMINAL_VERSION`,
#      `LC_BATERI_TAB_URL`) is exported for every login shell below
#      — the decode fallback does not (a known limit: it is a server without
#      a base64 decoder, and its `AcceptEnv LC_*` still may).
#      Then, when the payload carries one, it enters the starting directory.
#   1. prints the motd — sshd does not when it runs a command (`do_login` is
#      the interactive login's path). A known limit both ways: a server that
#      turned the motd off for ssh (`PrintMotd no`, no pam_motd) shows it now,
#      and the one-liner's decode fallback prints none; `Last login:` is lost and that is
#      accepted. `~/.hushlogin` silences it, as it
#      silences sshd's.
#   2. checks the login shell: zsh, bash and fish get the integration; any
#      other (sh, csh, BusyBox ash) gets a plain login shell.
#   3. looks for the files under `~/.local/share/bateri/shell/`
#      (the same fixed path every time: a shell reads its files when it
#      starts, so rewriting them under a running shell is harmless and nothing
#      piles up) — the login shell's own entry file. Missing (nothing could be
#      written there: no room, a file where the directory goes) is a fault.
#   4. `exec`s the login shell with the integration (with the blocks'
#      parent, `$1`, in `BATERI_RBLOCK`): zsh through the
#      `ZDOTDIR` swap, bash in POSIX mode with `ENV`, fish through
#      `XDG_DATA_DIRS` → `vendor_conf.d`. Each one reads the user's own login
#      files, unchanged; no rc file on the server is written.
#
# TWO CALLERS, ONE FILE. Besides the one-liner above, `kablo bateri` (`bin/bateri`) starts the
# integrated shell of a terminal an agent opened without a program by running
# THIS FILE, which is among the files written to `$bt_dir/boot.sh`: `sh boot.sh
# '' '' <version> -`. It then runs where the files are (`$0`), prints no motd and
# no proof — an empty nonce is no login attempt — and execs the same login shell.
#
# EVERY FAILURE IS A PLAIN LOGIN SHELL, never a broken connection: the reason
# goes to bateri as `ESC ] 8133 ; f ; {code} BEL` (`write`, `shell`; the
# one-liner says `decode`) and the pane's label shows it. The code is a fixed
# word, never text from the server.
#
# THE LOGIN SHELL'S `$0` IS ITS PATH, not `-zsh`: `exec -a` is not POSIX, so
# the shell is started with `-l` (and bash with `--posix -l`). A login file
# that tests `$0` for a leading `-` sees a difference — a known and narrow one.

# 0. The proof of the attempt, before anything else can fail.
case ${2-} in
  '' | *[!0-9a-f]*) ;;
  *) printf '\033]8133;i;up;%s\007' "$2" ;;
esac

# 0b. The terminal's identity, before every fault: every arm below
# `exec`s a login shell, so the plain ones carry it too. `LC_TERMINAL` is
# fixed (only bateri runs this file); the version (`$3`) and the tab's
# address (`$4`, `bateri://tab/<uuid>` or `-`) come from the wrapped command
# (`ssh_wrap::remote_command`) and are exported only in their own forms. A
# server whose `AcceptEnv LC_*` already brought them gets the same values:
# this is the path of the server that refused them.
LC_TERMINAL=bateri
export LC_TERMINAL
case ${3-} in
  '' | *[!0-9A-Za-z.+-]*) ;;
  *)
    LC_TERMINAL_VERSION=$3
    export LC_TERMINAL_VERSION
    ;;
esac
case ${4-} in
  bateri://tab/?*)
    case ${4#bateri://tab/} in
      *[!0-9A-F-]*) ;;
      *)
        LC_BATERI_TAB_URL=$4
        export LC_BATERI_TAB_URL
        ;;
    esac
    ;;
esac

# 0c. The starting directory: a tab opened by ⌘T from a remote tab carries
# the folder that tab was in, as `bt_cwd` above this file
# (`ssh_wrap::payload`) — absolute, `~` or `~/…`. Before every arm, so a
# plain login shell starts there too. A folder that is not there (or not
# ours to enter) is no fault: the shell starts at home, as a plain `ssh`
# does. `PWD` is exported so the login shell keeps the path as the dock
# showed it — a symlinked folder is not resolved to its target.
case ${bt_cwd-} in
  '~') bt_cwd=$HOME ;;
  '~/'*) bt_cwd=$HOME/${bt_cwd#'~/'} ;;
  /*) ;;
  *) bt_cwd= ;;
esac
if [ -n "$bt_cwd" ] && cd "$bt_cwd" 2>/dev/null; then
  export PWD
fi
unset bt_cwd

bt_fault() {
  printf '\033]8133;f;%s\007' "$1"
}

bt_login() {
  exec "${SHELL:-/bin/sh}" -l
}

# A PROGRAM TO BRING BACK after a restart (`KABLO_RUN_FILE`: kablo's pending command, one
# argument a line) is the integrated shell's job (`resume.*`, beside its files). A shell without
# the integration would never read it, so it is started from here: behind the login shell's
# startup files, as `sh`'s arguments — no argument is read as shell text —, with the program
# found on `PATH` or given by its absolute path, never a builtin. The login shell follows it.
# It cannot be stopped there: no shell above it could take it back.
bt_resume() {
  bt_file=${KABLO_RUN_FILE-}
  unset KABLO_RUN_FILE
  if [ -z "$bt_file" ] || [ ! -r "$bt_file" ]; then
    return 0
  fi
  set --
  while IFS= read -r bt_line; do
    set -- "$@" "$bt_line"
  done <"$bt_file"
  rm -f "$bt_file"
  [ $# -gt 0 ] || return 0
  # shellcheck disable=SC2016
  bt_run='trap : INT QUIT
bt_from_dir=$1
shift
bt_program=
case $1 in
  /*) bt_program=$1 ;;
  *)
    set -f
    IFS=:
    for bt_from in $PATH; do
      if [ -f "${bt_from:-.}/$1" ] && [ -x "${bt_from:-.}/$1" ]; then
        bt_program=${bt_from:-.}/$1
        break
      fi
    done
    unset IFS
    set +f
    ;;
esac
if [ -n "$bt_program" ]; then
  bt_name=${1##*/}
  if [ "$bt_name" = sh ]; then
    case ${2-} in */*) bt_name=${2##*/} ;; esac
  fi
  shift
  if cd -- "$bt_from_dir"; then
    printf "\033[2mbateri: resuming %s\033[22m\n" "$(printf %s "$bt_name" | tr -d "[:cntrl:]")"
    "$bt_program" "$@"
  fi
else
  printf "bateri: %s: command not found\n" "$(printf %s "$1" | tr -d "[:cntrl:]")" >&2
fi
exec "${SHELL:-/bin/sh}" -l'
  case ${SHELL##*/} in
    sh | bash | zsh | dash | ash | ksh | mksh)
      exec "$SHELL" -l -i -c 'exec /bin/sh -c "$@"' bateri "$bt_run" bateri "$PWD" "$@"
      ;;
    fish)
      exec "$SHELL" -l -i -c 'exec /bin/sh -c $argv' "$bt_run" bateri "$PWD" "$@"
      ;;
    *)
      exec /bin/sh -c "$bt_run" bateri "$PWD" "$@"
      ;;
  esac
}

# A plain login shell, the program to bring back first.
bt_plain() {
  bt_resume
  bt_login
}

# 1. The motd: Ubuntu's PAM writes the dynamic one at every login (also this
# one) and prints it before the static file; the two can be one file. Not for
# a terminal `kablo bateri` starts (no nonce): that is no login.
if [ -n "${2-}" ] && [ ! -e "$HOME/.hushlogin" ]; then
  if [ -r /run/motd.dynamic ]; then
    cat /run/motd.dynamic
  fi
  if [ -r /etc/motd ] && ! [ /etc/motd -ef /run/motd.dynamic ]; then
    cat /etc/motd
  fi
fi

# 2. The login shell, by name.
bt_shell=${SHELL##*/}
case $bt_shell in
  zsh | bash | fish) ;;
  *)
    bt_fault shell
    bt_plain
    ;;
esac

# 3. The files, where the call that wrote them put them: under the home, in the one place the
# wrappers and kablo look in.
bt_dir=$HOME/.local/share/bateri/shell
# Run from its own file, it is where the files are, whatever the environment.
case $0 in
  /*/boot.sh) bt_dir=${0%/boot.sh} ;;
esac

# The login shell's entry file, the one thing it cannot start without: a file that is not there
# is a write that failed (or never was).
case $bt_shell in
  zsh) bt_entry=zsh/.zshenv ;;
  bash) bt_entry=bash/bateri.bash ;;
  fish) bt_entry=fish/vendor_conf.d/bateri.fish ;;
esac
if [ ! -r "$bt_dir/$bt_entry" ]; then
  bt_fault write
  bt_plain
fi
# Files from before a program could be brought back: it is started as for a plain shell.
if [ -n "${KABLO_RUN_FILE-}" ] && [ ! -r "$bt_dir/$bt_shell/resume.$bt_shell" ]; then
  bt_resume
fi

# The remote blocks' parent: the local block of the `ssh`
# command, `sh -c`'s `$1` (`ssh_wrap::remote_command`), handed to the login
# shell's script, which takes it out of the environment again. Digits only;
# without it the scripts print no block marks.
case ${1-} in
  '' | *[!0-9]*) unset BATERI_RBLOCK ;;
  *)
    BATERI_RBLOCK=$1
    export BATERI_RBLOCK
    ;;
esac

# 4. The login shell with the integration.
case $bt_shell in
  zsh)
    # The `ZDOTDIR` swap (`zsh/zdotdir.zsh`, shared with the local wrapper).
    # A `ZDOTDIR` in this environment is NOT the user's starting value: sshd
    # ran the first hop as `zsh -c`, which already read `~/.zshenv`, and the
    # common `export ZDOTDIR=~/.config/zsh` there would make the swap skip
    # `~/.zshenv` itself. A plain `ssh` login starts without one, so the swap
    # starts without one too and reads `~/.zshenv`, which sets it again.
    unset BATERI_ZDOTDIR
    ZDOTDIR=$bt_dir/zsh
    export ZDOTDIR
    bt_login
    ;;
  bash)
    # `--rcfile` is ignored by a login shell, so bash starts in POSIX mode,
    # where an interactive shell reads only `$ENV` (kitty's method); our file
    # leaves POSIX mode and reads the login files in bash's own order. The
    # user's `ENV`, if any, travels in `BATERI_ENV`. POSIX mode's history file
    # would be `~/.sh_history`: without a `HISTFILE` of the user's, bash's own
    # default is set here and our file unexports it again.
    #
    # BEFORE BASH 4, `--rcfile` (measured: Apple's `/bin/bash` 3.2 ignores
    # `$ENV` under `--posix`): an interactive non-login shell that reads our
    # file, which reads the login files all the same — only `logout` and
    # `~/.bash_logout` are lost there.
    if [ -n "${ENV+x}" ]; then
      BATERI_ENV=$ENV
      export BATERI_ENV
    fi
    bt_rc=$bt_dir/bash/bateri.bash
    bt_major=$("$SHELL" -c 'echo "${BASH_VERSINFO[0]}"' 2>/dev/null)
    case $bt_major in
      [4-9] | [1-9][0-9])
        if [ -z "${HISTFILE+x}" ]; then
          HISTFILE=$HOME/.bash_history
          BATERI_HISTFILE=unexport
          export HISTFILE BATERI_HISTFILE
        fi
        ENV=$bt_rc
        export ENV
        exec "$SHELL" --posix -l
        ;;
      *)
        exec "$SHELL" --rcfile "$bt_rc" -i
        ;;
    esac
    ;;
  fish)
    # fish reads `vendor_conf.d` from every `XDG_DATA_DIRS` entry; ours is put
    # first and our file takes it out again (`BATERI_FISH_DIR` names it).
    #
    # Unset stays unset, but not as "just ours": fish computes its
    # `vendor_conf.d`, `functions` and `completions` paths from the variable at
    # startup, so a list holding only our directory would drop the two the
    # specification names as the default for an unset one
    # (`/usr/local/share` and `/usr/share`) for the whole session. They are
    # written after ours and `BATERI_XDG_UNSET` tells our file to unset the
    # variable again when it takes ours out.
    BATERI_FISH_DIR=$bt_dir
    export BATERI_FISH_DIR
    if [ -n "${XDG_DATA_DIRS-}" ]; then
      XDG_DATA_DIRS=$bt_dir:$XDG_DATA_DIRS
    else
      XDG_DATA_DIRS=$bt_dir:/usr/local/share:/usr/share
      BATERI_XDG_UNSET=1
      export BATERI_XDG_UNSET
    fi
    export XDG_DATA_DIRS
    # A program to bring back is run by `resume.fish` as the init command, behind the startup
    # files.
    if [ -n "${KABLO_RUN_FILE-}" ]; then
      exec "$SHELL" -l -C 'if functions -q __bateri_resume; __bateri_resume; end'
    fi
    bt_login
    ;;
esac
bt_login
