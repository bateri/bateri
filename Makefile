CARGO ?= cargo

# `make dev KABLO_LOCAL=<a kablo checkout>`: the copy is built against that checkout's crates and
# packs its `dist` (`make dist` there, on a commit that need not be pushed); `Cargo.toml`'s `rev`
# stays. For trying a kablo change in the app: `dev` puts `Cargo.lock` back, and no gate runs so.
ifneq ($(KABLO_LOCAL),)
KABLO_ROOT := $(abspath $(KABLO_LOCAL))
KABLO_DIST := $(KABLO_ROOT)/dist
KABLO_PATCH := patch."https://github.com/bateri/kablo"
CARGO := cargo --config '$(KABLO_PATCH).kablo-proto.path="$(KABLO_ROOT)/crates/kablo-proto"' --config '$(KABLO_PATCH).kablo-bateri.path="$(KABLO_ROOT)/crates/kablo-bateri"' --config '$(KABLO_PATCH).vte.path="$(KABLO_ROOT)/vendor/vte"' --config '$(KABLO_PATCH).alacritty_terminal.path="$(KABLO_ROOT)/vendor/alacritty_terminal"'
endif

# Prerequisite order is only guaranteed under serial make; under -j the promises
# "cheapest gate first" and "version first" break.
.NOTPARALLEL:
.PHONY: check prune fmt audit clippy test demopen test-heavy test-view test-one nextest linux-one gate gate-push hooks linux-server shader smoke terminfo test-race scan throughput bundle fonts-sums package install dev release publish ship release-gate sparkle dmgbuild

# Definition of done. Homebrew rustc is not pinned (there is deliberately no
# rust-toolchain.toml): the version is printed first so a clippy failure that
# arrives after a `brew upgrade` can be told apart from a code failure.
check:
	@rustc --version
	@$(MAKE) --no-print-directory prune fmt audit clippy test

# Debug builds leave each codegen unit's object file in target/debug/deps
# (macOS's unpacked debug info) and cargo never removes a stale one; they piled
# up by the hundred thousand, and every test binary that touches
# CoreFoundation lists its own directory when it starts (`CFBundleGetMainBundle`)
# — that listing became most of the test step (seen with `sample`).
# Objects older than two days belong to builds that have since been replaced;
# losing one only drops the debugger's line info for a crate not rebuilt since.
# The rest of a replaced build stays too: every toolchain upgrade, fork `rev`,
# dependency change or feature set leaves its libraries, test binaries and
# incremental caches beside the current ones, here and in `make linux-server`'s
# target/linux. They grew the target to 137 GB for a 5 MB app. A file nothing
# has read for three days (access time) is one no current build uses; a build
# that does need it again only recompiles it. Read, not written: a library that
# is still current keeps its first build's mtime for weeks.
prune:
	@if [ -d target/debug/deps ]; then find target/debug/deps -name '*.o' -mtime +2 -delete; fi
	@for deps in target/debug/deps target/linux/debug/deps; do \
		if [ -d $$deps ]; then find $$deps -type f -atime +3 -delete; fi; \
	done
	@for dir in target/debug/incremental/*/ target/linux/debug/incremental/*/; do \
		if [ -d "$$dir" ] && [ -z "$$(find "$$dir" -type f -atime -4 -print -quit)" ]; then rm -rf "$$dir"; fi; \
	done

fmt:
	$(CARGO) fmt --all -- --check

