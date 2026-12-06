//! Preserves the person's `AppKit` responder across checked keyboard preparation, dispatch, and
//! unsolicited page focus changes after an action ends or is cancelled.
//! Called on the main thread by the preview engine and the existing person-input monitor.
#[path = "focus_macos_policy.rs"]
mod policy;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSResponder, NSView, NSWindow, NSWindowWillCloseNotification};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSNotificationCenter, NSObjectProtocol, NSPoint, NSString,
    ns_string,
};
use objc2_web_kit::WKWebView;

use policy::{Policy, TabTarget};

struct Focus {
    generation: u64,
    page: Weak<NSView>,
    window: Weak<NSWindow>,
    previous: Option<Weak<NSResponder>>,
    page_chosen: bool,
}

struct WindowGuard {
    window: Weak<NSWindow>,
    observer: Retained<ResponderWatch>,
    close_observer: Option<Retained<AnyObject>>,
    pages: Vec<Weak<NSView>>,
    last_non_page: Option<Weak<NSResponder>>,
    chosen_responder: Option<Weak<NSResponder>>,
    policy: Policy,
    restoring: bool,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "VibeWorkResponderWatch"]
    #[ivars = usize]
    struct ResponderWatch;

    unsafe impl NSObjectProtocol for ResponderWatch {}

    impl ResponderWatch {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe(
            &self,
            _key_path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&AnyObject>,
            _context: *mut c_void,
        ) {
            responder_changed(*self.ivars());
        }
    }
);

