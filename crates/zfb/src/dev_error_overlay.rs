//! cli-4: the rebuild failures of `zfb dev`, sent to open tabs over the
//! live-reload channel so the page shows them until a rebuild succeeds.
//!
//! A failed tick's work is carried into the next tick (issue #4993), so a
//! later successful tick means its failure is fixed. The CSS pass is not
//! carried: an unrelated tick can succeed while a stylesheet is still
//! broken, so a CSS failure stays until the CSS pass itself builds again.
//!
//! A stub stands in for a module that does not parse in the dev bundle
//! (#5350), so its tick succeeds; its error stays shown, one entry per
//! module, while the bundle imports the stub. A route page that stands in
//! for an error module (#5327, #5381) is the same: its tick succeeds, and
//! its error stays shown until the page compiles again.

use std::path::PathBuf;
use std::sync::Mutex;

use zfb_server::livereload::{DevErrorState, ReloadEvent, ReloadTx};

/// The longest message sent to the browser; longer ones are cut.
const MESSAGE_LIMIT: usize = 16 * 1024;

pub(crate) struct DevErrorOverlay {
    tx: ReloadTx,
    /// What a live-reload client that connects later is sent first.
    shared: DevErrorState,
    project_root: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    tick: Option<String>,
    css: Option<String>,
    /// The CSS pass failed since the last tick ended: the tick's own error
    /// is that failure, already held in `css`.
    css_failed_in_tick: bool,
    /// The errors of the module stubs the bundle imports (#5350) and of
    /// the route pages standing in for an error module (#5381).
    stubs: Vec<String>,
    sent: Vec<String>,
}

impl DevErrorOverlay {
    pub(crate) fn new(tx: ReloadTx, project_root: PathBuf) -> Self {
        Self {
            tx,
            shared: DevErrorState::default(),
            project_root,
            state: Mutex::new(State::default()),
        }
    }

    /// The state the dev server replays to a client that connects.
    pub(crate) fn shared(&self) -> DevErrorState {
        self.shared.clone()
    }

    /// The CSS pass ran (`built`) or was asked and skipped, with its result.
    pub(crate) fn css_pass(&self, built: bool, result: Result<(), &anyhow::Error>) {
        let mut state = self.lock();
        match result {
            Err(error) => {
                state.css = Some(self.message(error));
                state.css_failed_in_tick = true;
            }
            Ok(()) if built => state.css = None,
            Ok(()) => return,
        }
        self.publish(&mut state);
    }

    pub(crate) fn tick_failed(&self, error: &anyhow::Error) {
        let mut state = self.lock();
        if !std::mem::take(&mut state.css_failed_in_tick) {
            state.tick = Some(self.message(error));
        }
        self.publish(&mut state);
    }

    pub(crate) fn tick_succeeded(&self) {
        let mut state = self.lock();
        state.css_failed_in_tick = false;
        state.tick = None;
        state.stubs = self.stub_messages();
        self.publish(&mut state);
    }

    /// Show the module stubs of the bundle the dev server started with.
    pub(crate) fn boot_bundled(&self) {
        let mut state = self.lock();
        state.stubs = self.stub_messages();
        self.publish(&mut state);
    }

