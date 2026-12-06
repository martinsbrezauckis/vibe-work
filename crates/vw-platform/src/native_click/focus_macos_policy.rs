//! Pure state machine tracking person-chosen page focus and native Tab targets per macOS window.
//! Depends only on standard primitives so unit tests run directly; called by `focus_macos`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TabTarget {
    pub(super) generation: u64,
    pub(super) window: usize,
    pub(super) initiating_responder: Option<usize>,
    pub(super) destination_page: usize,
}

#[derive(Default)]
pub(super) struct Policy {
    pub(super) last_non_page: Option<usize>,
    pub(super) chosen_page: Option<usize>,
    pub(super) tab_target: Option<TabTarget>,
}

impl Policy {
    pub(super) fn seed_non_page(&mut self, responder: usize) {
        if self.last_non_page.is_none() {
            self.last_non_page = Some(responder);
        }
    }

    pub(super) fn clear_chosen_page(&mut self) {
        self.chosen_page = None;
    }

    pub(super) fn on_non_page_responder(&mut self, responder: usize) {
        self.last_non_page = Some(responder);
        self.chosen_page = None;
    }

    pub(super) fn on_person_pressed(&mut self, hit_page: Option<usize>) {
        self.chosen_page = hit_page;
        self.tab_target = None;
    }

    pub(super) fn on_tab_start(&mut self, target: Option<TabTarget>) {
        self.tab_target = target;
    }

    pub(super) fn on_tab_end(
        &mut self,
        generation: u64,
        window: usize,
        page_responder: Option<usize>,
        non_page_responder: Option<usize>,
    ) {
        let matched_target = self
            .tab_target
            .filter(|t| t.generation == generation)
            .and_then(|_| {
                let target = self.tab_target.take()?;
                (target.window == window).then_some(target)
            });
        if let Some(page) = page_responder {
            if matched_target.is_some_and(|t| t.destination_page == page) {
                self.chosen_page = Some(page);
            } else if self.chosen_page != Some(page) {
                self.chosen_page = None;
            }
        } else {
            self.chosen_page = None;
            if let Some(responder) = non_page_responder {
                self.last_non_page = Some(responder);
            }
        }
    }

    /// Returns `true` when `page` took focus without a person click, matching Tab target, active act, or own send.
    pub(super) fn on_page_responder(
        &mut self,
        window: usize,
        page: usize,
        own_focus: bool,
        act_active: bool,
    ) -> bool {
        if own_focus || act_active {
            return false;
        }
        if self
            .tab_target
            .is_some_and(|t| t.window == window && t.destination_page == page)
        {
            self.chosen_page = Some(page);
            return false;
        }
        self.chosen_page != Some(page)
    }
}

#[cfg(test)]
mod tests {
    use super::{Policy, TabTarget};

    #[test]
    fn unsolicited_page_focus_after_act_must_restore_last_non_page() {
        let mut policy = Policy::default();
        let window = 1;
        let composer = 101;
        let preview = 202;
        policy.seed_non_page(composer);

        // Active act or synchronous keyboard send on this (window, preview) may use temporary preview focus.
        assert!(!policy.on_page_responder(window, preview, false, true));
        assert!(!policy.on_page_responder(window, preview, true, false));

        // After the act ended (`act_active = false`), delayed page focus() is unsolicited.
        assert!(policy.on_page_responder(window, preview, false, false));
        assert_eq!(policy.last_non_page, Some(composer));
    }

    #[test]
    fn deliberate_page_click_or_exact_tab_destination_allows_page_until_non_page_click() {
        let mut policy = Policy::default();
        let window = 1;
        let other_window = 2;
        let composer1 = 101;
        let composer2 = 102;
        let preview1 = 202;
        let preview2 = 203;
        policy.seed_non_page(composer1);

        policy.on_person_pressed(Some(preview1));
        assert!(!policy.on_page_responder(window, preview1, false, false));
        // Sibling preview in the same window is still unsolicited.
        assert!(policy.on_page_responder(window, preview2, false, false));

        // Clicking back outside the page revokes page permission and tracks composer 2.
        policy.on_person_pressed(None);
        policy.on_non_page_responder(composer2);
        assert!(policy.on_page_responder(window, preview1, false, false));
        assert_eq!(policy.last_non_page, Some(composer2));

        // Exact native Tab destination into preview1 is allowed, while preview2 or another window is rejected.
        policy.on_tab_start(Some(TabTarget {
            generation: 1,
            window,
            initiating_responder: Some(composer2),
            destination_page: preview1,
        }));
        assert!(policy.on_page_responder(window, preview2, false, false));
        assert!(policy.on_page_responder(other_window, preview1, false, false));
        assert!(!policy.on_page_responder(window, preview1, false, false));
        policy.on_tab_end(1, window, Some(preview1), None);
        assert!(!policy.on_page_responder(window, preview1, false, false));

        // Tab leaving preview1 to composer2 clears page choice.
        policy.on_tab_start(None);
        assert!(policy.on_page_responder(window, preview2, false, false));
        policy.on_tab_end(2, window, None, Some(composer2));
        assert!(policy.on_page_responder(window, preview1, false, false));

        // Tab between UI fields while a page races focus() never grants chosen_page.
        policy.on_tab_start(None);
        assert!(policy.on_page_responder(window, preview1, false, false));
        policy.on_tab_end(3, window, Some(preview1), None);
        assert!(policy.on_page_responder(window, preview1, false, false));
    }

    #[test]
    fn chosen_preview_survives_sibling_rejection_and_clears_when_preview_dies() {
        let mut policy = Policy::default();
        let window = 1;
        let composer = 101;
        let preview1 = 202;
        let preview2 = 203;
        policy.seed_non_page(composer);

        // Deliberate click into preview1 keeps chosen_page = preview1 even when preview2 is rejected.
        policy.on_person_pressed(Some(preview1));
        assert!(!policy.on_page_responder(window, preview1, false, false));
        assert!(policy.on_page_responder(window, preview2, false, false));
        assert_eq!(policy.chosen_page, Some(preview1));
        assert_eq!(policy.last_non_page, Some(composer));

        // If preview1 is torn down, clearing chosen_page falls back cleanly to composer.
        policy.clear_chosen_page();
        assert_eq!(policy.chosen_page, None);
        assert!(policy.on_page_responder(window, preview1, false, false));
        assert!(policy.on_page_responder(window, preview2, false, false));

        // Valid native Tab into preview1 also keeps chosen_page = preview1 across sibling rejection.
        policy.on_tab_start(Some(TabTarget {
            generation: 1,
            window,
            initiating_responder: Some(composer),
            destination_page: preview1,
        }));
        assert!(!policy.on_page_responder(window, preview1, false, false));
        policy.on_tab_end(1, window, Some(preview1), None);
        assert!(policy.on_page_responder(window, preview2, false, false));
        assert_eq!(policy.chosen_page, Some(preview1));
    }
}