thread_local! {
    static SAVED: RefCell<Option<Focus>> = const { RefCell::new(None) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static TAB_GENERATION: Cell<u64> = const { Cell::new(0) };
    static OWN_FOCUS: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    static WINDOWS: RefCell<HashMap<usize, WindowGuard>> = RefCell::new(HashMap::new());
}

struct OwnFocusReset(Option<(usize, usize)>);

impl Drop for OwnFocusReset {
    fn drop(&mut self) {
        OWN_FOCUS.with(|own| own.set(self.0));
    }
}

/// Runs `send` while `keyboard_macos::send` holds synchronous first responder on `(window, page)`.
pub(super) fn own_focus<R>(window: &NSWindow, page: &NSView, send: impl FnOnce() -> R) -> R {
    let target = ((&raw const *window) as usize, view_id(page));
    let previous = OWN_FOCUS.with(|own| own.replace(Some(target)));
    let _reset = OwnFocusReset(previous);
    send()
}

fn is_own_focus(window_ptr: usize, page_id: usize) -> bool {
    OWN_FOCUS.with(|own| own.get() == Some((window_ptr, page_id)))
}

fn act_active_for(window: &NSWindow, page: &NSView) -> bool {
    SAVED.with(|slot| {
        slot.borrow().as_ref().is_some_and(|saved| {
            saved.window.load().as_deref() == Some(window)
                && saved.page.load().as_deref() == Some(page)
        })
    })
}

fn in_wkwebview(responder: &NSResponder) -> bool {
    let Some(view) = responder.downcast_ref::<NSView>() else {
        return false;
    };
    if view.downcast_ref::<WKWebView>().is_some() {
        return true;
    }
    // SAFETY: `view` is a live main-thread `NSView`; walking its superview chain stays on the main thread.
    let mut parent = unsafe { view.superview() };
    while let Some(cur) = parent {
        if cur.downcast_ref::<WKWebView>().is_some() {
            return true;
        }
        // SAFETY: `cur` is retained on the main thread while inspecting its superview.
        parent = unsafe { cur.superview() };
    }
    false
}

fn native_tab_destination(
    window: &NSWindow,
    initiating: Option<&NSResponder>,
    backward: bool,
) -> Option<Retained<NSView>> {
    let Some(responder) = initiating else {
        return window.initialFirstResponder();
    };
    if is_window_itself(responder, window) {
        return window.initialFirstResponder();
    }
    // A `WKWebView` (such as the UI webview) handles Tab internally across its own DOM elements
    // and never synchronously transfers `firstResponder` to `nextValidKeyView` during `sendEvent:`.
    if in_wkwebview(responder) {
        return None;
    }
    let view = responder.downcast_ref::<NSView>()?;
    // SAFETY: `view` is a live main-thread `NSView`; AppKit's key-view loop queries stay on the main thread.
    unsafe {
        if backward {
            view.previousValidKeyView()
        } else {
            view.nextValidKeyView()
        }
    }
}

fn view_id(view: &NSView) -> usize {
    (&raw const *view) as usize
}

fn responder_id(responder: &NSResponder) -> usize {
    (&raw const *responder) as usize
}

fn is_window_itself(responder: &NSResponder, window: &NSWindow) -> bool {
    std::ptr::eq(&raw const *responder, (&raw const *window).cast())
}

fn in_page(responder: &NSResponder, page: &NSView) -> bool {
    responder
        .downcast_ref::<NSView>()
        .is_some_and(|view| std::ptr::eq(view, page) || view.isDescendantOf(page))
}

fn hit_in_page(window: &NSWindow, at: NSPoint, page: &NSView) -> bool {
    let Some(content) = window.contentView() else {
        return false;
    };
    // SAFETY: the retained content view and its parent belong to this window on the main thread.
    let parent = unsafe { content.superview() };
    let at = parent
        .as_ref()
        .map_or(at, |parent| parent.convertPoint_fromView(at, None));
    content.hitTest(at).is_some_and(|hit| {
        std::ptr::eq(&raw const *hit, &raw const *page) || hit.isDescendantOf(page)
    })
}

fn matched_page(pages: &[Weak<NSView>], responder: &NSResponder) -> Option<Retained<NSView>> {
    pages
        .iter()
        .filter_map(Weak::load)
        .find(|page| in_page(responder, page))
}

fn prune_pages(guard: &mut WindowGuard, window: &NSWindow) {
    guard.pages.retain(|known| {
        known
            .load()
            .is_some_and(|page| page.window().as_deref() == Some(window))
    });
    let page_alive = |id| {
        guard
            .pages
            .iter()
            .filter_map(Weak::load)
            .any(|page| view_id(&page) == id)
    };
    if guard.policy.chosen_page.is_some_and(|id| !page_alive(id)) {
        guard.policy.clear_chosen_page();
        guard.chosen_responder = None;
    }
    if guard
        .policy
        .tab_target
        .is_some_and(|target| !page_alive(target.destination_page))
    {
        guard.policy.tab_target = None;
    }
}

fn responder_in_window(responder: &NSResponder, window: &NSWindow) -> bool {
    responder.downcast_ref::<NSView>().is_none_or(|view| {
        view.window().as_deref() == Some(window) && !view.isHiddenOrHasHiddenAncestor()
    })
}

fn live_non_page(guard: &WindowGuard, window: &NSWindow) -> Option<Retained<NSResponder>> {
    guard
        .last_non_page
        .as_ref()
        .and_then(Weak::load)
        .filter(|r| responder_in_window(r, window))
}

fn chosen_live_responder(
    guard: &mut WindowGuard,
    window: &NSWindow,
    rejecting_page: &NSView,
) -> Option<Retained<NSResponder>> {
    let chosen_id = guard.policy.chosen_page?;
    if chosen_id == view_id(rejecting_page) {
        return None;
    }
    let chosen_page = guard
        .pages
        .iter()
        .filter_map(Weak::load)
        .find(|page| view_id(page) == chosen_id);
    let Some(chosen_page) = chosen_page else {
        guard.policy.clear_chosen_page();
        guard.chosen_responder = None;
        return None;
    };
    if chosen_page.window().as_deref() != Some(window) || chosen_page.isHiddenOrHasHiddenAncestor()
    {
        guard.policy.clear_chosen_page();
        guard.chosen_responder = None;
        return None;
    }
    let responder = guard.chosen_responder.as_ref().and_then(Weak::load)?;
    if !in_page(&responder, &chosen_page) || !responder_in_window(&responder, window) {
        guard.chosen_responder = None;
        return None;
    }
    Some(responder)
}

fn restore_targets(
    guard: &mut WindowGuard,
    window: &NSWindow,
    rejecting_page: &NSView,
) -> (Option<Retained<NSResponder>>, Option<Retained<NSResponder>>) {
    let non_page = live_non_page(guard, window);
    if let Some(chosen) = chosen_live_responder(guard, window, rejecting_page) {
        (Some(chosen), non_page)
    } else {
        (non_page, None)
    }
}

/// Registers a mounted preview `WKWebView` so unsolicited page `focus()` calls cannot keep `firstResponder`.
pub(super) fn watch_preview(page: &NSView) {
    let Some(window) = page.window() else {
        return;
    };
    register_preview(&window, page);
}

fn register_preview(window: &NSWindow, page: &NSView) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let window_ptr = (&raw const *window) as usize;
    let page_ptr = view_id(page);
    let already_attached = WINDOWS.with(|windows| windows.borrow().contains_key(&window_ptr));
    if already_attached {
        WINDOWS.with(|windows| {
            let mut windows = windows.borrow_mut();
            if let Some(guard) = windows.get_mut(&window_ptr) {
                prune_pages(guard, window);
                guard.pages.retain(|known| {
                    known
                        .load()
                        .is_some_and(|loaded| view_id(&loaded) != page_ptr)
                });
                guard.pages.push(Weak::new(page));
                seed_non_page_if_missing(guard, window);
            }
        });
        return;
    }

    let observer = ResponderWatch::alloc(mtm).set_ivars(window_ptr);
    // SAFETY: `init` on a freshly allocated main-thread NSObject subclass.
    let observer: Retained<ResponderWatch> = unsafe { msg_send![super(observer), init] };
    // SAFETY: KVO on `NSWindow.firstResponder`; removed in `detach_window` on `NSWindowWillCloseNotification`.
    unsafe {
        let () = msg_send![
            window,
            addObserver: &*observer,
            forKeyPath: ns_string!("firstResponder"),
            options: 0usize,
            context: std::ptr::null_mut::<c_void>()
        ];
    }
    let window_obj: &AnyObject = unsafe { &*(&raw const *window).cast::<AnyObject>() };
    let close_block = RcBlock::new(move |_: NonNull<NSNotification>| {
        detach_window(window_ptr);
    });
    // SAFETY: posted on the main thread when this `window` closes; removes KVO before deallocation.
    let close_observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSWindowWillCloseNotification),
            Some(window_obj),
            None,
            &close_block,
        )
    };
    let mut guard = WindowGuard {
        window: Weak::new(window),
        observer,
        close_observer: Some(close_observer.into()),
        pages: vec![Weak::new(page)],
        last_non_page: None,
        chosen_responder: None,
        policy: Policy::default(),
        restoring: false,
    };
    seed_non_page_if_missing(&mut guard, window);
    WINDOWS.with(|windows| {
        windows.borrow_mut().insert(window_ptr, guard);
    });
}

