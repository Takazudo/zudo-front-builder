//! `markdown::to_mdast` that reports an internal markdown-rs panic as an
//! ordinary parse error.
//!
//! markdown-rs 1.0.0 (still its newest release) reaches
//! `unreachable!("expected heading on stack")` when an unclosed JSX/HTML tag
//! sits in the text of a setext heading (`text <b>bold` above `---` or
//! `===`). Without a guard that ends `zfb build` with exit 101 and no file
//! name, and kills the `zfb dev` watcher. The same mistake without the
//! underline is a normal "Expected a closing tag" parse error, which this
//! guard imitates.
//!
//! On `wasm32` targets panics abort, so this guard cannot help there.

use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Once;

use markdown::mdast::Node;
use markdown::message::{Message, Place};
use markdown::unist::Point;
use markdown::ParseOptions;

/// The one markdown-rs 1.0.0 panic this module turns into a parse error.
const KNOWN_PANIC: &str = "expected heading on stack";

thread_local! {
    static INSIDE_GUARD: Cell<bool> = const { Cell::new(false) };
}

static INSTALL_HOOK: Once = Once::new();

fn payload_text(payload: &(dyn std::any::Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
}

fn is_known_panic(payload: &(dyn std::any::Any + Send)) -> bool {
    payload_text(payload).is_some_and(|text| text.contains(KNOWN_PANIC))
}

/// Chain a panic hook that stays silent only for [`KNOWN_PANIC`] raised on a
/// thread that is inside [`to_mdast_guarded`], so the converted panic does not
/// print a Rust panic banner beside the parse error. Any other panic, and any
/// panic on another thread, reaches the previous hook unchanged.
fn install_hook() {
    INSTALL_HOOK.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !(INSIDE_GUARD.with(Cell::get) && is_known_panic(info.payload())) {
                previous(info);
            }
        }));
    });
}

/// Parse `input` like [`markdown::to_mdast`], but turn the known markdown-rs
/// setext-heading panic into an `Err(Message)` that names the underline's
/// line when one can be found. Every other panic propagates unchanged.
///
/// # Errors
/// Every error `markdown::to_mdast` returns, plus the converted panic.
///
/// When `options` parse single-dollar inline math, the `$` rule in
/// `math_dollar` decides which pairs are math.
pub fn to_mdast_guarded(input: &str, options: &ParseOptions) -> Result<Node, Message> {
    let root = guard(input, || markdown::to_mdast(input, options))?;
    if !crate::math_dollar::applies(input, options) {
        return Ok(root);
    }
    crate::math_dollar::parse_with_rule(input, root, |text| {
        guard(text, || markdown::to_mdast(text, options))
    })
}

fn guard(input: &str, parse: impl FnOnce() -> Result<Node, Message>) -> Result<Node, Message> {
    install_hook();
    let was_inside = INSIDE_GUARD.with(|inside| inside.replace(true));
    let outcome = panic::catch_unwind(AssertUnwindSafe(parse));
    INSIDE_GUARD.with(|inside| inside.set(was_inside));
    match outcome {
        Ok(result) => result,
        Err(payload) if is_known_panic(payload.as_ref()) => Err(Message {
            place: setext_underline_after_open_tag(input)
                .map(|point| Box::new(Place::Point(point))),
            reason: "Unexpected setext heading underline (`---` or `===`) after an unclosed \
                     tag: close the tag (for example `<b>bold</b>`) or leave a blank line \
                     before the underline"
                .to_string(),
            rule_id: Box::new("unclosed-tag-in-setext-heading".into()),
            source: Box::new("zfb".into()),
        }),
        Err(payload) => panic::resume_unwind(payload),
    }
}

