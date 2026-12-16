//! The pure parts of a program's view: what its web view may reach, the headers
//! and the shell page it is given, and the deadlines.

use std::sync::Arc;
use std::time::Duration;

use bt_core::pencere::State;
use bt_gpu::AppFace;
use bt_shell_common::view_strip;
use objc2_app_kit::NSEventModifierFlags;
use objc2_foundation::{NSPoint, NSRect, NSSize};

use super::files::Pending;
use super::fonts::{self, Fonts};
use super::serve::{
    self, Frame, HANDLER, LOADED_HANDLER, Loads, Page, Route, SANDBOX, Served, css_color,
    deliver_script, ground_script, js_string, route,
};
use super::still::{self, Capture, PATIENCE, Shared, Still};
use super::wait::{OFFERED, OPENING, Waits};
use super::{
    Exit, INTERRUPT, QUIT, SUSPEND, ViewSize, Words, content_size, modifiers_of, signal_of,
};

const INSTANCE: &str = "v-0123456789abcdef0123456789abcdef";
const POLICY: &str = "default-src 'none'; script-src 'self' 'unsafe-inline'; connect-src 'self' https://api.example;";

fn url(path: &str) -> String {
    format!("bateri-view://{INSTANCE}/{path}")
}

/// The address of one of the app's fonts on the view's origin, as the page's script asks it.
fn font_url(name: &str) -> String {
    format!(
        "bateri-view://{INSTANCE}/{}{}",
        fonts::ROUTE,
        serve::percent_encode_path(name)
    )
}

fn bundle_page() -> Page {
    Page::new(
        INSTANCE.to_owned(),
        "index.html".to_owned(),
        POLICY.to_owned(),
        "camera; microphone",
        "#101010",
        Fonts::default(),
    )
}

/// A file service holding the files of a bundle, as the crate's gives them.
fn files(path: &str) -> Option<Served> {
    match path {
        "index.html" => Some(("text/html".to_owned(), Arc::from(&b"<html></html>"[..]))),
        "app.js" => Some((
            "text/javascript".to_owned(),
            Arc::from(&b"console.log(1)"[..]),
        )),
        "dir/style.css" => Some(("text/css".to_owned(), Arc::from(&b"body{}"[..]))),
        _ => None,
    }
}

// ---- what a URL names -------------------------------------------------------

#[test]
fn the_shell_is_the_one_page_at_the_roots_of_its_own_host() {
    for shell in [
        "bateri-view://shell/",
        "bateri-view://shell",
        "BATERI-VIEW://Shell/",
    ] {
        assert_eq!(route(INSTANCE, shell), Route::Shell, "{shell}");
    }
    assert_eq!(Page::shell_url(), "bateri-view://shell/");
    for other in [
        "bateri-view://shell/index.html",
        "bateri-view://shell:80/",
        "bateri-view://user@shell/",
    ] {
        assert_eq!(route(INSTANCE, other), Route::Refused, "{other}");
    }
}

#[test]
fn a_path_of_the_view_is_taken_bare_and_decoded() {
    assert_eq!(
        route(INSTANCE, &url("index.html")),
        Route::View("index.html".into())
    );
    assert_eq!(
        route(INSTANCE, &url("dir/style.css?v=2#top")),
        Route::View("dir/style.css".into()),
        "a query and a fragment are not the path"
    );
    assert_eq!(
        route(INSTANCE, &url("a%20b/%C3%BC.js")),
        Route::View("a b/\u{fc}.js".into())
    );
}

#[test]
fn a_foreign_instance_a_foreign_scheme_and_a_name_that_is_not_a_path_are_refused() {
    let other = "bateri-view://v-ffffffffffffffffffffffffffffffff/index.html";
    for refused in [
        other,
        "https://example.com/index.html",
        "file:///etc/passwd",
        "bateri-view:/index.html",
        "bateri-view://",
        "javascript:alert(1)",
        "",
    ] {
        assert_eq!(route(INSTANCE, refused), Route::Refused, "{refused}");
    }
    for refused in [
        url(""),
        url("../index.html"),
        url("dir/../index.html"),
        url("%2e%2e/index.html"),
        url("%2E%2E%2Findex.html"),
        url("./index.html"),
        url("dir//index.html"),
        url("dir/"),
        url("a%5Cb"),
        url("a%00b"),
        url("%ff"),
        url("%zz"),
        url("%4"),
    ] {
        assert_eq!(route(INSTANCE, &refused), Route::Refused, "{refused}");
    }
}

// ---- what it is answered with -----------------------------------------------

#[test]
fn a_file_of_the_bundle_is_served_with_its_type_and_the_crates_policy() {
    let page = bundle_page();
    for (path, media, body) in [
        ("index.html", "text/html", &b"<html></html>"[..]),
        ("app.js", "text/javascript", &b"console.log(1)"[..]),
        ("dir/style.css", "text/css", &b"body{}"[..]),
    ] {
        let reply = page.reply(&url(path), &files);
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(&*reply.body, body, "{path}");
        assert_eq!(reply.header("Content-Type"), Some(media), "{path}");
        assert_eq!(
            reply.header("Content-Security-Policy"),
            Some(POLICY),
            "the crate's policy, to the byte, on {path}"
        );
        assert_eq!(
            reply.header("Content-Length"),
            Some(body.len().to_string().as_str())
        );
        assert_eq!(reply.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(reply.header("Cache-Control"), Some("no-store"));
    }
}

/// Specification §12.1: the policy is the `Content-Security-Policy` header of the response to
/// every file served for the page, the entry included — a `<meta>` element is the page's own
/// writing and stands for nothing. So the policy is on every answer, the bytes of a file are
/// the program's untouched (no element is added to its entry to carry one), and the shell page
/// carries its own as a header too.
#[test]
fn the_policy_is_a_header_of_every_answer_and_never_an_element_of_a_page() {
    let page = bundle_page();
    for path in ["index.html", "app.js", "dir/style.css"] {
        let reply = page.reply(&url(path), &files);
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(
            reply.header("Content-Security-Policy"),
            Some(POLICY),
            "{path}"
        );
        let given = files(path).expect("a file of the bundle").1;
        assert_eq!(reply.body, given, "{path} is served as the program sent it");
    }
    let shell = page.reply(&Page::shell_url(), &files);
    assert!(shell.header("Content-Security-Policy").is_some());
    let text = shell_text(&page);
    assert!(
        !text.to_ascii_lowercase().contains("http-equiv"),
        "the shell's policy is its header: {text}"
    );
}

/// Specification §12.2: with every file the host serves comes the header that says the names are not
/// to be looked up ahead (`X-DNS-Prefetch-Control: off`), the shell page and a refusal included:
/// the engine's own switch for it is the other half, and a page the engine reads this of is held
/// to it where the switch is not looked at.
#[test]
fn every_answer_says_that_the_names_in_it_are_not_to_be_looked_up_ahead() {
    let page = bundle_page();
    let shell = page.reply(&Page::shell_url(), &files);
    let missing = page.reply(&url("secret.txt"), &files);
    assert_eq!(missing.status, 404);
    for reply in [
        page.reply(&url("index.html"), &files),
        page.reply(&url("app.js"), &files),
        shell,
        missing,
    ] {
        assert_eq!(
            reply.header("X-DNS-Prefetch-Control"),
            Some("off"),
            "{:?}",
            reply.headers
        );
    }
}

#[test]
fn what_the_manifest_does_not_name_is_a_404_and_so_is_every_other_origin() {
    let page = bundle_page();
    for missing in [
        url("secret.txt"),
        url("dir/other.css"),
        url("../index.html"),
        url("%2e%2e/index.html"),
        "bateri-view://v-ffffffffffffffffffffffffffffffff/index.html".to_owned(),
        "https://example.com/".to_owned(),
    ] {
        let reply = page.reply(&missing, &files);
        assert_eq!(reply.status, 404, "{missing}");
        assert!(reply.body.is_empty(), "{missing}");
        assert!(
            reply.header("Content-Security-Policy").is_some(),
            "even a refusal carries a policy"
        );
    }
}

#[test]
fn the_shell_frames_the_views_origin_and_nothing_else() {
    let page = bundle_page();
    let reply = page.reply(&Page::shell_url(), &files);
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.header("Content-Type"),
        Some("text/html; charset=utf-8")
    );
    let policy = reply.header("Content-Security-Policy").expect("a policy");
    assert!(policy.contains("default-src 'none'"), "{policy}");
    assert!(
        policy.contains(&format!("frame-src bateri-view://{INSTANCE};")),
        "{policy}"
    );
    assert!(policy.contains("script-src 'unsafe-inline'"), "{policy}");
    assert!(!policy.contains("connect-src"), "no fetch: default is none");
    assert!(policy.contains("form-action 'none'"), "{policy}");
    assert_eq!(
        reply.header("Content-Length"),
        Some(reply.body.len().to_string().as_str())
    );
}

// ---- the shell page ---------------------------------------------------------

fn shell_text(page: &Page) -> String {
    String::from_utf8(page.reply(&Page::shell_url(), &files).body.to_vec()).expect("text")
}

