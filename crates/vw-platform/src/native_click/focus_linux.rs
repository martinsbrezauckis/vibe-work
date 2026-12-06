//! Preserves the person's GTK focus throughout a checked keyboard action, including page preparation.
//! Called by the engine before the action and by native input while the target widget has temporary focus.
use std::cell::RefCell;

use gdk::prelude::*;
use gtk::prelude::*;

struct Focus {
    window: glib::WeakRef<gtk::Window>,
    page: glib::WeakRef<gtk::Widget>,
    previous: Option<glib::WeakRef<gtk::Widget>>,
    page_chosen: bool,
    handlers: [glib::SignalHandlerId; 4],
}

thread_local! {
    static SAVED: RefCell<Option<Focus>> = const { RefCell::new(None) };
}

fn in_page(widget: &gtk::Widget, page: &gtk::Widget) -> bool {
    widget == page || widget.is_ancestor(page)
}

/// Begins preserving the focus widget of this preview's window, before any preparation runs in `WebKit`.
/// # Errors
/// No app window, or temporary focus from an earlier action could not be restored.
pub fn preserve_focus(view: &webkit2gtk::WebView) -> Result<(), String> {
    restore_focus();
    if SAVED.with(|saved| saved.borrow().is_some()) {
        return Err(
            "The browser pane could not take keyboard focus. Focus it and try again.".into(),
        );
    }
    let page: &gtk::Widget = view.upcast_ref();
    let window = page
        .toplevel()
        .and_then(|top| top.downcast::<gtk::Window>().ok())
        .ok_or("Native keyboard has no app window. Open the browser pane and try again.")?;
    let previous = window.focused_widget();
    let handlers = [
        window.connect_set_focus(|_, widget| {
            if !super::person::is_own_input() {
                remember(widget, false);
            }
        }),
        window.connect_key_press_event(|window, _| before_key(window)),
        window.connect_key_release_event(|window, _| before_key(window)),
        window.connect_event_after(|window, event| {
            if !super::person::is_own_input()
                && event.event_type() == gdk::EventType::KeyPress
                && event.keyval().is_some_and(|key| {
                    key == *gdk::keys::constants::Tab || key == *gdk::keys::constants::ISO_Left_Tab
                })
            {
                remember(window.focused_widget().as_ref(), true);
            }
        }),
    ];
    SAVED.with(|saved| {
        *saved.borrow_mut() = Some(Focus {
            window: window.downgrade(),
            page: page.downgrade(),
            page_chosen: previous
                .as_ref()
                .is_some_and(|widget| in_page(widget, page)),
            previous: previous.as_ref().map(gtk::Widget::downgrade),
            handlers,
        });
    });
    Ok(())
}

fn remember(widget: Option<&gtk::Widget>, allow_page: bool) {
    SAVED.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some((saved, widget)) = slot.as_mut().zip(widget) else {
            return;
        };
        let Some(page) = saved.page.upgrade() else {
            return;
        };
        let page_focused = in_page(widget, &page);
        if allow_page || !page_focused {
            saved.previous = Some(widget.downgrade());
            saved.page_chosen = page_focused;
        }
    });
}

/// A real click accepted by the page-input watch is the person's choice of focus.
pub(super) fn person_pressed(view: &webkit2gtk::WebView) {
    let page: &gtk::Widget = view.upcast_ref();
    SAVED.with(|slot| {
        if let Some(saved) = slot.borrow_mut().as_mut()
            && saved.page.upgrade().as_ref() == Some(page)
        {
            saved.page_chosen = true;
        }
    });
}

type Temporary = (gtk::Widget, Option<gtk::Widget>);

fn temporary_focus(window: &gtk::Window, saved: &Focus) -> Option<Temporary> {
    if saved.page_chosen || saved.window.upgrade().as_ref() != Some(window) {
        return None;
    }
    let page = saved.page.upgrade()?;
    let current = window.focused_widget()?;
    in_page(&current, &page).then(|| {
        (
            page,
            saved.previous.as_ref().and_then(glib::WeakRef::upgrade),
        )
    })
}

fn restore(window: &gtk::Window, (page, previous): Temporary) -> bool {
    let previous = previous.filter(|widget| widget.is_ancestor(window));
    window.set_focus(previous.as_ref());
    let in_preview = || {
        window
            .focused_widget()
            .is_some_and(|widget| in_page(&widget, &page))
    };
    if in_preview() {
        window.set_focus(None::<&gtk::Widget>);
    }
    !in_preview()
}

fn before_key(window: &gtk::Window) -> glib::Propagation {
    if super::person::is_own_input() {
        return glib::Propagation::Proceed;
    }
    let temporary = SAVED.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|saved| temporary_focus(window, saved))
    });
    // GTK's default window handler routes the event through whichever widget now holds focus.
    glib::Propagation::from(temporary.is_some_and(|temporary| !restore(window, temporary)))
}

/// Returns the window to the saved widget and removes the event handlers for the finished action.
pub fn restore_focus() {
    let saved = SAVED.with(|slot| slot.borrow_mut().take());
    if let Some(saved) = saved
        && let Some(window) = saved.window.upgrade()
    {
        if temporary_focus(&window, &saved).is_some_and(|temporary| !restore(&window, temporary)) {
            // Keep protecting physical keys if the widget momentarily refuses to relinquish focus.
            SAVED.with(|slot| *slot.borrow_mut() = Some(saved));
        } else {
            for handler in saved.handlers {
                window.disconnect(handler);
            }
        }
    }
}