# The mechanical half of the project rules: agentless and done in seconds, on
# every `make check`. The checks that need judgment stay in code review.
# - Layering: `cargo tree` sees the contract in Cargo.toml, grep sees calls
#   leaking into the source (a use behind `cfg` may not show up in the tree).
#   The source grep drops comment lines: bt-core's header comment says "no
#   objc2". In bt-atlas `objc2-core-*` is allowed, only the `objc2` core is
#   forbidden.
# - bt-atlas's font system sits behind a trait: the CoreText/CoreGraphics
#   names (`objc2_core_*`, `CT…`/`CG…`/`CF…`) appear only in the macOS backend
#   (`coretext.rs`); the rules half stays platformless and the Linux backend
#   gets the same calls from the trait.
# - Panic: in bt-core's non-test code there is no unwrap/expect/panic!/
#   unreachable!; the deliberate one carries `// audit: {reason}` on its line.
#   The scan stops at the first `#[cfg(test)]` at line start, because the
#   test module is at the end of the file.
# - Shell: no line under `assets/shell/` writes to the user's rc files. The
#   list carries ALL FIVE of zsh's files: the files the wrapper redirects are
#   exactly those, and the gate never asks the question for a file whose name
#   is not in the list. `.zlogout` is in the list even though we have no such
#   file — the gate protects the user's files, not our directory.
# - bt-gpu sees no platform library: its direct dependencies (dev
#   included, `--depth 1`) and its source contain no objc2/dispatch2/block2/
#   metal. The GPU is reached through wgpu; what wgpu's Metal backend pulls in
#   **indirectly** is not this check's subject — the contract is the crate's
#   own code and manifest, the backend's internal dependencies are wgpu's
#   business. The layer and the vsync rhythm come from bt-shell-macos
#   (`Surface::from_layer`, `Pacer`). The `bt-shell` pattern of the "bt-gpu
#   does not link upward" line catches all three shell crates.
# - bt-shell-common sees no platform shell: its direct normal
#   dependencies contain no objc2 core, AppKit, Quartz, Foundation,
#   notification center, block2, or a platform shell (`bt-shell-macos`/
#   `-linux`) — the layering direction is `bt-shell-{macos,linux} ->
#   bt-shell-common`. Its only macOS-specific dependency is `dispatch2`, under
#   `cfg(macos)`; in the source `objc2`/`dispatch2`/`block2` appear only in
#   `watch`'s macOS body (`watch/dispatch.rs`).
# - Sheets: in bt-shell-macos every sheet is begun, ended and asked about
#   through one gate (`sheets.rs`), which decides where a question sits; a
#   `beginSheet…`/`endSheet…`/`attachedSheet` call anywhere else would open a
#   background tab's question over the front one once a window holds several
#   tabs, and nothing else would notice. The settings window's own panel
#   (`settings_window.rs` and its folder, a window of its own) is exempt; comment lines are
#   skipped.
# - The pane stands without bateri's application: in bt-shell-macos a module
#   that is the pane's reaches no application module (app, window, tab, menu,
#   …) — what it needs comes through its host (`PaneHost`) — and a pane is
#   opened only in `embed.rs`, bateri's own tabs included. A shortcut past
#   that door would work in bateri's tabs and silently not in a pane opened
#   without the application, as its tests open one.
# - The parser and the emulator are forks: `vte` and `alacritty_terminal` resolve
#   to kablo's repository, at the commit `[patch.crates-io]` pins (`rev` in
#   Cargo.toml), through that patch. If a patch stops applying (alacritty_terminal
#   moves to a vte version the fork is not, or to a release the other fork is
#   not), cargo falls back to the registry's crate with nothing but a warning in
#   its output and the fork's changes silently vanish.
# - `kablo-proto` (the wire format `bt-shell-common::kablo` speaks) is the third
#   crate taken from that repository and `kablo-bateri` (the text the `bateri` command
#   and the app say to each other) the fourth; both are pinned by the same commit as the two
#   forks: the four `rev`s in Cargo.toml are one hash and all four resolve to it.
#   Two commits would put two kablo versions in one build — the parser bateri
#   decodes the stream with and the format it speaks to the relay would no longer
#   come from the same source — and nothing but this line would say so.
# - `pencere-host`, `pencere-view`, `pencere-sandbox` and `pencere-drive` (the protocol a
#   program speaks to show a view in its pane, and the kit its native views are made with and
#   driven by) are crates of their own repository, not kablo's: Cargo.toml pins each by a full
#   commit hash and they resolve to github.com/bateri/pencere at that hash. The four share one
#   `rev` (one pencere, one protocol, one engine, one drive), and every crate of that repository
#   in the build (`pencere-wire` and `pencere-editor` too, which the host, the sandbox and the
#   drive bring) comes from it: a path or a
#   registry copy of the kit would be a second copy that drifts. They stay out of the kablo
#   rule above, because it is another repository with its own commits — one hash for the
#   two would be a coincidence, not a rule. The rules of the kit itself (what the engine and
#   the sandbox may link) are checked in pencere's own `make check`. The program's side of
#   the protocol (`pencere`, a dev-dependency of bt-core's test program) is pinned by the
#   same hash and checked the same way, dev edges included. The drive's features stay off in a
#   terminal: its pictures (`shot`, a font library) and the program library (`program`) are a
#   test host's, so neither `fontdue` nor `pencere` is a normal edge of bateri's crates.
# - The WebAssembly runtime and the pictures' decoders come in through `pencere-sandbox`
#   alone: no crate of bateri's own takes `wasmtime`, `zune-jpeg` or `resvg` (`cargo tree -i`
#   at depth 1 names a crate's direct dependents), and `png` only in bt-core, for the kitty
#   protocol's PNG payload. A second consumer would be a second runtime, or a second set of
#   decoders with limits of their own, beside the one whose limits the sandbox enforces.
# - It does NOT fail on a dependency change, it warns: a deliberate dependency
#   decision also changes Cargo.lock; review looks for the decision's record.
audit:
	@fail=0; \
	if $(CARGO) tree -p bt-core -e normal | grep -E "objc2|core-text|core-graphics|metal"; then echo "audit: bt-core links to a platform library"; fail=1; fi; \
	if $(CARGO) tree -p bt-atlas -e normal | grep -E "(^|[ ─])objc2 v"; then echo "audit: bt-atlas links to the objc2 core"; fail=1; fi; \
	if grep -rnE "objc2_core_|\b(CT|CG|CF)[A-Z][A-Za-z]+" crates/bt-atlas/src --include='*.rs' | grep -v "^crates/bt-atlas/src/coretext.rs:" | grep -v ":[[:space:]]*//"; then echo "audit: CoreText/CoreGraphics name in bt-atlas outside the macOS backend (coretext.rs)"; fail=1; fi; \
	if $(CARGO) tree -p bt-gpu -e normal | grep -E "bt-shell"; then echo "audit: bt-gpu links upward, to the shell layer (bt-shell-*)"; fail=1; fi; \
	if $(CARGO) tree -p bt-shell-common -e normal --depth 1 | grep -E "(^|[ ─])objc2 v|objc2-app-kit|objc2-quartz-core|objc2-foundation|objc2-user-notifications|block2|bt-shell-(macos|linux)"; then echo "audit: bt-shell-common links to a platform shell or the AppKit family"; fail=1; fi; \
	if grep -rnE "objc2|dispatch2|block2" crates/bt-shell-common/src | grep -v "^crates/bt-shell-common/src/watch/dispatch.rs:" | grep -v ":[[:space:]]*//"; then echo "audit: platform call in bt-shell-common outside watch's macOS body (watch/dispatch.rs)"; fail=1; fi; \
	if grep -rn "objc2\|core_text\|core_graphics" crates/bt-core/src | grep -v ":[[:space:]]*//"; then echo "audit: platform call in bt-core source"; fail=1; fi; \
	kablo_tree=$$($(CARGO) tree --workspace -e normal); kablo_revs=""; \
	for fork in vte alacritty_terminal kablo-proto kablo-bateri; do \
		fork_rev=$$(sed -n 's/^'"$$fork"' = { git = "https:\/\/github.com\/bateri\/kablo", rev = "\([0-9a-f]\{40\}\)" }$$/\1/p' Cargo.toml); \
		kablo_revs="$$kablo_revs $$fork_rev"; \
		if [ -z "$$fork_rev" ]; then echo "audit: Cargo.toml does not pin $$fork with a full commit hash (rev) of github.com/bateri/kablo"; fail=1; \
		elif ! echo "$$kablo_tree" | grep -qE "$$fork v[0-9.]+ \(https://github.com/bateri/kablo\?rev=$$fork_rev#"; then echo "audit: $$fork does not resolve to github.com/bateri/kablo at rev $$fork_rev — for a fork, is [patch.crates-io] in Cargo.toml still used?"; fail=1; fi; \
	done; \
	if [ "$$(echo $$kablo_revs | tr ' ' '\n' | sort -u | wc -l | tr -d ' ')" != "1" ]; then echo "audit: vte, alacritty_terminal, kablo-proto and kablo-bateri are not pinned by one kablo commit (rev):$$kablo_revs"; fail=1; fi; \
	pencere_tree=$$($(CARGO) tree --workspace -e normal,dev); pencere_revs=""; \
	for crate in pencere-host pencere-view pencere-sandbox pencere-drive pencere; do \
		pencere_rev=$$(sed -n 's/^'"$$crate"' = { git = "https:\/\/github.com\/bateri\/pencere", rev = "\([0-9a-f]\{40\}\)" }$$/\1/p' Cargo.toml); \
		pencere_revs="$$pencere_revs $$pencere_rev"; \
		if [ -z "$$pencere_rev" ]; then echo "audit: Cargo.toml does not pin $$crate with a full commit hash (rev) of github.com/bateri/pencere"; fail=1; \
		elif ! echo "$$pencere_tree" | grep -qE "(^|[ ─])$$crate v[0-9.]+ \(https://github.com/bateri/pencere\?rev=$$pencere_rev#"; then echo "audit: $$crate does not resolve to github.com/bateri/pencere at rev $$pencere_rev"; fail=1; fi; \
	done; \
	if [ "$$(echo $$pencere_revs | tr ' ' '\n' | sort -u | wc -l | tr -d ' ')" != "1" ]; then echo "audit: pencere-host, pencere-view, pencere-sandbox, pencere-drive and pencere are not pinned by one pencere commit (rev):$$pencere_revs"; fail=1; fi; \
	if echo "$$pencere_tree" | grep -E "(^|[ ─])pencere(-[a-z]+)? v[0-9.]+" | grep -vE "\(https://github.com/bateri/pencere\?rev=[0-9a-f]{40}#"; then echo "audit: a crate of pencere is in the build from somewhere other than github.com/bateri/pencere at a pinned commit — the kit is taken from pencere alone"; fail=1; fi; \
	if $(CARGO) tree --workspace -e normal | grep -E "(^|[ ─])(fontdue|pencere) v"; then echo "audit: the drive's pictures or the program library are linked — its features shot and program are a test host's, not a terminal's"; fail=1; fi; \
	for heavy in wasmtime zune-jpeg resvg png; do \
		own=$$($(CARGO) tree --workspace -e normal,dev -i $$heavy --depth 1 2>/dev/null | sed -n -E 's/^.*(├──|└──) (bt-[a-z-]+|bateri) v.*$$/\2/p'); \
		if [ "$$heavy" = png ]; then own=$$(echo "$$own" | grep -vx bt-core); fi; \
		if [ -n "$$own" ]; then echo "audit: $$own takes $$heavy directly — the runtime and the pictures' decoders come in through pencere-sandbox alone (bt-core's png is the kitty protocol's)"; fail=1; fi; \
	done; \
	if $(CARGO) tree -p bt-gpu -e normal,dev --depth 1 | grep -E "objc2|dispatch2|block2|metal"; then echo "audit: bt-gpu links directly to a platform library"; fail=1; fi; \
	if grep -rnE "objc2|dispatch2|block2|metal" crates/bt-gpu/src | grep -v ":[[:space:]]*//"; then echo "audit: platform call in bt-gpu source"; fail=1; fi; \
	for f in crates/bt-core/src/*.rs; do \
		awk -v file="$$f" '/^[[:space:]]*#\[cfg\(test\)\]/{exit} /\.unwrap\(\)|\.expect\(|panic!|unreachable!/ && !/\/\/ audit: / && !/^[[:space:]]*\/\//{print file":"NR": "$$0; hit=1} END{exit hit}' "$$f" \
			|| { echo "audit: unjustified panic path in bt-core ($$f)"; fail=1; }; \
	done; \
	if grep -rnE "beginSheet|endSheet|attachedSheet" crates/bt-shell-macos/src --include='*.rs' | grep -v "^crates/bt-shell-macos/src/sheets.rs:" | grep -v "^crates/bt-shell-macos/src/settings_window" | grep -v ":[[:space:]]*//"; then echo "audit: a sheet begun, ended or asked about outside the sheet gate (bt-shell-macos sheets.rs)"; fail=1; fi; \
	app_mods="agent|app|apps_card|arrange|card_gesture|global_keys|hold_service|leaving|menu|overview|palette|pane_drag|settings_window|split_view|tab|tab_bar|tab_capsule|tab_drag|tab_group|tab_head|tab_merge|tab_side|tab_switch|tab_title|updater|window"; \
	for f in crates/bt-shell-macos/src/*.rs; do \
		m=$$(basename "$$f" .rs); \
		if echo "$$m" | grep -qxE "lib|$$app_mods"; then continue; fi; \
		if grep -nE "crate::($$app_mods)\b|^use crate::\{[^}]*\b($$app_mods)\b" "$$f" | grep -vE "^[0-9]+:[[:space:]]*//"; then echo "audit: $$f is the pane's and reaches an application module (app, window, tab, …): what it needs goes through the pane's host (PaneHost) or comes down to the pane"; fail=1; fi; \
	done; \
	if grep -rn "TerminalPane::new(" crates/bt-shell-macos/src --include='*.rs' | grep -v "^crates/bt-shell-macos/src/embed.rs:" | grep -v ":[[:space:]]*//"; then echo "audit: a pane opened outside embed::open — every pane, bateri's tabs and the tests' alike, is born at that one door"; fail=1; fi; \
	if [ -d assets/shell ] && grep -rnE "(>>?|sed -i|tee).*(\.zshenv|\.zprofile|\.zshrc|\.zlogin|\.zlogout|\.bashrc|\.bash_profile|\.profile|config\.fish)" assets/shell; then echo "audit: shell integration writes to the user's rc file"; fail=1; fi; \
	git diff --quiet HEAD -- Cargo.lock $$(git ls-files '*Cargo.toml') || echo "audit: warning — Cargo.toml/Cargo.lock differs from HEAD; is the dependency decision recorded?"; \
	test $$fail -eq 0 && echo "audit: clean"

clippy:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

# The tests run under cargo-nextest (`brew install cargo-nextest`): each in a process of its own.
# In one process a test that starts a program gives it, for a moment, whatever descriptors the
# tests beside it have open, and a socket or a lock another test has just closed stays held (13 of
# 100 runs of those tests failed so, none under nextest). `.config/nextest.toml` ends a test that
# hangs. `--all-targets`: every test there is, the bare form leaves some out.
# The forks of the parser and of the emulator live in kablo's repository (`vendor/vte`
# and `vendor/alacritty_terminal` there), and their tests, upstream's and ours, run in
# kablo's gate: the owner of the code owns its tests. Here only the workspace's own.
# This is the fast tier: the heavy tests — those that start a real shell, program, ssh or
# kablo, or wait seconds on a clock — are `#[ignore = "heavy: …"]`, and the program view's and
# the completion list's tests (their own `main`) run only with `BT_HEAVY`. `test-heavy` and
# `test-view` run them; which of them a change needs, `make gate` and `make gate-push` decide.
# The tests with a `main` of their own come first: `tools/gate.sh` lets a step stand whose last
# run is nextest's and failed only in tests that pass alone, so nothing may be left to run after.
test: nextest
	$(TEST_ENV) $(CARGO) test --workspace $(addprefix --test ,$(OWN_MAIN)) --no-fail-fast
	$(TEST_ENV) $(CARGO) nextest run --workspace --all-targets -E 'not ($(OWN_MAIN_BINARIES))'

# The tests that are a program with a `main` of its own (`harness = false`: AppKit wants the main
# thread), which nextest cannot ask for a list of tests. One that is missing here is no silent
# loss: nextest asks it, and fails.
OWN_MAIN = completion_card embed hotkey_panel hotkey_row page_field pencere settings_window terminate
OWN_MAIN_BINARIES = none()$(foreach t,$(OWN_MAIN), | binary(=$(t)))

nextest:
	@command -v cargo-nextest >/dev/null 2>&1 || { echo "test: cargo-nextest is missing — brew install cargo-nextest"; exit 1; }

# What every test runs in, whoever started it. The tests start real shells, and what the
# terminal around them set leaks into those: bateri's own commands on `PATH` and `TERM_PROGRAM`
# (the remote shells' and `child`'s tests), and a missing `LANG` makes zsh count bytes (the
# session's tests). So nothing is inherited but what a build and a test cannot do without (the
# tests that start a program behind `login` need `USER`); the path is the compiler's and the
# system's, not the person's. `KABLO_DIST` is given whole:
# from where the tests run a relative one finds nothing and the real-kablo tests skip.
TEST_PATH = $(patsubst %/,%,$(dir $(shell which cargo))):/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin
TEST_ENV = env -i HOME="$(HOME)" USER="$(shell id -un)" LOGNAME="$(shell id -un)" \
	LANG=en_US.UTF-8 PATH="$(TEST_PATH)" \
	KABLO_DIST="$(abspath $(KABLO_DIST))" \
	$(if $(CARGO_TARGET_DIR),CARGO_TARGET_DIR="$(CARGO_TARGET_DIR)")

