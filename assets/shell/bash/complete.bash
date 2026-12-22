# bateri's completion list for bash — Tab's matches shown by the terminal, in a list at the caret.
#
# Read (`.`) by the LOCAL wrapper (`bateri.bash`) and by the REMOTE one (`remote/bash/bateri.bash`),
# after the user's files, and only where the list is wanted (`[shell] completion_list`: without it
# `BATERI_COMPLETE=off` is in the environment); it defines functions and prints nothing. The two
# shells differ by the identity `dock.bash` describes.
#
# WHAT TAB DOES, the wire and the words that come back are `zsh/complete.zsh`'s, which says them at
# length; `bt-core`'s `complete.rs` says what each field is. In short: one match goes on the line;
# with several, what they all begin with goes on the line, the matches go to the terminal, and the
# shell waits for the terminal to say that it shows them, and then for the choice. A terminal that
# says nothing, or `no`, leaves Tab to readline. What is different in bash:
#
# THE MATCHES ARE GATHERED HERE. zsh tells its matches as it adds them; readline tells nobody. So
# this does what bash does for the word at the caret (`__bateri_complete_gather`): the command's
# `complete` specification with the variables a completion function reads, the commands where a
# command stands, variables, users, and file names. Where it finds nothing, and for what it does
# not know (a file pattern, a host name, the later lines of a command), readline completes as it
# always did.
#
# THE LINE IS DRAWN HERE WHILE THE LIST IS UP. readline erases the line before it runs a function a
# key is bound to and draws it again after (bash 4.4 to 5.3, measured: the caret is left at the
# start of the line's first row). For a function that waits, the line would be gone for as long as
# the list is open, from the dock too, which reads it from the screen. So the first thing the
# function does is to draw the prompt and the line, and the last is to take them away.
#
# TAB IS TWO KEYS. A function cannot call readline's own completion, so Tab types two sequences no
# keyboard sends: the first runs the function, and the function decides what the second is — the
# function of readline's Tab had, what was typed while the shell waited, or nothing.
#
# THE USER'S TAB. It is taken where it is one of readline's completion functions. Who bound Tab to
# something else chose that, and keeps it. fzf's completions (`**`) are `complete` functions, and
# work as they do. No file of the user's is written, and `complete`'s specifications are only read.
#
# How a line is split and a word gathered began as tern's bash completion:
# https://github.com/stencil-hq/tern, Copyright (c) 2026 Stencil Labs, Inc., MIT; the license is in
# THIRD-PARTY-LICENSES.txt.

# The last Tab's matches, one place each: the word, its description, the letter of its kind.
__bateri_cmp_words=() __bateri_cmp_says=() __bateri_cmp_kinds=()
# This shell's requests are counted; two in a row without a word back and the next `rest` go
# straight to readline, because each one costs the wait.
__bateri_cmp_id=0 __bateri_cmp_missed=0 __bateri_cmp_rest=0
# The most matches a request carries (`complete.rs`'s `MAX_ITEMS`) and the most bytes, under the
# terminal's bound for the payload by what stands in front of the columns.
__bateri_cmp_most=2000 __bateri_cmp_bytes=250000
# The seconds a request waits for the terminal's first word: a terminal's turn on this machine, and
# a slow line's round trip from a server.
__bateri_cmp_wait=0.3
[[ -z ${__bateri_rshell-} ]] || __bateri_cmp_wait=1
# readline's function Tab had, the keymaps it is taken in, and whether it is taken now.
__bateri_cmp_tab= __bateri_cmp_maps=() __bateri_cmp_taken=0
# The line and the caret Tab was last left to readline on, and whether the line being typed is a
# later one of its command (`PS2` sets it).
__bateri_cmp_left= __bateri_cmp_later=0
# Whether `compopt` is ours now (`__bateri_complete_ask_spec`), and a `!` between double quotes.
__bateri_cmp_opting=0 __bateri_cmp_bang='"\!"'

# ─── The word at the caret ────────────────────────────────────────────────

