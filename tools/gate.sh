#!/bin/bash
# Runs the checks a change needs, chosen by the files it touched, and stamps what passed them.
#
#   gate.sh commit      the fast tier (`make check`) every time, and the heavy tests of the
#                       areas the change touched: a module of bt-shell-common names its own
#                       tests (`kablo/…` → `kablo::`), the shell scripts name the shells', the
#                       agent's and the remote scripts' tests, the page engine and the
#                       sandbox name the sandbox's (the script against the engine's page
#                       among them), the program view's files and the completion list's
#                       their tests in a window; a manifest, the Makefile or this script
#                       names every heavy test.
#   gate.sh push        everything once, on a clean tree: the fast tier, every heavy test, the
#                       program view, `make linux-server` when what bateri runs on a server
#                       changed, `make bundle` when what goes in the package changed. The
#                       pre-push hook (`tools/pre-push`) asks for its stamp.
#   gate.sh check-push  whether HEAD passed the push tier (the release gate's question).
#
# A test that fails beside the others is run again alone, a few times. Passing every time, it
# lost a race with its neighbours and the step stands; it is named on the screen and in the
# `bateri-gate-flaky` list under the git directory. Failing once, the step is red. A name that
# comes back to the list is a test to be mended: most of them judge a moment too early, and a
# short sleep put where the two things it looks at happen makes it fail every time.
#
# A test that hangs is ended by nextest (`.config/nextest.toml`), which names it; the tests with
# a `main` of their own run under cargo, and one of those that says nothing for `SILENT` seconds
# is killed here with what it started. Either way the step is red: a hang, or a test that died,
# is never run again alone.
#
# A stamp names the content that passed — the working tree's files as a git tree, the
# uncommitted and the untracked ones included, the ignored and excluded ones not — so
# committing what passed keeps its stamp, and the same content is never checked twice. The
# files a run looks at are those that differ from the last content that passed; with no
# stamp, from the upstream's. A tier passes with nothing run when the content differs from
# its last green one only in files no build or test reads (`UNREAD`: the README, the
# changelog and the pre-push hook; `docs/SETTINGS.md` is read by tests and is not one).
#
# Each step's output goes to a log under the git directory; the screen gets one line a step.
set -u
tier=${1:?usage: gate.sh commit|push|check-push}
cd "$(git rev-parse --show-toplevel)" || exit 1
git_dir=$(git rev-parse --git-dir)
# Shared by the worktrees of the repository: a stamp names content, so what passed in one has
# passed in all of them. The logs and the index are the worktree's own.
stamp=$(git rev-parse --git-common-dir)/bateri-gate
logs=$git_dir/bateri-gate-logs
UNREAD="README.md CHANGELOG.md tools/pre-push"

# The working tree as a tree object, through a copy of the index: the real one is not touched.
index=$(mktemp)
cp "$git_dir/index" "$index" 2>/dev/null
GIT_INDEX_FILE=$index git add -A >/dev/null 2>&1
tree=$(GIT_INDEX_FILE=$index git write-tree)
rm -f "$index"

# The stamp is a list, newest last, of what passed: `<tier> <tree>`. Going back to content
# that passed (a revert, a stash) finds it again; the list keeps its last few hundred lines.
stamped() { [ -f "$stamp" ] && grep -qx "$1 $tree" "$stamp"; }
last_of() { [ -f "$stamp" ] && sed -n "s/^$1 \\([0-9a-f]*\\)\$/\\1/p" "$stamp" | tail -n 1; }
write_stamp() {
    local t
    for t in "$@"; do
        { [ -f "$stamp" ] && grep -vx "$t $tree" "$stamp"; echo "$t $tree"; } |
            tail -n 300 >"$stamp.new.$$" && mv "$stamp.new.$$" "$stamp"
    done
}
only_unread() {
    local f
    while IFS= read -r f; do
        [ -n "$f" ] || continue
        case " $UNREAD " in *" $f "*) ;; *) return 1 ;; esac
    done <<<"$1"
}

if [ "$tier" = check-push ]; then
    [ -z "$(git status --porcelain)" ] && stamped push && exit 0
    echo "gate: $(git rev-parse --short HEAD) has not passed \`make gate-push\` on a clean tree"
    exit 1