# The tests `#[ignore]`d for something else than being heavy, by their paths: the race tier
# (`make test-race`), the font inventories (`make scan`, `raster_digest`), the frame-loop
# measurement hook, the askpass child the master tests start themselves and the tests that
# need a local sshd, the reader's throughput benchmarks (`make throughput`, in release) and the
# file-receive measurement over a real kablo (`measure_file_receive`, release, by hand). A new
# `#[ignore]` of that kind goes here too, or the heavy runs try it.
NOT_HEAVY = --skip ::race_ --skip census::tests::census --skip raster_digest \
	--skip wgpu_tests::offscreen_frame_loop --skip ssh_route::tests::askpass_child \
	--skip ssh_route::tests::a_real_master_opens --skip ssh_route::tests::password_sshd_ \
	--skip reader::throughput --skip kablo::local::tests::measure_file_receive

# The libraries' heavy tests: those whose path holds one of AREA's words
# (`AREA="child:: kablo::"`), every one without it; an area may have none. Nothing is built again:
# the same test binaries as `test`, the ignored tests taken.
test-heavy: nextest demopen
	$(TEST_ENV) $(CARGO) nextest run --workspace --lib --run-ignored only --no-tests pass -E '$(HEAVY)'

HEAVY = $(if $(strip $(AREA)),(none()$(foreach a,$(AREA), | test($(a)))),all())$(foreach t,$(filter-out --skip,$(NOT_HEAVY)), - test($(t)))

# The program the end-to-end tests of a pane run in it (`crates/bt-core/examples/demopen.rs`,
# written with pencere's library of the program's side). `cargo test --workspace --all-targets`
# builds it as a test target, not where the tests look for it, and `--lib` not at all, so the
# heavy tier builds it first. A test that finds it missing fails, it does not skip.
demopen:
	$(CARGO) build -p bt-core --example demopen

# The tests that go end to end in a window on screen, which the person does not see (tens of
# seconds, one at a time): the program view in a real web view, and the completion list over a real
# zsh.
test-view:
	$(TEST_ENV) BT_HEAVY=1 $(CARGO) test --workspace --test pencere --test completion_card

# One test alone, by the binary nextest names it in and its whole name: what `tools/gate.sh` asks
# of a test that failed beside the others.
test-one: nextest
	$(TEST_ENV) $(CARGO) nextest run --workspace --all-targets --run-ignored all -E 'binary_id(=$(BINARY)) & test(=$(NAME))'

# What a change needs, picked by the files it touched (`tools/gate.sh` says how): `gate` for
# a commit — the fast tier and the touched areas' heavy tests; `gate-push` before a push —
# everything once, `make linux-server` and `make bundle` when their inputs changed. Each stamps
# the tree that passed; the pre-push hook asks for `gate-push`'s, `make hooks` puts it in place.
gate:
	@tools/gate.sh commit

gate-push:
	@tools/gate.sh push

hooks:
	ln -sf "$(CURDIR)/tools/pre-push" "$$(git rev-parse --git-path hooks)/pre-push"

# Opens the window, and when BT_RUN_SECONDS expires looks at the number of
# frames, cells, glyphs, rule lines and atlas slots:
# frames=N cells=K glyphs=G rules=R slots=U/T slots2=U/T load=smoke requests=I content=C \
#   motion=M slide=S quiet=Sms teardown=clean profile=debug samples=off back=B back_wakes=W \
#   pipeline=ok
# Red if ONE of the first four (frames, cells, glyphs, rules) or `motion` is 0;
# `slots`, `slots2`, `load`, `requests`, `slide` and `profile` are not gates,
# they are counters and labels. `slots` is the atlas's **mask** plane, `slots2`
# its **color** plane: both share the same slot grid, have separate
# counters, and their totals are the same. Since the recipe prints no emoji,
# `slots2=0/T` is expected; the reason it is on the line is diagnosis — a plane
# it could not see would fail the way Braille once did (spending zero slots,
# silent).
# `slide` is the witness of the content's offset and is expected to be 0
# because the recipe does not trigger it; the reason it is on the line is
# diagnosis, read together with `motion` it tells which animator did not settle.
# `motion` is a requirement, not a counter: the smoke recipe has a
# cursor motion (bt-core smoke_shell), so 0 means "the animation path never
# ran". The hidden link is written there too — the requirement rests on the
# default cursor style being ANIMATED.
# THE SECOND ANIMATION GATE IS INVISIBLE IN THE TOKEN: if an animation has not
# settled at the deadline the run falls red (app.rs Verdict::MotionUnsettled)
# and the line is never printed — the decision is in `verdict`, because the
# token line is printed only on a green run. Its whole value is being
# independent of speed: the `content` limit only sees a leak that is fast
# enough.
# THE UPPER LIMIT is on `content`, NOT on `frames` (see app.rs
# IDLE_FRAME_LIMIT): the symptom of a change that breaks zero-frames-when-idle
# is not too few frames but TOO MANY, yet a legitimate animation also inflates
# `frames` — so the limit counts the content frames that were DECIDED to be
# drawn. `slots` is not a gate but a counter — its threshold was not measured,
# and an unmeasured number is not written into a gate.
# THE LOWER LIMIT is on `quiet` (the time between the last frame and the
# deadline; if there are no frames at all it is `none` and that is red too):
# MEASURED and wired into the gate (app.rs QUIET_FLOOR, whose doc carries the
# number and its derivation). Its rule is the
# OPPOSITE of the others — large in a healthy run, small under a leak — and it
# is the gate's most sensitive layer: it sees EVERY leak whose period is
# shorter than the floor, while the `content` limit sees only one that is fast
# enough. A leak that requests frames rarely enough to stay under the limit
# passed GREEN without this arm (measured).
# The floor DEPENDS on the duration of `BT_RUN_SECONDS` and on smoke_shell's
# sleep: whoever shortens the duration must re-derive it too, or the gate
# fails while the code is right.
# `teardown` is PARTLY a gate: panic arms turn it red, the two arms that are a
# recorded debt do not — if they were wired in, the gate would fall red over a
# known debt.
# `samples=off` = the measurement gate (BT_FRAME_STATS) was off; measurement
# tokens are NEVER printed in that run.
# TWO TABS: the smoke run opens its first tab with the smoke recipe, waits for
# that tab's first content frame (at most BT_RUN_SECONDS), then opens the
# MEASURED tab the way Cmd-T does; the deadline counts from the measured tab's birth and every token
# above is the measured tab's. The first tab goes behind it, hidden, and its
# recipe's second print (bt-core smoke_shell) lands while it is hidden:
# `back` = the frames it decided to draw while hidden (content + motion +
# slide, NOT the GPU's `frames`) — red if > 0; `back_wakes` = the damage
# notices it got while hidden — red if 0, because without one `back=0` proves
# nothing. Both say `none` under the measurement load, which has one tab.
# The full list of tokens and their contract: app.rs Report::token_line;
# the `teardown` values are in teardown_token, `insufficient` in push_span.
# In a headless environment the binary prints "SKIPPED" to stdout and exits
# 78; make returns that as 2 — the distinguishing signal is the stdout text,
# not the exit code. `cargo run` respects CARGO_TARGET_DIR and passes through
# the child's exit code.
# `env -u`: a BT_SCROLL_TEST or BT_FRAME_STATS exported in the shell would
# SILENTLY turn the gate into another run — `var_os` looks at PRESENCE, not
# the value, so even `BT_SCROLL_TEST=` selects the load. That run prints
# `load=load` and exits 0, while the `cells`/`rules` half is never tested: the
# gate stays green but tests something other than what it claims. The gate
# must be hermetic.
# In a timed run the window opens at a floating level (`float_for_timed_run`):
# wgpu gives no drawable to an occluded window, and the gate used to fall with
# `frames=0` when another application was in front.
smoke:
	env -u BT_SCROLL_TEST -u BT_FRAME_STATS BT_RUN_SECONDS=3 $(CARGO) run -q -p bateri

# WGSL canary: the shaders are embedded with `include_str!` and have no build
# step, so the canary is the test that sets up the pipelines — naga validation
# + pipeline creation on a device requested with Vulkan's immediate floor.
# Since there is a single canary, "1 passed" is searched for: if the
# test's name changes or it falls behind `cfg`, cargo returns 0 with zero tests
# and the gate would silently stay green.
shader:
	@out=$$($(CARGO) test -p bt-gpu --lib -- --exact renderer::wgpu_tests::wgsl_pipelines_build 2>&1); st=$$?; \
	echo "$$out" | tail -3; \
	test $$st -eq 0 && echo "$$out" | grep -q "test result: ok. 1 passed" || { echo "shader: the canary did not run or failed"; exit 1; }

# Runs on changes that touch shared state (PTY reader thread <-> frame
# producer). ThreadSanitizer needs nightly; the toolchain is not pinned (there
# is deliberately no `rust-toolchain.toml`, Homebrew rustc) and there is no
# nightly: instead the race_* stress runs under two different timing
# profiles — first in parallel, then on a single thread. Only the race tests run
# the second time: the rest of the suite is `make check`'s, and running all of it
# again on one thread took half of this target's time and found nothing but the
# flaky tests of code the change had not touched. When TSan nightly arrives, the
# third line goes HERE.
test-race:
	$(TEST_ENV) $(CARGO) test --workspace -- --ignored race_
	$(TEST_ENV) $(CARGO) test --workspace -- --ignored --test-threads=1 race_

# Inventory of the fallback-glyph gate: passes every character in the
# symbol and emoji blocks through the atlas's own gate and prints, per block
# and for 13/16pt × @1x/@2x, the groups (in the base / fit from the fallback /
# in no font / rejected by the gate), the ratio histogram of the rejected ones
# and a per-font breakdown. The definition of the ratios is
# `crates/bt-atlas/src/census.rs` -> `classify`. NOT in `make check`: its
# result depends on the fonts installed on the machine, so it cannot be a
# gate. `BT_SCAN_FONT=Family` changes the base family. Release, because nearly
# ten thousand characters are measured.
scan:
	$(CARGO) test -p bt-atlas --release -- --ignored census --nocapture

# The reader's processing throughput on kitty's six `kitten __benchmark__`
# workloads, headless, in MiB/s: bateri's read path with a pipe's 1 MiB reads
# and a macOS PTY's 1 KiB ones, and a bare alacritty `Term` beside them; then
# where the time goes, each walker of the read path taken out in turn. The
# workloads and what a run is checked for are `crates/bt-core/src/reader/throughput.rs`.
# NOT a gate: its numbers depend on the machine and on what else runs on it —
# to compare two trees, run them in turns, a few rounds each. Release, because
# a debug build's numbers say nothing.
throughput:
	$(CARGO) test -p bt-core --lib --release -- --ignored --test-threads=1 reader::throughput --nocapture