# Reads $1, the line up to the caret, the way bash does before it completes. Leaves, in variables of
# its caller:
#
#   __bt_line    the command the caret is in, from its first word
#   __bt_split   its words as a completion function gets them (`COMP_WORDS`): cut at blanks and at
#                `COMP_WORDBREAKS`, whose other characters are words of their own
#   __bt_raw     the word at the caret as it is typed, from the last break on
#   __bt_word    the same without its quoting
#   __bt_quote   the quote that is open at the caret
#   __bt_name    the command's name; empty where the caret is on it
#   __bt_file    set after `<` and `>`, where a file is meant whatever the command is
#   __bt_value   set in the value of an assignment in front of the command
__bateri_complete_read() {
  local line=$1 c= quote= word= bare= breaks=${COMP_WORDBREAKS//[\"\' $'\t\n']/}
  local assigned='^[[:alpha:]_][[:alnum:]_]*(\[[^]]*\])?\+?$'
  local -i i start=0 begun=0
  __bt_split=() __bt_name= __bt_file= __bt_value=
  for (( i = 0; i < ${#line}; i++ )); do
    c=${line:i:1}
    if [[ $quote == "'" ]]; then
      word+=$c
      if [[ $c == "'" ]]; then quote=; else bare+=$c; fi
    elif [[ $c == \\ ]]; then
      (( ++i ))
      word+=$c${line:i:1}
      # In double quotes a backslash is itself before most characters.
      [[ $quote == '"' && ${line:i:1} != [\"\\\$\`] ]] && bare+=$c
      bare+=${line:i:1}
      begun=1
    elif [[ $quote == '"' ]]; then
      word+=$c
      if [[ $c == '"' ]]; then quote=; else bare+=$c; fi
    elif [[ $c == [\"\'] ]]; then
      quote=$c word+=$c begun=1
    elif [[ $c == [$' \t'] ]]; then
      (( begun )) && __bateri_complete_word_ends
      word= bare= begun=0
    elif [[ $c == [\;\|\&\(\)\`$'\n'] && ! ( $c == '&' && ( ${line:i-1:1} == '>' || ${line:i+1:1} == '>' ) ) \
      && ! ( $c == '|' && $i -gt 0 && ${line:i-1:1} == '>' ) ]]; then
      __bt_split=() __bt_name= __bt_file= __bt_value= word= bare= begun=0
      (( start = i + 1 ))
    elif [[ $c == '=' && -z $__bt_name$__bt_file$__bt_value && $word =~ $assigned ]]; then
      __bt_value=1 word= bare=
    elif [[ $c == [\<\>] || ( -n $breaks && $breaks == *"$c"* ) ]]; then
      # `PATH=one:two`: a value has parts and no words.
      if [[ -n $__bt_value && $c != [\<\>] ]]; then
        word= bare=
        continue
      fi
      (( begun )) && __bateri_complete_word_ends
      # A run of breaks is one word.
      word=$c
      while [[ -n ${line:i+1:1} && ( ${line:i+1:1} == [\<\>] || $breaks == *"${line:i+1:1}"* ) ]]; do
        (( ++i ))
        word+=${line:i:1}
      done
      __bt_split+=( "$word" )
      [[ $word == *[\<\>]* ]] && __bt_file=1
      word= bare= begun=0
    else
      word+=$c bare+=$c begun=1
    fi
  done
  __bt_raw=$word __bt_word=$bare __bt_quote=$quote
  __bt_line=${line:start}
  while [[ $__bt_line == [$' \t']* ]]; do __bt_line=${__bt_line:1}; done
  # Right after a break the break is the word at the caret, as in bash (`--opt=`).
  if (( begun )) || [[ -z $line || $c == [$' \t'] ]] || (( ! ${#__bt_split[@]} )); then
    __bt_split+=( "$word" )
  fi
}

# A word of the command is over: `word` and `bare` of `__bateri_complete_read`. The first that is
# neither an assignment nor a word a command follows is the command's name.
__bateri_complete_word_ends() {
  if [[ -z $__bt_name && -z $__bt_file ]]; then
    if [[ -n $__bt_value || $word == @(if|then|elif|else|while|until|do|time|!|\{) ]]; then
      # What a function is told begins at the command.
      __bt_split=() __bt_value=
      (( start = i + 1 ))
      return
    fi
    __bt_name=$bare
  fi
  __bt_file=
  __bt_split+=( "$word" )
}

# ─── The matches ──────────────────────────────────────────────────────────

# Reads the specification of the command named $1 into its caller's `__bt_spec` (the options for
# `compgen`), `__bt_func`, `__bt_run` and `__bt_opts` (`-o`'s names). $2 is the option of `complete`
# to ask by where there is no name (`-D`, `-E`, `-I`). Status 1: there is none.
#
# `complete -p` prints the specification as a command, quoted to be read again: that is what the
# `eval` reads.
__bateri_complete_spec() {
  local said
  if [[ -n ${2-} ]]; then
    said=$(builtin complete -p "$2" 2> /dev/null) || return 1
  else
    said=$(builtin complete -p -- "$1" 2> /dev/null) \
      || said=$(builtin complete -p -- "${1##*/}" 2> /dev/null) || return 1
  fi
  local -a args=()
  builtin eval "args=( ${said#complete } )" 2> /dev/null || return 1
  local -i i
  __bt_spec=() __bt_func= __bt_run= __bt_opts=' '
  for (( i = 0; i < ${#args[@]}; i++ )); do
    case ${args[i]} in
      -F) __bt_func=${args[++i]} ;;
      -C) __bt_run=${args[++i]} ;;
      -o) __bt_opts+="${args[++i]} " ;;
      -[AGWXPS]) __bt_spec+=( "${args[i]}" "${args[i+1]}" ) && (( ++i )) ;;
      -[abcdefgjksuv]) __bt_spec+=( "${args[i]}" ) ;;
    esac
  done
}

# What a completion function says about its matches while it runs (`compopt -o nospace`): the
# builtin answers only inside readline's own completion, so it is this that hears it.
__bateri_complete_opt() {
  while (( $# )); do
    case $1 in
      -o) __bt_opts+="${2-} " && shift ;;
      +o) __bt_opts=${__bt_opts//" ${2-} "/ } && shift ;;
    esac
    shift
  done
  return 0
}

# Takes it away again: here, or at the next prompt when a `^C` ended the function.
__bateri_complete_unopt() {
  (( __bateri_cmp_opting )) || return 0
  __bateri_cmp_opting=0
  unset -f compopt
}

# Runs the specification that was read, for the command named $1; its matches are in
# `__bt_found`. Status 124: the function put another specification in its place, to be asked now.
__bateri_complete_ask_spec() {
  local COMP_LINE=$__bt_line COMP_POINT=${#__bt_line} COMP_TYPE=9 COMP_KEY=9
  local -a COMP_WORDS=( "${__bt_split[@]}" ) COMPREPLY=()
  local COMP_CWORD=$(( ${#__bt_split[@]} - 1 ))
  local __bt_before= __bt_at=${__bt_raw#[\"\']} __bt_theirs=
  (( COMP_CWORD )) && __bt_before=${__bt_split[COMP_CWORD-1]}
  __bt_found=()
  if [[ -n $__bt_func ]]; then
    declare -F compopt > /dev/null && __bt_theirs=1
    if [[ -z $__bt_theirs ]]; then
      __bateri_cmp_opting=1
      compopt() { __bateri_complete_opt "$@"; }
    fi
    "$__bt_func" "$1" "$__bt_at" "$__bt_before"
    local -i __bt_status=$?
    __bateri_complete_unopt
    (( __bt_status != 124 )) || return 124
    __bt_found=( "${COMPREPLY[@]}" )
  fi
  if [[ -n $__bt_run ]]; then
    export COMP_LINE COMP_POINT COMP_TYPE COMP_KEY
    builtin mapfile -t -O "${#__bt_found[@]}" __bt_found \
      < <(builtin eval "$__bt_run \"\$1\" \"\$__bt_at\" \"\$__bt_before\"" 2> /dev/null)
  fi
  if (( ${#__bt_spec[@]} )); then
    builtin mapfile -t -O "${#__bt_found[@]}" __bt_found \
      < <(builtin compgen "${__bt_spec[@]}" -- "$__bt_word" 2> /dev/null)
    # `-f`, `-d` and the actions of their name give files.
    [[ " ${__bt_spec[*]} " == *' -'[df]' '* || " ${__bt_spec[*]} " == *' -A '@(file|directory)' '* ]] \
      && __bt_opts+='filenames '
  fi
  return 0
}

# File names (or, with $1 `d`, folders) that begin with the word, in `__bt_found`. A variable that
# stands in front of a path is read for the names and kept on the line.
__bateri_complete_files() {
  local front= path=$__bt_word
  if [[ $__bt_quote != "'" && $__bt_word =~ ^\$\{?([[:alpha:]_][[:alnum:]_]*)\}?/ ]]; then
    front=${BASH_REMATCH[0]%/}
    path=${!BASH_REMATCH[1]-}${__bt_word:${#front}}
  fi
  builtin mapfile -t __bt_found < <(builtin compgen "-${1:-f}" -- "$path" 2> /dev/null)
  if [[ -n $front ]]; then
    path=${path%"${__bt_word:${#front}}"}
    __bt_found=( "${__bt_found[@]/#"$path"/$front}" )
  fi
  __bt_opts+='filenames '
}

# The matches for the word at the caret, in `__bateri_cmp_words` and beside it, and in the
# caller's variables what `__bateri_complete_read` leaves and
#
#   __bt_opts    ` nospace `, ` filenames `, …: how a match is put on the line
#   __bt_ran     set when a function or a command of a specification was run for them
#
# Status 1: there is something at the caret this does not know, and it is readline's.
__bateri_complete_gather() {
  local -a __bt_found=() __bt_spec=()
  local __bt_func= __bt_run= __bt_kind=- __bt_tried=
  local -i __bt_turns=0
  __bateri_cmp_words=() __bateri_cmp_says=() __bateri_cmp_kinds=()
  __bt_opts=' ' __bt_ran=
  __bateri_complete_read "$1"
  # A pattern (readline replaces it with what it matches), a host, a command inside quotes.
  [[ $__bt_raw != *[\*\?\[]* && $__bt_raw != *\$\(* && $__bt_raw != *\`* ]] || return 1
  [[ ${1%"$__bt_raw"} != *@ ]] || return 1

  if [[ -n $__bt_file ]]; then
    __bateri_complete_files
  elif [[ -n $__bt_value ]]; then
    __bateri_complete_default
  elif [[ -z $__bt_name && $__bt_word != [\$\~]* && ${#__bt_split[@]} -eq 1 ]]; then
    # On the command's own name: a specification only where the user made one for it.
    if [[ -z $__bt_word ]]; then __bt_tried=-E; else __bt_tried=-I; fi
    if __bateri_complete_spec '' $__bt_tried; then
      return 1
    fi
    builtin mapfile -t __bt_found < <(builtin compgen -c -- "$__bt_word" 2> /dev/null)
    if (( ${#__bt_found[@]} )); then
      __bt_kind=c
      [[ $__bt_word == */* ]] && __bt_opts+='filenames '
    else
      __bateri_complete_files
    fi
  else
    if [[ -n $__bt_name ]]; then
      while (( __bt_turns++ < 8 )) \
        && { __bateri_complete_spec "$__bt_name" || __bateri_complete_spec '' -D; }; do
        [[ -z $__bt_func$__bt_run ]] || __bt_ran=1
        __bateri_complete_ask_spec "$__bt_name"
        (( $? == 124 )) || break
        __bt_func= __bt_run= __bt_spec=() __bt_opts=' '
      done
    fi
    if (( ! ${#__bt_found[@]} )); then
      if [[ $__bt_opts == *' dirnames '* ]]; then
        __bateri_complete_files d
      elif [[ -z $__bt_name || -z $__bt_func$__bt_run${__bt_spec[*]-} \
        || $__bt_opts == *' default '* || $__bt_opts == *' bashdefault '* ]]; then
        __bateri_complete_default
      fi
    elif [[ $__bt_opts == *' plusdirs '* ]]; then
      __bt_spec=( "${__bt_found[@]}" )
      __bateri_complete_files d
      __bt_found=( "${__bt_spec[@]}" "${__bt_found[@]}" )
    fi
  fi
  __bateri_complete_keep
}

# What bash offers for a word no specification answers for: a variable, a user, a file.
__bateri_complete_default() {
  __bt_opts=' '
  if [[ $__bt_quote != "'" && $__bt_word =~ ^(\$\{?)([[:alnum:]_]*)$ ]]; then
    local open=${BASH_REMATCH[1]} close=
    [[ $open == '${' ]] && close='}'
    builtin mapfile -t __bt_found < <(builtin compgen -v -- "${BASH_REMATCH[2]}")
    __bt_found=( "${__bt_found[@]/#/$open}" )
    __bt_found=( "${__bt_found[@]/%/$close}" )
    __bt_kind=v
  elif [[ -z $__bt_quote && $__bt_word =~ ^~([^/]*)$ ]]; then
    builtin mapfile -t __bt_found < <(builtin compgen -u -P '~' -- "${BASH_REMATCH[1]}" 2> /dev/null)
    __bt_kind=u
    __bt_opts=' nospace '
  else
    __bateri_complete_files
  fi
}

# `__bt_found` into the arrays of the matches: each word once, a description that is written behind
# it cut off (`images  (List images)`, what the completions of Go programs give when there are
# several), its kind. What bateri's scripts keep in the shell is nobody's to complete.
__bateri_complete_keep() {
  local -A seen=()
  local word say kind path
  local -i files=0
  [[ $__bt_opts == *' filenames '* ]] && files=1
  for word in "${__bt_found[@]}"; do
    say=
    if [[ -n $__bt_ran ]] && (( ! files )) && [[ $word =~ ^([^[:blank:]]+)[[:blank:]][[:blank:]]+\((.*)\)[[:blank:]]*$ ]]; then
      word=${BASH_REMATCH[1]} say=${BASH_REMATCH[2]}
    fi
    [[ -n $word && -z ${seen[$word]-} && $word != *__bateri_* ]] || continue
    seen[$word]=1
    kind=$__bt_kind
    if (( files )); then
      path=$word
      if [[ $path == '~/'* ]]; then
        path=$HOME${path:1}
      elif [[ $path =~ ^~[[:alnum:]_.-]+/ ]]; then
        builtin eval "path=${BASH_REMATCH[0]}\${path:${#BASH_REMATCH[0]}}"
      elif [[ $path =~ ^\$\{?([[:alpha:]_][[:alnum:]_]*)\}?/ ]]; then
        path=${!BASH_REMATCH[1]-}/${path#*/}
      fi
      if [[ -d $path ]]; then
        kind=d
        [[ $word == */ ]] || word+=/
      elif [[ -L $path ]]; then kind=l
      elif [[ -f $path && -x $path ]]; then kind=c
      elif [[ -e $path ]]; then kind=f
      fi
    elif [[ $kind == - && $word == -* ]]; then
      kind=o
    fi
    __bateri_cmp_words+=( "$word" ) __bateri_cmp_says+=( "$say" ) __bateri_cmp_kinds+=( "$kind" )
  done
  return 0
}

# ─── The line ─────────────────────────────────────────────────────────────

# $1 as it stands on the line in the word's place, in REPLY: what is typed stays as it is typed when
# $1 goes on from it, so `~`, `$HOME` and an open quote stay. A file's name is quoted, the way the
# word is; any other word is its completion's to quote.
#
# In double quotes nothing keeps a `!` from the history, whose text would be on the line, and run:
# the quotes are closed around it.
__bateri_complete_quoted() {
  local rest=$1 head=
  if [[ -n $__bt_raw && $rest == "$__bt_word"* ]]; then
    head=$__bt_raw rest=${rest:${#__bt_word}}
  else
    head=$__bt_quote
    if [[ -z $__bt_quote && $rest == '~'*/* && $__bt_opts == *' filenames '* ]]; then
      head=${rest%%/*}/ rest=${rest#*/}
    fi
  fi
  if [[ -n $rest && $__bt_opts == *' filenames '* && $__bt_opts != *' noquote '* ]]; then
    case $__bt_quote in
      "'") rest=${rest//\'/\'\\\'\'} ;;
      '"')
        rest=${rest//\\/\\\\} rest=${rest//\"/\\\"} rest=${rest//\$/\\\$} rest=${rest//\`/\\\`}
        [[ $- != *H* ]] || rest=${rest//\!/"$__bateri_cmp_bang"}
        ;;
      *) builtin printf -v rest %q "$rest" ;;
    esac
  fi
  REPLY=$head$rest
}

# Puts $1 in the place of the word at the caret, with the caret behind it. `READLINE_POINT` counts
# bytes before bash 5.0 (`dock.bash`).
__bateri_complete_put() {
  local left=${__bt_left:0:${#__bt_left}-${#__bt_raw}}$1
  __bt_left=$left __bt_raw=$1
  READLINE_LINE=$left$__bt_right
  __bateri_complete_point
}

__bateri_complete_point() {
  if (( BASH_VERSINFO[0] < 5 )); then
    local LC_ALL=C
  fi
  READLINE_POINT=${#__bt_left}
}

# Match $1 (its place) on the line: a folder with its `/`, open for what is in it; anything else
# with its quote closed and a space behind it, where its completion leaves one.
__bateri_complete_pick() {
  local REPLY word=${__bateri_cmp_words[$1]}
  __bateri_complete_quoted "$word"
  if [[ ${__bateri_cmp_kinds[$1]} != d ]]; then
    if [[ -n $__bt_quote ]] && { [[ $__bt_opts == *' filenames '* && $__bt_opts != *' noquote '* ]] \
      || [[ $REPLY != *[!\\]"$__bt_quote" ]]; }; then
      # The quote right of the caret is the one that closes it.
      [[ $__bt_right != "$__bt_quote"* ]] || __bt_right=${__bt_right:1}
      REPLY+=$__bt_quote
    fi
    [[ $__bt_opts == *' nospace '* || $REPLY == *' ' || $__bt_right == ' '* ]] || REPLY+=' '
  fi
  __bateri_complete_put "$REPLY"
}

# Draws the prompt and the line where readline erased them, the caret in its place, from the
# line's first cell; the place is remembered in the terminal (`ESC 7`). A line that will take more
# rows than are left under it scrolls the screen first, or the place would be a row off.
#
# The prompt is readline's: `PS1` as bash expands it, its last line. With a dock it is
# `dock.bash`'s and expands to itself; the user's own is expanded once more, at a Tab.
__bateri_complete_draw() {
  if [[ -z $__bt_prompt ]]; then
    __bateri_complete_status "$__bt_code"
    __bt_prompt=${PS1@P}
    __bt_prompt=${__bt_prompt//[$'\001\002']/}
    __bt_prompt=${__bt_prompt##*$'\n'}
    # What of it takes cells.
    local escape=$'\e\\[[^[:alpha:]@~]*[[:alpha:]@~]|\e\\][^\a\e]*(\a|\e\\\\)|\e.'
    __bt_shown=$__bt_prompt
    while [[ $__bt_shown =~ $escape ]]; do __bt_shown=${__bt_shown/"${BASH_REMATCH[0]}"/}; done
    __bt_shown=${__bt_shown//[[:cntrl:]]/}
  fi
  local line=$__bt_left$__bt_right wide=$__bt_shown$__bt_left$__bt_right rows
  # A character outside ASCII is at most two cells.
  local wider=${wide//[[:ascii:]]/}
  (( wide = ${#wide} + ${#wider} ))
  (( rows = (wide + 2) / (${COLUMNS:-80} > 0 ? ${COLUMNS:-80} : 80) ))
  if (( rows )); then
    local down=
    while (( ${#down} < rows )); do down+=$'\n'; done
    builtin printf '%s\e[%dA\r' "$down" "$rows"
  fi
  builtin printf '\e7%s%s' "$__bt_prompt" "$line"
  [[ -z $__bt_right ]] || builtin printf '\e8%s%s' "$__bt_prompt" "$__bt_left"
}

__bateri_complete_status() { return "$1"; }

# Takes away what was drawn: readline draws the line again from here.
__bateri_complete_undraw() {
  builtin printf '\e8\e[J'
}

# ─── The terminal ─────────────────────────────────────────────────────────

# Prints $1 to the terminal as this shell's: `8134;` with the server's identity in front.
__bateri_complete_say() {
  builtin printf '\e]8134;%s%s\a' "${__bateri_rshell:+bt_remote=$__bateri_rshell.$__bateri_block;}" "$1"
}

# The strings $2… as the wire carries them, in the array named $1: `%`, `;` and the control
# characters as `%XX`, whole arrays at a time.
__bateri_complete_escape() {
  local -n __bt_out=$1
  shift
  __bt_out=( "${@//%/%25}" )
  __bt_out=( "${__bt_out[@]//;/%3B}" )
  if [[ "${__bt_out[*]}" == *[[:cntrl:]]* ]]; then
    local LC_ALL=C c code
    local -i i at
    for (( i = 0; i < ${#__bt_out[@]}; i++ )); do
      while [[ ${__bt_out[i]} == *[[:cntrl:]]* ]]; do
        c=${__bt_out[i]%%[[:cntrl:]]*}
        at=${#c}
        c=${__bt_out[i]:at:1}
        builtin printf -v code '%%%02X' "'$c"
        __bt_out[i]=${__bt_out[i]:0:at}$code${__bt_out[i]:at+1}
      done
    done
  fi
}

# A request's body for the matches at places $2…, in REPLY: MORE, $1 (the two fields TYPED and
# WORD, or FILTER and nothing) and the columns. bash sorts what it lists unless the specification
# says not to, and the terminal does it for us: one head without a text, `s` or `u`.
__bateri_complete_columns() {
  local lead=$1 IFS=';' kinds= numbers= places= order=s
  shift
  local -i more=0 count=$# i
  (( count > __bateri_cmp_most )) && (( more = 1, count = __bateri_cmp_most ))
  [[ $__bt_opts == *' nosort '* ]] && order=u
  local -a words=() says=() at=( "${@:1:count}" )
  for i in "${at[@]}"; do
    words+=( "${__bateri_cmp_words[i]}" ) says+=( "${__bateri_cmp_says[i]}" )
  done
  __bateri_complete_escape words "${words[@]}"
  __bateri_complete_escape says "${says[@]}"
  while :; do
    kinds= numbers= places=
    for i in "${at[@]:0:count}"; do
      kinds+=${__bateri_cmp_kinds[i]} numbers+=,$(( i + 1 )) places+=,0
    done
    REPLY="$more;$lead;1;$order;$kinds;${numbers:1};${places:1}"
    (( count )) && REPLY+=";${words[*]:0:count};${says[*]:0:count}"
    __bateri_complete_fits || { (( more = 1, count /= 2 )); continue; }
    break
  done
}

# Whether REPLY is within the bytes a request may take.
__bateri_complete_fits() {
  local LC_ALL=C
  (( ${#REPLY} <= __bateri_cmp_bytes ))
}

# Waits for what the terminal says to the request, in REPLY, without the request's number; at most
# $1 seconds for its first byte, or as long as it takes. Status 1: nothing came. 2: something that
# is not an answer came — a key — and is in `__bt_typed`, whole as far as it was read.
#
# An answer to an earlier request is dropped, and any other of the terminal's commands
# (`dock.bash`) goes back with the keys.
__bateri_complete_hear() {
  local head=$'\e[8133~' got ch said
  local -a wait=()
  [[ -z ${1-} ]] || wait=( -t "$1" )
  while :; do
    got=
    while [[ $got != "$head" ]]; do
      if [[ -z $got ]]; then
        IFS= read -rs -d '' -n1 "${wait[@]}" ch || return 1
      else
        IFS= read -rs -d '' -n1 -t 0.5 ch || break
      fi
      got+=$ch
      [[ $head == "$got"* ]] || break
    done
    if [[ $got != "$head" ]]; then
      __bt_typed+=$got
      return 2
    fi
    said= ch=
    while IFS= read -rs -d '' -n1 -t 0.5 ch && [[ $ch != $'\a' ]]; do
      said+=$ch
    done
    if [[ $said == "c;$__bateri_cmp_id;"* ]]; then
      REPLY=${said#"c;$__bateri_cmp_id;"}
      return 0
    elif [[ $said != c\;* ]]; then
      __bt_typed+=$head$said$'\a'
      return 2
    fi
  done
}

# What the filter $1 finds among all the matches, sent: a word or a description that holds the
# filter's characters in their order, spaces and case aside. The terminal ranks them, as it does
# the ones it has.
__bateri_complete_find() {
  local pattern='*' filter=${1// /} lead REPLY
  local -i i restore=0
  for (( i = 0; i < ${#filter}; i++ )); do
    pattern+="\\${filter:i:1}*"
  done
  local -a found=() field=()
  shopt -q nocasematch || restore=1
  shopt -s nocasematch
  for i in "${!__bateri_cmp_words[@]}"; do
    # shellcheck disable=SC2053
    if [[ ${__bateri_cmp_words[i]} == $pattern || ${__bateri_cmp_says[i]} == $pattern ]]; then
      found+=( "$i" )
      (( ${#found[@]} > __bateri_cmp_most )) && break
    fi
  done
  (( restore )) && shopt -u nocasematch
  __bateri_complete_escape field "$1"
  __bateri_complete_columns "${field[0]-};" "${found[@]}"
  __bateri_complete_say "f;$__bateri_cmp_id;$REPLY"
}

# Runs $1 with `^C` a key. Before bash 5.1 an interrupt in a function a key is bound to is seen by
# readline alone and not by the `read` that waits: the shell hangs until the next key, and then runs
# a piece of the line (measured on 4.4 and 5.0). There the key itself comes to `read`, and
# `__bateri_complete` does what it asks for. It is the terminal's interrupt character that goes
# and not its signals, which `read` turns on for itself.
__bateri_complete_held() {
  if (( BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 501 )); then
    "$1"
    return
  fi
  local modes
  modes=$(command stty -g 2> /dev/null)
  command stty intr undef 2> /dev/null
  "$1"
  local -i status=$?
  [[ -z $modes ]] || command stty "$modes" 2> /dev/null
  return $status
}

# Sends the matches, and does what comes of it. Status 1: the terminal does not show them.
__bateri_complete_list() {
  local REPLY
  local -a field=()
  (( ++__bateri_cmp_id ))
  __bateri_complete_escape field "$__bt_raw" "$__bt_word"
  __bateri_complete_columns "${field[0]};${field[1]}" "${!__bateri_cmp_words[@]}"
  __bateri_complete_say "q;$__bateri_cmp_id;$REPLY"
  __bateri_complete_hear "$__bateri_cmp_wait"
  case $? in
    0)
      __bateri_cmp_missed=0
      [[ $REPLY == ok ]] || return 1
      ;;
    1)
      __bateri_complete_say "x;$__bateri_cmp_id"
      (( ++__bateri_cmp_missed > 1 )) && __bateri_cmp_missed=0 __bateri_cmp_rest=20
      return 1
      ;;
    *)
      __bateri_complete_say "x;$__bateri_cmp_id"
      return 0
      ;;
  esac
  while :; do
    if ! __bateri_complete_hear; then
      __bateri_complete_say "x;$__bateri_cmp_id"
      return 0
    fi
    case $REPLY in
      ok) ;;
      find\;*) __bateri_complete_find "${REPLY#find;}" ;;
      pick\;*)
        REPLY=${REPLY#pick;}
        [[ $REPLY == [1-9]* && $REPLY != *[!0-9]* && ${#REPLY} -lt 9 ]] \
          && (( REPLY <= ${#__bateri_cmp_words[@]} )) && __bateri_complete_pick $(( REPLY - 1 ))
        return 0
        ;;
      none\;*)
        __bt_left+=${REPLY#none;}
        READLINE_LINE=$__bt_left$__bt_right
        __bateri_complete_point
        return 0
        ;;
      *) return 0 ;;
    esac
  done
}

# ─── Tab ──────────────────────────────────────────────────────────────────

# Tab's first key. `$?` is handed back, as `dock.bash`'s widget does.
__bateri_complete() {
  local __bt_code=$? __bt_hand=1
  local __bt_line= __bt_raw= __bt_word= __bt_quote= __bt_name= __bt_file= __bt_value= __bt_opts=' ' __bt_ran=
  local -a __bt_split=()
  local __bt_left= __bt_right= __bt_prompt= __bt_shown= __bt_typed=
  # `^C` ends the function where it stands, and the second key is still to come: it does nothing
  # until this says otherwise.
  __bateri_complete_type ''
  __bateri_complete_tab
  # The second key: readline's own completion, or what was typed meanwhile, or nothing.
  if (( __bt_hand )); then
    __bateri_complete_hand
  elif [[ $__bt_typed == $'\003'* ]]; then
    # `^C` (`__bateri_complete_held`): the line goes, and a new prompt comes.
    READLINE_LINE= READLINE_POINT=0
    __bateri_complete_next accept-line
  else
    __bateri_cmp_left=
    __bateri_complete_type "$__bt_typed"
  fi
  return "$__bt_code"
}

# What Tab does; `__bt_hand` stays 1 when it is readline's to do.
__bateri_complete_tab() {
  (( ! __bateri_cmp_later )) || return
  if (( __bateri_cmp_rest > 0 )); then
    (( __bateri_cmp_rest-- ))
    return
  fi
  # A control character is not drawn as it is (a line of the history can hold a line break).
  [[ $READLINE_LINE != *[[:cntrl:]]* ]] || return
  if (( BASH_VERSINFO[0] < 5 )); then
    __bateri_complete_cut "$READLINE_POINT"
  else
    __bt_left=${READLINE_LINE:0:READLINE_POINT}
  fi
  __bt_right=${READLINE_LINE:${#__bt_left}}
  # An empty word right before another, where a search of the history leaves the caret: a match
  # would run into it.
  [[ -z $__bt_right || $__bt_right == [[:blank:]]* || ( -n $__bt_left && $__bt_left != *[[:blank:]] ) ]] \
    || return
  __bateri_complete_draw
  if __bateri_complete_gather "$__bt_left"; then
    case ${#__bateri_cmp_words[@]} in
      0) ;;
      1)
        # A match a function gave is not asked for again: it may have taken its time, or have been
        # chosen by the user on the way (fzf).
        if [[ -n $__bt_ran ]]; then
          __bateri_complete_pick 0
          __bt_hand=0
        fi
        ;;
      *)
        __bateri_complete_together
        if __bateri_complete_held __bateri_complete_list; then
          __bt_hand=0
        else
          # For the rest of this line Tab is readline's alone, so a second one lists.
          __bateri_complete_release
        fi
        ;;
    esac
  fi
  __bateri_complete_undraw
}

# The first $1 bytes of the line, in `__bt_left` (bash 4.4).
__bateri_complete_cut() {
  local LC_ALL=C
  __bt_left=${READLINE_LINE:0:$1}
}

# What all the matches begin with goes on the line, when it goes on from what is typed.
__bateri_complete_together() {
  local all=${__bateri_cmp_words[0]} word REPLY
  for word in "${__bateri_cmp_words[@]:1}"; do
    while [[ $word != "$all"* ]]; do all=${all:0:${#all}-1}; done
    [[ -n $all ]] || return 0
  done
  [[ $all == "$__bt_word"?* ]] || return 0
  __bateri_complete_quoted "$all"
  __bateri_complete_put "$REPLY"
  __bt_word=$all
  __bateri_complete_undraw
  __bateri_complete_draw
}

# The second key types $1, byte by byte as the macro's text writes them, or does nothing.
__bateri_complete_type() {
  local LC_ALL=C text=$1 keys= c
  local -i i code
  for (( i = 0; i < ${#text}; i++ )); do
    builtin printf -v code %d "'${text:i:1}"
    builtin printf -v c '\\%03o' $(( code & 255 ))
    keys+=$c
  done
  __bateri_complete_next "\"$keys\""
}

# The second key is $1: a function of readline's, or keys in quotes.
__bateri_complete_next() {
  local map
  for map in "${__bateri_cmp_maps[@]}"; do
    bind -m "$map" "\"\\e[8134~b\": $1" 2> /dev/null
  done
}

# The second key is readline's completion. readline lists what it finds at a second Tab in a row,
# and does not see one in a row here: the line and the caret where Tab left them say it.
__bateri_complete_hand() {
  local does=$__bateri_cmp_tab at="$READLINE_POINT $READLINE_LINE"
  [[ $does == complete && $at == "$__bateri_cmp_left" ]] && does=possible-completions
  __bateri_cmp_left=$at
  __bateri_complete_next "$does"
}

# Gives Tab back to readline until the next prompt.
__bateri_complete_release() {
  local map
  for map in "${__bateri_cmp_maps[@]}"; do
    bind -m "$map" "\"\\C-i\": $__bateri_cmp_tab" 2> /dev/null
  done
  __bateri_cmp_taken=0
}

# A late answer where there is no dock, whose edit widget reads it otherwise.
__bateri_complete_late() {
  local status=$? ch
  local -i read=0
  while (( ++read < 512 )) && IFS= read -rs -d '' -n1 -t 0.5 ch && [[ $ch != $'\a' ]]; do :; done
  return $status
}

# At every prompt, after the user's `PROMPT_COMMAND`: takes Tab over, at the first one by the rule
# in this file's header, later when it was given back. `PS2` says that a line is a later one of its
# command, through an arithmetic subscript that prints nothing (`PS0`'s way in `bateri.bash`).
__bateri_complete_arm() {
  local map own
  __bateri_complete_unopt
  __bateri_cmp_later=0 __bateri_cmp_left=
  if [[ -z $__bateri_cmp_tab ]]; then
    __bateri_cmp_tab=none
    # A multiplexer started under this shell's variables would drop the request.
    [[ -z ${TMUX-}${STY-}${ZELLIJ-} ]] || return 0
    for map in emacs vi-insert; do
      own=$(bind -m $map -p 2> /dev/null)
      own=${own#*$'\n''"\C-i": '}
      own=${own%%$'\n'*}
      case $own in
        complete | menu-complete | complete-into-braces | possible-completions) ;;
        *) continue ;;
      esac
      [[ $__bateri_cmp_tab == none || $__bateri_cmp_tab == "$own" ]] || continue
      __bateri_cmp_tab=$own
      __bateri_cmp_maps+=( $map )
      bind -m $map -x '"\e[8134~a": __bateri_complete'
      (( __bateri_dock )) || bind -m $map -x '"\e[8133~": __bateri_complete_late'
    done
  fi
  [[ $__bateri_cmp_tab != none ]] || return 0
  if [[ ${PS2-} != *__bateri_cmp_later=1* ]] && shopt -q promptvars; then
    PS2='${__bateri_none[__bateri_cmp_later=1]-}'${PS2-}
  fi
  (( ! __bateri_cmp_taken )) || return 0
  __bateri_cmp_taken=1
  for map in "${__bateri_cmp_maps[@]}"; do
    bind -m $map '"\C-i": "\e[8134~a\e[8134~b"'
  done
}
