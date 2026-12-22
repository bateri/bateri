# bateri — brings a program back after a restart. Shared by the Mac's wrapper and the server's;
# `source`d by both before the user's files.
#
# kablo starts a terminal again with `KABLO_RUN_FILE`, a file of its own that holds the command
# that was reported for it, one argument a line. The variable leaves the environment here, so
# nothing the shell starts sees it, and the directory the shell was started in is kept: that is
# where the command belongs, whatever a startup file does with `cd`.
#
# The command runs at the first prompt, from the LAST entry of `PROMPT_COMMAND`, behind every
# hook of the user's: a job of its own, which ⌃Z stops and `fg` brings back, and a block of its
# own (`__bateri_resume_open`, each wrapper's marks). It is no line, so it is not in the history.
if [ -n "${KABLO_RUN_FILE-}" ]; then
  __bateri_run_file=$KABLO_RUN_FILE
  __bateri_run_dir=$PWD

  # Called once the wrapper's own hooks are in `PROMPT_COMMAND`.
  __bateri_resume_arm() {
    builtin cd -- "$__bateri_run_dir" 2> /dev/null
    if (( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 501 )) \
      && [[ $(declare -p PROMPT_COMMAND 2> /dev/null) == 'declare -a'* ]]; then
      PROMPT_COMMAND+=(__bateri_resume)
    else
      PROMPT_COMMAND=${PROMPT_COMMAND:+${PROMPT_COMMAND}$'\n'}__bateri_resume
    fi
  }

  __bateri_resume() {
    local status=$?
    [[ -n ${__bateri_run_file-} ]] || return $status
    local file=$__bateri_run_file line name code program
    local command_line
    command_line=()
    unset __bateri_run_file
    # A line each, the empty ones too: an empty argument is an argument.
    while IFS= read -r line; do command_line+=("$line"); done < "$file"
    command rm -f -- "$file"
    (( ${#command_line[@]} )) || return $status
    builtin cd -- "$__bateri_run_dir" || return $status
    name=${command_line[0]}
    # A script run by `sh` is named for the script, as it is for the person.
    [[ ${name##*/} == sh && ${command_line[1]-} == */* ]] && name=${command_line[1]}
    __bateri_resume_open $'\e[2mbateri: resuming '"$(printf '%q' "${name##*/}")"$'\e[22m'
    # An external program of that name, never an alias, a function or a builtin; no argument is
    # read as shell text.
    if program=$(type -P -- "${command_line[0]}"); then
      "$program" "${command_line[@]:1}"
    else
      printf 'bash: %s: command not found\n' "${command_line[0]}" >&2
      (exit 127)
    fi
    code=$?
    # The finished command's marks and the next prompt's, as after any command. An interrupted
    # one (⌃C) leaves this function at once; the prompt that follows does the same then.
    __bateri_resume_status "$code"
    __bateri_precmd
    if declare -F __bateri_prompt > /dev/null; then
      __bateri_prompt
    fi
    return $code
  }

  __bateri_resume_status() {
    return "$1"
  }
fi
unset KABLO_RUN_FILE