# Builds release and installs `bateri.app` under target/ (NOT to
# /Applications). It contains Sparkle (`Contents/Frameworks/`, below) and the
# signature; notarization is `package`'s job, because it goes to Apple and
# takes minutes.
# An unsigned package is also signed at least **ad-hoc** (`codesign -s -`)
# before the check: the signature the linker puts on the binary does not seal
# the package's resources, and Gatekeeper called the copy sent to another Mac
# as a zip "damaged" and trashed it (seen on the user's friend's machine). With
# a valid ad-hoc signature the same copy drops to the "unidentified developer"
# warning and opens via System Settings -> Privacy & Security -> "Open Anyway".
#
# The signing identity (`SIGN_ID`) is **chosen automatically**: a valid
# "Developer ID Application" in the keychain if there is one, else "Apple
# Development", else ad-hoc (`-`). So that there is no setting to remember;
# since the certificate's name carries personal data (an e-mail), it is not
# written into the repo and is read from the keychain on every run. It can be
# overridden by hand: `make bundle SIGN_ID=-` forces ad-hoc, `SIGN_ID="name"` a
# specific identity. The difference is the identity's **persistence**: the
# requirement an ad-hoc signature defines is the package's own fingerprint and
# changes on every build, so macOS treats every build as a different
# application and the granted permissions (accessibility, full disk access)
# are asked again after an update. A certificate you generated in the keychain
# binds that requirement to the certificate and keeps it stable across builds.
# Nothing changes for Gatekeeper on another Mac — nobody trusts the
# certificate, the warning is the same; only Developer ID plus notarization
# removes it. If there is no identity it falls, by name, before `codesign`.
#
# If the identity is not ad-hoc the signature is applied with the **hardened
# runtime** (`-o runtime`): notarization requires it and library validation
# loads the Sparkle in the package only with the same team's signature. With
# Developer ID there is also a **secure timestamp** (`--timestamp`, Apple's
# server — `bundle` needs the network with that identity); notarization rejects
# a signature without a timestamp. Apple Development and ad-hoc stay without a
# timestamp: they will not be notarized and `make install` must work offline
# too.
SIGN_OPTS = $(if $(filter -,$(SIGN_ID)),--timestamp=none,--options runtime $(if $(findstring Developer ID Application:,$(SIGN_ID)),--timestamp,--timestamp=none))
SIGN = codesign --force --sign '$(SIGN_ID)' $(SIGN_OPTS)
SIGN_ID ?= $(eval SIGN_ID := $$(shell ids=$$$$(security find-identity -v -p codesigning 2>/dev/null); \
	for kind in "Developer ID Application" "Apple Development"; do \
		n=$$$$(printf '%s\n' "$$$$ids" | sed -n "s/.*\"\($$$$kind: [^\"]*\)\".*/\1/p" | head -n 1); \
		[ -n "$$$$n" ] && { echo "$$$$n"; exit 0; }; \
	done; echo -))$(SIGN_ID)
