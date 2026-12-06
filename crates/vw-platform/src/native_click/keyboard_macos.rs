//! `AppKit` keyboard/text input delivered only to the checked `WKWebView`'s own content responder.
//! Called on the main thread after isolated document and permission validation; never posts global events.
use super::Keyboard;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSView};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSProcessInfo, NSRange, NSString};
use objc2_web_kit::WKWebView;
use std::sync::atomic::{AtomicBool, Ordering};

/// Sends one bounded keyboard operation to this native view.
/// # Errors
/// [`super::super::NOT_IN_FRONT`] for an inactive app or a hidden or non-key window; refuses unavailable views.
pub fn send(
    pointer: *mut std::ffi::c_void,
    point: (f64, f64),
    input: &Keyboard,
    sent: &AtomicBool,
) -> Result<(), String> {
    let main =
        MainThreadMarker::new().ok_or("Native keyboard requires the UI thread. Try again.")?;
    // SAFETY: Tauri supplies this live WKWebView in its main-thread callback; retained for this dispatch.
    let view = unsafe { Retained::retain(pointer.cast::<WKWebView>()) }
        .ok_or("The browser view closed. Read the page again.")?;
    let base: &NSView = &view;
    let window = base
        .window()
        .ok_or("The browser window closed. Open the browser pane and try again.")?;
    let shown = window.isVisible() && !base.isHiddenOrHasHiddenAncestor();
    let kind = match input {
        Keyboard::Text(_) => super::super::InputKind::Text,
        Keyboard::Key(..) => super::super::InputKind::Key,
    };
    // Only the WINDOW hidden or minimized counts as "Vibe Work is hidden": a hidden pane in a visible window keeps the
    // not-in-front answer, so the person typing in the composer never has their focus moved into the page.
    super::super::require_front_for(
        kind,
        shown,
        !window.isVisible() || window.isMiniaturized(),
        NSApplication::sharedApplication(main).isActive() && window.isKeyWindow(),
    )?;
    super::super::macos::refuse_open_menu()?;
    // Hidden input the person allowed: the window has no pixels to hit-test, so the point checks are skipped and the
    // input goes to the page's own focused editor through the content responder.
    if shown {
        check_point(base, &window, point)?;
    }
    // A shown WKWebView accepts insertText on the view itself. Keys still need an AppKit responder;
    // keep any focus transfer for them synchronous, like the existing hidden-window route.
    super::super::focus_macos::own_focus(&window, base, || -> Result<(), String> {
        let restore = (!shown || matches!(input, Keyboard::Key(..))).then(|| RestoreResponder {
            window: window.clone(),
            previous: window.firstResponder(),
        });
        let responder =
            if restore.is_some() {
                window.makeFirstResponder(Some(base));
                Some(window.firstResponder().ok_or(
                    "The browser has no keyboard responder. Focus the pane and try again.",
                )?)
            } else {
                None
            };
        let target = if let Some(responder) = &responder {
            responder
                .downcast_ref::<NSView>()
                .filter(|target| std::ptr::eq(*target, base) || target.isDescendantOf(base))
                .ok_or("Keyboard focus left the browser pane. Focus it and try again.")?
        } else {
            base
        };
        match input {
            Keyboard::Text(text) => {
                // SAFETY: respondsToSelector checks the public NSTextInputClient entry on this live content responder.
                if !target.respondsToSelector(sel!(insertText:replacementRange:)) {
                    return Err("This browser responder cannot accept native text. Choose an editable field and try again.".into());
                }
                let string = NSString::from_str(text);
                sent.store(true, Ordering::Release);
                // SAFETY: the selected public NSTextInputClient method takes NSString and NSRange. NSNotFound uses the current selection.
                unsafe {
                    let _: () = msg_send![target, insertText: &*string, replacementRange: NSRange::new(isize::MAX.cast_unsigned(), 0)];
                }
            }
            Keyboard::Key(name, bits) => {
                let (characters, code) = characters(name);
                let characters = NSString::from_str(&characters);
                let flags = [
                    (1, NSEventModifierFlags::Option),
                    (2, NSEventModifierFlags::Control),
                    (4, NSEventModifierFlags::Command),
                    (8, NSEventModifierFlags::Shift),
                ]
                .into_iter()
                .filter(|(bit, _)| bits & bit != 0)
                .fold(NSEventModifierFlags::empty(), |flags, (_, bit)| flags | bit);
                let event = |kind| {
                    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                    kind, NSPoint::new(0.0, 0.0), flags, NSProcessInfo::processInfo().systemUptime(), window.windowNumber(), None, &characters, &characters, false, code)
                    .ok_or("AppKit could not create the page key. Try again.")
                };
                let down = event(NSEventType::KeyDown)?;
                let up = event(NSEventType::KeyUp)?;
                sent.store(true, Ordering::Release);
                target.keyDown(&down);
                target.keyUp(&up);
            }
        }
        Ok(())
    })
}
/// Gives the window its first responder back after a synchronous dispatch.
struct RestoreResponder {
    window: Retained<objc2_app_kit::NSWindow>,
    previous: Option<Retained<objc2_app_kit::NSResponder>>,
}
impl Drop for RestoreResponder {
    fn drop(&mut self) {
        self.window.makeFirstResponder(self.previous.as_deref());
    }
}