    fn stub_messages(&self) -> Vec<String> {
        zfb_build::bundler::live_module_stub_errors()
            .into_iter()
            .chain(zfb_build::bundler::live_page_error_module_errors())
            .map(|error| self.message(&anyhow::anyhow!("{error}")))
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn message(&self, error: &anyhow::Error) -> String {
        let text = crate::output::format_error_for_page(error, &self.project_root);
        let text = text.trim_end();
        if text.len() <= MESSAGE_LIMIT {
            return text.to_string();
        }
        let mut cut = MESSAGE_LIMIT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        format!(
            "{}\n… (cut; the whole error is in the terminal)",
            &text[..cut]
        )
    }

    /// Send the open failures when they changed: a tab that dismissed one
    /// is not shown the same text again.
    fn publish(&self, state: &mut State) {
        let messages: Vec<String> = [&state.tick, &state.css]
            .into_iter()
            .flatten()
            .chain(&state.stubs)
            .cloned()
            .collect();
        if messages == state.sent {
            return;
        }
        state.sent.clone_from(&messages);
        let event = if messages.is_empty() {
            ReloadEvent::DevErrorsCleared
        } else {
            ReloadEvent::DevErrors { messages }
        };
        self.shared.set(&event);
        // No receiver means no open tab; `shared` replays on connect.
        let _ = self.tx.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use tokio::sync::broadcast;

    fn overlay() -> (
        DevErrorOverlay,
        broadcast::Receiver<ReloadEvent>,
        PathBuf,
        std::sync::MutexGuard<'static, ()>,
    ) {
        // tick_succeeded / boot_bundled read process-global stub errors.
        // Hold the session lock and start from a clean map so a parallel
        // or earlier Development bundle cannot leak into these assertions.
        let live = zfb_build::bundler::lock_live_dev_errors_for_tests();
        zfb_build::bundler::reset_live_dev_errors_for_tests();
        let root = std::env::temp_dir().join("zfb-overlay-root");
        let (tx, rx) = broadcast::channel(16);
        (DevErrorOverlay::new(tx, root.clone()), rx, root, live)
    }

    fn drain(rx: &mut broadcast::Receiver<ReloadEvent>) -> Vec<ReloadEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn messages(event: &ReloadEvent) -> Vec<String> {
        match event {
            ReloadEvent::DevErrors { messages } => messages.clone(),
            other => panic!("expected errors, got {other:?}"),
        }
    }

    #[test]
    fn a_failed_tick_shows_until_a_tick_succeeds_with_a_relative_path() {
        let (overlay, mut rx, root, _live) = overlay();
        let error = anyhow!("bad YAML in {}", root.join("content/posts/a.md").display());
        overlay.tick_failed(&error);
        let sent = drain(&mut rx);
        assert_eq!(sent.len(), 1);
        let text = messages(&sent[0]).join("\n");
        assert!(text.contains("bad YAML in content/posts/a.md"), "{text}");
        assert!(!text.contains(&*root.to_string_lossy()), "{text}");

        // The same failure again is not sent again.
        overlay.tick_failed(&error);
        assert!(drain(&mut rx).is_empty());

        overlay.tick_succeeded();
        assert_eq!(drain(&mut rx), vec![ReloadEvent::DevErrorsCleared]);
        overlay.tick_succeeded();
        assert!(drain(&mut rx).is_empty());
    }

    #[test]
    fn a_css_failure_stays_until_the_css_pass_builds_again() {
        let (overlay, mut rx, _, _live) = overlay();
        let error = anyhow!("failed to resolve authored CSS import");
        overlay.css_pass(true, Err(&error));
        // The tick fails with the same CSS error: one message, not two.
        overlay.tick_failed(&error);
        let sent = drain(&mut rx);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(messages(&sent[0]).len(), 1);

        // An unrelated tick succeeds; the stylesheet is still broken.
        overlay.tick_succeeded();
        // A tick whose CSS request did not build leaves it too.
        overlay.css_pass(false, Ok(()));
        assert!(drain(&mut rx).is_empty());

        overlay.css_pass(true, Ok(()));
        assert_eq!(drain(&mut rx), vec![ReloadEvent::DevErrorsCleared]);
    }

    #[test]
    fn another_failure_keeps_the_overlay_while_one_is_fixed() {
        let (overlay, mut rx, _, _live) = overlay();
        overlay.css_pass(true, Err(&anyhow!("css broken")));
        overlay.tick_failed(&anyhow!("css broken"));
        overlay.tick_failed(&anyhow!("content broken"));
        let last = drain(&mut rx).pop().unwrap();
        assert_eq!(messages(&last).len(), 2, "{last:?}");

        overlay.tick_succeeded();
        let last = drain(&mut rx).pop().unwrap();
        assert_eq!(messages(&last).len(), 1, "{last:?}");
        assert!(messages(&last)[0].contains("css broken"));
    }

    #[test]
    fn the_shared_state_follows_what_was_sent() {
        let (overlay, _rx, _, _live) = overlay();
        let shared = overlay.shared();
        assert_eq!(shared.current(), None);
        overlay.tick_failed(&anyhow!("broken"));
        assert!(matches!(
            shared.current(),
            Some(ReloadEvent::DevErrors { .. })
        ));
        overlay.tick_succeeded();
        assert_eq!(shared.current(), None);
    }

    #[test]
    fn a_long_message_is_cut_on_a_char_boundary() {
        let (overlay, mut rx, _, _live) = overlay();
        overlay.tick_failed(&anyhow!("{}", "é".repeat(MESSAGE_LIMIT)));
        let text = messages(&drain(&mut rx)[0]).join("");
        assert!(text.len() < MESSAGE_LIMIT + 100);
        assert!(text.ends_with("the whole error is in the terminal)"));
    }
}