#
# The package is first built in `$(STAGE)` and moved to replace `$(APP)` only
# if it passes the check: had it been built in place, a failed run would leave
# an openable package without a license or icon at the path the Dock shows.
#
# The CONTENT of the inputs (`assets/bundle/`, `assets/shell/`) is tested by
# `bundle_assets` inside `make check`; the check here tests the PRODUCT: if an
# input stayed in place and was not copied into the package, that test would
# stay green. The check's list is deliberately written separately from the copy
# lines — had it read from the same variable, a file deleted from the copy
# would be deleted from the check too.
#
# `LSMinimumSystemVersion` is filled from the binary's own `minos`, TOML is not
# parsed: `.cargo/config.toml`'s `[env]` reaches rustc from there, but a
# `MACOSX_DEPLOYMENT_TARGET` exported in the shell overrides it. When the plist
# is read from the binary the two can never diverge — if they did,
# LaunchServices would open the app on a system it cannot run on.
#
# The URL scheme (`CFBundleURLTypes` -> `bateri`) is also looked for in
# the product: `bateri://tab/<id>` is registered with LaunchServices only from
# the package's plist, and a scheme dropped from the template would silently
# turn into "open opens nothing".
#
# `X = $(eval X := $$(shell …))$(X)`: lazy AND once. Plain `=` would rerun the
# command on every expansion (`$(APP)` is expanded more than twenty times in
# the recipe), `:=` on every make invocation — `check` included. The target
# directory comes from `cargo metadata`: `CARGO_TARGET_DIR` is not the only
# source (`build.target-dir` and `CARGO_BUILD_TARGET_DIR` exist too) and a
# wrong directory would silently package a stale binary. What it does not
# cover: the `build.target` triple (`target/<triple>/`).
TARGET_DIR = $(eval TARGET_DIR := $$(shell $(CARGO) metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p'))$(TARGET_DIR)
APP = $(TARGET_DIR)/release/bateri.app
STAGE = $(APP).partial
ICONSET = $(TARGET_DIR)/release/bateri.iconset
# Updating: Sparkle 2 (`bt-shell-macos::updater` loads it at run time). The
# framework does not enter the repo; the version and sha256 are fixed here, the
# tarball is downloaded into `$(SPARKLE_DIR)` on the first `bundle`, and a
# download whose digest does not match fails. Only on the `bundle` path:
# `make check`, `smoke` and `cargo run` are without Sparkle. It enters the
# package with `ditto --arch arm64` (the tarball is universal, the package is
# Apple silicon only) and the XPC services are dropped — Sparkle's
# documentation wants them only for a sandboxed app, and bateri is not
# sandboxed (it spawns a shell). The remaining two helpers (`Autoupdate`,
# `Updater.app`) and the framework are re-signed **inside out** with our
# identity: the outer package's signature does not sign the inner ones and
# Sparkle comes ad-hoc signed. No `--deep` (Sparkle's documentation).
SPARKLE_VERSION = 2.10.0
SPARKLE_SHA256 = c2bf58aa8387266ac179357b1415d6f2635f044da8be41042af32425dae6da0c
SPARKLE_DIR = $(TARGET_DIR)/sparkle-$(SPARKLE_VERSION)
# kablo, the program a server keeps a terminal's program alive with: the package
# carries one binary per target (the servers `ssh` reaches may be Linux or macOS,
# either architecture) and puts the one a server needs there on the first `ssh`
# (`bt-shell-common::kablo::install`). The files are a kablo release's — what
# kablo's `make dist` writes: the binaries, `SHA256SUMS`, `LICENSE` and
# `THIRD-PARTY-LICENSES.txt` —, taken from `$(KABLO_DIST)`, which is the
# development path (the sibling checkout's `dist`) until kablo's release is
# published, and checked against **its** `SHA256SUMS` before a byte is copied:
# the version is whatever the release's names say, nothing here (or in the
# application) names one. Mach-O files in the package are code to the signing
# and the notarization, so the macOS binaries are signed with the package's
# identity, and the list the application checks a file against before it sends
# it is written afterwards from the files as they are.
KABLO_DIST ?= ../kablo/dist
KABLO_TARGETS = x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin
# The feed Sparkle reads; written into `Info.plist` at `bundle` time.
# GitHub's `releases/latest/download/` address always serves the same-named
# file of the newest release, so publishing a version is publishing the update
# — the site has nothing to do with versions, and even if the site went down
# installed copies would still update. Overridden in trials: `make package
# FEED_URL=https://…`.
REPO = bateri/bateri
FEED_URL ?= https://github.com/$(REPO)/releases/latest/download/appcast.xml

sparkle:
	@test -f $(SPARKLE_DIR)/.verified && exit 0; \
	rm -rf $(SPARKLE_DIR) && mkdir -p $(SPARKLE_DIR) && \
	curl -fsSL -o $(SPARKLE_DIR).tar.xz \
		https://github.com/sparkle-project/Sparkle/releases/download/$(SPARKLE_VERSION)/Sparkle-$(SPARKLE_VERSION).tar.xz && \
	echo '$(SPARKLE_SHA256)  $(SPARKLE_DIR).tar.xz' | shasum -a 256 -c - >/dev/null || \
		{ echo "sparkle: Sparkle-$(SPARKLE_VERSION).tar.xz could not be downloaded or its digest does not match"; rm -f $(SPARKLE_DIR).tar.xz; exit 1; }; \
	tar -xJf $(SPARKLE_DIR).tar.xz -C $(SPARKLE_DIR) && rm -f $(SPARKLE_DIR).tar.xz && touch $(SPARKLE_DIR)/.verified

# The version comes from the manifest (`cargo metadata --no-deps`), not from
# `cargo pkgid`: pkgid reads Cargo.lock and the lock is updated only at build
# time — the first `make release` after a version bump was producing a package
# with the old number (measured, in the update trial).
VERSION = $(eval VERSION := $$(shell $(CARGO) metadata --format-version 1 --no-deps | sed -n 's/.*"name":"bateri","version":"\([^"]*\)".*/\1/p'))$(VERSION)
# The icon's name in one place: the template's `CFBundleIconFile`.
ICON = $(eval ICON := $$(shell plutil -extract CFBundleIconFile raw assets/bundle/Info.plist.in))$(ICON)

bundle: sparkle
	@case '$(APP)' in *[[:space:]]*) echo "bundle: the target directory has a space ($(APP)); the recipe would split the paths"; exit 1;; esac
	@# CFBundleVersion wants at most a three-part dotted integer; `0.2.0-alpha.1` passes plutil but not LaunchServices.
	@echo '$(VERSION)' | grep -Eq '^[0-9]+(\.[0-9]+){0,2}$$' || { echo "bundle: version '$(VERSION)' is not in CFBundleVersion format"; exit 1; }
	$(CARGO) build --release -p bateri
	rm -rf $(STAGE) $(ICONSET)
	mkdir -p $(STAGE)/Contents/MacOS $(STAGE)/Contents/Resources $(ICONSET)
	cp $(TARGET_DIR)/release/bateri $(STAGE)/Contents/MacOS/
	minos=$$(vtool -show-build $(STAGE)/Contents/MacOS/bateri | awk '$$1=="minos"{print $$2; exit}'); \
	sed -e 's/@VERSION@/$(VERSION)/g' -e "s/@MACOS_MIN@/$$minos/g" -e 's|@FEED_URL@|$(FEED_URL)|g' \
		assets/bundle/Info.plist.in > $(STAGE)/Contents/Info.plist
	@# iconutil wants the standard ten sizes; `sips -s format icns` rejects 1024.
	@for s in 16 32 128 256 512; do \
		sips -z $$s $$s assets/bundle/$(ICON).png --out $(ICONSET)/icon_$${s}x$${s}.png >/dev/null && \
		sips -z $$((s*2)) $$((s*2)) assets/bundle/$(ICON).png --out $(ICONSET)/icon_$${s}x$${s}@2x.png >/dev/null || exit 1; \
	done
	iconutil -c icns $(ICONSET) -o $(STAGE)/Contents/Resources/$(ICON).icns
	rm -rf $(ICONSET)
	@# GPL-3.0 §4: the binary ships with a copy of the license; its source is LICENSE at the root.
	cp LICENSE assets/bundle/Credits.html assets/bundle/THIRD-PARTY-LICENSES.txt $(STAGE)/Contents/Resources/
	@# The wrapper is copied file by file, NOT with `cp -R assets/shell`:
	@# as long as ZDOTDIR points at our directory, an arm that writes there
	@# (`/etc/zshrc` once spawned a `.zsh_history` there) or a
	@# `.DS_Store` would silently enter the product through a recursive copy.
	@# That the directory's inventory is EXACTLY these ten files (the dock's
	@# functions, `dock.zsh`, the completion's, `complete.zsh`, the agents' function,
	@# `agents.zsh`, and the resumed program's, `resume.zsh`, among them) is tested
	@# by `bundle_assets`; fish's is the file below, in the `vendor_conf.d`
	@# fish reads it from (`shell/` is the `XDG_DATA_DIRS` entry that
	@# makes fish find it) and its dock's functions, `dock.fish`, the completion's,
	@# `complete.fish`, the agents' function, `agents.fish`, and `resume.fish`, one level above,
	@# where fish reads nothing by itself; bash's is the file `ENV` points at and the files it
	@# reads, `dock.bash`, `complete.bash`, `agents.bash` and `resume.bash`. The remote wrapper
	@# (`assets/shell/remote/`) is not copied: the application embeds it (with the
	@# dock, completion, agents and resume files) and writes it to a server.
	mkdir -p $(STAGE)/Contents/Resources/shell/zsh
	cp assets/shell/zsh/.zshenv assets/shell/zsh/.zprofile assets/shell/zsh/.zshrc \
		assets/shell/zsh/.zlogin assets/shell/zsh/bateri.zsh assets/shell/zsh/dock.zsh \
		assets/shell/zsh/complete.zsh assets/shell/zsh/agents.zsh assets/shell/zsh/zdotdir.zsh \
		assets/shell/zsh/resume.zsh \
		$(STAGE)/Contents/Resources/shell/zsh/
	mkdir -p $(STAGE)/Contents/Resources/shell/fish/vendor_conf.d
	cp assets/shell/fish/vendor_conf.d/bateri.fish $(STAGE)/Contents/Resources/shell/fish/vendor_conf.d/
	cp assets/shell/fish/dock.fish assets/shell/fish/complete.fish assets/shell/fish/agents.fish \
		assets/shell/fish/resume.fish $(STAGE)/Contents/Resources/shell/fish/
	mkdir -p $(STAGE)/Contents/Resources/shell/bash
	cp assets/shell/bash/bateri.bash assets/shell/bash/dock.bash assets/shell/bash/complete.bash \
		assets/shell/bash/agents.bash assets/shell/bash/resume.bash $(STAGE)/Contents/Resources/shell/bash/
	@# kablo's files: the release is checked against its own list, then exactly the
	@# files the list names are copied (no glob: a second version in the directory
	@# would be a package with two).
	@test -f $(KABLO_DIST)/SHA256SUMS || { echo "bundle: there is no kablo release in $(KABLO_DIST) (KABLO_DIST names the directory of one — kablo's \`make dist\` writes it)"; exit 1; }
	@(cd $(KABLO_DIST) && shasum -a 256 -c SHA256SUMS >/dev/null 2>&1) || { echo "bundle: $(KABLO_DIST) is not what its SHA256SUMS says"; exit 1; }
	mkdir -p $(STAGE)/Contents/Resources/kablo
	@listed=$$(awk '{print $$2}' $(KABLO_DIST)/SHA256SUMS | grep '^kablo-'); \
	for t in $(KABLO_TARGETS); do echo "$$listed" | grep -q -- "-$$t\$$" || { echo "bundle: the kablo release lists no binary for $$t"; exit 1; }; done; \
	for f in $$listed LICENSE THIRD-PARTY-LICENSES.txt; do cp $(KABLO_DIST)/$$f $(STAGE)/Contents/Resources/kablo/ || exit 1; done
	@# The fonts: assets/fonts is checked against its own list (`make fonts-sums` writes it)
	@# and then exactly the files the list names are copied — no recursive copy, for the
	@# reason the shell wrapper's comment above gives.
	@test -f assets/fonts/SHA256SUMS || { echo "bundle: assets/fonts/SHA256SUMS is missing (make fonts-sums writes it)"; exit 1; }
	@(cd assets/fonts && shasum -a 256 -c SHA256SUMS >/dev/null 2>&1) || { echo "bundle: assets/fonts is not what its SHA256SUMS says (make fonts-sums after a deliberate change)"; exit 1; }
	@test "$$(awk '{print $$2}' assets/fonts/SHA256SUMS)" = "$$(cd assets/fonts && find . -type f ! -name SHA256SUMS ! -name .DS_Store | sed 's|^\./||' | LC_ALL=C sort)" || { echo "bundle: assets/fonts holds files its SHA256SUMS does not list, or lists files it lacks"; exit 1; }
	mkdir -p $(STAGE)/Contents/Resources/fonts
	@while read -r sum f; do \
		mkdir -p "$(STAGE)/Contents/Resources/fonts/$$(dirname "$$f")" && cp "assets/fonts/$$f" "$(STAGE)/Contents/Resources/fonts/$$f" || exit 1; \
	done < assets/fonts/SHA256SUMS; \
	cp assets/fonts/SHA256SUMS $(STAGE)/Contents/Resources/fonts/
	mkdir -p $(STAGE)/Contents/Frameworks
	ditto --arch arm64 $(SPARKLE_DIR)/Sparkle.framework $(STAGE)/Contents/Frameworks/Sparkle.framework
	rm -rf $(STAGE)/Contents/Frameworks/Sparkle.framework/XPCServices \
		$(STAGE)/Contents/Frameworks/Sparkle.framework/Versions/B/XPCServices
	@# Signing is last and inside out: any byte entering the package later
	@# would break the seal, and the outer signature also seals the inner ones.
	@test '$(SIGN_ID)' = - || security find-identity -p codesigning | grep -qF '"$(SIGN_ID)"' || \
		{ echo "bundle: there is no code-signing identity named '$(SIGN_ID)' in the keychain (security find-identity -p codesigning)"; exit 1; }
	$(SIGN) $(STAGE)/Contents/Frameworks/Sparkle.framework/Versions/B/Autoupdate
	$(SIGN) $(STAGE)/Contents/Frameworks/Sparkle.framework/Versions/B/Updater.app
	$(SIGN) $(STAGE)/Contents/Frameworks/Sparkle.framework
	@# kablo's macOS binaries are code in Resources; the list the application
	@# checks them against is written now, from the files as they are.
	for f in $(STAGE)/Contents/Resources/kablo/kablo-*-apple-darwin; do $(SIGN) $$f || exit 1; done
	cd $(STAGE)/Contents/Resources/kablo && shasum -a 256 kablo-* LICENSE THIRD-PARTY-LICENSES.txt > SHA256SUMS
	$(SIGN) --entitlements assets/bundle/bateri.entitlements $(STAGE)
	codesign --verify --deep --strict $(STAGE)
	@c=$(STAGE)/Contents; fail() { echo "bundle: content check failed — $$1"; exit 1; }; \
	key() { plutil -extract "$$1" raw $$c/Info.plist 2>/dev/null; }; \
	plutil -lint -s $$c/Info.plist || fail "Info.plist is invalid"; \
	! grep -q '@[A-Z_]*@' $$c/Info.plist || fail "Info.plist has an unfilled placeholder"; \
	exe=$$c/MacOS/$$(key CFBundleExecutable); test -f $$exe && test -x $$exe || fail "CFBundleExecutable is not in the package"; \
	minos=$$(vtool -show-build $$exe | awk '$$1=="minos"{print $$2; exit}'); \
	test -n "$$minos" && test "$$(key LSMinimumSystemVersion)" = "$$minos" || fail "LSMinimumSystemVersion is not the binary's minos ('$$minos')"; \
	test -s "$$c/Resources/$$(key CFBundleIconFile).icns" || fail "the icon is not in the package"; \
	test "$$(key CFBundleURLTypes.0.CFBundleURLSchemes.0)" = bateri || fail "the URL scheme (bateri) is not in Info.plist"; \
	test "$$(key SUFeedURL)" = '$(FEED_URL)' || fail "SUFeedURL is not '$(FEED_URL)'"; \
	test -n "$$(key SUPublicEDKey)" || fail "SUPublicEDKey is not in Info.plist"; \
	fw=$$c/Frameworks/Sparkle.framework; \
	test -f $$fw/Versions/B/Sparkle && test -x $$fw/Versions/B/Autoupdate || fail "Sparkle.framework is not in the package"; \
	test ! -e $$fw/Versions/B/XPCServices || fail "Sparkle's XPC services were left in the package"; \
	test "$$(lipo -archs $$fw/Versions/B/Sparkle)" = arm64 || fail "Sparkle was not thinned to arm64"; \
	team() { codesign -dv "$$1" 2>&1 | sed -n 's/^TeamIdentifier=//p'; }; \
	for x in $$fw $$fw/Versions/B/Autoupdate $$fw/Versions/B/Updater.app; do \
		test "$$(team $$x)" = "$$(team $(STAGE))" || fail "$$x is not signed with the same identity as the package"; \
	done; \
	test '$(SIGN_ID)' = - || codesign -dv $(STAGE) 2>&1 | grep -q 'flags=.*runtime' || fail "no hardened runtime"; \
	ents=$$(codesign -d --entitlements :- $(STAGE) 2>/dev/null); \
	for e in allow-jit allow-unsigned-executable-memory; do \
		echo "$$ents" | grep -q "com.apple.security.cs.$$e" || fail "the application is not signed with the $$e entitlement (the sandbox's runtime compiles page modules and runs them)"; \
	done; \
	cmp -s LICENSE $$c/Resources/LICENSE || fail "LICENSE is not in the package or differs from the input"; \
	for f in Credits.html THIRD-PARTY-LICENSES.txt; do \
		cmp -s assets/bundle/$$f $$c/Resources/$$f || fail "$$f is not in the package or differs from the input"; \
	done; \
	for f in zsh/.zshenv zsh/.zprofile zsh/.zshrc zsh/.zlogin zsh/bateri.zsh zsh/dock.zsh zsh/complete.zsh zsh/agents.zsh zsh/zdotdir.zsh zsh/resume.zsh fish/vendor_conf.d/bateri.fish fish/dock.fish fish/complete.fish fish/agents.fish fish/resume.fish bash/bateri.bash bash/dock.bash bash/complete.bash bash/agents.bash bash/resume.bash; do \
		cmp -s assets/shell/$$f $$c/Resources/shell/$$f || fail "shell/$$f is not in the package or differs from the input"; \
	done; \
	fd=$$c/Resources/fonts; \
	test -s $$fd/SHA256SUMS || fail "the fonts' list of sums is not in the package"; \
	cmp -s assets/fonts/SHA256SUMS $$fd/SHA256SUMS || fail "the fonts' list of sums differs from the input"; \
	(cd $$fd && shasum -a 256 -c SHA256SUMS >/dev/null 2>&1) || fail "the fonts are not what the package's list says"; \
	test "$$(cd $$fd && find . -type f ! -name SHA256SUMS | wc -l | tr -d ' ')" = "$$(wc -l < $$fd/SHA256SUMS | tr -d ' ')" || fail "the package holds font files its list does not name"; \
	while read -r sum f; do cmp -s "assets/fonts/$$f" "$$fd/$$f" || fail "fonts/$$f is not in the package or differs from the input"; done < assets/fonts/SHA256SUMS; \
	kd=$$c/Resources/kablo; \
	test -s $$kd/SHA256SUMS || fail "kablo's list of sums is not in the package"; \
	(cd $$kd && shasum -a 256 -c SHA256SUMS >/dev/null 2>&1) || fail "kablo's files are not what the package's list says"; \
	for t in $(KABLO_TARGETS); do ls $$kd/kablo-*-$$t >/dev/null 2>&1 || fail "kablo has no binary for $$t in the package"; done; \
	for f in LICENSE THIRD-PARTY-LICENSES.txt; do cmp -s $(KABLO_DIST)/$$f $$kd/$$f || fail "kablo's $$f is not in the package or differs from the release's"; done; \
	for f in $$kd/kablo-*; do \
		sum=$$(awk -v n="$$(basename $$f)" '$$2==n{print $$1}' $(KABLO_DIST)/SHA256SUMS); \
		case $$f in *-apple-darwin) codesign --verify --strict $$f 2>/dev/null || fail "$$f is not signed";; \
		*) test "$$(shasum -a 256 < $$f | awk '{print $$1}')" = "$$sum" || fail "$$f differs from the kablo release";; esac; \
	done; \
	rm -rf $(APP) && mv $(STAGE) $(APP) && \
	echo "bundle: $(APP) (version $(VERSION), macOS floor $$minos, signature $(if $(filter -,$(SIGN_ID)),ad-hoc,'$(SIGN_ID)'))"