fn seed_non_page_if_missing(guard: &mut WindowGuard, window: &NSWindow) {
    if let Some(current) = window.firstResponder()
        && !is_window_itself(&current, window)
        && matched_page(&guard.pages, &current).is_none()
    {
        guard.policy.seed_non_page(responder_id(&current));
        if guard.last_non_page.is_none() {
            guard.last_non_page = Some(Weak::from_retained(&current));
        }
    }
}

fn detach_window(window_ptr: usize) {
    let guard = WINDOWS.with(|windows| windows.borrow_mut().remove(&window_ptr));
    let Some(guard) = guard else {
        return;
    };
    if let Some(window) = guard.window.load() {
        // SAFETY: removes the KVO observation added in `register_preview` before `window` deallocates.
        unsafe {
            let () = msg_send![
                &*window,
                removeObserver: &*guard.observer,
                forKeyPath: ns_string!("firstResponder")
            ];
        }
    }
    if let Some(close_observer) = guard.close_observer {
        // SAFETY: removes the notification block token registered in `register_preview`.
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver(&close_observer);
        }
    }
}

fn restore_away_from_page(
    window: &NSWindow,
    page: &NSView,
    primary: Option<&NSResponder>,
    fallback: Option<&NSResponder>,
) -> bool {
    window.makeFirstResponder(primary);
    let in_preview = || window.firstResponder().is_some_and(|r| in_page(&r, page));
    if in_preview() && fallback.is_some() {
        window.makeFirstResponder(fallback);
    }
    if in_preview() {
        window.makeFirstResponder(None);
    }
    !in_preview()
}