#[test]
fn the_frame_gets_the_views_url_the_crates_allow_and_the_fixed_sandbox() {
    let text = shell_text(&bundle_page());
    assert!(
        text.contains(&format!(
            "<iframe id=\"view\" src=\"{}\" sandbox=\"{SANDBOX}\" allow=\"camera; microphone\"></iframe>",
            url("index.html")
        )),
        "{text}"
    );
    assert!(text.contains("background: #101010;"), "{text}");
}

#[test]
fn the_sandbox_lets_the_view_run_and_leave_nothing_of_the_frame() {
    let tokens: Vec<&str> = SANDBOX.split(' ').collect();
    assert!(tokens.contains(&"allow-scripts"));
    assert!(
        tokens.contains(&"allow-same-origin"),
        "its own origin, which is not the shell's"
    );
    for forbidden in [
        "allow-top-navigation",
        "allow-top-navigation-by-user-activation",
        "allow-popups",
        "allow-popups-to-escape-sandbox",
        "allow-modals",
        "allow-downloads",
        "allow-pointer-lock",
        "allow-presentation",
        "allow-orientation-lock",
    ] {
        assert!(!tokens.contains(&forbidden), "{forbidden}");
    }
}

#[test]
fn what_the_frame_is_given_cannot_end_its_attribute() {
    let page = Page::new(
        INSTANCE.to_owned(),
        "a\"><script>x()</script>.html".to_owned(),
        POLICY.to_owned(),
        "camera\" onload=\"x()",
        "#000000\"><script>",
        Fonts::default(),
    );
    let text = shell_text(&page);
    assert!(
        text.contains("allow=\"camera&quot; onload=&quot;x()\""),
        "{text}"
    );
    // The entry's name is a path: escaped for the URL, then for the attribute.
    assert!(!text.contains("a\"><script>"), "{text}");
    assert!(
        text.contains("a%22%3E%3Cscript%3Ex%28%29%3C/script%3E.html"),
        "{text}"
    );
    assert!(!text.contains("<script>x()"), "{text}");
    assert_eq!(
        text.matches("<script>").count(),
        1,
        "the shell's own script only: {text}"
    );
}

#[test]
fn the_shell_takes_a_message_only_from_its_frames_window() {
    let text = shell_text(&bundle_page());
    assert!(
        text.contains("event.source !== frame.contentWindow"),
        "{text}"
    );
    assert!(text.contains("JSON.stringify(event.data)"), "{text}");
    assert!(text.contains("JSON.parse(text)"), "{text}");
    assert!(
        text.contains(&format!("handlers.{HANDLER};")),
        "the handler every message goes to: {text}"
    );
}

#[test]
fn the_shell_tells_the_application_when_the_frame_has_loaded_and_nothing_else_does() {
    let text = shell_text(&bundle_page());
    // On the frame's own load, on a handler of its own: the view's messages go to the other.
    assert!(
        text.contains(&format!("handlers.{LOADED_HANDLER};")),
        "{text}"
    );
    assert!(
        text.contains("frame.addEventListener(\"load\""),
        "the frame's load: {text}"
    );
    assert!(text.contains("loaded.postMessage(\"loaded\")"), "{text}");
    assert_ne!(HANDLER, LOADED_HANDLER);
    // The only call that posts what the view sent is the message listener's.
    assert_eq!(text.matches("host.postMessage(").count(), 1, "{text}");
}

/// The page's first `context` is not a call of the bridge's own: it is one more thing the page
/// is told and goes in their order, taken where the rest of them are (`drain_views`). A source
/// scan, because the bridge needs a window server.
#[test]
fn the_first_context_of_a_page_goes_in_the_order_of_what_the_page_is_told() {
    let source = include_str!("../pencere_view.rs");
    let at = source
        .find("if name.to_string() == serve::LOADED_HANDLER")
        .expect("the loaded handler");
    let body = &source[at..at + source[at..].find("return;").expect("its end")];
    assert!(body.contains("session.view_page_loaded()"), "{body}");
    assert!(!body.contains("evaluateJavaScript"), "{body}");
    // The one call of the shell page's script that hands the page a message is `deliver`'s.
    assert_eq!(source.matches("serve::deliver_script(").count(), 1);
    assert!(!source.contains("view_page_context"));
}

#[test]
fn a_css_colour_is_the_themes_bytes() {
    assert_eq!(css_color([0, 0, 0]), "#000000");
    assert_eq!(css_color([26, 28, 33]), "#1a1c21");
    assert_eq!(css_color([255, 255, 255]), "#ffffff");
}

// ---- what is passed to the shell's script -----------------------------------

#[test]
fn a_message_is_a_string_in_the_script_and_never_its_code() {
    assert_eq!(js_string("plain"), "\"plain\"");
    assert_eq!(js_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
    assert_eq!(js_string("a\nb\rc\td"), "\"a\\nb\\rc\\td\"");
    assert_eq!(js_string("\u{0}\u{1f}"), "\"\\u0000\\u001f\"");
    assert_eq!(js_string("\u{2028}\u{2029}"), "\"\\u2028\\u2029\"");
    assert_eq!(
        js_string("\u{1f600}"),
        "\"\u{1f600}\"",
        "printable text is as it is"
    );
    let hostile = "\");alert(1);(\"";
    let script = deliver_script(hostile);
    assert_eq!(script, "window.pencere.deliver(\"\\\");alert(1);(\\\"\")");
    // The literal is one argument: unescaped quotes would end it.
    let body = script
        .strip_prefix("window.pencere.deliver(")
        .and_then(|rest| rest.strip_suffix(')'))
        .expect("one call");
    let mut escaped = false;
    let mut quotes = 0;
    for c in body.chars() {
        match (escaped, c) {
            (true, _) => escaped = false,
            (false, '\\') => escaped = true,
            (false, '"') => quotes += 1,
            _ => {}
        }
    }
    assert_eq!(quotes, 2, "{body}");
    assert_eq!(
        ground_script("#102030"),
        "window.pencere.ground(\"#102030\")"
    );
}

// ---- what the web view may navigate to --------------------------------------

/// The view's own frame before its entry has loaded: the web view reports a frame that holds
/// nothing yet by an empty address.
const FRESH: Frame<'static> = Frame::Below { holds: Some("") };

/// The view's own frame once its entry has loaded: it holds a document of the application's
/// scheme (here, `url("index.html")`).
const OWN: Frame<'static> = Frame::Below {
    holds: Some(OWN_HOLDS),
};
const OWN_HOLDS: &str = "bateri-view://v-0123456789abcdef0123456789abcdef/index.html";

#[test]
fn the_shell_loads_once_as_the_top_document_and_nothing_else_does() {
    let page = bundle_page();
    let shell = Page::shell_url();
    let mut loads = Loads::default();
    assert!(
        !page.allows(&url("index.html"), Frame::Top, &mut loads),
        "the view is not a top document"
    );
    assert!(!page.allows("https://example.com/", Frame::Top, &mut loads));
    assert!(!page.allows("file:///etc/passwd", Frame::Top, &mut loads));
    assert!(!page.allows("about:blank", Frame::Top, &mut loads));
    assert_eq!(loads, Loads::default(), "a refusal is not a load");
    assert!(page.allows(&shell, Frame::Top, &mut loads));
    assert!(
        !page.allows(&shell, Frame::Top, &mut loads),
        "a reload is the shell loaded again"
    );
    assert!(!page.allows(&url("index.html"), Frame::Top, &mut loads));
}

#[test]
fn the_views_frame_loads_its_entry_before_anything_else_and_nothing_else() {
    let page = bundle_page();
    let mut loads = Loads::default();
    assert!(
        !page.allows(&Page::shell_url(), FRESH, &mut loads),
        "the shell inside the shell"
    );
    assert!(!page.allows("https://example.com/", FRESH, &mut loads));
    assert!(!page.allows("http://localhost:8080/", FRESH, &mut loads));
    assert!(!page.allows(
        "bateri-view://v-ffffffffffffffffffffffffffffffff/index.html",
        FRESH,
        &mut loads
    ));
    assert!(!page.allows(&url("../index.html"), FRESH, &mut loads));
    assert_eq!(loads, Loads::default(), "a refusal is not a load");
    // A blank frame has no origin to leave, and it is not the entry.
    assert!(page.allows("about:blank", FRESH, &mut loads));
    assert!(!loads.entry);
    assert!(page.allows(&url("index.html"), FRESH, &mut loads));
    assert!(loads.entry && !loads.shell);
}

/// Specification §12.3: after the load of its entry, every navigation of the web view to
/// another document is cancelled, whatever starts it — a link, a change of `location`, a form,
/// a reload — and the bundle's own files are no exception.
#[test]
fn after_the_entry_has_loaded_no_other_document_is_navigated_to_whatever_starts_it() {
    let page = bundle_page();
    let mut loads = Loads::default();
    assert!(page.allows(&Page::shell_url(), Frame::Top, &mut loads));
    assert!(page.allows(&url("index.html"), FRESH, &mut loads));
    for destination in [
        // The entry again: a reload, and a form posted to the page itself.
        url("index.html"),
        url("index.html?q=1"),
        // With a query before the fragment it is another document, however it ends.
        url("index.html?q=1#section"),
        // A link, a `location` and a form that name another file of the bundle, a fragment
        // on it included.
        url("dir/other.html"),
        url("dir/other.html#section"),
        url("app.js"),
        url("app.js#top"),
        // A blank page, the shell, and everything that is not the view's.
        "about:blank".to_owned(),
        "about:blank#top".to_owned(),
        Page::shell_url(),
        format!("{}#top", Page::shell_url()),
        "https://example.com/".to_owned(),
        "https://example.com/#top".to_owned(),
        "file:///etc/passwd".to_owned(),
        "javascript:alert(1)".to_owned(),
        "bateri-view://v-ffffffffffffffffffffffffffffffff/index.html#top".to_owned(),
    ] {
        assert!(!page.allows(&destination, OWN, &mut loads), "{destination}");
        assert!(
            !page.allows(&destination, Frame::Top, &mut loads),
            "{destination}"
        );
    }
    assert_eq!(
        loads,
        Loads {
            shell: true,
            entry: true
        },
        "nothing that was cancelled is recorded as a load"
    );
}