# The list `bundle` checks assets/fonts against: every file of the tree but the list
# itself, with its sha256. Rewritten after a deliberate change of a font or its license.
fonts-sums:
	cd assets/fonts && find . -type f ! -name SHA256SUMS ! -name .DS_Store | sed 's|^\./||' | LC_ALL=C sort | xargs shasum -a 256 > SHA256SUMS

# Targets that have no input yet. They exist so that `proje.md`'s verification
# table does not carry a target name that does not exist; if run they say "not
# yet" and fall red, they do not say "passed". make returns a recipe failure as
# 2; the distinguishing signal is the "not yet" text on stdout. When the
# target becomes real, delete its line and remove it from the list at the top
# of proje.md too.
not_yet = @echo "not yet: $(1)"; exit 1


# The zip to be sent to another Mac: compresses `bundle`'s checked package with
# `ditto` (the same format as Finder's "Compress"; `zip -r` can corrupt macOS's
# extended attributes and the signature seal). It has the version in its name
# so an old zip is not sent by mistake.
#
# **Notarized with Developer ID**: the package is zipped and goes to Apple
# (`notarytool submit --wait`, the `$(NOTARY_PROFILE)` profile in the keychain —
# set up with `xcrun notarytool store-credentials`, the password does not enter
# the repo), and if accepted the ticket is **stapled** to the package and the
# zip is taken again AFTER that: the ticket is inside the package, and a Mac
# that opens an unstapled zip offline cannot ask Apple and would drop to the
# warning. The gate is `spctl` saying "Notarized Developer ID". With another
# identity there is no notarization and the recipient passes the Gatekeeper
# warning on first launch via System Settings -> Privacy & Security -> "Open
# Anyway".
#
# **Two outputs, two readers.** The zip is Sparkle's: on an update the user
# drags nothing and the zip is small; the feed's item names it with its
# version. The DMG is for first install and has **no version** in its name:
# GitHub's `releases/latest/download/bateri.dmg` link then never goes stale and
# the site shows it as is. On first install the Finder window shows a single
# job that makes the user drag the app to Applications (background, arrow,
# Applications shortcut; layout `assets/dmg/settings.py`, visual
# `tools/dmg_background.py`). An app that came with the zip stayed in
# Downloads and was opened from there; macOS runs an app opened that way from a
# read-only copy (App Translocation) and Sparkle cannot update it. The DMG is
# built from the stapled app inside it, and is itself also signed, notarized
# and stapled — a Mac that opens the downloaded DMG should not ask questions
# either.
#
# The DMG is built by `dmgbuild` (version and dependencies pinned, downloaded
# into a venv at `$(DMGBUILD_DIR)` on the first run, does not enter the repo):
# it writes Finder's layout file (`.DS_Store`) itself, i.e. it does not drive
# Finder with AppleScript — it runs headless and without asking permission.
ZIP = $(TARGET_DIR)/release/bateri-$(VERSION).zip
DMG = $(TARGET_DIR)/release/bateri.dmg
NOTARY_PROFILE ?= bateri-notary
DMGBUILD_VERSION = 1.6.7
DMGBUILD_DIR = $(TARGET_DIR)/dmgbuild-$(DMGBUILD_VERSION)

dmgbuild:
	@test -x $(DMGBUILD_DIR)/bin/dmgbuild && exit 0; \
	rm -rf $(DMGBUILD_DIR) && python3 -m venv $(DMGBUILD_DIR) && \
	$(DMGBUILD_DIR)/bin/pip install -q --disable-pip-version-check \
		dmgbuild==$(DMGBUILD_VERSION) ds_store==1.3.3 mac_alias==2.2.3 || \
		{ echo "dmgbuild: could not be installed (python3 -m venv + pip, needs the network)"; rm -rf $(DMGBUILD_DIR); exit 1; }

# Notarizes and staples: $(1) is the file that goes to Apple, $(2) the item to
# staple. Never called with an identity other than Developer ID.
define notarize
	out=$$(xcrun notarytool submit $(1) --keychain-profile '$(NOTARY_PROFILE)' --wait 2>&1) || true; \
	echo "$$out" | tail -n 2; \
	echo "$$out" | grep -q 'status: Accepted' || { \
		id=$$(echo "$$out" | sed -n 's/^ *id: //p' | head -n 1); \
		echo "package: notarization was not accepted$${id:+ — details: xcrun notarytool log $$id --keychain-profile $(NOTARY_PROFILE)}"; exit 1; }; \
	xcrun stapler staple -q $(2); \
	xcrun stapler validate -q $(2)
endef

package: bundle dmgbuild
	codesign --verify --deep --strict $(APP)
	rm -f $(ZIP) $(ZIP).notary $(DMG)
	@if printf '%s' '$(SIGN_ID)' | grep -q '^Developer ID Application:'; then \
		set -e; \
		ditto -c -k --sequesterRsrc --keepParent $(APP) $(ZIP).notary; \
		echo "package: sending the app to Apple for notarization (may take a few minutes)"; \
		$(call notarize,$(ZIP).notary,$(APP)); \
		rm -f $(ZIP).notary; \
		spctl -a -vv -t exec $(APP) 2>&1 | grep -q 'source=Notarized Developer ID' || \
			{ echo "package: spctl does not see the package as notarized"; spctl -a -vv -t exec $(APP); exit 1; }; \
	else \
		echo "package: NOT notarized — signature is '$(SIGN_ID)', not Developer ID"; \
	fi
	ditto -c -k --sequesterRsrc --keepParent $(APP) $(ZIP)
	$(DMGBUILD_DIR)/bin/dmgbuild -s assets/dmg/settings.py -D app=$(APP) \
		-D icon=$(APP)/Contents/Resources/$(ICON).icns -D here=$(CURDIR)/assets/dmg bateri $(DMG)
	@if printf '%s' '$(SIGN_ID)' | grep -q '^Developer ID Application:'; then \
		set -e; \
		codesign --force --sign '$(SIGN_ID)' --timestamp $(DMG); \
		echo "package: sending the DMG to Apple for notarization"; \
		$(call notarize,$(DMG),$(DMG)); \
		spctl -a -vv -t open --context context:primary-signature $(DMG) 2>&1 | grep -q 'source=Notarized Developer ID' || \
			{ echo "package: spctl does not see the DMG as notarized"; spctl -a -vv -t open --context context:primary-signature $(DMG); exit 1; }; \
	fi
	@echo "package: $(ZIP) + $(DMG) ($$(lipo -archs $(APP)/Contents/MacOS/bateri), macOS $$(plutil -extract LSMinimumSystemVersion raw $(APP)/Contents/Info.plist)+)"