fn responder_changed(window_ptr: usize) {
    let restoration = WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let guard = windows.get_mut(&window_ptr)?;
        if guard.restoring {
            return None;
        }
        let window = guard.window.load()?;
        prune_pages(guard, &window);
        let current = window.firstResponder()?;
        if let Some(page) = matched_page(&guard.pages, &current) {
            let page_id = view_id(&page);
            let own_focus = is_own_focus(window_ptr, page_id);
            let act_active = act_active_for(&window, &page);
            if !guard
                .policy
                .on_page_responder(window_ptr, page_id, own_focus, act_active)
            {
                if guard.policy.chosen_page == Some(page_id) && !own_focus {
                    guard.chosen_responder = Some(Weak::from_retained(&current));
                }
                return None;
            }
            guard.restoring = true;
            let (primary, fallback) = restore_targets(guard, &window, &page);
            return Some((window, page, primary, fallback));
        }
        if !is_window_itself(&current, &window) {
            guard.policy.on_non_page_responder(responder_id(&current));
            guard.last_non_page = Some(Weak::from_retained(&current));
            guard.chosen_responder = None;
        }
        None
    });
    if let Some((window, page, primary, fallback)) = restoration {
        let _ = restore_away_from_page(&window, &page, primary.as_deref(), fallback.as_deref());
        WINDOWS.with(|windows| {
            if let Some(guard) = windows.borrow_mut().get_mut(&window_ptr) {
                guard.restoring = false;
            }
        });
        if window.firstResponder().is_some_and(|r| in_page(&r, &page)) {
            let owned_window = window;
            let owned_page = page;
            crate::native_click::macos_after(std::time::Duration::ZERO, move || {
                let targets = WINDOWS.with(|windows| {
                    let mut windows = windows.borrow_mut();
                    let guard = windows.get_mut(&window_ptr)?;
                    prune_pages(guard, &owned_window);
                    if guard.policy.chosen_page == Some(view_id(&owned_page))
                        || act_active_for(&owned_window, &owned_page)
                    {
                        return None;
                    }
                    guard.restoring = true;
                    Some(restore_targets(guard, &owned_window, &owned_page))
                });
                if let Some((primary, fallback)) = targets {
                    if owned_window
                        .firstResponder()
                        .is_some_and(|r| in_page(&r, &owned_page))
                    {
                        let _ = restore_away_from_page(
                            &owned_window,
                            &owned_page,
                            primary.as_deref(),
                            fallback.as_deref(),
                        );
                    }
                    WINDOWS.with(|windows| {
                        if let Some(guard) = windows.borrow_mut().get_mut(&window_ptr) {
                            guard.restoring = false;
                        }
                    });
                }
            });
        }
    }
}

/// Begins preserving the responder of this live Tauri view's window before page preparation.
/// # Errors
/// Called without a mounted view or window, or `AppKit` has refused to relinquish temporary focus.
pub fn preserve_focus(pointer: *mut std::ffi::c_void) -> Result<(), String> {
    restore_focus();
    if SAVED.with(|saved| saved.borrow().is_some()) {
        return Err("Keyboard focus left the browser pane. Focus it and try again.".into());
    }
    // SAFETY: Tauri supplies its live WKWebView on the main thread. The snapshot keeps weak references.
    let page = unsafe { Retained::retain(pointer.cast::<NSView>()) }
        .ok_or("The browser view closed. Read the page again.")?;
    let window = page
        .window()
        .ok_or("The browser window closed. Open the browser pane and try again.")?;
    register_preview(&window, &page);
    let previous = window.firstResponder();
    let generation = GENERATION.with(|next| {
        let generation = next.get().wrapping_add(1);
        next.set(generation);
        generation
    });
    SAVED.with(|saved| {
        *saved.borrow_mut() = Some(Focus {
            generation,
            page: Weak::from_retained(&page),
            window: Weak::from_retained(&window),
            page_chosen: previous.as_ref().is_some_and(|r| in_page(r, &page)),
            previous: previous.as_ref().map(Weak::from_retained),
        });
    });
    Ok(())
}

type Temporary = (Retained<NSView>, Option<Retained<NSResponder>>);

fn temporary_focus(window: &NSWindow, saved: &Focus) -> Option<Temporary> {
    if saved.page_chosen || saved.window.load().as_deref() != Some(window) {
        return None;
    }
    let page = saved.page.load()?;
    let current = window.firstResponder()?;
    in_page(&current, &page).then(|| (page, saved.previous.as_ref().and_then(Weak::load)))
}