fi
case $tier in commit | push) ;; *) echo "usage: gate.sh commit|push|check-push" >&2; exit 64 ;; esac

if stamped "$tier" || { [ "$tier" = commit ] && stamped push; }; then
    echo "gate ($tier): this content already passed; nothing runs again"
    exit 0
fi
if [ "$tier" = push ] && [ -n "$(git status --porcelain)" ]; then
    echo "gate (push): the tree is not clean; commit first — a push sends commits"
    exit 1
fi

# The last green content of this tier: every green run moves the commit tier's, a push run
# only its own.
if [ "$tier" = commit ]; then last=$(last_of base); else last=$(last_of push); fi
if [ -n "$last" ] && only_unread "$(git diff --name-only "$last" "$tree")"; then
    echo "gate ($tier): only files no build or test reads changed ($UNREAD); nothing runs"
    if [ "$tier" = push ]; then write_stamp push commit base; else write_stamp commit base; fi
    exit 0
fi
upstream=$(git rev-parse -q --verify '@{u}' || git rev-parse -q --verify origin/main)
base=$(git rev-parse "$(git merge-base HEAD "$upstream")^{tree}")
[ "$tier" = commit ] && [ -n "$last" ] && base=$last
files=$(git diff --name-only "$base" "$tree")

areas=""
all_heavy=0 view=0 server=0 bundle=0 smoke=0 race=0
while IFS= read -r f; do
    [ -n "$f" ] || continue
    case $f in
    Cargo.toml | Cargo.lock | */Cargo.toml | Makefile | tools/gate.sh) all_heavy=1 ;;
    crates/bt-shell-common/src/lib.rs) all_heavy=1 ;;
    crates/bt-shell-common/src/*)
        m=${f#crates/bt-shell-common/src/}
        m=${m%%/*}
        areas="$areas ${m%.rs}::"
        ;;
    # The pane's session against a real program (the end-to-end tests that run `demopen`).
    crates/bt-core/src/session* | crates/bt-core/src/flow* | crates/bt-core/src/reader* | \
        crates/bt-core/src/pencere*) areas="$areas session::tests::" ;;
    # The same program runs in the page's tests of bt-shell-common (`--files`, `--lua-files`).
    crates/bt-core/examples/*) areas="$areas session::tests:: native_view::" ;;
    assets/shell/*) areas="$areas child:: ssh_wrap:: agent::" ;;
    esac
    case $f in
    crates/bt-shell-macos/src/pencere_view* | crates/bt-core/src/pencere* | \
        crates/bt-shell-common/src/view_* | crates/bt-shell-macos/tests/pencere.rs) view=1 ;;
    crates/*/src/complet* | crates/bt-shell-macos/tests/completion_card.rs | \
        assets/shell/*/complete.*) view=1 ;;
    esac
    case $f in
    assets/shell/* | crates/bt-shell-common/src/agent/* | crates/bt-shell-common/src/ssh_wrap* | \
        crates/bt-shell-common/src/kablo/install* | crates/bt-shell-common/src/apps/upload* | \
        crates/bt-shell-common/src/paste_folder* | \
        tools/linux/* | Cargo.lock | Makefile | tools/gate.sh) server=1 ;;
    esac
    case $f in assets/bundle/* | assets/shell/* | crates/bateri/*) bundle=1 ;; esac
    case $f in crates/bt-shell-macos/src/* | crates/bt-gpu/src/*) smoke=1 ;; esac
    case $f in crates/bt-core/src/reader* | crates/bt-core/src/session* | crates/bt-gpu/src/link*) race=1 ;; esac
done <<<"$files"
areas=$(printf '%s\n' $areas | sort -u | tr '\n' ' ')
[ "$all_heavy" = 1 ] && view=1

count=$(printf '%s\n' "$files" | grep -c .)
echo "gate ($tier): $count files differ from the last content that passed"

mkdir -p "$logs"
flaky=$(git rev-parse --git-common-dir)/bateri-gate-flaky
ALONE_RUNS=3
ALONE_MOST=30
# How long a test binary may say nothing (no test ends, no line of its own) before it is taken
# for a hang. The longest silence of a binary that passed was 21 s (the program view's, in a run
# of `make test`, `test-heavy` and `test-view` with each line timed, 2026-11-25, on a Mac at load
# 12; a whole binary took at most 130 s). 120 s is over five times that, and past the 60 s after
# which libtest names a test that is still running, which is how a hang gets its name.
SILENT=120

# The test binaries the gate runs now: processes under the gate whose program is a target's
# (`…/deps/…`), each without another one above it (a test may start its own binary again).
test_binaries() {
    ps -A -o pid=,ppid=,comm= | awk -v gate=$$ '
        { up[$1] = $2; deps[$1] = ($0 ~ /\/deps\//) }
        END {
            for (p in up) {
                if (!deps[p]) continue
                for (q = up[p]; q > 1 && q != gate && !deps[q]; q = up[q]) {}
                if (q == gate) print p
            }
        }'
}

# A process and everything under it.
family() {
    ps -A -o pid=,ppid= | awk -v top="$1" '
        { up[$1] = $2 }
        END { for (p in up) { for (q = p; q > 1 && q != top; q = up[q]) {}; if (q == top) print p } }'
}

# What the killed binary was still running, by its log: the tests libtest said had been running
# for over 60 seconds, or that a run of one test began, and that have not ended since the
# binary's `Running` line; the binary itself when it names no test (a target with its own
# `main`).
hung_tests() {
    awk '
        $1 == "Running" { split("", open); split("", ended); target = $0; sub(/^ *Running /, "", target) }
        $1 == "test" && / has been running for over / { open[$2] = 1 }
        $1 == "test" && / \.\.\. *$/ { open[$2] = 1 }
        $1 == "test" && / \.\.\. [a-zA-Z]/ { ended[$2] = 1 }
        END {
            for (t in open) if (!(t in ended)) { print t; named = 1 }
            if (!named) print target
        }' "$1"
}

# Watches a step whose output goes to `$1`, for as long as the gate is there: a test binary that
# leaves the log silent for $SILENT seconds (libtest's warnings not counted) is killed with what
# it started, and what it was running is added to `$1.hung`.
watch() {
    local log=$1 heard=-1 now bins seen="" since=$SECONDS b
    while kill -0 $$ 2>/dev/null; do
        sleep 1
        now=$(grep -v ' has been running for over ' "$log" 2>/dev/null | wc -c)
        bins=$(test_binaries | sort | tr '\n' ' ')
        if [ "$now" != "$heard" ] || [ "$bins" != "$seen" ]; then
            heard=$now seen=$bins since=$SECONDS
        elif [ -n "$bins" ] && [ $((SECONDS - since)) -ge "$SILENT" ]; then
            hung_tests "$log" >>"$log.hung"
            for b in $bins; do kill -9 $(family "$b") 2>/dev/null; done
            since=$SECONDS
        fi
    done
}

# Runs a command with its output in `$1`, as `"$@" >"$1" 2>&1` does, under `watch`. A command
# whose test binary was killed fails, whatever it said.
watched() {
    local log=$1 status watcher
    shift
    rm -f "$log.hung"
    watch "$log" &
    watcher=$!
    "$@" >"$log" 2>&1
    status=$?
    kill "$watcher" 2>/dev/null
    wait "$watcher" 2>/dev/null
    [ -e "$log.hung" ] && return 1
    return "$status"
}

# The tests that failed in a log and nothing else, a line each: what `make` runs one alone with.
# Nothing at all when anything else failed too: a build, a test that hung or died (nextest names
# those by another word than FAIL), a program with its own `main`, or when the log does not end in
# as many failed tests as were counted.
failed_alone() {
    awk '
        # nextest: the failures are listed again under its summary.
        /^ +Summary \[/ {
            runs++; listed = 1
            for (i = 2; i <= NF; i++) if ($i ~ /^failed,?$/) counted += $(i - 1)
            if (/timed out/) other = 1
            next
        }
        listed && /^ +[A-Z][A-Za-z+ -]* \[ *[0-9.]+s\]/ {
            if ($0 ~ /^ +FAIL( \+ LEAK)? \[/) test[++n] = "test-one BINARY=" $(NF - 1) " NAME=" $NF
            else if ($1 != "SLOW" && $1 != "LEAK" && $1 != "FLAKY") other = 1
        }
        # libtest, in the container.
        /^test .* \.\.\. FAILED$/ { test[++n] = "linux-one NAME=" $2 }
        /^test result: FAILED/ { runs++; counted += $6 }
        END { if (runs == 1 && !other && n > 0 && n == counted) for (i = 1; i <= n; i++) print test[i] }
    ' "$1" | sort -u
}

# Whether what failed in the log is only tests that pass alone, every one of them $ALONE_RUNS
# times, where it failed: a test that failed on Linux is run there. Sets `alone` to their names.
# More tests than a race explains are a failure.
passes_alone() {
    local log=$1 tests names run i
    alone=""
    tests=$(failed_alone "$log")
    [ -n "$tests" ] && [ "$(wc -l <<<"$tests")" -le "$ALONE_MOST" ] || return 1
    while IFS= read -r run; do
        for ((i = 0; i < ALONE_RUNS; i++)); do
            # The words are the target and its variables: no test's name has a space in it.
            # shellcheck disable=SC2086
            watched "$log.alone" make $run </dev/null || return 1
            grep -qE '^ +Summary .* 1 test run: 1 passed|^test result: ok\. 1 passed' "$log.alone" || return 1
        done
    done <<<"$tests"
    names=$(sed 's/.* NAME=//' <<<"$tests" | sort -u)
    alone=$(tr '\n' ' ' <<<"$names")
    while IFS= read -r run; do echo "$(date +%F) $run" >>"$flaky"; done <<<"$names"
}

# A step red for a test binary killed for its silence (its log is `$3`), with what it ran.
hung() {
    echo "  $1: FAILED ($((SECONDS - $2)) s) — hung, killed after $SILENT s of silence:" \
        "$(sort -u "$3.hung" | tr '\n' ' ')— $3"
    exit 1
}

step() {
    local name=$1
    shift
    local start=$SECONDS out=$logs/$name.log
    rm -f "$out.alone.hung"
    if watched "$out" "$@"; then
        echo "  $name: ok ($((SECONDS - start)) s)"
    elif [ -e "$out.hung" ]; then
        hung "$name" "$start" "$out"
    elif [ "$name" = linux-server ] && grep -q '^SKIPPED' "$out"; then
        echo "  $name: SKIPPED — $(grep -m1 '^SKIPPED' "$out")"
    elif passes_alone "$out"; then
        echo "  $name: ok ($((SECONDS - start)) s) — failed beside the others, passed alone: ${alone% }"
    elif [ -e "$out.alone.hung" ]; then
        hung "$name" "$start" "$out.alone"
    else
        echo "  $name: FAILED ($((SECONDS - start)) s) — $out"
        tail -n 20 "$out" | sed 's/^/    /'
        exit 1
    fi
}

if [ "$tier" = commit ]; then
    step check make check
    if [ "$all_heavy" = 1 ]; then
        step heavy make test-heavy
    elif [ -n "${areas// /}" ]; then
        echo "  heavy tests of:${areas% }"
        step heavy make test-heavy AREA="$areas"
    fi
    [ "$view" = 1 ] && step view make test-view
    [ "$server" = 1 ] && echo "  linux-server: what runs on a server changed — \`make gate-push\` runs it on Linux"
    [ "$bundle" = 1 ] && echo "  bundle: what goes in the package changed — \`make gate-push\` builds it"
else
    if stamped commit; then echo "  check: this content passed it already"; else step check make check; fi
    if stamped full; then
        echo "  heavy and view: this content passed them already"
    else
        step heavy make test-heavy
        step view make test-view
    fi
    [ "$server" = 1 ] && step linux-server make linux-server
    [ "$bundle" = 1 ] && step bundle make bundle
fi
[ "$smoke" = 1 ] && echo "  smoke: window code changed — \`make smoke\` if what a window does changed"
[ "$race" = 1 ] && echo "  race: the reader or the frame path changed — \`make test-race\` if shared state did"

# `full`: every test of the suite passed for this content — a commit run that took every heavy
# test and the view, or a push run — so the push tier does not run them again.
if [ "$tier" = push ]; then
    write_stamp push commit full base
elif [ "$all_heavy" = 1 ]; then
    write_stamp commit full base
else
    write_stamp commit base
fi
echo "gate ($tier): green — stamped $(git rev-parse --short HEAD)'s content"