# Publishing a version is a single command, on this Mac:
#
#   make ship        release + push main + publish — end to end
#
# Its two halves can also be called separately, because the split itself is the
# point: the zip is tried on this Mac before it is opened to everyone.
#
#   make release     gates, package (build, sign, notarize, staple),
#                    release note and feed -> $(RELEASE_DIR); apart from
#                    Apple's notarization nothing leaves the machine
#   make publish     tags the built commit as v<version>, pushes the tag and
#                    opens the GitHub release with the zip, DMG and feed
#                    (`gh`)
#
# **Gates first, then the package** (`release-gate`; the package takes minutes
# and the gate is cheap): the version comes from a known code — the tree is
# clean and `v$(VERSION)` exists neither here nor on origin — and comes with a
# release note. The branch is not asked: the real guarantee is `publish`'s
# "commit is on origin/main" gate, i.e. a commit going to main can also be
# packaged in another worktree. The note's only source is `CHANGELOG.md` at the
# root (Keep a Changelog, English): the gate cuts out the `## [$(VERSION)]`
# section, and if the section is missing or empty it stops before the package
# is built. The note shows both on the release page and in Sparkle's "new
# version available" window — a window without a note was pushing the user to
# "Install" without knowing what they were installing. The version number is
# `Cargo.toml`'s; the gate reads it, there is no need to give `VERSION=`. The
# gate also stops first if the kablo in `$(KABLO_DIST)` is not the published one
# this tree pins (`kablo-published`): the package would carry it without a word.
#
# `release` writes the commit it built to `$(RELEASE_DIR)/commit` and `publish`
# tags **that** commit, not whatever HEAD is at that moment — the tag always
# names the code inside the zip. The tag is not pushed on its own: if the
# commit is not on origin/main `publish` stops, otherwise a commit no branch
# holds would be published.
#
# **The feed has a single item.** `releases/latest/download/appcast.xml` always
# serves the newest release's, so the only item read is the newest; the items
# of older versions would reach no installed copy. `generate_appcast` runs from
# a temporary folder that holds only this version's zip and note, signs the zip
# with the secret EdDSA key (the key is in the keychain, `generate_keys`; if it
# is lost no more updates can ever be sent to installed copies — back it up
# with `generate_keys -x`) and the download address is the release's own
# address (`releases/download/v<version>/`). There are no delta updates
# (`--maximum-deltas 0`): the package is small. A package that is not notarized
# does not enter the release: the copy Sparkle downloads must also pass
# Gatekeeper.
#
# Rolling back a faulty version is **a new version**: Sparkle does not go down
# to an older version, and deleting a release returns `latest` to the previous
# one but leaves the copies that installed that version where they are.
RELEASE_DIR = $(TARGET_DIR)/release/v$(VERSION)
NOTES = $(RELEASE_DIR)/notes.md
RELEASE_URL = https://github.com/$(REPO)/releases/download/v$(VERSION)/

release-gate: kablo-published
	@echo '$(VERSION)' | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$$' || { echo "release: version '$(VERSION)' is not x.y.z (Cargo.toml)"; exit 1; }
	@test -z "$$(git status --porcelain)" || { echo "release: the working tree is not clean, the version must come from a known code"; exit 1; }
	@tools/gate.sh check-push || { echo "release: run \`make gate-push\` first — a release goes out only from a commit that passed every test"; exit 1; }
	@! git rev-parse -q --verify 'refs/tags/v$(VERSION)' >/dev/null || { echo "release: tag v$(VERSION) already exists — bump the version in Cargo.toml"; exit 1; }
	@! git ls-remote --exit-code --tags origin 'refs/tags/v$(VERSION)' >/dev/null || { echo "release: tag v$(VERSION) already exists on origin"; exit 1; }
	@rm -rf $(RELEASE_DIR) && mkdir -p $(RELEASE_DIR); \
	awk -v v='$(VERSION)' '/^## \[/ { if (on) exit; if (index($$0, "## [" v "]") == 1) { on = 1; next } } on' CHANGELOG.md \
		| awk 'NF { p = 1 } p' | awk '{ l[NR] = $$0 } END { n = NR; while (n > 0 && l[n] ~ /^[[:space:]]*$$/) n--; for (i = 1; i <= n; i++) print l[i] }' > $(NOTES); \
	grep -q '[^[:space:]]' $(NOTES) || { echo "release: CHANGELOG.md has no '## [$(VERSION)]' section or it is empty (turn Unreleased into the version)"; exit 1; }

release: release-gate package
	@spctl -a -vv -t exec $(APP) 2>&1 | grep -q 'source=Notarized Developer ID' && xcrun stapler validate -q $(APP) || \
		{ echo "release: the package is not notarized, it does not enter the release"; exit 1; }
	@spctl -a -vv -t open --context context:primary-signature $(DMG) 2>&1 | grep -q 'source=Notarized Developer ID' || \
		{ echo "release: the DMG is not notarized, it does not enter the release"; exit 1; }
	@test "$$(plutil -extract SUFeedURL raw $(APP)/Contents/Info.plist)" = '$(FEED_URL)' || { echo "release: the package's feed is not $(FEED_URL)"; exit 1; }
	cp $(ZIP) $(DMG) $(RELEASE_DIR)/
	rm -rf $(RELEASE_DIR)/feed && mkdir -p $(RELEASE_DIR)/feed
	cp $(ZIP) $(RELEASE_DIR)/feed/
	cp $(NOTES) $(RELEASE_DIR)/feed/bateri-$(VERSION).md
	$(SPARKLE_DIR)/bin/generate_appcast --maximum-deltas 0 --embed-release-notes \
		--download-url-prefix '$(RELEASE_URL)' -o $(RELEASE_DIR)/appcast.xml $(RELEASE_DIR)/feed
	rm -rf $(RELEASE_DIR)/feed
	@test "$$(grep -c '<item>' $(RELEASE_DIR)/appcast.xml)" = 1 && grep -q 'url="$(RELEASE_URL)bateri-$(VERSION).zip"' $(RELEASE_DIR)/appcast.xml \
		&& grep -q 'sparkle:edSignature=' $(RELEASE_DIR)/appcast.xml || { echo "release: the feed is not a single, signed item pointing at the release"; exit 1; }
	git rev-parse HEAD > $(RELEASE_DIR)/commit
	@echo "release: $(RELEASE_DIR) ($$(cat $(RELEASE_DIR)/commit)) — try $(APP), then: make publish"

publish:
	@for f in bateri-$(VERSION).zip bateri.dmg appcast.xml notes.md commit; do \
		test -f $(RELEASE_DIR)/$$f || { echo "publish: $(RELEASE_DIR)/$$f is missing — run make release first"; exit 1; }; \
	done
	@! git ls-remote --exit-code --tags origin 'refs/tags/v$(VERSION)' >/dev/null || { echo "publish: tag v$(VERSION) already exists on origin"; exit 1; }
	git fetch -q origin main
	@git merge-base --is-ancestor "$$(cat $(RELEASE_DIR)/commit)" origin/main || { echo "publish: the built commit is not on origin/main — push main first"; exit 1; }
	git tag -a 'v$(VERSION)' -m 'bateri $(VERSION)' "$$(cat $(RELEASE_DIR)/commit)"
	git push origin 'v$(VERSION)'
	gh release create 'v$(VERSION)' $(RELEASE_DIR)/bateri.dmg $(RELEASE_DIR)/bateri-$(VERSION).zip $(RELEASE_DIR)/appcast.xml \
		--repo '$(REPO)' --verify-tag --latest --title 'bateri $(VERSION)' --notes-file $(NOTES)
	@echo "publish: v$(VERSION) — https://github.com/$(REPO)/releases/tag/v$(VERSION)"

# Stops on non-main BEFORE waiting on notarization, not after:
# `publish` wants the commit on origin/main and only main is pushed here.
ship:
	@test "$$(git branch --show-current)" = main || { echo "ship: branch is not main"; exit 1; }
	$(MAKE) release
	git push origin main
	$(MAKE) publish

# Installs onto this Mac: puts `bundle`'s checked package into `$(INSTALL_DIR)`.
# It is not written over the old package with `ditto`, because `ditto` merges
# and a file deleted in the new version would be left over from the old
# package. The copy first lands under a temporary name beside it and replaces
# the old one only when the copy is done: so that an install cut halfway does
# not destroy the working package. It stops if a bateri is open and does not
# close it — killing the shells in the user's session is not a build target's
# decision. Only the application counts: its argv is the binary alone (or
# with AppKit's `-` options), while `bateri ssh-hold …` — the program of a pane
# that shows a terminal a server keeps — and the other subcommands carry a
# word after it and do not block an install.
INSTALL_DIR ?= /Applications
INSTALLED = $(INSTALL_DIR)/bateri.app

install: kablo-rev bundle
	@if pgrep -f '^$(INSTALLED)/Contents/MacOS/bateri( -.*)?$$' >/dev/null; then \
		echo "install: $(INSTALLED) is open — quit it first (⌘Q), then retry"; exit 1; fi
	rm -rf $(INSTALLED).new
	ditto $(APP) $(INSTALLED).new
	codesign --verify --deep --strict $(INSTALLED).new
	rm -rf $(INSTALLED)
	mv $(INSTALLED).new $(INSTALLED)
	@echo "install: $(INSTALLED)"

# A development copy beside the installed bateri, which it does not touch: this tree packaged as
# `bundle` packages it, made another application — `bateri-dev`, `dev.bateri.dev`, in
# `target/dev/` — and opened. Its session is its own (`restore_dir` names it by the bundle), its
# settings too (`BateriProfile`: `~/.config/bateri-dev/`, a copy of the installed bateri's the
# first time). It never updates itself (no Sparkle) and does not answer `bateri://` links (the
# installed bateri does). A copy that is open is not quit for you: quit it yourself (⌘Q, which
# leaves its terminals running; Quit and End Programs ends them) and run this again.
# `make dev DEV_NAME=dev2` makes a second copy beside the first, to be another computer of the
# same person (a profile's roaming between two Macs is tried with it): its own name `bateri-dev2`,
# bundle `dev2.bateri.dev`, `BateriProfile` `dev2`, `target/dev2/`, `~/.config/bateri-dev2/` and
# `~/Library/Application Support/bateri-dev2/`, so that nothing of it is the first copy's. The
# name is `dev` and what follows it, letters, digits and `-` (the copy's browser engine is run
# where it is for a profile named so, `development_app`).
# The browser element's engine is a release, which a copy with no team signature does
# not trust: `make dev BROWSER_APP=<the helper's app>` makes the copy run that app where it is
# (`BateriBrowserApp` in its `Info.plist`, read only by a copy that names a profile), with no
# signature check; without it the copy has no engine.
# To try the download the person is offered (the note on the first link, Settings ▸ Apps ▸ Links),
# `make dev BROWSER_RELEASES=<folder>` makes the copy download its engine from a local release
# (`BateriBrowserReleases` in its `Info.plist`, read only by a copy that names a profile) with the
# real downloader and its checks, the team's signature apart; `make browser-release` makes the
# folder from the helper's app. The release package has neither key.
BROWSER_APP ?=
BROWSER_RELEASES ?=
DEV_NAME ?= dev
DEV_APP = $(TARGET_DIR)/$(DEV_NAME)/bateri-$(DEV_NAME).app
DEV_ID = $(DEV_NAME).bateri.dev
DEV_SETTINGS = $(HOME)/.config/bateri-$(DEV_NAME)
# What is packaged is the kablo this tree is built against: the pins of kablo's crates in
# `Cargo.toml` are one commit, and the release in `$(KABLO_DIST)` belongs to it. A development
# release says the commit it was built from (its version ends `+` and the first twelve digits of
# it); a published one has the version `Cargo.lock` gives the pinned crates, so no version is ever
# typed. Any other release would be a bateri whose kablo and kablo's crates are two versions of the
# wire; this stops before anything is packaged or opened.
KABLO_DIST_VERSION = awk '{print $$2}' $(KABLO_DIST)/SHA256SUMS | grep '^kablo-' | sed -E 's/^kablo-(.*)-(aarch64|x86_64)-(apple|unknown)-.*/\1/' | sort -u
.PHONY: kablo-rev kablo-published kablo-bump
ifneq ($(KABLO_LOCAL),)
kablo-rev:
	@echo 'kablo: built against $(KABLO_ROOT), not the pin in Cargo.toml'