fn restore_saved_temporary(window: &NSWindow, (page, previous): Temporary) -> bool {
    let window_ptr = (&raw const *window) as usize;
    let fallback = WINDOWS.with(|windows| {
        windows
            .borrow()
            .get(&window_ptr)
            .and_then(|guard| live_non_page(guard, window))
    });
    let primary = previous.filter(|r| responder_in_window(r, window));
    restore_away_from_page(window, &page, primary.as_deref(), fallback.as_deref())
}

/// Returns the window to the saved responder when the act ends or is cancelled.
pub fn restore_focus() {
    let saved = SAVED.with(|slot| slot.borrow_mut().take());
    if let Some(saved) = saved
        && let Some(window) = saved.window.load()
        && let Some(temporary) = temporary_focus(&window, &saved)
        && !restore_saved_temporary(&window, temporary)
    {
        // Keep intercepting keys until AppKit lets a deliberate focus change take effect.
        SAVED.with(|slot| *slot.borrow_mut() = Some(saved));
    }
}

/// An ordinary physical key should follow the person's focus, even during asynchronous page preparation.
/// Returns false only if `AppKit` left the temporary page responder in place after both restoration attempts.
pub(super) fn before_key(window: &NSWindow) -> bool {
    let window_ptr = (&raw const *window) as usize;
    let current = window.firstResponder();
    let in_any_watched_page = current.as_deref().is_some_and(|responder| {
        WINDOWS.with(|windows| {
            windows
                .borrow()
                .get(&window_ptr)
                .is_some_and(|guard| matched_page(&guard.pages, responder).is_some())
        })
    });
    let temporary = SAVED.with(|slot| {
        let mut slot = slot.borrow_mut();
        let saved = slot
            .as_mut()
            .filter(|s| s.window.load().as_deref() == Some(window))?;
        let page = saved.page.load()?;
        if let Some(current) = current.as_ref()
            && !in_page(current, &page)
            && !in_any_watched_page
            && !is_window_itself(current, window)
        {
            saved.previous = Some(Weak::from_retained(current));
            saved.page_chosen = false;
        }
        temporary_focus(window, saved)
    });
    if let Some(temporary) = temporary {
        return restore_saved_temporary(window, temporary);
    }
    let fallback = WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let guard = windows.get_mut(&window_ptr)?;
        prune_pages(guard, window);
        let current = current.as_deref()?;
        let page = matched_page(&guard.pages, current)?;
        let page_id = view_id(&page);
        let own_focus = is_own_focus(window_ptr, page_id);
        let act_active = act_active_for(window, &page);
        guard
            .policy
            .on_page_responder(window_ptr, page_id, own_focus, act_active)
            .then(|| {
                let (primary, fallback) = restore_targets(guard, window, &page);
                (page, primary, fallback)
            })
    });
    if let Some((page, primary, fallback)) = fallback {
        return restore_away_from_page(window, &page, primary.as_deref(), fallback.as_deref());
    }
    true
}

/// Called for a person's mouse press that the page-input block let through.
pub(super) fn person_pressed(window: &NSWindow, at: NSPoint) {
    let window_ptr = (&raw const *window) as usize;
    WINDOWS.with(|windows| {
        if let Some(guard) = windows.borrow_mut().get_mut(&window_ptr) {
            prune_pages(guard, window);
            let hit = guard
                .pages
                .iter()
                .filter_map(Weak::load)
                .find(|page| hit_in_page(window, at, page));
            guard.policy.on_person_pressed(hit.as_deref().map(view_id));
            guard.chosen_responder = hit.and_then(|page| {
                window
                    .firstResponder()
                    .filter(|current| in_page(current, &page))
                    .map(|current| Weak::from_retained(&current))
            });
        }
    });
    let capture = SAVED.with(|slot| {
        let mut slot = slot.borrow_mut();
        let saved = slot.as_mut()?;
        let owned_window = saved.window.load().filter(|w| &**w == window)?;
        let page = saved.page.load()?;
        if hit_in_page(window, at, &page) {
            saved.page_chosen = true;
            return None;
        }
        Some((
            owned_window,
            saved.generation,
            temporary_focus(window, saved),
        ))
    });
    if let Some((window, generation, temporary)) = capture {
        if let Some(temporary) = temporary {
            let _ = restore_saved_temporary(&window, temporary);
        }
        remember_after_dispatch(window, generation, false);
    }
}

