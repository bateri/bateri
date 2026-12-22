# bateri — brings a program back after a restart. Shared by the Mac's wrapper and the server's;
# `source`d by both before the user's files.
#
# kablo starts a terminal again with `KABLO_RUN_FILE`, a file of its own that holds the command
# that was reported for it, one argument a line. The variable leaves the environment here, so
# nothing the shell starts sees it, and the directory the shell was started in is kept: that is
# where the command belongs, whatever a startup file does with `cd`.
#
# At the first prompt the command is RUN AS A LINE: ` bateri-resume` is put on the command line
# and accepted, so it is a command like any typed one — a block with its time and status, a job
# that ⌃Z stops and `fg` brings back, behind every prompt hook. Not from a prompt hook: a theme
# that holds the terminal until the shell is idle (Powerlevel10k's instant prompt) would have the
# program read nothing and write to a file. The line is written into a history list of its own,
# which goes at the next prompt.
if [[ -n ${KABLO_RUN_FILE-} ]]; then
  typeset -g __bateri_run_file=$KABLO_RUN_FILE __bateri_run_dir=$PWD

  # Called once the user's files are read (`__bateri_hooks`).
  __bateri_resume_setup() {
    builtin cd -- $__bateri_run_dir 2>/dev/null
    if autoload -Uz +X add-zle-hook-widget 2>/dev/null; then
      typeset -g __bateri_resume_hooked=1
      add-zle-hook-widget line-init __bateri_resume_line
    else
      (( ${+widgets[zle-line-init]} )) && zle -A zle-line-init __bateri_resume_was
      zle -N zle-line-init __bateri_resume_line
    fi
  }

  __bateri_resume_line() {
    # Only at the shell's own prompt: a `vared` in a startup file is a line editor too.
    [[ $CONTEXT == start ]] || return 0
    if (( ${+__bateri_resume_hooked} )); then
      add-zle-hook-widget -d line-init __bateri_resume_line
    elif (( ${+widgets[__bateri_resume_was]} )); then
      zle -A __bateri_resume_was zle-line-init
      zle -D __bateri_resume_was
      zle zle-line-init
    else
      zle -D zle-line-init
    fi
    # What a startup file left on the line comes back at the next one.
    [[ -n $BUFFER ]] && zle .push-line
    fc -p
    autoload -Uz add-zsh-hook
    add-zsh-hook precmd __bateri_resume_forget
    BUFFER=' bateri-resume'
    zle accept-line
  }

  __bateri_resume_forget() {
    add-zsh-hook -d precmd __bateri_resume_forget
    fc -P
  }

  bateri-resume() {
    emulate -L zsh
    unfunction bateri-resume
    (( ${+__bateri_run_file} )) || return 0
    local file=$__bateri_run_file dir=$__bateri_run_dir line name
    unset __bateri_run_file __bateri_run_dir
    local -a command_line
    # A line each, the empty ones too: an empty argument is an argument.
    while IFS= read -r line; do command_line+=("$line"); done <$file || return
    command rm -f -- $file
    (( ${#command_line} )) || return 0
    builtin cd -q -- $dir || return
    name=${command_line[1]}
    # A script run by `sh` is named for the script, as it is for the person.
    [[ ${name:t} == sh && ${command_line[2]-} == */* ]] && name=${command_line[2]}
    print -r -- $'\e[2mbateri: resuming '${(V)name:t}$'\e[22m'
    # An external program of that name, never an alias, a function or a builtin; no argument is
    # read as shell text.
    command ${command_line[1]} "${(@)command_line[2,-1]}"
  }
fi
unset KABLO_RUN_FILE
