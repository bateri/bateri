# bateri's completion list for fish — Tab's matches shown by the terminal, in a list at the caret.
#
# Read (`source`) by the LOCAL wrapper (`vendor_conf.d/bateri.fish`) and by the REMOTE one
# (`remote/fish/vendor_conf.d/bateri.fish`), and only where the list is wanted
# (`[shell] completion_list`: without it `BATERI_COMPLETE=off` is in the environment). It sits one
# level above `vendor_conf.d` for `dock.fish`'s reason, defines functions and prints nothing.
#
# WHAT TAB DOES and the wire are `zsh/complete.zsh`'s, which says them at length; `bt-core`'s
# `complete.rs` says what each field is. In short: one match goes on the line; with several, what
# they all begin with goes on the line and the matches go to the terminal, which shows them and
# says what was chosen. What is different in fish:
#
# NOBODY WAITS. fish draws its line when the function a key is bound to is over, and its `read`
# cannot give up after a moment, so the function asks and returns. The request says so with its
# letter (`k`, where a shell that waits says `q`), and the terminal's answer comes as KEYS no
# keyboard has: sixteen for the digits of its bytes in hexadecimal (`CSI 57664 u` to `CSI 57679 u`)
# and one that ends it (`CSI 57651 u`). They are keys to fish 4 and sequences of bytes to fish 3
# (3.6 and 4.9, measured). No part of an answer is text, because fish reads ahead (4.9 asks where
# the cursor is when the window changes, and keeps what comes before the reply): text behind a key
# would sometimes be typed into the line, where the next Enter runs it. For the same reason no
# program is started to read it.
#
# A TERMINAL THAT SAYS NOTHING costs one Tab: the first asks, the next one, while there is no word
# back, does nothing — it may only have been quick — and the one after that is fish's own, as are
# the twenty that follow.
#
# THE USER'S TAB. It is taken at the first prompt, after `config.fish`, and only where it is fish's
# own `complete`. A user who bound it keeps it. fish's list (its pager) is not touched: it opens
# where the terminal's does not, and Tab is fish's while it is open.
#
# The kinds told from descriptions and the way a word is quoted began as tern's fish completion:
# https://github.com/stencil-hq/tern, Copyright (c) 2026 Stencil Labs, Inc., MIT; the license is in
# THIRD-PARTY-LICENSES.txt.

# The last Tab's matches: as fish gave them, and their descriptions.
set -g __bateri_cmp_words
set -g __bateri_cmp_says
# This shell's requests are counted. The one that is open, and whether the terminal said that it
# shows it.
set -g __bateri_cmp_id 0
set -g __bateri_cmp_open ''
set -g __bateri_cmp_shown 0
# Tabs since the open request, and how many more are fish's own.
set -g __bateri_cmp_again 0
set -g __bateri_cmp_rest 0
# The line up to the word, and the word, as the request found them.
set -g __bateri_cmp_head ''
set -g __bateri_cmp_token ''
# Whether the word is a command's name.
set -g __bateri_cmp_command 0
# The most matches a request carries (`complete.rs`'s `MAX_ITEMS`) and the most bytes.
set -g __bateri_cmp_most 2000
set -g __bateri_cmp_bytes 250000

# What has come of the terminal's answer, in hexadecimal.
set -g __bateri_cmp_heard ''

# ─── The request ───

# Prints `$argv` to the terminal as this shell's.
function __bateri_complete_say
    set -l tag ''
    set -q __bateri_rshell; and set tag "bt_remote=$__bateri_rshell.$__bateri_block;"
    printf '\e]8134;%s%s\a' $tag "$argv"
end

# Each of `$argv` as the wire carries it, one to a line: `%` and `;` as `%XX`, and a control
# character, which the terminal could not show, as one.
function __bateri_complete_escape
    set -q argv[1]; or return 0
    string replace -a -- % %25 $argv | string replace -a -- ';' %3B \
        | string replace -ra -- '[\x00-\x1f\x7f]' %01
end