/// The visible window's checks: geometry inside the view and no other native view over the point.
fn check_point(
    base: &NSView,
    window: &objc2_app_kit::NSWindow,
    point: (f64, f64),
) -> Result<(), String> {
    let bounds = base.bounds();
    if !(0.0..1.0).contains(&point.0)
        || !(0.0..1.0).contains(&point.1)
        || bounds.size.width < 1.0
        || bounds.size.height < 1.0
    {
        return Err("The browser's native geometry changed. Read the page and try again.".into());
    }
    let local = NSPoint::new(
        bounds.origin.x + bounds.size.width * point.0,
        bounds.origin.y
            + bounds.size.height
                * if base.isFlipped() {
                    point.1
                } else {
                    1.0 - point.1
                },
    );
    let position = base.convertPoint_toView(local, None);
    let content = window
        .contentView()
        .ok_or("The browser's native content view closed. Open the pane and try again.")?;
    // SAFETY: both views are retained on the main thread through this synchronous hit test.
    let parent = unsafe { content.superview() };
    let at = parent.as_ref().map_or(position, |parent| {
        parent.convertPoint_fromView(position, None)
    });
    if !content
        .hitTest(at)
        .is_some_and(|hit| std::ptr::eq(&raw const *hit, base) || hit.isDescendantOf(base))
    {
        return Err(
            "Another native view covers the browser target. Show the browser pane and try again."
                .into(),
        );
    }
    Ok(())
}
fn characters(name: &str) -> (String, u16) {
    let (character, code) = match name {
        "Backspace" => ('\u{7f}', 51),
        "Tab" => ('\t', 48),
        "Enter" => ('\r', 36),
        "Escape" => ('\u{1b}', 53),
        "Space" => (' ', 49),
        "ArrowUp" => ('\u{f700}', 126),
        "ArrowDown" => ('\u{f701}', 125),
        "ArrowLeft" => ('\u{f702}', 123),
        "ArrowRight" => ('\u{f703}', 124),
        // No key position, never the "a" key's or the Help key's (see `key_positions`): code "Unidentified".
        "Insert" => ('\u{f727}', crate::key_positions::NO_KEY_POSITION),
        "Delete" => ('\u{f728}', 117),
        "Home" => ('\u{f729}', 115),
        "End" => ('\u{f72b}', 119),
        "PageUp" => ('\u{f72c}', 116),
        "PageDown" => ('\u{f72d}', 121),
        "Shift" => ('\0', 56),
        "Control" => ('\0', 59),
        "Alt" => ('\0', 58),
        "Meta" => ('\0', 55),
        // A letter or digit has its US key (code "KeyQ", also for Command+C and the other editing shortcuts); any
        // other character has none (code "Unidentified").
        _ => {
            return (
                name.to_owned(),
                crate::key_positions::typed_character_key(name),
            );
        }
    };
    (character.to_string(), code)
}

#[cfg(test)]
mod tests {
    use super::characters;
    use crate::key_positions::NO_KEY_POSITION;
    // PREDICT (before the fix): fails. Insert and every typed character were sent as virtual key 0, so the page saw
    // code "KeyA" for Insert, "q" and ",".
    #[test]
    fn insert_and_typed_characters_carry_a_true_code() {
        assert_eq!(
            characters("Insert"),
            ("\u{f727}".to_owned(), NO_KEY_POSITION)
        );
        assert_eq!(characters("q"), ("q".to_owned(), 12));
        assert_eq!(characters("7"), ("7".to_owned(), 26));
        assert_eq!(characters(","), (",".to_owned(), NO_KEY_POSITION));
        assert_eq!(characters("ā"), ("ā".to_owned(), NO_KEY_POSITION));
        // The editing shortcuts keep their keys.
        for (key, code) in [("a", 0), ("c", 8), ("x", 7), ("v", 9), ("z", 6), ("y", 16)] {
            assert_eq!(characters(key).1, code, "{key}");
        }
    }
}
