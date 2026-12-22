# bateri's completion list for zsh — Tab's matches shown by the terminal, in a list at the caret.
#
# `source`d at the top level by the LOCAL wrapper (`bateri.zsh`) and by the REMOTE one
# (`remote/zsh/bateri.zsh`), before the user's files, and only where the list is wanted
# (`[shell] completion_list`: without it `BATERI_COMPLETE=off` is in the environment); it defines
# functions and prints nothing. The two shells differ by the identity `dock.zsh` describes.
#
# WHAT TAB DOES. zsh's own completion runs as it always did; a function that stands in for
# `compadd` meanwhile writes down what it adds. One match goes on the line the way zsh puts it
# there. With several, what they all begin with goes on the line, the matches go to the terminal,
# and the shell waits for a word back:
#
#   nothing in a moment   a terminal that shows no list (an older bateri, another program's): the
#                         widget Tab had runs, and lists the matches in the grid;
#   `no`                  the same, at once: the list is off now, or the pane is not looked at;
#   `ok`                  the list is on the screen; what comes of it follows.
#
# WIRE FORMAT (its reader is `bt-core`'s `complete.rs`, which says what each field is; the two
# change together, and a shell that is open goes on with the script it was started with):
#
#   ESC ] 8134 ; [bt_remote=<P>.<S>.<n>;] q ; ID ; MORE ; TYPED ; WORD ; {columns} BEL
#   ESC ] 8134 ; […] f ; ID ; MORE ; FILTER ; ; {columns} BEL     what a filter found
#   ESC ] 8134 ; […] x ; ID BEL                                   the shell waits no more
#
#   ESC [ 8133 ~ c ; ID ; ok | no | pick;NUMBER | none;TEXT | find;FILTER BEL
#
# The answers come on the edit widget's sequence (`dock.zsh`), so one that is late is read and
# dropped by it instead of being typed.
#
# THE USER'S TAB. It is taken only at a prompt where `compinit` has run and Tab is still one of
# zsh's own completion widgets, or Oh My Zsh's that prints dots while they work
# (`__bateri_complete_take`). Who bound Tab to something else — fzf-tab, fzf, a widget of their
# own — chose that list, and keeps it. No file of the user's is written; the widget Tab had is
# neither wrapped nor changed, and is what Tab falls back to.
#
# The recorder (`__bateri_complete_add`) and how a match is put back on the line
# (`__bateri_complete_insert`) follow tern's zsh completion: https://github.com/stencil-hq/tern,
# Copyright (c) 2026 Stencil Labs, Inc., MIT; the license is in THIRD-PARTY-LICENSES.txt.

# The matches of the last Tab, one place each: as zsh inserts it (quoted), as zsh would list it
# (its description among it), and the `compadd` call that added it.
typeset -ga __bateri_cmp_hit __bateri_cmp_shown __bateri_cmp_call
# The calls, one place each: the options to add a match again with (quoted, one string), the
# four parameters zsh matched against, the text in front of a word that is not in the match, the
# directory its files are in, the letter of its tag's kind, its head's place in the heads. And the
# quote the caret is in: the matches are quoted for it, without the quote itself.
typeset -ga __bateri_cmp_args __bateri_cmp_ipre __bateri_cmp_pre __bateri_cmp_suf __bateri_cmp_isuf
typeset -ga __bateri_cmp_front __bateri_cmp_dir __bateri_cmp_letter __bateri_cmp_under
# The heads, `s` or `u` (zsh sorts what is under it) and the text.
typeset -ga __bateri_cmp_heads
# This shell's requests are counted; a call that could not be written down makes the whole record
# worthless (`lost`); two requests in a row without a word back and the next `rest` go straight to
# the widget Tab had, because each one costs the wait.
typeset -gi __bateri_cmp_id=0 __bateri_cmp_open=0 __bateri_cmp_lost=0 __bateri_cmp_pick=0
typeset -gi __bateri_cmp_missed=0 __bateri_cmp_rest=0 __bateri_cmp_fell=0
# The widget Tab had, what was typed while the shell waited, and the separator between a match and
# its description in zsh's list (the `list-separator` style).
typeset -g __bateri_cmp_tab= __bateri_cmp_typed= __bateri_cmp_sep= __bateri_cmp_quote=
# How a hook is called so that the widget behind it still counts as the last one: zsh 5.9 has the
# option, an older one says it does not know it.
typeset -ga __bateri_cmp_nolast=()
[[ $ZSH_VERSION == (5.<9->|<6->.)* ]] && __bateri_cmp_nolast=( -f nolast )