# The letter of each match's kind, for the matches at `$argv`, as one word.
function __bateri_complete_kinds
    set -l kinds
    for i in $argv
        set -l word $__bateri_cmp_words[$i]
        set -l say $__bateri_cmp_says[$i]
        set -l kind -
        # What stands behind an `=` is the match (`--file=src/`, `NAME=value`).
        string match -qr -- '^[-\w]+=.' $word; and set word (string replace -r -- '^[^=]*=' '' $word)
        if string match -q -- '-*' $word
            set kind o
        else if string match -qr -- '^\$[^/]*/?$' $word
            set kind v
        else if string match -q -- '*/' $word
            set kind d
        else if test $__bateri_cmp_command = 1
            set kind c
        else
            string match -q -- '~/*' $word; and set word $HOME(string sub -s 2 -- $word)
            if test -L "$word"
                set kind l
            else if test -f "$word" -a -x "$word"
                set kind c
            else if test -e "$word"
                set kind f
            else if string match -qir -- '(^|\s)branch$|^head$' $say
                set kind b
            else if string match -qir -- '(^|\s)tag$' $say
                set kind t
            else if string match -qir -- '^remote( alias)?$|^host(name)?$' $say
                set kind h
            else if string match -qir -- '^user(name)?$' $say
                set kind u
            else if string match -qi -- 'variable*' $say
                set kind v
            end
        end
        set -a kinds $kind
    end
    string join '' -- $kinds
end

# Prints the body of a request for the matches at `$argv[2..]`: MORE, `$argv[1]` (the two fields
# TYPED and WORD, or FILTER and nothing) and the columns, under one head without a text, sorted as
# fish's own list is.
function __bateri_complete_columns
    set -l lead $argv[1]
    set -l at $argv[2..]
    set -l more 0
    if test (count $at) -gt $__bateri_cmp_most
        set more 1
        set at $at[1..$__bateri_cmp_most]
    end
    if not set -q at[1]
        echo -- "$more;$lead;1;s;;;"
        return
    end
    set -l words (__bateri_complete_escape $__bateri_cmp_words[$at])
    set -l says (__bateri_complete_escape $__bateri_cmp_says[$at])
    set -l kinds (__bateri_complete_kinds $at)
    set -l body
    while true
        set -l many (count $at)
        set body "$more;$lead;1;s;"(string sub -l $many -- $kinds)';'(string join , -- $at)';'(string repeat -n $many ,0 | string sub -s 2)';'(string join ';' -- $words[1..$many] $says[1..$many])
        # A character outside ASCII is at most four bytes.
        test (string replace -ra -- '[^\x00-\x7f]' xxxx $body | string length) -le $__bateri_cmp_bytes
        and break
        set more 1
        set at $at[1..(math -s 0 $many / 2)]
    end
    echo -- $body
end

# The matches the filter `$argv[1]` finds among all of them, sent: those whose word or description
# holds its characters in their order, spaces and case aside. The terminal ranks them, as it does
# the ones it has.
function __bateri_complete_find
    set -l letters (string split -- '' (string replace -a -- ' ' '' $argv[1]))
    set -l pattern '(?i)'(string join -- '.*' (string escape --style=regex -- $letters))
    set -l found
    set -l i 0
    for word in $__bateri_cmp_words
        set i (math $i + 1)
        if string match -qr -- $pattern $word; or string match -qr -- $pattern $__bateri_cmp_says[$i]
            set -a found $i
            test (count $found) -gt $__bateri_cmp_most; and break
        end
    end
    __bateri_complete_say "f;$__bateri_cmp_open;"(__bateri_complete_columns (__bateri_complete_escape $argv[1])';' $found)
end

# ─── The line ───

# `$argv[1]` as it stands on the line in the place of the word `$argv[2]`: what is typed stays as it
# is typed when the match goes on from it, so `~` and `$HOME` stay, and so does a `~user/`.
function __bateri_complete_quoted
    set -l word $argv[1]
    set -l token $argv[2]
    set -l head ''
    set -l many (string length -- "$token")
    if test $many -gt 0; and test (string sub -l $many -- $word) = "$token"
        set head $token
        set word (string sub -s (math $many + 1) -- $word)
    else if string match -qr -- '^~[^/]*/' $word
        set head (string replace -r -- '/.*' / $word)
        set word (string replace -r -- '^[^/]*/' '' $word)
    end
    test -n "$word"; and set word (string escape --no-quoted -- $word)
    echo -- "$head$word"
