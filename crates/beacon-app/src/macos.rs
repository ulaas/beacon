//! The terminal window on macOS keeps the system's own close, minimise
//! and zoom buttons. Its title bar is see-through and its content fills
//! the whole window, so Beacon draws its own bar under them; the buttons
//! are then moved to the middle of that bar, which is taller than the
//! system's. AppKit puts them back whenever it lays the title bar out
//! again, such as on a resize, so this is done again each time.

use objc2_app_kit::{NSView, NSWindow, NSWindowButton, NSWindowStyleMask};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Where the first button starts and how far apart they are, in points:
/// those of a window with a toolbar.
const LEFT: f64 = 13.0;
const SPACING: f64 = 20.0;

/// The width Beacon's title bar leaves free at its left for the buttons.
pub const BUTTONS_WIDTH: f32 = 78.0;

fn ns_window(window: &winit::window::Window) -> Option<objc2::rc::Retained<NSWindow>> {
    let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: winit's handle points at the window's live content view, and
    // winit calls into Beacon on the main thread, where AppKit is used.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    view.window()
}

/// Put the buttons in the middle of a title bar `bar` points high.
pub fn place_window_buttons(window: &winit::window::Window, bar: f64, focus_mode: bool) {
    let Some(w) = ns_window(window) else { return };
    // In full screen the system shows its own title bar over the content.
    if w.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let Some(close) = w.standardWindowButton(NSWindowButton::CloseButton) else { return };
    // The buttons sit in the title bar view, in a container as high as the
    // title bar: make that as high as Beacon's, at the top of the window.
    // SAFETY: plain reads of the view tree, on the main thread.
    let Some(container) = (unsafe { close.superview().and_then(|bar_view| bar_view.superview()) }) else { return };
    container.setHidden(focus_mode);
    if focus_mode {
        return;
    }
    let mut frame = container.frame();
    frame.size.height = bar;
    frame.origin.y = w.frame().size.height - bar;
    container.setFrame(frame);
    let height = close.frame().size.height;
    for (i, kind) in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton].into_iter().enumerate() {
        if let Some(button) = w.standardWindowButton(kind) {
            let mut origin = button.frame().origin;
            origin.x = LEFT + i as f64 * SPACING;
            origin.y = ((bar - height) / 2.0).round();
            button.setFrameOrigin(origin);
        }
    }
}