# The most matches a request carries (`complete.rs`'s `MAX_ITEMS`) and the most bytes, under the
# terminal's bound for the payload by what stands in front of the columns.
typeset -gi __bateri_cmp_most=2000 __bateri_cmp_bytes=250000

# The seconds a request waits for the terminal's first word: a terminal's turn on this machine
# (`__bateri_complete_setup` gives a server's shell a slow line's round trip).
typeset -g __bateri_cmp_wait=0.3

# The letter of the kind that $1 names, in REPLY; `-` when it names none. $1 is a completion tag
# (`local-directories`) or a head (`shell function`), read word by word: `profiles` is no file.
__bateri_complete_letter() {
  emulate -L zsh
  case -${${(L)1}//[^a-z]/-}- in
    (*-(option|options)-*) REPLY=o ;;
    (*-(directory|directories|dirs|folder|folders)-*) REPLY=d ;;
    (*-(file|files|paths)-*) REPLY=f ;;
    (*-(command|commands|subcommand|subcommands|executables|builtins|function|functions|alias|aliases)-*) REPLY=c ;;
    (*-(head|heads|branch|branches)-*) REPLY=b ;;
    (*-(tag|tags)-*) REPLY=t ;;
    (*-(remote|remotes|host|hosts)-*) REPLY=h ;;
    (*-(user|users)-*) REPLY=u ;;
    (*-(process|processes|jobs|pids)-*) REPLY=p ;;
    (*-(parameter|parameters|variable|variables)-*) REPLY=v ;;
    (*-(manual|manuals)-*) REPLY=m ;;
    (*) REPLY=- ;;
  esac
}

# Stands in for `compadd` while Tab's completion runs: writes down what the call adds, then adds it.
#
# Everything local is prefixed: the callers name their own arrays in the arguments, and a name of
# ours would hide theirs. Nothing is done per match here — the files are not looked at, the
# descriptions not cut — because a call can add tens of thousands and only the ones that are sent
# need it.
__bateri_complete_add() {
  # `_approximate` corrects what is typed through a `compadd` of its own, which it defines only
  # where there is none: what its function does to the word and to the call is done here.
  local __bt_prefix=$PREFIX
  if (( ${_comp_correct:-0} )); then
    [[ ${argv[(I)-[a-zA-Z]#U[a-zA-Z]#]} -eq 0 && ${#:-$PREFIX$SUFFIX} -le $_comp_correct ]] && return
    local -i __bt_at=${argv[(I)-p]}
    if [[ $PREFIX == \~* && ( $__bt_at -eq 0 || $argv[__bt_at+1] != \~* ) ]]; then
      PREFIX="~(#a$_comp_correct)$PREFIX[2,-1]"
    else
      PREFIX="(#a$_comp_correct)$PREFIX"
    fi
    (( _correct_group && ${${argv[1,(r)-(|-)]}[(I)-*[JV]]} )) \
      && _correct_expl[_correct_group]=${argv[1,(r)-(-|)][(R)-*[JV]]}
    set -- "${(@)_correct_expl}" "$@"
  fi
  local -a __bt_front __bt_hidden __bt_suffix __bt_dir __bt_file __bt_shown __bt_text __bt_group
  local -a __bt_order __bt_drop __bt_asks __bt_keep __bt_hits __bt_lines
  if ! zparseopts -a __bt_keep \
      P:=__bt_front p:=__bt_hidden S:=__bt_suffix W:=__bt_dir f=__bt_file d:=__bt_shown X:=__bt_text \
      J:=__bt_group V:=__bt_group o::=__bt_order O:=__bt_asks A:=__bt_asks D:=__bt_asks \
      x:=__bt_drop a=__bt_drop k=__bt_drop l=__bt_drop 1=__bt_drop 2=__bt_drop C=__bt_drop \
      i: s: I: r: R: F: E: M+: q e Q n U 2>/dev/null; then
    __bateri_cmp_lost=1
  # A call that only filters words for its caller adds nothing.
  elif (( ! $#__bt_asks )); then
    # The lines zsh would list, cut down by `compadd` to the words that match, in step with them.
    if (( $#__bt_shown )); then
      if [[ $__bt_shown[2] == \(*\) ]]; then
        __bt_lines=( "${(@Q)${(z)__bt_shown[2][2,-2]}}" )
      else
        __bt_lines=( "${(@P)__bt_shown[2]}" )
      fi
    fi
    builtin compadd -A __bt_hits -D __bt_lines "$@"
    if (( $#__bt_hits )); then
      (( $#__bt_lines == $#__bt_hits )) || __bt_lines=( "${(@)__bt_hits/*/}" )
      # The head: the call's explanation without its colours, else its group's name.
      local __bt_head=${(%)__bt_text[2]} REPLY
      __bt_head=${__bt_head//$'\e'\[[0-9;]#[a-zA-Z]/}
      __bt_head=${__bt_head//[[:cntrl:]]/}
      [[ -n $__bt_head || $__bt_group[2] == (-default-|default) ]] || __bt_head=$__bt_group[2]
      local -i __bt_under=0
      if [[ -n $__bt_head ]]; then
        [[ $__bt_group[1] == -V || $__bt_order == *nosort* ]] && __bt_head=u$__bt_head || __bt_head=s$__bt_head
        __bt_under=${__bateri_cmp_heads[(ie)$__bt_head]}
        (( __bt_under <= $#__bateri_cmp_heads )) || __bateri_cmp_heads+=( "$__bt_head" )
      fi
      # The kind: by the tag, by the head where there is none, a parameter's by what the call says
      # (`-e`). Where the files are: `-W`, or the path as typed when it stands for itself — nothing in it is
      # expanded here, since a `$(…)` on the line would run.
      __bateri_complete_letter "$curtag"
      [[ $REPLY == - ]] && __bateri_complete_letter "${__bt_head[2,-1]}"
      [[ $REPLY == - ]] && (( ${__bt_keep[(Ie)-e]} )) && REPLY=v
      local __bt_where=-
      if (( $#__bt_file )); then
        __bt_where=${__bt_dir[2]}
        if [[ -n $__bt_where ]]; then
          [[ $__bt_where == */ ]] || __bt_where+=/
        elif [[ $IPREFIX$__bt_hidden[2] == *[\$\`~]* ]]; then
          __bt_where=-
        else
          __bt_where=${(Q)${:-$__bateri_cmp_quote$IPREFIX$__bt_hidden[2]$__bateri_cmp_quote}}
        fi
      fi
      __bt_keep+=( "${(@)__bt_front}" "${(@)__bt_hidden}" "${(@)__bt_suffix}" "${(@)__bt_dir}" $__bt_file )
      # Found by a pattern: the word it takes the place of does not match it when it is added again.
      [[ -z $compstate[pattern_match] ]] || __bt_keep+=( -U )
      __bateri_cmp_args+=( "${(j: :)${(@q)__bt_keep}}" )
      __bateri_cmp_ipre+=( "$IPREFIX" ) __bateri_cmp_pre+=( "$__bt_prefix" )
      __bateri_cmp_suf+=( "$SUFFIX" ) __bateri_cmp_isuf+=( "$ISUFFIX" )
      __bateri_cmp_front+=( "${(Q)${:-$__bateri_cmp_quote$__bt_front[2]$__bt_hidden[2]$__bateri_cmp_quote}}" )
      __bateri_cmp_dir+=( "$__bt_where" ) __bateri_cmp_letter+=( $REPLY ) __bateri_cmp_under+=( $__bt_under )
      __bateri_cmp_hit+=( "${(@)__bt_hits}" )
      __bateri_cmp_shown+=( "${(@)__bt_lines}" )
      __bateri_cmp_call+=( ${(@)__bt_hits/*/$#__bateri_cmp_args} )
    fi
  fi
  builtin compadd "$@"
}

# The completion widget that runs zsh's completion with the recorder in `compadd`'s place. It runs
# with the user's options, because they decide what is matched and inserted; the ones set here are
# those zsh's own completion sets for itself.
#
# With several matches nothing is listed, and only what they all begin with is inserted — when it
# is longer than what is typed: a completer that corrects a word can find a shorter one, and the
# line does not lose a letter to a list. Then `open` asks the caller to send the matches.
#
# The heads are the completion's plain descriptions: `format` is answered with `%d` while this
# runs, and one of the user's for a single tag goes by when `_description` renders it; matches that
# share a description come one by one. The user's styles are asked and never written: one that is
# computed (`zstyle -e`) cannot be read and put back. `COLUMNS` is wide so that no description is
# cut to the window.
__bateri_complete_run() {
  setopt local_options no_ksh_arrays no_sh_word_split no_aliases
  local -A __bt_own
  local __bt_name
  for __bt_name in compadd zformat zstyle; do
    (( ${+functions[$__bt_name]} )) && __bt_own[$__bt_name]=$functions[$__bt_name]
  done
  __bateri_cmp_quote=${compstate[quote]:#\`}
  {
    compadd() { __bateri_complete_add "$@" }
    zstyle() {
      if [[ $1 == -s && $2 == *:descriptions && $3 == format ]]; then
        : ${(P)4::=%d}
      elif [[ $1 == -T && $3 == list-grouped ]]; then
        return 1
      else
        builtin zstyle "$@"
      fi
    }
    zformat() {
      if [[ $1 == -[fF] && ${funcstack[2]-} == _description ]]; then
        builtin zformat "$1" "$2" '%d' "${(@)argv[4,-1]}"
      else
        builtin zformat "$@"
      fi
    }
    COLUMNS=500 _main_complete
  } always {
    for __bt_name in compadd zformat zstyle; do
      unfunction $__bt_name 2>/dev/null
      (( ${+__bt_own[$__bt_name]} )) && functions[$__bt_name]=$__bt_own[$__bt_name]
    done
  }
  local -aU __bt_words
  __bt_words=( "${(@)__bateri_cmp_hit}" )
  (( ! __bateri_cmp_lost && $#__bt_words > 1 && compstate[nmatches] > 1 )) || return 0
  zstyle -s ":completion:${curcontext}:" list-separator __bateri_cmp_sep || __bateri_cmp_sep=--
  __bateri_cmp_open=1
  compstate[list]=
  if (( ${#compstate[unambiguous]} > ${#IPREFIX} + ${#PREFIX} )); then
    compstate[insert]=unambiguous
  else
    compstate[insert]=
  fi
}

# The completion widget that puts match `pick` on the line, the way zsh inserts it: with the
# suffix and the prefixes of the call that added it, and a space after it where zsh leaves one.
__bateri_complete_insert() {
  setopt local_options no_ksh_arrays no_sh_word_split
  local -i call=$__bateri_cmp_call[__bateri_cmp_pick]
  local -a args
  args=( "${(@Q)${(z)__bateri_cmp_args[call]}}" )
  [[ -n $__bateri_cmp_args[call] ]] || args=()
  IPREFIX=$__bateri_cmp_ipre[call] PREFIX=$__bateri_cmp_pre[call]
  SUFFIX=$__bateri_cmp_suf[call] ISUFFIX=$__bateri_cmp_isuf[call]
  builtin compadd "${(@)args}" -Q -- "$__bateri_cmp_hit[__bateri_cmp_pick]"
  compstate[list]=
  compstate[insert]=1
  [[ $RBUFFER == ' '* ]] || compstate[insert]+=' '
}

# A request's body for the matches at places $@, in REPLY: MORE, the two fields the caller left in
# `__bt_lead` (TYPED and WORD, or FILTER and nothing) and the columns.
#
# Here a match gets what it is shown with: the word with what stands in front of it, a folder's
# `/`, its kind (a file is looked at) and its description, cut out of the line zsh would list. A
# word that stands twice under one head is sent once.
__bateri_complete_columns() {
  emulate -L zsh
  setopt extended_glob
  local -a words says numbers places
  local -A seen
  local kinds= front= dir= base= letter= word= bare= say= sep=${(b)__bateri_cmp_sep}
  local -i place call=0 under=0 more=0
  for place; do
    if (( call != __bateri_cmp_call[place] )); then
      call=$__bateri_cmp_call[place]
      front=$__bateri_cmp_front[call] dir=$__bateri_cmp_dir[call]
      base=$__bateri_cmp_letter[call] under=$__bateri_cmp_under[call]
    fi
    bare=${(Q)${:-$__bateri_cmp_quote$__bateri_cmp_hit[place]$__bateri_cmp_quote}}
    # (In double quotes a `!` keeps its backslash: it is the history's, not the quote's.)
    [[ $__bateri_cmp_quote == \" ]] && bare=${bare//\\\!/!}
    # What bateri's scripts keep in the shell is nobody's to complete.
    [[ $bare == __bateri_* ]] && continue
    word=$front$bare
    (( ${+seen[$under:$word]} )) && continue
    if (( $#numbers == __bateri_cmp_most )); then
      more=1
      break
    fi
    seen[$under:$word]=1
    letter=$base
    if [[ $dir != - ]]; then
      if [[ -d $dir$bare ]]; then
        letter=d
        [[ $word == */ ]] || word+=/
      elif [[ -L $dir$bare ]]; then
        letter=l
      elif [[ -f $dir$bare && -x $dir$bare ]]; then
        letter=c
      elif [[ $letter != d || -e $dir$bare ]]; then
        letter=f
      fi
    fi
    [[ $letter == - && $bare == -* ]] && letter=o
    # `word  -- what it does` (`_describe`), or a line that begins with the word, or a line of
    # its own that says something else.
    say=${${${__bateri_cmp_shown[place]//[[:cntrl:]]/ }##[[:space:]]#}%%[[:space:]]#}
    if [[ -n $say ]]; then
      if [[ $say == *[[:space:]]${~sep}[[:space:]]* ]]; then
        say=${say#*[[:space:]]${~sep}[[:space:]]}
      elif [[ $say == (${(b)bare}|${(b)__bateri_cmp_hit[place]})(|[[:space:]]*) ]]; then
        say=${say#(${(b)bare}|${(b)__bateri_cmp_hit[place]})}
      fi
      say=${say##[[:space:]]#}
    fi
    words+=( "$word" ) says+=( "$say" ) numbers+=( $place )
    places+=( $(( under - 1 )) ) kinds+=$letter
  done
  # A match without a head has none to point at.
  places=( ${places/#%-1/-} )
  # From here on bytes, not characters: the bound is the terminal's, and a byte that is no
  # character of the locale's passes as it is.
  local LC_ALL=C
  setopt no_multibyte
  __bateri_complete_escape words "${(@)words}"
  __bateri_complete_escape says "${(@)says}"
  local -a heads
  __bateri_complete_escape heads "${(@)__bateri_cmp_heads}"
  local -i count=$#numbers
  while :; do
    REPLY="$more;$__bt_lead;$#heads;"
    (( $#heads )) && REPLY+="${(j:;:)heads};"
    REPLY+="$kinds[1,count];${(j:,:)numbers[1,count]};${(j:,:)places[1,count]}"
    if (( count )); then
      REPLY+=";${(j:;:)${(@)words[1,count]}};${(j:;:)${(@)says[1,count]}}"
    fi
    (( ${#REPLY} > __bateri_cmp_bytes && count > 1 )) || break
    (( more = 1, count /= 2 ))
  done
}

# The strings $2… as the wire carries them, in the array named $1: `%`, `;` and the control
# characters as `%XX`. Whole arrays at a time, which is what keeps two thousand names a matter of
# milliseconds. The caller has set the C locale.
__bateri_complete_escape() {
  local name=$1
  shift
  local -a out
  out=( "${(@)argv//\%/%25}" )
  out=( "${(@)out//;/%3B}" )
  if [[ "$out" == *[[:cntrl:]]* ]]; then
    out=( "${(@)out//(#m)[[:cntrl:]]/%${(l:2::0:)$(( [##16] #MATCH ))}}" )
  fi
  set -A $name "${(@)out}"
}

# Prints $1 to the terminal as this shell's: `8134;` with the server's identity in front.
__bateri_complete_say() {
  print -nr -- $'\e]8134;'${__bateri_rshell:+bt_remote=$__bateri_rshell.$__bateri_block;}$1$'\a'
}

# Sends the matches and waits for the terminal to say it shows them. Status 0: it does. 1: it does
# not, or said nothing in time. 2: the user typed on, and the keys are in `typed`.
__bateri_complete_ask() {
  emulate -L zsh
  setopt extended_glob
  # Keys that came while the matches were gathered: the user has gone on without the list.
  (( ! PENDING && ! KEYS_QUEUED_COUNT )) || return 2
  local -a parts
  local REPLY typed= word= __bt_lead=
  parts=( ${(z)LBUFFER} )
  [[ -n $parts && $LBUFFER == *"$parts[-1]" ]] && typed=$parts[-1]
  # `--color=al`: the matches are for what is behind the part zsh leaves alone.
  [[ -n $__bateri_cmp_ipre[1] ]] && typed=${typed#"$__bateri_cmp_ipre[1]"}
  word=${(Q)typed}
  # A quote that is still open is not taken off with its pair.
  [[ $word == [\'\"]* ]] && word=${word[2,-1]}
  () {
    local LC_ALL=C
    setopt local_options no_multibyte
    __bateri_complete_escape parts "$typed" "$word"
  }
  __bt_lead="$parts[1];$parts[2]"
  (( ++__bateri_cmp_id ))
  __bateri_complete_columns {1..$#__bateri_cmp_hit}
  __bateri_complete_say "q;$__bateri_cmp_id;$REPLY"
  __bateri_complete_hear $__bateri_cmp_wait
  case $? in
    (0)
      __bateri_cmp_missed=0
      [[ $REPLY == ok ]] && return 0
      return 1
      ;;
    (2) __bateri_complete_say "x;$__bateri_cmp_id"; return 2 ;;
  esac
  __bateri_complete_say "x;$__bateri_cmp_id"
  (( ++__bateri_cmp_missed > 1 )) && __bateri_cmp_missed=0 __bateri_cmp_rest=20
  return 1
}

# Waits for what the terminal says to the request, in REPLY, without the request's number; at most
# $1 seconds for its first byte, or as long as it takes. Status 1: nothing came. 2: something that
# is not an answer came — a key — and is in `typed`, whole as far as it was read.
#
# An answer to an earlier request is dropped, and any other of the terminal's commands
# (`dock.zsh`) goes back with the keys: the widget it is for reads it when this one is done.
__bateri_complete_hear() {
  emulate -L zsh
  local head=$'\e[8133~' got ch said
  local -a wait
  [[ -n $1 ]] && wait=( -t $1 )
  while :; do
    got=
    while [[ $got != $head ]]; do
      if [[ -z $got ]]; then
        read -s -k 1 $wait ch || return 1
      else
        read -s -k 1 -t 0.5 ch || break
      fi
      got+=$ch
      [[ $head == "$got"* ]] || break
    done
    if [[ $got != $head ]]; then
      __bateri_cmp_typed+=$got
      return 2
    fi
    said= ch=
    while read -s -k 1 -t 0.5 ch && [[ $ch != $'\a' ]]; do
      said+=$ch
    done
    if [[ $said == c\;$__bateri_cmp_id\;* ]]; then
      REPLY=${said#c;$__bateri_cmp_id;}
      return 0
    elif [[ $said != c\;* ]]; then
      __bateri_cmp_typed+=$head$said$'\a'
      return 2
    fi
  done
}

# What the filter $1 finds among all the matches, sent: a word or a description that holds the
# filter's characters in their order, spaces and case aside. The terminal ranks them, as it does
# the ones it has.
__bateri_complete_find() {
  emulate -L zsh
  setopt extended_glob
  local REPLY __bt_lead= ch hit shown pattern='(#i)*'
  local -a found names
  local -i place=0 call
  for ch in ${(s::)${1// /}}; do
    pattern+="${(b)ch}*"
  done
  # The words as the list shows them, with what stands in front.
  for (( call = 1; call <= $#__bateri_cmp_front; call++ )); do
    names+=( "${(@)__bateri_cmp_hit[${__bateri_cmp_call[(ie)$call]},${__bateri_cmp_call[(Ie)$call]}]/#/$__bateri_cmp_front[call]}" )
  done
  # Not by index: a look into a long array costs its length.
  for hit shown in "${(@)names:^__bateri_cmp_shown}"; do
    (( ++place ))
    if [[ $hit == ${~pattern} || $shown == ${~pattern} ]]; then
      found+=( $place )
      (( $#found > __bateri_cmp_most )) && break
    fi
  done
  () {
    local LC_ALL=C
    setopt local_options no_multibyte
    __bateri_complete_escape __bt_lead "$1"
  } "$1"
  __bt_lead="$__bt_lead;"
  __bateri_complete_columns $found
  __bateri_complete_say "f;$__bateri_cmp_id;$REPLY"
}

# The list is on the screen: does what comes of it.
#
# Any key that reaches the shell ends the wait — the terminal's list holds the keyboard while it is
# up, so a key here means it is not — and so does a bateri that is gone: the terminal it left is
# shown again by the next one, whose first key ends the wait.
__bateri_complete_wait() {
  emulate -L zsh
  local REPLY
  while :; do
    if ! __bateri_complete_hear; then
      __bateri_complete_say "x;$__bateri_cmp_id"
      return 0
    fi
    case $REPLY in
      (ok) ;;
      (find\;*) __bateri_complete_find "${REPLY#find;}" ;;
      (pick\;<->)
        __bateri_cmp_pick=${REPLY#pick;}
        (( __bateri_cmp_pick >= 1 && __bateri_cmp_pick <= $#__bateri_cmp_hit )) \
          && zle __bateri_complete_insert
        return 0
        ;;
      (none\;*) LBUFFER+=${REPLY#none;}; return 0 ;;
      (*) return 0 ;;
    esac
  done
}

# Tab. The widget is `bateri-complete`, without an underscore in front: zsh-autosuggestions passes
# over the widgets that have one, and it has to see that Tab changed the line.
#
# A second Tab right after one the terminal showed no list for is the old widget's alone: it may be
# in the middle of its menu, which a completion run in between would end.
#
# The line is drawn, and the dock's mirror with it, before the matches are sent: the list opens at
# the caret, and the caret has moved by what they all begin with. `zle -R` draws the grid's line
# and calls no hook; the mirror's is called here, through its dispatcher and before the drawing as
# zsh does it, so a highlighter's colours are the new line's too (`-w`: the dispatcher finds its
# hooks by its own name in `WIDGET`).
__bateri_complete() {
  if (( __bateri_cmp_fell )) && [[ $LASTWIDGET == bateri-complete ]] || (( __bateri_cmp_rest > 0 )); then
    (( __bateri_cmp_rest > 0 )) && (( __bateri_cmp_rest-- ))
    zle $__bateri_cmp_tab
    return
  fi
  __bateri_cmp_hit=() __bateri_cmp_shown=() __bateri_cmp_call=() __bateri_cmp_heads=()
  __bateri_cmp_args=() __bateri_cmp_ipre=() __bateri_cmp_pre=() __bateri_cmp_suf=() __bateri_cmp_isuf=()
  __bateri_cmp_front=() __bateri_cmp_dir=() __bateri_cmp_letter=() __bateri_cmp_under=()
  __bateri_cmp_open=0 __bateri_cmp_lost=0 __bateri_cmp_fell=0 __bateri_cmp_typed=
  zle __bateri_complete_run
  local -i ret=$?
  (( __bateri_cmp_open )) || return ret
  (( ${+widgets[zle-line-pre-redraw]} )) && zle zle-line-pre-redraw $__bateri_cmp_nolast -Nw
  zle -R
  __bateri_complete_ask
  case $? in
    (0) __bateri_complete_wait; ret=0 ;;
    (1) __bateri_cmp_fell=1; zle $__bateri_cmp_tab; ret=$? ;;
    (*) ret=0 ;;
  esac
  # The mirror even when nothing changed: the terminal waits for the reply to its answer.
  (( __bateri_dock )) && __bateri_dock_redraw
  # What was typed meanwhile is typed now, by the widgets it is for.
  [[ -z $__bateri_cmp_typed ]] || zle -U -- $__bateri_cmp_typed
  return ret
}

# A late answer where there is no dock, whose edit widget reads it otherwise.
__bateri_complete_late() {
  emulate -L zsh
  local ch
  local -i read=0
  while (( ++read < 512 )) && read -s -k 1 -t 0.5 ch && [[ $ch != $'\a' ]]; do :; done
}

# Sets the list up; its caller is `__bateri_hooks`, after the user's files.
__bateri_complete_setup() {
  [[ -z $__bateri_rshell ]] || __bateri_cmp_wait=1
  add-zsh-hook precmd __bateri_complete_take
}

# Before a prompt, until it is decided: takes Tab over. The decision waits for `compinit`, which a
# plugin manager may run after the first prompt; until then it costs one look. What it asks is said
# in this file's header.
__bateri_complete_take() {
  emulate -L zsh
  (( ${+functions[_main_complete]} )) || return 0
  add-zsh-hook -d precmd __bateri_complete_take
  # A multiplexer started under this shell's variables would drop the request.
  [[ -z ${TMUX-}${STY-}${ZELLIJ-} ]] || return 0
  local map own
  local -a maps bound
  maps=( main emacs viins )
  bound=( ${${(f)"$(for map in $maps; do bindkey -M $map '^I'; done)"}##* } )
  own=$bound[1]
  case ${own#.} in
    (expand-or-complete|menu-expand-or-complete|expand-or-complete-with-dots)
      zle -C __bateri_complete_run .expand-or-complete __bateri_complete_run ;;
    (expand-or-complete-prefix)
      zle -C __bateri_complete_run .expand-or-complete-prefix __bateri_complete_run ;;
    (complete-word|menu-complete)
      zle -C __bateri_complete_run .complete-word __bateri_complete_run ;;
    (*) return 0 ;;
  esac
  __bateri_cmp_tab=$own
  zle -C __bateri_complete_insert .complete-word __bateri_complete_insert
  zle -N bateri-complete __bateri_complete
  (( __bateri_dock )) || zle -N __bateri_complete_late
  local -i at
  for (( at = 1; at <= $#maps; at++ )); do
    [[ $bound[at] == $own ]] && bindkey -M $maps[at] '^I' bateri-complete
    (( __bateri_dock )) || bindkey -M $maps[at] $'\e[8133~' __bateri_complete_late
  done
}