end

# Puts `$argv[1]` in the place of the word at the caret, with the caret behind it. What stands
# right of the caret stays.
function __bateri_complete_put
    set -l left (commandline -c | string collect)
    set -l token (commandline -ct | string collect)
    set -l line (commandline | string collect)
    set -l many (math (string length -- "$left") - (string length -- "$token"))
    set -l new (string sub -l $many -- "$left")$argv[1]
    commandline -r -- $new(string sub -s (math (string length -- "$left") + 1) -- "$line")
    commandline -C (string length -- "$new")
end

# Match `$argv[1]` (its place) on the line, with a space behind it unless it is one that goes on:
# fish's own rule, by its last character. A `~user` goes on too: it is a folder.
function __bateri_complete_pick
    set -l word $__bateri_cmp_words[$argv[1]]
    set -l new (__bateri_complete_quoted $word (commandline -ct | string collect))
    set -l behind (string sub -s (math (commandline -C) + 1) -l 1 -- (commandline | string collect))
    if not string match -qr -- '[/=@:.,-]$|^~[^/]*$' $word; and test "$behind" != ' '
        set new "$new "
    end
    __bateri_complete_put $new
end

# ─── Tab ───

function __bateri_complete --description "bateri: Tab's matches, shown by the terminal"
    if test $__bateri_cmp_rest -gt 0
        set -g __bateri_cmp_rest (math $__bateri_cmp_rest - 1)
        commandline -f complete
        return
    end
    # fish's own list is open, or the command has several lines.
    if commandline --paging-mode; or test (commandline | count) -gt 1
        commandline -f complete
        return
    end
    if test -n "$__bateri_cmp_open"; and test $__bateri_cmp_shown = 0
        if test $__bateri_cmp_again -gt 0
            __bateri_complete_say "x;$__bateri_cmp_open"
            set -g __bateri_cmp_open ''
            set -g __bateri_cmp_rest 20
            commandline -f complete
        end
        set -g __bateri_cmp_again (math $__bateri_cmp_again + 1)
        return
    end
    set -g __bateri_cmp_open ''

    set -l token (commandline -ct | string collect)
    # A pattern: fish puts what it matches in its place.
    if string match -qr -- '(^|[^\\\\])[*?]' "$token"
        commandline -f complete
        return
    end
    # What bateri's scripts keep in the shell is nobody's to complete.
    set -l matches (complete -C (commandline -cp | string collect) | string match -v -- '__bateri_*')
    if test (count $matches) -lt 2
        if set -q matches[1]
            set -g __bateri_cmp_words (string replace -r -- '\t.*' '' $matches)
            __bateri_complete_pick 1
        else
            commandline -f complete
        end
        return
    end
    set -g __bateri_cmp_words (string replace -r -- '\t.*' '' $matches)
    set -g __bateri_cmp_says (string replace -r -- '^[^\t]*\t?' '' $matches | string replace -r -- '^Variable: ' '')
    set -g __bateri_cmp_command 0
    test (count (commandline -cpo)) -eq 0; and not string match -q -- '*=*' "$token"
    and set -g __bateri_cmp_command 1

    # What they all begin with goes on the line, when it goes on from what is typed.
    set -l typed (string unescape -- "$token" 2> /dev/null | string collect)
    test -n "$typed"; or set typed "$token"
    set -l many (string length -- "$typed")
    set -l first $__bateri_cmp_words[1]
    set -l whole (string length -- $first)
    if test (string sub -l $many -- $first) = "$typed"
        set -l next $many
        while test $next -lt $whole
            and not string match -rvq -- '^'(string sub -l (math $next + 1) -- $first | string escape --style=regex) $__bateri_cmp_words
            set next (math $next + 1)
        end
        if test $next -gt $many
            set typed (string sub -l $next -- $first)
            __bateri_complete_put (__bateri_complete_quoted $typed "$token")
            set token (commandline -ct | string collect)
        end
    end

    set -l left (commandline -c | string collect)
    set -g __bateri_cmp_head (string sub -l (math (string length -- "$left") - (string length -- "$token")) -- "$left")
    set -g __bateri_cmp_token "$token"
    set -g __bateri_cmp_id (math $__bateri_cmp_id + 1)
    set -g __bateri_cmp_open $__bateri_cmp_id
    set -g __bateri_cmp_shown 0
    set -g __bateri_cmp_again 0
    set -l fields (__bateri_complete_escape "$token" "$typed")
    __bateri_complete_say "k;$__bateri_cmp_open;"(__bateri_complete_columns "$fields[1];$fields[2]" (seq (count $__bateri_cmp_words)))