/// A page that routes by the `#` of its address keeps working: a navigation that changes only
/// the fragment of the page's own address loads nothing and reaches nothing, so it is not what
/// the lock is for — a link to `#section`, a `location.hash`, whatever the fragment holds.
#[test]
fn a_change_of_the_fragment_of_the_page_itself_is_let_through_and_loads_nothing() {
    let page = bundle_page();
    let mut loads = Loads::default();
    assert!(page.allows(&Page::shell_url(), Frame::Top, &mut loads));
    // Before the entry it is the entry, as any address of it is.
    assert!(page.allows(&url("index.html#first"), FRESH, &mut loads));
    let loaded = loads;
    for destination in [
        url("index.html#section"),
        url("index.html#"),
        url("index.html#/route/a?b=1&c=d"),
        url("index.html#a#b"),
        // The address as the web view spells it: the scheme and host in any case.
        format!("BATERI-VIEW://{INSTANCE}/index.html#section"),
        // A fragment that looks like another address is still only a fragment.
        url("index.html#../secret.txt"),
        url("index.html#https://example.com/"),
    ] {
        assert!(page.allows(&destination, OWN, &mut loads), "{destination}");
    }
    assert_eq!(loads, loaded, "a fragment is not a load");
    // Only the page's frame: the top document is the shell's, and it never moves.
    assert!(!page.allows(&url("index.html#section"), Frame::Top, &mut loads));
    // And a view with an entry in a directory, its path spelled with escapes.
    let nested = Page::new(
        INSTANCE.to_owned(),
        "dir/a b.html".to_owned(),
        POLICY.to_owned(),
        "",
        "#101010",
        Fonts::default(),
    );
    let mut loads = Loads::default();
    assert!(nested.allows(&Page::shell_url(), Frame::Top, &mut loads));
    assert!(nested.allows(&url("dir/a%20b.html"), FRESH, &mut loads));
    assert!(nested.allows(&url("dir/a%20b.html#x"), OWN, &mut loads));
    assert!(!nested.allows(&url("dir/a%20b.html"), OWN, &mut loads));
    assert!(!nested.allows(&url("dir/other.html#x"), OWN, &mut loads));
    assert!(!nested.allows(&url("index.html#x"), OWN, &mut loads));
}

/// The person may have allowed the page to embed an origin, and the policy says which: the
/// lock is for the view's own frame. A frame the page nested goes where the policy lets it —
/// its first page, the ones after it, a blank one — and never to what is the application's own:
/// the shell, a file of the bundle, another view's.
#[test]
fn a_frame_the_page_nested_is_not_held_to_the_page_and_still_not_let_into_the_application() {
    let page = bundle_page();
    let mut loads = Loads::default();
    assert!(page.allows(&Page::shell_url(), Frame::Top, &mut loads));
    assert!(page.allows(&url("index.html"), FRESH, &mut loads));
    let loaded = loads;
    // The frame is new and holds nothing, then a page of its origin, and goes on from there.
    let blank = Frame::Below { holds: Some("") };
    let theirs = Frame::Below {
        holds: Some("https://video.example.com/a"),
    };
    for (frame, destination) in [
        (blank, "https://video.example.com/"),
        (blank, "about:blank"),
        (theirs, "https://video.example.com/b"),
        (theirs, "https://video.example.com/a#part"),
        (theirs, "https://elsewhere.example.com/"),
        (theirs, "about:blank"),
    ] {
        assert!(
            page.allows(destination, frame, &mut loads),
            "{frame:?} to {destination}"
        );
    }
    for (frame, destination) in [
        (blank, Page::shell_url()),
        (blank, url("index.html")),
        (blank, url("dir/other.html")),
        (
            blank,
            "bateri-view://v-ffffffffffffffffffffffffffffffff/index.html".to_owned(),
        ),
        (theirs, url("app.js")),
        (theirs, format!("{}#top", Page::shell_url())),
    ] {
        assert!(
            !page.allows(&destination, frame, &mut loads),
            "{frame:?} to {destination}"
        );
    }
    assert_eq!(
        loads, loaded,
        "a frame of the page's is not a load of the view's"
    );
    // The top document is still the shell's, whoever asks.
    assert!(!page.allows("https://video.example.com/", Frame::Top, &mut loads));
}

/// The view's own frame is the one that holds a document of the application, and one whose
/// document cannot be told is taken for it: the page's frame goes nowhere, its fragment aside,
/// however the destination is spelled, and having a frame of its own nested does not change that.
#[test]
fn the_views_own_frame_is_told_by_the_document_it_holds_and_goes_nowhere_else() {
    let page = bundle_page();
    let mut loads = Loads::default();
    assert!(page.allows(&Page::shell_url(), Frame::Top, &mut loads));
    assert!(page.allows(&url("index.html"), FRESH, &mut loads));
    assert_eq!(OWN_HOLDS, url("index.html"));
    let unknown = Frame::Below { holds: None };
    for frame in [OWN, unknown] {
        for destination in [
            "https://video.example.com/",
            "about:blank",
            "javascript:void(0)",
            "data:text/html,<p>x</p>",
        ] {
            assert!(
                !page.allows(destination, frame, &mut loads),
                "{frame:?} to {destination}"
            );
        }
        assert!(
            page.allows(&url("index.html#next"), frame, &mut loads),
            "{frame:?}"
        );
    }
}

/// The decision is the bridge's one question, asked of every navigation, and the shell's
/// word that its frame has loaded is not what the lock hangs on: a navigation that comes
/// before the load event (a script that redirects as it parses) is a navigation too.
#[test]
fn the_bridge_asks_the_one_question_of_every_navigation_and_keeps_its_answers() {
    let source = include_str!("../pencere_view.rs");
    let at = source
        .find("    fn allows(&self, action: &WKNavigationAction)")
        .expect("the bridge's allows");
    let body = source[at..].split("\n    }\n").next().expect("its end");
    assert!(
        body.contains("ivars.page.allows(&url, frame, &mut loads)"),
        "{body}"
    );
    assert!(body.contains("ivars.loads.set(loads)"), "{body}");
    // A navigation with no target frame is a new window's, and it is refused.
    assert!(body.contains("let Some(target) = target else"), "{body}");
    let decide = source
        .find("fn decide(")
        .map(|at| source[at..].split("\n        }\n").next().expect("its end"))
        .expect("decide");
    assert!(decide.contains("self.allows(action)"), "{decide}");
    assert!(
        decide.contains("WKNavigationActionPolicy::Cancel"),
        "{decide}"
    );
    // The one place that lets anything load is that question: nothing else answers `Allow`.
    assert_eq!(source.matches("WKNavigationActionPolicy::Allow").count(), 1);
}

#[test]
fn an_origin_is_random_hex_that_is_never_the_shells_name() {
    let name = serve::instance([0xab; 16]);
    assert_eq!(name, "v-abababababababababababababababab");
    assert_ne!(name, "shell");
    assert_ne!(serve::instance([0; 16]), serve::instance([1; 16]));
}

// ---- the key the application keeps ------------------------------------------

#[test]
fn the_ttys_signal_characters_alone_are_the_programs() {
    let control = NSEventModifierFlags::Control;
    // ⌃C, ⌃\ and ⌃Z, each as the byte the tty turns into its signal (specification §11.3).
    for (character, byte) in [("\u{3}", INTERRUPT), ("\u{1c}", QUIT), ("\u{1a}", SUSPEND)] {
        assert_eq!(signal_of(control, Some(character)), Some(byte));
        // Caps Lock and the numeric pad's flags are not modifiers that change it.
        assert_eq!(
            signal_of(control | NSEventModifierFlags::CapsLock, Some(character)),
            Some(byte)
        );
        for flags in [
            NSEventModifierFlags::empty(),
            control | NSEventModifierFlags::Shift,
            control | NSEventModifierFlags::Command,
            control | NSEventModifierFlags::Option,
            NSEventModifierFlags::Command,
        ] {
            assert_eq!(signal_of(flags, Some(character)), None, "{flags:?}");
        }
    }
    assert_eq!(
        (INTERRUPT, QUIT, SUSPEND),
        (0x03, 0x1c, 0x1a),
        "the bytes the tty is set to take unless the program changed them"
    );
    assert_eq!(
        signal_of(control, Some("c")),
        None,
        "a letter is the view's"
    );
    assert_eq!(signal_of(control, Some("z")), None);
    assert_eq!(signal_of(control, Some("\\")), None);
    assert_eq!(
        signal_of(control, Some("\u{4}")),
        None,
        "⌃D is not a signal"
    );
    assert_eq!(signal_of(control, None), None);
    assert_eq!(signal_of(NSEventModifierFlags::empty(), Some("c")), None);
}