/// Lets a real Tab move focus in its usual order after [`before_key`] has returned it to the person.
pub(super) fn person_tabbed(window: &NSWindow, backward: bool, allow_traversal: bool) {
    let window_ptr = (&raw const *window) as usize;
    let tab_generation = TAB_GENERATION.with(|next| {
        let generation = next.get().wrapping_add(1);
        next.set(generation);
        generation
    });
    let mut tab_target_page = None;
    let has_guard = WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let Some(guard) = windows.get_mut(&window_ptr) else {
            return false;
        };
        prune_pages(guard, window);
        let initiating = window.firstResponder();
        let destination = allow_traversal
            .then(|| native_tab_destination(window, initiating.as_deref(), backward))
            .flatten();
        let destination_page = destination
            .as_deref()
            .and_then(|dest| matched_page(&guard.pages, dest))
            .map(|page| view_id(&page));
        tab_target_page = destination_page;
        let target = destination_page.map(|destination_page| TabTarget {
            generation: tab_generation,
            window: window_ptr,
            initiating_responder: initiating.as_deref().map(responder_id),
            destination_page,
        });
        guard.policy.on_tab_start(target);
        true
    });
    if has_guard {
        let owned_window = unsafe { Retained::retain((&raw const *window).cast_mut()) };
        if let Some(owned_window) = owned_window {
            crate::native_click::macos_after(std::time::Duration::ZERO, move || {
                let restore_racing = WINDOWS.with(|windows| {
                    let mut windows = windows.borrow_mut();
                    let guard = windows.get_mut(&window_ptr)?;
                    prune_pages(guard, &owned_window);
                    let current = owned_window.firstResponder();
                    let page = current
                        .as_deref()
                        .and_then(|r| matched_page(&guard.pages, r));
                    let non_page = current
                        .as_deref()
                        .filter(|r| page.is_none() && !is_window_itself(r, &owned_window));
                    guard.policy.on_tab_end(
                        tab_generation,
                        window_ptr,
                        page.as_deref().map(view_id),
                        non_page.map(responder_id),
                    );
                    if let Some(non_page) = non_page {
                        guard.last_non_page = Some(Weak::new(non_page));
                        guard.chosen_responder = None;
                        return None;
                    }
                    if let Some(ref page) = page
                        && guard.policy.chosen_page == Some(view_id(page))
                    {
                        guard.chosen_responder = current.as_ref().map(Weak::from_retained);
                        return None;
                    }
                    if guard.policy.chosen_page.is_none() {
                        guard.chosen_responder = None;
                    }
                    page.filter(|p| guard.policy.chosen_page != Some(view_id(p)))
                        .map(|p| {
                            let (primary, fallback) = restore_targets(guard, &owned_window, &p);
                            (p, primary, fallback)
                        })
                });
                if let Some((page, primary, fallback)) = restore_racing {
                    let _ = restore_away_from_page(
                        &owned_window,
                        &page,
                        primary.as_deref(),
                        fallback.as_deref(),
                    );
                }
            });
        }
    }
    let capture = SAVED.with(|slot| {
        let slot = slot.borrow();
        let saved = slot.as_ref()?;
        let owned_window = saved.window.load().filter(|w| &**w == window)?;
        let allow_saved_page = saved
            .page
            .load()
            .is_some_and(|page| tab_target_page == Some(view_id(&page)));
        Some((owned_window, saved.generation, allow_saved_page))
    });
    if let Some((window, generation, allow_saved_page)) = capture {
        remember_after_dispatch(window, generation, allow_saved_page);
    }
}

fn remember_after_dispatch(window: Retained<NSWindow>, generation: u64, allow_page: bool) {
    // Let normal event dispatch select its own responder first.
    crate::native_click::macos_after(std::time::Duration::ZERO, move || {
        SAVED.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(saved) = slot.as_mut().filter(|saved| saved.generation == generation) else {
                return;
            };
            let Some(page) = saved.page.load() else {
                return;
            };
            let previous = window.firstResponder();
            let page_focused = previous.as_ref().is_some_and(|r| in_page(r, &page));
            if allow_page || !page_focused {
                saved.previous = previous.as_ref().map(Weak::from_retained);
                saved.page_chosen = page_focused;
            }
        });
    });
}