/// First line that is a setext underline (`=`/`-` run, up to three leading
/// spaces) directly below a non-blank line containing `<`.
fn setext_underline_after_open_tag(input: &str) -> Option<Point> {
    let mut previous: Option<&str> = None;
    let mut offset = 0;
    for (index, line) in input.split_inclusive('\n').enumerate() {
        let text = line.trim_end_matches(['\n', '\r']);
        let indent = text.len() - text.trim_start_matches(' ').len();
        let body = text.trim();
        let is_underline = indent <= 3
            && !body.is_empty()
            && (body.bytes().all(|b| b == b'=') || body.bytes().all(|b| b == b'-'));
        if is_underline && previous.is_some_and(|p| !p.trim().is_empty() && p.contains('<')) {
            return Some(Point::new(index + 1, indent + 1, offset + indent));
        }
        previous = Some(text);
        offset += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASES: &[&str] = &[
        "text <b>bold\n---\n\nnext\n",
        "Hello <b>bold\n===\n",
        "<Note>Some text\n---\n",
        "# Title\n\nintro\n\nHello <b>bold\n===\n",
    ];

    #[test]
    fn unclosed_tag_above_setext_underline_is_a_parse_error() {
        for input in CASES {
            let message = to_mdast_guarded(input, &ParseOptions::mdx())
                .expect_err("must be reported as an error, not panic");
            assert!(
                message.reason.contains("unclosed tag"),
                "{input:?}: {}",
                message.reason
            );
            let expected_line = input
                .lines()
                .position(|l| l == "---" || l == "===")
                .unwrap()
                + 1;
            match message.place.as_deref() {
                Some(Place::Point(point)) => assert_eq!(point.line, expected_line, "{input:?}"),
                other => panic!("{input:?}: expected a line, got {other:?}"),
            }
        }
    }

    #[test]
    fn unguarded_parser_still_panics_on_these_inputs() {
        // Keeps this guard honest: when markdown-rs fixes the bug, this test
        // fails and the guard can be reconsidered.
        for input in CASES {
            install_hook();
            INSIDE_GUARD.with(|inside| inside.set(true));
            let outcome = panic::catch_unwind(|| markdown::to_mdast(input, &ParseOptions::mdx()));
            INSIDE_GUARD.with(|inside| inside.set(false));
            let payload = outcome.expect_err("markdown-rs no longer panics; reconsider the guard");
            assert!(is_known_panic(payload.as_ref()), "{input:?}");
        }
    }

    #[test]
    fn ordinary_input_and_ordinary_errors_pass_through() {
        let ok = to_mdast_guarded("Title\n---\n", &ParseOptions::mdx()).unwrap();
        assert_eq!(
            ok,
            markdown::to_mdast("Title\n---\n", &ParseOptions::mdx()).unwrap()
        );
        let plain = markdown::to_mdast("a <b>bold\n", &ParseOptions::mdx()).unwrap_err();
        let guarded = to_mdast_guarded("a <b>bold\n", &ParseOptions::mdx()).unwrap_err();
        assert_eq!(guarded, plain);
    }

    #[test]
    fn other_panics_propagate_unchanged() {
        let outcome = panic::catch_unwind(|| guard("x", || panic!("some other bug")));
        let payload = outcome.expect_err("an unknown panic must not become an error");
        assert_eq!(payload_text(payload.as_ref()), Some("some other bug"));
    }

    #[test]
    fn the_hook_stays_silent_only_for_the_known_panic_inside_the_guard() {
        install_hook();
        let known: Box<dyn std::any::Any + Send> = Box::new(KNOWN_PANIC);
        let other: Box<dyn std::any::Any + Send> = Box::new("boom");
        assert!(is_known_panic(known.as_ref()));
        assert!(!is_known_panic(other.as_ref()));
        // Another thread is never inside this thread's guard.
        INSIDE_GUARD.with(|inside| inside.set(true));
        let other_thread = std::thread::spawn(|| INSIDE_GUARD.with(Cell::get))
            .join()
            .unwrap();
        INSIDE_GUARD.with(|inside| inside.set(false));
        assert!(!other_thread);
    }
}