/// Both kinds of view send the three characters by the one function and the one writer: the
/// web view's `keyDown:` and the page's key, and neither names a byte of its own.
#[test]
fn both_kinds_of_view_send_a_signal_character_the_one_way() {
    let view = include_str!("../pencere_view.rs");
    let at = view.find("fn key_down(").expect("the web view's keyDown:");
    let key_down = view[at..].split("\n        }\n").next().expect("its end");
    assert!(key_down.contains("signal_of("), "{key_down}");
    assert!(
        key_down.contains("pane.signal_program(character)"),
        "{key_down}"
    );
    let pane = include_str!("../pane.rs");
    let pane = &pane[..pane.find("#[cfg(test)]").unwrap_or(pane.len())];
    let body = |name: &str| {
        let at = pane.find(name).expect(name);
        pane[at..].split("\n    }\n").next().expect("its end")
    };
    // The page's key goes by the one place that reads a signal, as a page's field's command does.
    let page_key = body("pub(crate) fn page_key(");
    assert!(page_key.contains("self.page_signal(event)"), "{page_key}");
    let page_signal = body("fn page_signal(");
    assert!(
        page_signal.contains("pencere_view::signal_of("),
        "{page_signal}"
    );
    // The three characters are written by one function, which is the gate of the terminal's
    // own keys; nothing else in either file writes a signal byte.
    assert_eq!(pane.matches("session.write(&[character])").count(), 1);
    assert!(!pane.contains("INTERRUPT]"), "no byte is written by name");
}

// ---- the deadlines ----------------------------------------------------------

#[test]
fn a_wait_is_set_once_for_the_state_that_waits_and_for_no_other() {
    let mut waits = Waits::default();
    for quiet in [State::Idle, State::Open, State::Ended] {
        assert_eq!(waits.observe(Some(quiet)), None, "{quiet:?}");
    }
    assert_eq!(waits.observe(None), None, "a pane that hosts no views");

    let (opening, delay) = waits.observe(Some(State::Opening)).expect("an open waits");
    assert_eq!(delay, OPENING);
    assert_eq!(
        waits.observe(Some(State::Opening)),
        None,
        "news in the same state does not push the time out"
    );
    let (offered, delay) = waits.observe(Some(State::Offered)).expect("an offer waits");
    assert_eq!(delay, OFFERED);
    assert_ne!(opening, offered);
    assert_eq!(waits.observe(Some(State::Offered)), None);
}

#[test]
fn a_wait_that_is_not_the_one_set_is_nothing_when_it_wakes() {
    let mut waits = Waits::default();
    let (opening, _) = waits.observe(Some(State::Opening)).expect("set");
    // The view started: the wait for the open is cancelled.
    assert_eq!(waits.observe(Some(State::Open)), None);
    assert!(
        !waits.expired(opening),
        "the open was over; its time is nothing"
    );

    // A later open has its own number; the old one still means nothing.
    let (again, _) = waits.observe(Some(State::Opening)).expect("set");
    assert!(!waits.expired(opening));
    assert!(waits.expired(again), "the one that is set ends the wait");
    assert!(!waits.expired(again), "and only once");
}

#[test]
fn a_state_that_still_waits_after_its_time_sets_the_wait_again() {
    let mut waits = Waits::default();
    let (first, _) = waits.observe(Some(State::Opening)).expect("set");
    assert!(waits.expired(first));
    // The conversation did not leave `Opening` (the news that follows says so):
    // the next look sets another, with a number of its own.
    let (second, delay) = waits.observe(Some(State::Opening)).expect("set again");
    assert_ne!(first, second);
    assert_eq!(delay, OPENING);
    assert!(!waits.expired(first));
    assert!(waits.expired(second));
}

#[test]
fn the_deadlines_are_policy_values_in_the_order_their_reasons_give() {
    assert!(
        OPENING >= Duration::from_secs(10),
        "files cross a link, and the person is asked"
    );
    assert!(
        OFFERED >= Duration::from_secs(10),
        "a program opens again at once, or is busy"
    );
}

#[test]
fn a_token_nobody_took_up_is_forgotten_after_a_time() {
    // After a restart the program is offered a new token, and the conversation is `Offered`:
    // it waits, and the token is gone when the time is up. Before, no deadline ran and
    // a program that never opened again kept an unasked token valid for as long as the pane.
    let mut waits = Waits::default();
    let (offered, delay) = waits.observe(Some(State::Offered)).expect("an offer waits");
    assert_eq!(delay, OFFERED);
    assert_eq!(waits.observe(Some(State::Offered)), None, "once");
    assert!(waits.expired(offered));
}

#[test]
fn an_offer_that_ran_out_is_not_waited_for_again_until_the_conversation_has_been_elsewhere() {
    let mut waits = Waits::default();
    let (first, _) = waits.observe(Some(State::Offered)).expect("set");
    assert!(waits.expired(first));
    // A token for a `hello` is the same state, and the end of its wait changed nothing: a wait
    // set again at every look would run for as long as the pane sits there.
    assert_eq!(waits.observe(Some(State::Offered)), None);
    assert_eq!(waits.observe(Some(State::Offered)), None);
    // The program opened (or was forgotten): another state, and the next offer waits again.
    assert_eq!(
        waits.observe(Some(State::Opening)).map(|(_, d)| d),
        Some(OPENING)
    );
    let (second, _) = waits
        .observe(Some(State::Offered))
        .expect("a new offer waits");
    assert_ne!(first, second);
    assert!(waits.expired(second));
    // A restart offer that follows one that ran out is a new offer even where nothing was
    // observed between.
    assert_eq!(waits.observe(Some(State::Offered)), None);
    waits.restart_offered();
    assert!(waits.observe(Some(State::Offered)).is_some());
}

#[test]
fn an_offer_made_again_while_the_first_is_waited_for_has_a_time_of_its_own() {
    let mut waits = Waits::default();
    let (first, _) = waits.observe(Some(State::Offered)).expect("set");
    // The first offer went nowhere and the program is offered again: a new token, a new time.
    waits.restart_offered();
    let (second, delay) = waits
        .observe(Some(State::Offered))
        .expect("the new offer waits");
    assert_eq!(delay, OFFERED);
    assert_ne!(first, second);
    assert!(
        !waits.expired(first),
        "the first offer's time is not the new one's"
    );
    assert!(waits.expired(second));
}

// ---- the view's area and the header's words -------------------------------------