else
kablo-rev:
	@revs=$$(grep 'git = "https://github.com/bateri/kablo"' Cargo.toml | sed -E 's/.*rev = "([0-9a-f]+)".*/\1/' | sort -u); \
	case "$$revs" in ""|*[!0-9a-f]*) echo "kablo: Cargo.toml pins kablo's crates at more than one commit (or none): $$revs"; exit 1;; esac; \
	test -f $(KABLO_DIST)/SHA256SUMS || { echo "kablo: there is no kablo release in $(KABLO_DIST) (KABLO_DIST names the directory of one — kablo's \`make dist\` writes it)"; exit 1; }; \
	version=$$($(KABLO_DIST_VERSION)); \
	test "$$(echo "$$version" | wc -l | tr -d ' ')" = 1 || { echo "kablo: $(KABLO_DIST) holds more than one kablo version: $$version"; exit 1; }; \
	pinned=$$(awk -F'"' '/^name = "kablo-bateri"$$/ {getline; print $$2; exit}' Cargo.lock); \
	built=$${version#*+}; \
	if { test "$$built" = "$$version" && test "$$version" != "$$pinned"; } || { test "$$built" != "$$version" && test "$${revs#$$built}" = "$$revs"; }; then \
		echo "kablo: the kablo in $(KABLO_DIST) is $$version, and this tree pins kablo $$pinned at $$revs."; \
		echo "kablo: build the pinned one — \`make dist\` in kablo's checkout at $$revs, or \`make release\` there to publish it — or give KABLO_DIST=<its dist>."; \
		exit 1; \
	fi
endif

# Moves bateri to the commit kablo's checkout is at: the `rev` of its four crates, `Cargo.lock`
# and the release in `dist` that gets packed. The commit has to be on GitHub's `main`, where
# cargo fetches it from.
KABLO_CHECKOUT ?= ../kablo
kablo-bump:
	@rev=$$(git -C $(KABLO_CHECKOUT) rev-parse HEAD) || exit 1; \
	git -C $(KABLO_CHECKOUT) fetch -q origin; \
	git -C $(KABLO_CHECKOUT) merge-base --is-ancestor $$rev origin/main || { echo "kablo-bump: $$rev is not on kablo's origin/main; push it first"; exit 1; }; \
	sed -i '' -E 's|(github.com/bateri/kablo", rev = ")[0-9a-f]{40}|\1'"$$rev"'|' Cargo.toml; \
	$(CARGO) update -p kablo-proto -p kablo-bateri -p vte -p alacritty_terminal; \
	echo "kablo-bump: Cargo.toml pins kablo at $$rev"
	$(MAKE) -C $(KABLO_CHECKOUT) dist
	@$(MAKE) --no-print-directory kablo-rev

# A release of bateri carries a published kablo; a development release is for `dev`.
kablo-published: kablo-rev
	@version=$$($(KABLO_DIST_VERSION)); \
	case "$$version" in *+*) echo "kablo: the kablo in $(KABLO_DIST) is $$version, a development release: publish kablo first — \`make release\` in its checkout writes it there."; exit 1;; esac

dev: kablo-rev
	@echo '$(DEV_NAME)' | grep -Eq '^dev[A-Za-z0-9-]*$$' || { echo "dev: DEV_NAME is dev, or dev and letters, digits and - (dev2): '$(DEV_NAME)'"; exit 1; }
	@test -z '$(BROWSER_APP)' || test -z '$(BROWSER_RELEASES)' || { echo "dev: BROWSER_APP runs an engine where it is and BROWSER_RELEASES downloads one: give one of them"; exit 1; }
	@if pgrep -f '^$(DEV_APP)/Contents/MacOS/bateri( -.*)?$$' >/dev/null; then \
		echo "dev: bateri-$(DEV_NAME) is open — quit it first (⌘Q), then retry"; exit 1; fi
	@lock=$$(mktemp); cp Cargo.lock $$lock; \
	$(MAKE) --no-print-directory bundle APP=$(DEV_APP) SIGN_ID=-; built=$$?; \
	if [ -n "$(KABLO_LOCAL)" ]; then cp $$lock Cargo.lock; fi; \
	rm -f $$lock; exit $$built
	@p=$(DEV_APP)/Contents/Info.plist; \
	plutil -replace CFBundleIdentifier -string $(DEV_ID) $$p && \
	plutil -replace CFBundleName -string bateri-$(DEV_NAME) $$p && \
	plutil -replace CFBundleDisplayName -string bateri-$(DEV_NAME) $$p && \
	plutil -insert BateriProfile -string $(DEV_NAME) $$p && \
	{ test -z '$(BROWSER_APP)' || plutil -insert BateriBrowserApp -string '$(abspath $(BROWSER_APP))' $$p; } && \
	{ test -z '$(BROWSER_RELEASES)' || plutil -insert BateriBrowserReleases -string '$(abspath $(BROWSER_RELEASES))' $$p; } && \
	for k in CFBundleURLTypes SUFeedURL SUPublicEDKey SUEnableAutomaticChecks; do plutil -remove $$k $$p || exit 1; done
	rm -rf $(DEV_APP)/Contents/Frameworks/Sparkle.framework
	codesign --force --deep --sign - --entitlements assets/bundle/bateri.entitlements $(DEV_APP)
	codesign --verify --deep --strict $(DEV_APP)
	@test -d $(DEV_SETTINGS) || { mkdir -p $(DEV_SETTINGS) && \
		if test -d $(HOME)/.config/bateri; then cp -R $(HOME)/.config/bateri/. $(DEV_SETTINGS)/; fi && \
		echo "dev: the copy's settings are $(DEV_SETTINGS), from the installed bateri's this once"; }
	open $(DEV_APP)

# A local release of the browser engine for `make dev BROWSER_RELEASES=<folder>`: the helper's
# archive, SHA256SUMS and notice.json in a folder. Not a release: it signs, notarizes and uploads
# nothing (`tools/browser-release.sh` says what it does).
#   make browser-release BROWSER_APP=<the helper's bateri-browser.app> BROWSER_RELEASES=<folder>
.PHONY: browser-release
browser-release:
	@test -n '$(BROWSER_APP)' && test -n '$(BROWSER_RELEASES)' || { echo "browser-release: give BROWSER_APP=<the helper's bateri-browser.app> and BROWSER_RELEASES=<the folder to make>"; exit 1; }
	@tools/browser-release.sh '$(abspath $(BROWSER_APP))' '$(abspath $(BROWSER_RELEASES))'

terminfo:
	$(call not_yet,assets/terminfo comes with a shell/TERM set)

# What bateri runs on a server, which is Linux far more often than not: the line the window
# sends another machine's shell (`agent::relay`), the agent's one-line command and the remote
# shells' integration (`ssh_wrap::remote_shells`), kablo's install steps and the step that writes
# a program on a server (`apps::upload`), in a Linux shell with Linux's tools. (The `bateri`
# command itself is kablo's: its tests are in kablo's repository, `make e2e` and `make linux`
# there.) `make gate-push` runs it when their files changed. The app ships for macOS, so nothing
# else of it is tested on Linux.
#
# In Docker, in the image from `tools/linux/Dockerfile`, with `--locked` (a run that would change
# Cargo.lock fails red, it does not silently resolve new versions): the repo is bound to `/w`,
# outputs go to `target/linux` (so they do not mix with the macOS build), crate downloads in a
# named volume. OUTSIDE `make check`, because it needs Docker. If Docker is missing or the daemon
# does not answer, it prints "SKIPPED" to stdout and exits 78; make returns that as 2 — as in
# `make smoke`, the distinguishing signal is the stdout text, not the exit code.
LINUX_DOCKERFILE = tools/linux/Dockerfile
LINUX_RUST = $(shell sed -n 's/^FROM rust:\([0-9]*\.[0-9]*\)-.*/\1/p' $(LINUX_DOCKERFILE))
LINUX_IMAGE = bateri-linux:$(LINUX_RUST)
# In a linked worktree `.git` is a file naming the main repository's git directory by its
# absolute path, which the container does not have: the tests that read the repository would
# find none. The common git directory is mounted read-only at that same path; in the main
# checkout it is `.git` itself and nothing more is mounted.
LINUX_GIT_COMMON = $(shell git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)
LINUX_GIT_MOUNT = $(if $(filter-out $(CURDIR)/.git,$(LINUX_GIT_COMMON)),-v "$(LINUX_GIT_COMMON)":"$(LINUX_GIT_COMMON)":ro)
SERVER_TESTS = agent::relay:: ssh_wrap::remote_shells:: ssh_wrap::resume_tests:: kablo::install:: apps::upload:: paste_folder:: upload::tests::paste

LINUX_TEST = docker run --rm -v "$(CURDIR)":/w $(LINUX_GIT_MOUNT) -v bateri-linux-cargo:/usr/local/cargo/registry \
		-v bateri-linux-cargo-git:/usr/local/cargo/git \
		-e CARGO_TARGET_DIR=/w/target/linux $(LINUX_IMAGE) \
		sh -c 'cargo test -p bt-shell-common --lib --locked -- --include-ignored

linux-server:
	@if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then \
		echo "SKIPPED: Docker is missing or the daemon does not answer — make linux-server could not run"; exit 78; fi
	docker build -q -t $(LINUX_IMAGE) -f $(LINUX_DOCKERFILE) tools/linux
	$(LINUX_TEST) $(NOT_HEAVY) $(SERVER_TESTS)'

# One of them alone, there: a test that fails on Linux is not asked of this Mac.
linux-one:
	$(LINUX_TEST) --exact $(NAME) --test-threads=1'