end

# Whether the caret is still in the word the open request is about, or in what it grew to.
function __bateri_complete_still
    set -l left (commandline -c | string collect)
    set -l token (commandline -ct | string collect)
    set -l head (string sub -l (math (string length -- "$left") - (string length -- "$token")) -- "$left")
    test "$head" = "$__bateri_cmp_head"
    and test (string sub -l (string length -- "$__bateri_cmp_token") -- "$token") = "$__bateri_cmp_token"
end

# A digit of the terminal's answer.
function __bateri_complete_hear
    set -g __bateri_cmp_heard $__bateri_cmp_heard$argv[1]
end

# The answer's end. One to a request that is not open any more is dropped.
function __bateri_complete_answer --description 'bateri: what the completion list says'
    set -l said (printf (string replace -ra '(..)' '\\\\x$1' -- "$__bateri_cmp_heard") | string collect)
    set -g __bateri_cmp_heard ''
    set -l field (string split -m 2 -- ';' "$said")
    test "$field[1]" = c -a -n "$__bateri_cmp_open" -a "$field[2]" = "$__bateri_cmp_open"
    or return 0
    if not __bateri_complete_still
        # The line went on while the answer was on its way: nobody wants the list any more.
        __bateri_complete_say "x;$__bateri_cmp_open"
        set -g __bateri_cmp_open ''
        return 0
    end
    set -l rest (string split -m 1 -- ';' "$field[3]")
    switch "$rest[1]"
        case ok
            set -g __bateri_cmp_shown 1
        case find
            __bateri_complete_find "$rest[2]"
        case pick
            set -g __bateri_cmp_open ''
            string match -qr -- '^[1-9][0-9]{0,7}$' "$rest[2]"
            and test $rest[2] -le (count $__bateri_cmp_words)
            and __bateri_complete_pick $rest[2]
        case none
            set -g __bateri_cmp_open ''
            test -n "$rest[2]"; and commandline -i -- "$rest[2]"
        case '*'
            set -g __bateri_cmp_open ''
            commandline -f complete
    end
    return 0
end

# A line taken back with `^C`: fish 4 draws no prompt for it, which would tell the terminal.
function __bateri_complete_cancel --on-event fish_cancel
    test -n "$__bateri_cmp_open"; and __bateri_complete_say "x;$__bateri_cmp_open"
    __bateri_complete_forget
end

# A new prompt: whatever was open belongs to a line that is over.
function __bateri_complete_forget --on-event fish_prompt
    set -g __bateri_cmp_open ''
    set -g __bateri_cmp_heard ''
end

# At the first prompt, after `config.fish`: takes Tab over, by the rule in this file's header.
function __bateri_complete_arm --on-event fish_prompt
    functions -e __bateri_complete_arm
    # A multiplexer started under this shell's variables would drop the request.
    set -q TMUX; or set -q STY; or set -q ZELLIJ; and return
    bind --preset \t 2> /dev/null | string match -qr -- '\scomplete$'; or return
    for mode in default insert
        bind --user -M $mode \t > /dev/null 2>&1; and continue
        bind -M $mode \t __bateri_complete
        # Both spellings: fish 3 binds the bytes, fish 4 the character.
        bind -M $mode \e\[57651u __bateri_complete_answer
        bind -M $mode \ue133 __bateri_complete_answer
        for digit in 0 1 2 3 4 5 6 7 8 9 a b c d e f
            set -l key (math 0x$digit + 57664)
            bind -M $mode \e\[{$key}u "__bateri_complete_hear $digit"
            bind -M $mode (printf '\\ue14'$digit) "__bateri_complete_hear $digit"
        end
    end
end