fn pane(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

#[test]
fn the_view_is_told_the_whole_pane_and_nothing_negative() {
    // The header over a view is the owner's, outside the pane: the view has all of it.
    for bounds in [pane(0.0, 0.0, 800.0, 600.0), pane(10.0, 20.0, 333.5, 250.0)] {
        assert_eq!(
            content_size(bounds),
            ViewSize {
                width: bounds.size.width.floor() as u32,
                height: bounds.size.height.floor() as u32,
            }
        );
    }
    assert_eq!(
        content_size(pane(0.0, 0.0, -4.0, 0.0)),
        ViewSize {
            width: 0,
            height: 0
        }
    );
}

#[test]
fn the_header_over_a_view_says_its_words_and_its_way_out_whatever_the_ground() {
    let words = view_strip::strip(Some("Containers"), Some("prod"), Some("Docker UI"));
    let kept = Words::new(words.clone(), &[], Exit::Quit);
    for dark in [false, true] {
        let head = kept.head(dark);
        assert_eq!(head.words, words);
        assert_eq!(head.exit, Exit::Quit);
        // No icon given: the header draws the mark of what runs the program.
        assert!(!head.has_icon());
    }
    // Quit is ⌃C to the program; a demo's button takes its page down.
    assert_eq!(Exit::Quit.action(), objc2::sel!(quitProgram:));
    assert_eq!(Exit::Close.action(), objc2::sel!(closeUiPage:));
}

#[test]
fn the_keys_modifiers_are_the_four_a_shortcut_uses() {
    let held = modifiers_of(NSEventModifierFlags::Command | NSEventModifierFlags::Shift);
    assert!(held.command && held.shift && !held.control && !held.option);
    // Caps Lock and the function key change nothing about which shortcut a key is.
    let held = modifiers_of(
        NSEventModifierFlags::Command
            | NSEventModifierFlags::CapsLock
            | NSEventModifierFlags::Function,
    );
    assert!(held.command && !held.shift && !held.control && !held.option);
    let held = modifiers_of(NSEventModifierFlags::Control | NSEventModifierFlags::Option);
    assert!(held.control && held.option && !held.command);
}

// ---- the card's picture of a view ---------------------------------------------

/// A page of 800×450 points, a tile of the same shape: all of the page, at the tile's
/// pixels (a tile of 400 pixels at two to the point is 200 points wide).
#[test]
fn a_tile_of_the_pages_shape_takes_the_whole_page() {
    assert_eq!(
        still::capture((800.0, 450.0), 2.0, (400, 225)),
        Some(Capture {
            rect: [0.0, 0.0, 800.0, 450.0],
            width: 200.0
        })
    );
}

/// The terminal's rule, and not another: the picture fills the tile and what spills over is cut
/// off the right and the top, so the left edge and the bottom stay (`bt_gpu::tile_crop`).
#[test]
fn a_tile_of_another_shape_keeps_the_left_edge_and_the_bottom() {
    // A wide page, a tall tile: the right is cut.
    let wide = still::capture((800.0, 400.0), 2.0, (100, 200)).expect("a capture");
    assert_eq!(wide.rect, [0.0, 0.0, 200.0, 400.0]);
    assert_eq!(wide.width, 50.0);
    // A tall page, a wide tile: the top is cut, and the rectangle stands on the bottom.
    let tall = still::capture((400.0, 800.0), 2.0, (200, 100)).expect("a capture");
    assert_eq!(tall.rect, [0.0, 600.0, 400.0, 200.0]);
    assert_eq!(
        tall.rect[1] + tall.rect[3],
        800.0,
        "down to the page's bottom"
    );
    assert_eq!(tall.width, 100.0);
    // Whatever the shapes, the rectangle is the crop of the one rule over the page's pixels.
    for (view, scale, tile) in [
        ((640.0_f64, 368.0_f64), 2.0_f64, (300_u32, 120_u32)),
        ((1000.0, 700.0), 1.0, (120, 300)),
        ((333.0, 777.0), 2.0, (101, 99)),
    ] {
        let [u0, v0, u1, v1] = bt_gpu::tile_crop(
            (
                (view.0 * scale).round() as u32,
                (view.1 * scale).round() as u32,
            ),
            tile,
        );
        let got = still::capture(view, scale, tile).expect("a capture");
        let want = [
            f64::from(u0) * view.0,
            f64::from(v0) * view.1,
            f64::from(u1 - u0) * view.0,
            f64::from(v1 - v0) * view.1,
        ];
        for (got, want) in got.rect.iter().zip(want) {
            assert!(
                (got - want).abs() < 1e-3,
                "{view:?} {tile:?}: {got} vs {want}"
            );
        }
    }
}

#[test]
fn a_page_or_a_tile_with_nothing_in_it_has_no_picture() {
    assert_eq!(still::capture((0.0, 450.0), 2.0, (400, 225)), None);
    assert_eq!(still::capture((800.0, 0.0), 2.0, (400, 225)), None);
    assert_eq!(still::capture((800.0, 450.0), 2.0, (0, 225)), None);
    assert_eq!(still::capture((800.0, 450.0), 2.0, (400, 0)), None);
    assert_eq!(still::capture((800.0, 450.0), 0.0, (400, 225)), None);
}

fn picture() -> objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage> {
    picture_of(2, 2)
}

fn picture_of(
    width: u32,
    height: u32,
) -> objc2_core_foundation::CFRetained<objc2_core_graphics::CGImage> {
    crate::snapshot::image(&bt_gpu::Snapshot {
        width,
        height,
        rgba: vec![255; (width * height * 4) as usize],
    })
    .expect("a picture")
}

/// The view's first picture, taken when it loaded, is what a card finds the first time it
/// asks: the tile is not empty while the card's own request is on its way. Once a picture cut
/// to the tile has come, a first one that is late does not take its place, and one that was
/// taken before the card let go of its pictures is not kept.
#[test]
fn the_first_picture_is_there_for_the_first_card_and_gives_way_to_the_cards_own() {
    use objc2_core_graphics::CGImage;
    use std::time::Instant;
    let now = Instant::now();
    let shared = Shared::default();
    // The view loaded and its picture came before any card asked (generation 0 is a view's
    // own first).
    Still::first_came(&shared, 0, Some(picture_of(8, 4)));
    let (image, ask) = Still::call(&shared, now);
    let image = image.expect("the first call has the first picture");
    assert_eq!(CGImage::width(Some(&image)), 8);
    let generation = ask.expect("and still asks for the tile's own");
    // The tile's own comes and replaces it.
    Still::answered(&shared, generation, Some(picture_of(4, 4)));
    let (image, _) = Still::call(&shared, now + std::time::Duration::from_millis(500));
    assert_eq!(CGImage::width(Some(&image.expect("a picture"))), 4);
    // A first picture that is late does not take the tile's place.
    Still::first_came(&shared, generation, Some(picture_of(8, 4)));
    let (image, _) = Still::call(&shared, now + std::time::Duration::from_millis(600));
    assert_eq!(CGImage::width(Some(&image.expect("a picture"))), 4);
    // The card lets go: what was taken before is not kept after, and a view that gave nothing
    // leaves the card with nothing (the pane shows its terminal then).
    Still::release(&shared);
    Still::first_came(&shared, generation, Some(picture_of(8, 4)));
    assert!(Still::call(&shared, now).0.is_none());
    Still::first_came(&shared, generation + 1, None);
    assert!(Still::call(&shared, now).0.is_none());
}

/// The card asks every half second: a call asks for the next picture and gives the last one
/// that came, a request still on its way is not asked twice, and one that never comes back is
/// asked again.
#[test]
fn the_card_is_given_the_last_picture_and_one_request_is_in_flight() {
    use std::time::Instant;
    let shared = Shared::default();
    let start = Instant::now();
    let (image, ask) = Still::call(&shared, start);
    assert!(image.is_none(), "nothing has come yet");
    let generation = ask.expect("the first call asks");
    // The next turns of the card find it on its way.
    for later in [100, 500, 1900] {
        let (image, ask) = Still::call(&shared, start + std::time::Duration::from_millis(later));
        assert!(image.is_none() && ask.is_none(), "after {later} ms");
    }
    // It comes: the next call has it, and asks for the next.
    Still::answered(&shared, generation, Some(picture()));
    let (image, ask) = Still::call(&shared, start + std::time::Duration::from_millis(500));
    assert!(image.is_some(), "the picture that came");
    let generation = ask.expect("and asks again");
    // An answer with nothing (a view that could not be shot) leaves the last picture.
    Still::answered(&shared, generation, None);
    let (image, ask) = Still::call(&shared, start + std::time::Duration::from_millis(1000));
    assert!(image.is_some() && ask.is_some());
    // A request that does not come back is asked again after the patience, not before.
    let late = start + std::time::Duration::from_millis(1000);
    let (_, ask) = Still::call(&shared, late + PATIENCE / 2);
    assert!(ask.is_none());
    let (_, ask) = Still::call(&shared, late + PATIENCE);
    assert!(ask.is_some());
}

/// A motion plays the view's own picture and never the card's: the whole view, at the size it had
/// when it was taken (whatever the pixels the web view gave back), at the top left corner of the
/// room the pane has. The card letting go of its pictures leaves it, a view that could not be shot
/// leaves the last one, and it is asked for one at a time.
#[test]
fn a_motion_plays_the_views_own_picture_at_its_own_size_in_the_top_left_corner() {
    use std::time::Instant;
    let shared = Shared::default();
    let now = Instant::now();
    assert!(Still::own(&shared).is_none(), "none has come yet");
    let first = Still::own_due(&shared, now).expect("the first call asks");
    assert!(
        Still::own_due(&shared, now + PATIENCE / 2).is_none(),
        "one at a time"
    );
    // 800 × 450 points, taken at two pixels to the point, plus a wide room for it later: the
    // picture is as big as the view was, not as big as the pixels or the room.
    Still::own_answered(&shared, first, (800.0, 450.0), Some(picture_of(1600, 900)));
    let own = Still::own(&shared).expect("the picture that came");
    assert_eq!(own.placed(), [0.0, 0.0, 800.0, 450.0]);
    // The card's pictures let go: the motion's is not the card's.
    Still::release(&shared);
    let own = Still::own(&shared).expect("a card letting go leaves it");
    assert_eq!(own.placed(), [0.0, 0.0, 800.0, 450.0]);
    // A view that could not be shot leaves the last picture where it was and may be asked again.
    let second = Still::own_due(&shared, now + PATIENCE).expect("asked again");
    Still::own_answered(&shared, second, (400.0, 300.0), None);
    assert_eq!(
        Still::own(&shared).expect("still the last").placed(),
        [0.0, 0.0, 800.0, 450.0]
    );
    // A newer picture, of the view at another size, takes its place at the size it was taken at.
    let third = Still::own_due(&shared, now + PATIENCE + PATIENCE / 4).expect("asked again");
    Still::own_answered(&shared, third, (400.0, 300.0), Some(picture_of(800, 600)));
    assert_eq!(
        Still::own(&shared).expect("the newer").placed(),
        [0.0, 0.0, 400.0, 300.0]
    );
}

/// A request that took longer than the patience was asked again; its late answer does not take
/// the place of the newer picture.
#[test]
fn a_late_answer_to_an_older_request_for_the_views_own_picture_is_let_go() {
    use std::time::Instant;
    let shared = Shared::default();
    let now = Instant::now();
    let old = Still::own_due(&shared, now).expect("asked");
    let new = Still::own_due(&shared, now + PATIENCE).expect("asked again");
    Still::own_answered(&shared, new, (400.0, 300.0), Some(picture_of(800, 600)));
    Still::own_answered(&shared, old, (800.0, 450.0), Some(picture_of(1600, 900)));
    assert_eq!(
        Still::own(&shared).expect("the newer").placed(),
        [0.0, 0.0, 400.0, 300.0]
    );
}

/// What to ask the web view for to have its own picture: all of it, as wide in points as it is.
#[test]
fn the_views_own_picture_is_all_of_the_view_at_its_own_width() {
    assert_eq!(
        still::own_capture((800.0, 450.0)),
        Some(Capture {
            rect: [0.0, 0.0, 800.0, 450.0],
            width: 800.0,
        })
    );
    assert_eq!(still::own_capture((0.0, 450.0)), None);
    assert_eq!(still::own_capture((800.0, 0.0)), None);
}

/// The card letting go of its pictures lets go of the last one, and an answer to a request
/// made before is not kept: the picture of a card that is gone would otherwise stay as long
/// as the view.
#[test]
fn a_picture_that_comes_after_the_card_let_go_is_not_kept() {
    use std::time::Instant;
    let shared = Shared::default();
    let now = Instant::now();
    let (_, ask) = Still::call(&shared, now);
    let before = ask.expect("a request");
    Still::answered(&shared, before, Some(picture()));
    assert!(Still::call(&shared, now).0.is_some());
    Still::release(&shared);
    assert!(Still::call(&shared, now).0.is_none(), "the last one went");
    // The old request comes back after the release.
    Still::answered(&shared, before, Some(picture()));
    assert!(
        Still::call(&shared, now).0.is_none(),
        "and the late one is not kept"
    );
}

// ---- the files that are read off the main thread ------------------------------

#[test]
fn only_what_is_read_from_the_disk_is_read_off_the_main_thread() {
    let page = bundle_page();
    // A file of the bundle and one of the app's fonts wait for the disk (the file queue's).
    assert!(page.reads_disk(&url("index.html")));
    assert!(page.reads_disk(&url("app/main.js")));
    assert!(page.reads_disk(&font_url("Mono.ttf")));
    // The shell page, a path the page refuses and another view's origin are answered from
    // memory: nothing waits for a file.
    assert!(!page.reads_disk(&Page::shell_url()));
    assert!(!page.reads_disk(&url("../etc/passwd")));
    assert!(!page.reads_disk(&font_url("../Mono.ttf")));
    assert!(!page.reads_disk("bateri-view://v-ffffffffffffffffffffffffffffffff/index.html"));
    // A reply that is not a file's never asks the file service.
    let asked = std::cell::Cell::new(false);
    for text in [Page::shell_url(), url("../x"), font_url("a/b.ttf")] {
        page.reply(&text, &|_| {
            asked.set(true);
            None
        });
    }
    assert!(!asked.get());
}

#[test]
fn a_task_is_answered_when_its_file_is_ready_and_only_if_it_is_still_held() {
    let mut pending = Pending::new();
    let (view, other) = (1usize, 2usize);
    let kept = pending.hold(view, "kept");
    let stopped = pending.hold(view, "stopped");
    let theirs = pending.hold(other, "theirs");
    // The web view stopped one before its file came back.
    assert!(pending.stop(|task| *task == "stopped"));
    assert!(!pending.stop(|task| *task == "stopped"), "once");
    assert_eq!(
        pending.finish(stopped),
        None,
        "a stopped task is not answered"
    );
    assert_eq!(pending.finish(kept), Some("kept"));
    assert_eq!(pending.finish(kept), None, "and answered once");
    // A view that closes takes its tasks with it and no one else's.
    let late = pending.hold(view, "late");
    pending.forget(view);
    assert_eq!(pending.finish(late), None);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending.finish(theirs), Some("theirs"));
}

