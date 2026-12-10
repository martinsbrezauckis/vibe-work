//! Native full-screen geometry regression. Called by cargo test on an isolated Xvfb display.
//! Uses `WebKitGTK` in the production preview layout; no page or window-manager mocks.

use super::*;

#[test]
#[ignore = "requires an isolated display: xvfb-run cargo test -p vw-webview full_screen_fills -- --ignored"]
fn full_screen_fills_the_layer_and_restores_the_panel() {
    gtk::init().unwrap();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_default_size(900, 600);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let main = webkit2gtk::WebView::new();
    let page = webkit2gtk::WebView::new();
    vbox.pack_start(&main, true, true, 0);
    vbox.pack_start(&page, true, true, 0);
    window.add(&vbox);
    window.show_all();
    show_at(&page, (120, 60, 400, 240)).unwrap();
    while gtk::events_pending() {
        gtk::main_iteration_do(false);
    }
    let layer = page.parent().unwrap().downcast::<gtk::Fixed>().unwrap();
    page_full_screen(&page, true);
    allocate_exact(&layer, page.upcast_ref());
    let a = page.allocation();
    let bounds = layer.allocation();
    assert_eq!(
        (a.x(), a.y(), a.width(), a.height()),
        (bounds.x(), bounds.y(), bounds.width(), bounds.height()),
        "the person's full-screen page must fill the window, without the normal app panels"
    );
    // App ResizeObserver updates must not put the page back into a panel during full screen.
    show_at(&page, (100, 50, 450, 270)).unwrap();
    assert_eq!(page.allocation().width(), layer.allocation().width());
    page_full_screen(&page, false);
    let a = page.allocation();
    assert_eq!(
        (a.x(), a.y(), a.width(), a.height()),
        (bounds.x() + 100, bounds.y() + 50, 450, 270)
    );
    window.close();
}

#[test]
#[ignore = "requires an isolated display: xvfb-run cargo test -p vw-webview tauris_webview_container -- --ignored"]
fn tauris_webview_container_is_the_preview_layer_inside_the_overlay() {
    gtk::init().unwrap();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_default_size(900, 600);
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    // What tauri-runtime-wry 2.13 builds: one GtkFixed in the window's box that holds every webview of the window.
    let container = gtk::Fixed::new();
    let main = webkit2gtk::WebView::new();
    let page = webkit2gtk::WebView::new();
    main.set_size_request(900, 600);
    container.put(&main, 0, 0);
    container.put(&page, 0, 0);
    vbox.pack_start(&container, true, true, 0);
    window.add(&vbox);
    window.show_all();

    prepare(&main).unwrap();
    // The container is the preview layer and sits in the preview overlay, in its own place in the box.
    assert_eq!(container.widget_name(), LAYER_NAME);
    let overlay = container
        .parent()
        .unwrap()
        .downcast::<gtk::Overlay>()
        .unwrap();
    assert_eq!(overlay.widget_name(), OVERLAY_NAME);
    assert_eq!(vbox.children().len(), 1);
    prepare(&main).unwrap();
    assert_eq!(
        container.parent().unwrap(),
        overlay.clone().upcast::<gtk::Widget>()
    );

    show_at(&page, (120, 60, 400, 240)).unwrap();
    while gtk::events_pending() {
        gtk::main_iteration_do(false);
    }
    assert_eq!(
        page.parent().unwrap(),
        container.clone().upcast::<gtk::Widget>()
    );
    assert_eq!(
        (container.child_x(&page), container.child_y(&page)),
        (120, 60)
    );
    let a = page.allocation();
    let bounds = container.allocation();
    assert_eq!(
        (
            a.x() - bounds.x(),
            a.y() - bounds.y(),
            a.width(),
            a.height()
        ),
        (120, 60, 400, 240),
        "the preview sits at its own bounds above the main webview"
    );
    let m = main.allocation();
    assert_eq!(
        (m.width(), m.height()),
        (900, 600),
        "the main webview keeps its own size"
    );
    // Moves and parks go through the same layer.
    show_at(&page, (10, 20, 300, 200)).unwrap();
    park(&page, 640, 480).unwrap();
    assert_eq!(page.size_request(), (640, 480));
    assert!(page.style_context().has_class("vw-preview"));
    assert!(!main.style_context().has_class("vw-preview"));
    window.close();
}

#[test]
#[ignore = "requires an isolated display: xvfb-run cargo test -p vw-webview a_fixed_layer_of_another_name -- --ignored"]
fn a_fixed_layer_of_another_name_is_refused() {
    gtk::init().unwrap();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    let foreign = gtk::Fixed::new();
    foreign.set_widget_name("somebody-elses-layer");
    let page = webkit2gtk::WebView::new();
    foreign.put(&page, 0, 0);
    window.add(&foreign);
    window.show_all();
    let error = place(&page, (0, 0, 100, 100)).unwrap_err();
    assert!(error.contains("did not create"), "{error}");
    window.close();
}

#[test]
#[ignore = "requires an isolated display: xvfb-run cargo test -p vw-webview an_unnamed_foreign_fixed -- --ignored"]
fn an_unnamed_foreign_fixed_is_refused() {
    gtk::init().unwrap();
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    let foreign = gtk::Fixed::new();
    let page = webkit2gtk::WebView::new();
    foreign.put(&page, 0, 0);
    window.add(&foreign);
    window.show_all();

    let error = place(&page, (0, 0, 100, 100)).unwrap_err();
    assert!(error.contains("did not create"), "{error}");
    assert_eq!(foreign.widget_name().as_str(), foreign.type_().name());
    window.close();
}