#[test]
fn the_scheme_handler_reads_a_file_off_the_main_thread_and_answers_on_it() {
    // The call of the file service (`Session::serve_view_file`: it waits for the conversation
    // and reads and checks up to 8 MiB) is made on the file queue, and the task is
    // answered back on the main queue from the reply that came. A call in the handler's own
    // body would be the main thread waiting.
    let source = include_str!("../pencere_view.rs");
    let at = |text: &str| source.find(text).unwrap_or_else(|| panic!("`{text}`"));
    let answer = &source[at("    fn answer(")..at("    fn respond(")];
    assert!(
        !answer.contains("serve_view_file"),
        "the handler's body does not call the file service"
    );
    assert!(
        answer.matches(".reply(").count() == 1 && answer.contains("&|_| None"),
        "the one reply the handler's body makes is the one that asks for no file"
    );
    assert!(
        answer.contains("reads_disk("),
        "what is read from the disk goes to the queue, and only that"
    );
    let queued = &answer[answer.find("files_queue()").expect("the file queue")..];
    let (on_queue, back) = queued
        .split_once("DispatchQueue::main()")
        .expect("and back on the main queue");
    assert!(
        on_queue.contains("read_file_reply("),
        "the file is read on the queue"
    );
    assert!(
        back.contains("respond("),
        "and the task is answered on the main queue"
    );
    // The one call is the queue's reader.
    let reader = &source[at("fn read_file_reply(")..];
    assert!(reader.contains("serve_view_file"));
    let calls = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//") && line.contains("serve_view_file"))
        .count();
    assert_eq!(calls, 1, "the file service is called from one place");
}

#[test]
fn the_view_asks_the_systems_random_bytes_of_the_core_and_not_of_libc() {
    let source = include_str!("../pencere_view.rs");
    assert!(!source.contains("getentropy"));
    assert!(source.contains("system_random()"));
}

// ---- the app's own fonts, for the page ----------------------------------------

/// A folder with the font files of a test, removed with it. Named by the process and the test,
/// so two tests of one run do not share one.
struct Folder(std::path::PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bt-view-fonts-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the test's folder");
        Self(dir)
    }

    /// Writes `bytes` as the file `name` and says how the page's table lists it.
    fn face(&self, family: &str, name: &str, bytes: &[u8], italic: bool, w: (u16, u16)) -> AppFace {
        self.face_in("", family, name, bytes, italic, w)
    }

    /// [`Folder::face`], in the folder `sub` of this one (a family's folder of the app's fonts).
    fn face_in(
        &self,
        sub: &str,
        family: &str,
        name: &str,
        bytes: &[u8],
        italic: bool,
        w: (u16, u16),
    ) -> AppFace {
        let dir = self.0.join(sub);
        std::fs::create_dir_all(&dir).expect("a family's folder");
        let file = dir.join(name);
        std::fs::write(&file, bytes).expect("a font file");
        AppFace {
            family: family.to_owned(),
            file,
            italic,
            weight: w,
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Only the folder this test made.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn font_page(faces: &[AppFace]) -> Page {
    Page::new(
        INSTANCE.to_owned(),
        "index.html".to_owned(),
        POLICY.to_owned(),
        "",
        "#101010",
        Fonts::of(faces),
    )
}

#[test]
fn a_font_is_named_by_the_prefix_no_path_of_a_bundle_can_have() {
    assert_eq!(
        route(INSTANCE, &font_url("Mono[wght].ttf")),
        Route::AppFont("Mono[wght].ttf".to_owned())
    );
    assert_eq!(
        route(
            INSTANCE,
            &format!("bateri-view://{INSTANCE}/bateri-font:Mono%5Bwght%5D.ttf?x=1#y")
        ),
        Route::AppFont("Mono[wght].ttf".to_owned()),
        "the query and the fragment are not part of the name"
    );
    // Nothing that is not one name: empty, a path, an escape that is a slash or a NUL.
    for refused in [
        format!("bateri-view://{INSTANCE}/bateri-font:"),
        format!("bateri-view://{INSTANCE}/bateri-font:a/b.ttf"),
        format!("bateri-view://{INSTANCE}/bateri-font:..%2Fa.ttf"),
        format!("bateri-view://{INSTANCE}/bateri-font:a%00.ttf"),
        format!("bateri-view://{INSTANCE}/bateri-font:a%5Cb.ttf"),
        // Another view's origin, and the shell's own host, are not this view's fonts.
        "bateri-view://v-ffffffffffffffffffffffffffffffff/bateri-font:Mono.ttf".to_owned(),
        "bateri-view://shell/bateri-font:Mono.ttf".to_owned(),
    ] {
        assert_eq!(route(INSTANCE, &refused), Route::Refused, "{refused}");
    }
    // A path of a bundle, an attached file's name included, is still a path of the view.
    assert_eq!(
        route(INSTANCE, &url("sha256:0123abcd")),
        Route::View("sha256:0123abcd".to_owned())
    );
    assert_eq!(
        route(INSTANCE, &url("bateri-font")),
        Route::View("bateri-font".to_owned()),
        "without the colon it is a file name like any"
    );
}

#[test]
fn a_font_is_served_with_its_type_and_the_views_policy() {
    let folder = Folder::new("served");
    let page = font_page(&[
        folder.face("Mono", "Mono[wght].ttf", b"roman-bytes", false, (100, 800)),
        folder.face("Plex", "Plex-Bold.otf", b"bold-bytes", false, (700, 700)),
    ]);
    for (name, media, body) in [
        ("Mono[wght].ttf", "font/ttf", &b"roman-bytes"[..]),
        ("Plex-Bold.otf", "font/otf", &b"bold-bytes"[..]),
    ] {
        // The files service of the bundle is not asked: a font is the page's own list's.
        let reply = page.reply(&font_url(name), &|path| {
            panic!("the bundle was asked for {path}")
        });
        assert_eq!(reply.status, 200, "{name}");
        assert_eq!(&*reply.body, body, "{name}");
        assert_eq!(reply.header("Content-Type"), Some(media), "{name}");
        assert_eq!(
            reply.header("Content-Security-Policy"),
            Some(POLICY),
            "the view's policy, to the byte, on {name}"
        );
        assert_eq!(
            reply.header("Content-Length"),
            Some(body.len().to_string().as_str())
        );
        assert_eq!(reply.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(reply.header("Cache-Control"), Some("no-store"));
        assert_eq!(reply.header("X-DNS-Prefetch-Control"), Some("off"));
    }
}

#[test]
fn a_name_that_is_not_in_the_list_is_not_found_and_nothing_else_is_read() {
    let folder = Folder::new("refused");
    let listed = folder.face_in("listed", "Mono", "Mono.ttf", b"font", false, (400, 400));
    let page = font_page(&[listed]);
    // A file that lies beside the listed one, and one above it, are not in the list, and a name
    // is never joined to a directory: nothing it holds takes it out of the list.
    std::fs::write(folder.0.join("listed/secret.ttf"), b"not for the page").unwrap();
    std::fs::write(folder.0.join("outside.ttf"), b"out").unwrap();
    for refused in [
        font_url("secret.ttf"),
        font_url("unknown.ttf"),
        font_url("../outside.ttf"),
        format!("bateri-view://{INSTANCE}/bateri-font:..%2Foutside.ttf"),
        font_url(&folder.0.join("listed/Mono.ttf").display().to_string()),
        font_url("mono.ttf"),
        font_url(""),
        format!("bateri-view://{INSTANCE}/BATERI-FONT:Mono.ttf"),
        "bateri-view://v-ffffffffffffffffffffffffffffffff/bateri-font:Mono.ttf".to_owned(),
        "bateri-view://shell/bateri-font:Mono.ttf".to_owned(),
        "https://example.com/bateri-font:Mono.ttf".to_owned(),
    ] {
        let reply = page.reply(&refused, &|_| None);
        assert_eq!(reply.status, 404, "{refused}");
        assert!(reply.body.is_empty(), "{refused}");
    }
    // The listed one is there, so the 404s above are the list's doing and not a broken fixture.
    assert_eq!(page.reply(&font_url("Mono.ttf"), &|_| None).status, 200);
}

#[test]
fn a_font_name_asked_as_a_path_of_the_bundle_is_the_bundles_to_answer() {
    let folder = Folder::new("bundle");
    let page = font_page(&[folder.face("Mono", "Mono.ttf", b"the-font", false, (400, 400))]);
    // The same name, as a path of the bundle: the crate's file service answers, and it has no
    // such file. No font is given for it.
    let asked = std::cell::RefCell::new(Vec::new());
    let reply = page.reply(&url("Mono.ttf"), &|path| {
        asked.borrow_mut().push(path.to_owned());
        None
    });
    assert_eq!(reply.status, 404);
    assert!(reply.body.is_empty());
    assert_eq!(*asked.borrow(), ["Mono.ttf"]);
    // And a page that asks for the colon name gets the font and the bundle is not asked.
    let reply = page.reply(&font_url("Mono.ttf"), &|path| {
        asked.borrow_mut().push(path.to_owned());
        None
    });
    assert_eq!(&*reply.body, b"the-font");
    assert_eq!(
        asked.borrow().len(),
        1,
        "the bundle was not asked for the font"
    );
}

#[test]
fn a_page_cannot_navigate_to_a_font() {
    let folder = Folder::new("navigate");
    let page = font_page(&[folder.face("Mono", "Mono.ttf", b"font", false, (400, 400))]);
    let mut loads = Loads::default();
    assert!(page.allows(&Page::shell_url(), Frame::Top, &mut loads));
    for frame in [Frame::Top, Frame::Below { holds: None }] {
        assert!(
            !page.allows(&font_url("Mono.ttf"), frame, &mut loads),
            "a font is a resource of a page, not a document of a frame"
        );
    }
}

/// The faces of a made-up set of the app's families: a variable family with an italic file, a
/// static one in four, and one with no italic at all.
fn the_families(folder: &Folder) -> Vec<AppFace> {
    vec![
        folder.face("JetBrains Mono", "JB[wght].ttf", b"a", false, (100, 800)),
        folder.face(
            "JetBrains Mono",
            "JB-Italic[wght].ttf",
            b"b",
            true,
            (100, 800),
        ),
        folder.face("IBM Plex Mono", "Plex-Regular.ttf", b"c", false, (400, 400)),
        folder.face("IBM Plex Mono", "Plex-Italic.ttf", b"d", true, (400, 400)),
        folder.face("IBM Plex Mono", "Plex-Bold.ttf", b"e", false, (700, 700)),
        folder.face(
            "IBM Plex Mono",
            "Plex-BoldItalic.ttf",
            b"f",
            true,
            (700, 700),
        ),
        folder.face("Fira Code", "Fira-VF.ttf", b"g", false, (300, 700)),
    ]
}

#[test]
fn the_table_has_a_face_for_every_file_with_the_style_and_weights_the_file_declares() {
    let folder = Folder::new("table");
    let fonts = Fonts::of(&the_families(&folder));
    let table: Vec<(&str, &str, bool, (u16, u16))> = fonts
        .faces()
        .iter()
        .map(|face| {
            (
                face.family.as_str(),
                face.name.as_str(),
                face.italic,
                face.weight,
            )
        })
        .collect();
    assert_eq!(
        table,
        [
            ("JetBrains Mono", "JB[wght].ttf", false, (100, 800)),
            ("JetBrains Mono", "JB-Italic[wght].ttf", true, (100, 800)),
            ("IBM Plex Mono", "Plex-Regular.ttf", false, (400, 400)),
            ("IBM Plex Mono", "Plex-Italic.ttf", true, (400, 400)),
            ("IBM Plex Mono", "Plex-Bold.ttf", false, (700, 700)),
            ("IBM Plex Mono", "Plex-BoldItalic.ttf", true, (700, 700)),
            // No italic file, no italic face: the engine slants it, the grid does not.
            ("Fira Code", "Fira-VF.ttf", false, (300, 700)),
        ]
    );
    let script = fonts
        .script(INSTANCE)
        .expect("a script for a table with faces");
    for declared in [
        r#"["JetBrains Mono", "/bateri-font:JB%5Bwght%5D.ttf", "100 800", "normal"]"#,
        r#"["JetBrains Mono", "/bateri-font:JB-Italic%5Bwght%5D.ttf", "100 800", "italic"]"#,
        r#"["IBM Plex Mono", "/bateri-font:Plex-BoldItalic.ttf", "700", "italic"]"#,
        r#"["Fira Code", "/bateri-font:Fira-VF.ttf", "300 700", "normal"]"#,
    ] {
        assert!(script.contains(declared), "{declared}\n{script}");
    }
    assert_eq!(script.matches("/bateri-font:").count(), 7);
    assert_eq!(
        script.matches("\"italic\"").count(),
        3,
        "Fira Code has no italic face"
    );
}

#[test]
fn a_family_the_user_has_is_not_declared_to_the_page() {
    // The table is made of the files that were registered: the pass left the family the user
    // had alone, so none of its files is listed, and a `FontFace` of the same name would have
    // covered their copy.
    let folder = Folder::new("kept");
    let registered: Vec<AppFace> = the_families(&folder)
        .into_iter()
        .filter(|face| face.family != "IBM Plex Mono")
        .collect();
    let script = Fonts::of(&registered).script(INSTANCE).unwrap();
    assert!(!script.contains("IBM Plex Mono"), "{script}");
    assert!(!script.contains("Plex-"), "{script}");
    assert!(script.contains("JetBrains Mono") && script.contains("Fira Code"));
    // The pass kept every family: nothing to declare, no script, and no user script at all.
    assert_eq!(Fonts::of(&[]).script(INSTANCE), None);
    assert!(Fonts::default().is_empty());
    assert_eq!(
        font_page(&[]).font_script(),
        None,
        "a page with no fonts has no script"
    );
}

#[test]
fn a_file_the_page_cannot_be_given_is_left_out_of_the_table() {
    let folder = Folder::new("left-out");
    let fonts = Fonts::of(&[
        folder.face("One", "One.ttf", b"1", false, (400, 400)),
        // The name an earlier file has: the earlier one is what the name serves.
        folder.face_in("two", "Two", "One.ttf", b"2", false, (400, 400)),
        // Not a format a page is given.
        folder.face("Three", "Three.ttc", b"3", false, (400, 400)),
        folder.face("Four", "Four.woff2", b"4", false, (400, 400)),
        // A family that cannot be written inside quotes.
        folder.face("Five\" ; evil", "Five.ttf", b"5", false, (400, 400)),
        folder.face("", "Six.ttf", b"6", false, (400, 400)),
        folder.face("Seven", "Seven.OTF", b"7", false, (400, 400)),
    ]);
    let names: Vec<&str> = fonts
        .faces()
        .iter()
        .map(|face| face.name.as_str())
        .collect();
    assert_eq!(names, ["One.ttf", "Seven.OTF"]);
    let page = Page::new(
        INSTANCE.to_owned(),
        "index.html".to_owned(),
        POLICY.to_owned(),
        "",
        "#101010",
        fonts,
    );
    assert_eq!(&*page.reply(&font_url("One.ttf"), &|_| None).body, b"1");
    assert_eq!(
        page.reply(&font_url("Seven.OTF"), &|_| None)
            .header("Content-Type"),
        Some("font/otf")
    );
}

/// Runs `script` in JavaScriptCore (`osascript -l JavaScript`, which every Mac has), once for each
/// of `documents` — the protocol and host name of the document it runs in, and whether the engine
/// has a `FontFace` there —, with a font set that only records what it is given. Says what each
/// run added, as one JSON text: a list with a list of faces for every document. One process for
/// all of them: it is a script host, started once, and not a program the test would wait for.
fn run_font_script(script: &str, documents: &[(&str, &str, bool)]) -> String {
    let cases: Vec<String> = documents
        .iter()
        .map(|(protocol, host, face)| {
            format!("[{}, {}, {face}]", js_string(protocol), js_string(host))
        })
        .collect();
    let program = r#"
var script = SCRIPT;
var cases = [CASES];
JSON.stringify(cases.map(function (one) {
  var added = [];
  function FontFace(family, source, descriptors) {
    this.family = family; this.source = source; this.descriptors = descriptors;
  }
  var document = { fonts: { add: function (face) {
    added.push([face.family, face.source, face.descriptors.weight, face.descriptors.style]);
  } } };
  var location = { protocol: one[0], hostname: one[1] };
  new Function("location", "document", "FontFace", script)(
    location, document, one[2] ? FontFace : undefined);
  return added;
}))
"#
    .replace("SCRIPT", &js_string(script))
    .replace("CASES", &cases.join(", "));
    let output = std::process::Command::new("osascript")
        .args(["-l", "JavaScript", "-e", &program])
        .output()
        .expect("osascript runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn the_script_declares_the_faces_in_the_views_own_document_and_in_no_other() {
    let folder = Folder::new("script");
    let fonts = Fonts::of(&[
        folder.face("Mono", "Mono[wght].ttf", b"a", false, (100, 800)),
        folder.face("Mono", "Mono-Italic[wght].ttf", b"b", true, (100, 800)),
    ]);
    let script = fonts.script(INSTANCE).unwrap();
    let declared = r#"[["Mono","url(/bateri-font:Mono%5Bwght%5D.ttf)","100 800","normal"],["Mono","url(/bateri-font:Mono-Italic%5Bwght%5D.ttf)","100 800","italic"]]"#;
    let upper = INSTANCE.to_ascii_uppercase();
    // The documents the web view runs the script in: the view's own (the scheme and the
    // instance's host, a host not told by its case) and everything else — the shell page (the
    // application's own host), another view's instance, a frame the page nested from the network,
    // a blank frame, and an engine with no `FontFace`. Only the first two are given the faces.
    let documents = [
        ("bateri-view:", INSTANCE, true),
        ("bateri-view:", upper.as_str(), true),
        ("bateri-view:", "shell", true),
        ("bateri-view:", "v-ffffffffffffffffffffffffffffffff", true),
        ("bateri-view:", "", true),
        ("https:", INSTANCE, true),
        ("https:", "example.com", true),
        ("about:", "", true),
        ("data:", "", true),
        ("bateri-view:", INSTANCE, false),
    ];
    let expected = format!(
        "[{}]",
        [
            declared, declared, "[]", "[]", "[]", "[]", "[]", "[]", "[]", "[]"
        ]
        .join(",")
    );
    assert_eq!(run_font_script(&script, &documents), expected);
}

// ---- what an agent does in the view ------------------------------------------

/// The agent's script is in a world of its own and speaks by a handler of that world alone: the
/// handler is added with the world and never without one (a handler of the page's world would be
/// the page's to call), the script is put in with the world, and nothing else of the web view runs
/// a script in it. A source scan: the web view needs a window server (`tests/pencere.rs` runs the
/// chain).
#[test]
fn the_agents_script_and_its_handler_are_in_a_world_the_page_cannot_see() {
    let host = include_str!("../pencere_view.rs");
    let agent = include_str!("agent.rs");
    // The handler: with the world, and no add of that name without one.
    assert!(
        host.contains("addScriptMessageHandler_contentWorld_name("),
        "the agent's handler is added to the world"
    );
    assert_eq!(
        host.matches("addScriptMessageHandler_name(").count(),
        2,
        "the page's two handlers are the only ones of the page's world"
    );
    assert!(
        host.contains("initWithSource_injectionTime_forMainFrameOnly_inContentWorld("),
        "the script is put in with the world"
    );
    // Every frame, from the start of its document: the program's frame is a child of the shell's.
    let script = &host[host
        .find("initWithSource_injectionTime_forMainFrameOnly_inContentWorld(")
        .expect("the agent's script")..];
    let call = &script[..script.find(");").expect("its end")];
    assert!(
        call.contains("WKUserScriptInjectionTime::AtDocumentStart"),
        "{call}"
    );
    assert!(
        call.contains("false"),
        "every frame, not the main one only: {call}"
    );
    assert!(call.contains("&world"), "{call}");
    // Calls into the page: by the world, in the frame the script said was the program's, and no
    // other call of a script runs in the agent's world.
    assert_eq!(
        agent
            .matches("callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(")
            .count(),
        1
    );
    assert!(
        agent.contains("&self.world"),
        "the call is made in the world"
    );
    assert!(
        agent.contains("Some(&frame)"),
        "and in the frame the script named"
    );
    assert!(
        !agent.contains("evaluateJavaScript")
            && !host[host.find("fn run(").unwrap_or(0)..].contains("__bateriAgent"),
        "the shell page's own calls never reach the agent's object"
    );
    // The page's file panel is turned away while a request is carried out, and the pasteboard is
    // put back if the page wrote it.
    let files = include_str!("../pane_files.rs");
    let panel = &files[files.find("fn web_open_panel(").expect("web_open_panel")..];
    let panel = &panel[..panel.find("let open = ").expect("the panel's making")];
    assert!(panel.contains("self.agent_active()"), "{panel}");
    assert!(agent.contains("kept::enter(") && agent.contains("kept::leave("));
    assert!(agent.contains("impl Drop for WebRun"));
    // The pasteboard's data is read only for an action that can make a page copy.
    assert!(agent.contains("may_copy(&self.view.action)"));
    // The panel that was turned away is counted for the answer.
    assert!(panel.contains("effects.panels += 1"), "{panel}");
    // The handler's message is one thing: the frame is there.
    assert_eq!(super::agent::HANDLER, "bateriAgent");
    assert_ne!(super::agent::HANDLER, HANDLER);
    assert_ne!(super::agent::HANDLER, LOADED_HANDLER);
}

/// What the script says of a page is the page's words, written so that none of them can end a
/// record early, and the script runs nothing the page gives it, builds no markup, and acts only in
/// the frame whose parent is the top document. A source scan of the script.
#[test]
fn the_agents_script_encodes_what_the_page_says_and_runs_nothing_of_it() {
    let source = include_str!("agent.js");
    for dangerous in [
        "eval(",
        "new Function",
        "innerHTML",
        "outerHTML",
        "document.write",
        "insertAdjacentHTML",
        "location.href =",
        "window.open",
        "fetch(",
        "XMLHttpRequest",
    ] {
        assert!(
            !source.contains(dangerous),
            "the agent's script has {dangerous}"
        );
    }
    // Where the page's words go into a record they go through the encoder.
    for words in [
        "enc(role)",
        "enc(words)",
        "enc(labelOf(el))",
        // What the page calls a kind, what it says it is for, and its keys: `+` and the encoded text.
        "\"+\" + enc(words)",
    ] {
        assert!(source.contains(words), "{words}");
    }
    // The item line is told in one place, and every word of the page in it is encoded there.
    let tell = &source[source.find("const tell = ").expect("tell")..];
    let tell = &tell[..tell.find("return items.length - 1;").expect("tell's end")];
    assert!(
        tell.contains("enc(role), enc(words)")
            && tell.contains("optional(kind), optional(about), optional(keys)"),
        "{tell}"
    );
    // Only the program's frame answers: a child of the top, never the top and never a frame of the
    // page's own.
    assert!(source.contains("window === window.top || window.parent !== window.top"));
    // One message, to the agent's handler, and the object is frozen.
    assert_eq!(source.matches("postMessage(").count(), 1);
    assert!(source.contains("postMessage(\"ready\")"));
    assert!(source.contains("Object.freeze("));
    // Past the most of the words the fields and the boxes that scroll are still told of, and what
    // left the document is let go of.
    let walk = &source[source.find("const walk = ").expect("walk")..];
    let cap = &walk[..walk
        .find("if (over(el) || el.nodeType !== 1) return;")
        .expect("the cap's end")];
    assert!(
        cap.contains("ITEMS_MOST") && cap.contains("walkInside(el)"),
        "{cap}"
    );
    assert!(source.contains("prune();") && source.contains("!el.isConnected"));
    // The fields and the whole look are bounded, so that a page of thousands of inputs cannot make
    // a look longer than the call may take.
    assert!(
        source.contains("fields.length >= FIELDS_MOST")
            && source.contains("++visited <= WALK_MOST")
            && source.contains("++afar > WALK_MOST")
    );
    // The record's version is what the reader of it expects.
    assert!(source.contains(&format!(
        "\"{}\",",
        bt_shell_common::agent::view::web::RECORD
    )));
}
