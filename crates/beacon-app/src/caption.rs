//! The parts of a borderless window that Beacon draws as its title bar
//! and its edges, told to Windows as such.
//!
//! Windows asks a window what lies under the pointer (`WM_NCHITTEST`)
//! before anything is clicked. Answering "the title bar" or "the left
//! edge" there lets the system itself move and resize the window, as it
//! does any other: a double click maximises it, dragging it to the top of
//! the screen snaps it, and the menu of a right click is the system's.
//!
//! Starting a move from a click instead, once the click has arrived,
//! comes too late when the click is short: the button is up before the
//! move begins, and the window is left in the move the keyboard does,
//! where every key that is not an arrow plays the system's error sound.
//!
//! The question is asked inside the system's own handling of messages,
//! where the window's state cannot be reached, so each window keeps what
//! its last frame showed in a `Regions`, which the answer is read from.

use std::sync::{Arc, Mutex};

use beacon_ui::Rect;
use winit::window::{ResizeDirection, Window};

/// What lies under a point of a window, for the system. Only Windows
/// asks.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// Beacon's own: a click there is Beacon's to answer.
    Client,
    /// The title bar: the window moves from there.
    Caption,
    /// An edge or corner: the window is resized from there.
    Edge(ResizeDirection),
}

/// Where a window's title bar and edges are, in pixels from its top left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Regions {
    /// How wide the edges are that resize the window.
    pub border: f32,
    /// Where the window is moved from.
    pub caption: Vec<Rect>,
    /// What is drawn over the title bar and answers a click itself.
    pub above: Vec<Rect>,
}

impl Regions {
    /// What is at `(x, y)` in a window `size` pixels large.
    #[cfg(any(windows, test))]
    pub fn hit(&self, x: f32, y: f32, size: (f32, f32), maximized: bool) -> Hit {
        if let Some(dir) = edge_at((x, y), size, self.border).filter(|_| !maximized) {
            Hit::Edge(dir)
        } else if self.caption.iter().any(|r| r.contains(x, y)) && !self.above.iter().any(|r| r.contains(x, y)) {
            Hit::Caption
        } else {
            Hit::Client
        }
    }
}

/// Which edge or corner of a window `size` pixels large `pos` is on, for
/// edges `border` pixels wide.
pub fn edge_at(pos: (f32, f32), size: (f32, f32), border: f32) -> Option<ResizeDirection> {
    let (left, right) = (pos.0 < border, pos.0 >= size.0 - border);
    let (top, bottom) = (pos.1 < border, pos.1 >= size.1 - border);
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (_, true, true, _) => ResizeDirection::NorthEast,
        (true, _, _, true) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::West,
        (_, true, ..) => ResizeDirection::East,
        (_, _, true, _) => ResizeDirection::North,
        (_, _, _, true) => ResizeDirection::South,
        _ => return None,
    })
}

/// Have the system ask `window` where its title bar and edges are, and
/// answer from what is returned, which the window keeps up to date.
/// Elsewhere it is kept, and not asked.
pub fn install(window: &Window) -> Arc<Mutex<Regions>> {
    let regions = Arc::new(Mutex::new(Regions::default()));
    #[cfg(windows)]
    windows::install(window, regions.clone());
    #[cfg(not(windows))]
    let _ = window;
    regions
}

/// Keep `now` as what the system is told, from the next question on.
pub fn update(regions: &Mutex<Regions>, now: Regions) {
    let mut kept = regions.lock().unwrap_or_else(|e| e.into_inner());
    if *kept != now {
        *kept = now;
    }
}

#[cfg(windows)]
mod windows {
    use super::{Hit, Regions};
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetClientRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed, RegisterWindowMessageW, WM_NCDESTROY, WM_NCHITTEST};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::{ResizeDirection, Window};

    /// Tells this hook from any other on the window.
    const ID: usize = 0x4245_4143; // "BEAC"

    pub fn install(window: &Window, regions: Arc<Mutex<Regions>>) {
        let Ok(handle) = window.window_handle() else { return };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
        let hwnd = handle.hwnd.get() as HWND;
        // The window holds one reference, given back when it is destroyed.
        let data = Arc::into_raw(regions) as usize;
        if unsafe { SetWindowSubclass(hwnd, Some(hook), ID, data) } == 0 {
            drop(unsafe { Arc::from_raw(data as *const Mutex<Regions>) });
        }
    }

    /// The message a taskbar sends every window when it has started.
    fn taskbar_created() -> u32 {
        static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")) })
    }

    unsafe extern "system" fn hook(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, data: usize) -> LRESULT {
        match msg {
            WM_NCHITTEST => {
                // What the system finds itself, such as the shadow around
                // the window, stands; only Beacon's own area is asked about.
                let found = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
                if found != HTCLIENT as LRESULT {
                    return found;
                }
                let mut at = POINT { x: (lparam & 0xffff) as i16 as i32, y: ((lparam >> 16) & 0xffff) as i16 as i32 };
                let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                if unsafe { ScreenToClient(hwnd, &mut at) } == 0 || unsafe { GetClientRect(hwnd, &mut client) } == 0 {
                    return found;
                }
                let regions = unsafe { &*(data as *const Mutex<Regions>) };
                let regions = regions.lock().unwrap_or_else(|e| e.into_inner());
                let maximized = unsafe { IsZoomed(hwnd) } != 0;
                let code = match regions.hit(at.x as f32, at.y as f32, (client.right as f32, client.bottom as f32), maximized) {
                    Hit::Client => HTCLIENT,
                    Hit::Caption => HTCAPTION,
                    Hit::Edge(dir) => match dir {
                        ResizeDirection::East => HTRIGHT,
                        ResizeDirection::North => HTTOP,
                        ResizeDirection::NorthEast => HTTOPRIGHT,
                        ResizeDirection::NorthWest => HTTOPLEFT,
                        ResizeDirection::South => HTBOTTOM,
                        ResizeDirection::SouthEast => HTBOTTOMRIGHT,
                        ResizeDirection::SouthWest => HTBOTTOMLEFT,
                        ResizeDirection::West => HTLEFT,
                    },
                };
                code as LRESULT
            }
            WM_NCDESTROY => {
                unsafe { RemoveWindowSubclass(hwnd, Some(hook), ID) };
                drop(unsafe { Arc::from_raw(data as *const Mutex<Regions>) });
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            // Kept from winit 0.30, which holds the window's state while it
            // tells the taskbar whether to show the window, and waits for
            // the answer. Any message that comes in meanwhile, such as a
            // window manager's that moves the window, wants that state too,
            // and the window waits for itself for good. Nothing is lost: a
            // taskbar finds the windows that are there by itself, and
            // Beacon hides none from it. (winit's next version lets go of
            // the state first; this can go when Beacon is on it.)
            _ if msg != 0 && msg == taskbar_created() => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn the_title_bar_moves_the_window_but_not_what_is_drawn_over_it() {
        let r = Regions { border: 6.0, caption: vec![rect(200.0, 0.0, 400.0, 40.0)], above: vec![rect(300.0, 5.0, 30.0, 30.0)] };
        let size = (1000.0, 700.0);
        assert_eq!(r.hit(250.0, 20.0, size, false), Hit::Caption);
        assert_eq!(r.hit(310.0, 20.0, size, false), Hit::Client, "a control over the bar");
        assert_eq!(r.hit(100.0, 20.0, size, false), Hit::Client, "a tab, beside the bar");
        assert_eq!(r.hit(250.0, 300.0, size, false), Hit::Client, "the terminal");
    }

    #[test]
    fn edges_resize_unless_the_window_is_maximized() {
        let r = Regions { border: 6.0, caption: vec![rect(0.0, 0.0, 1000.0, 40.0)], above: Vec::new() };
        let size = (1000.0, 700.0);
        assert_eq!(r.hit(2.0, 2.0, size, false), Hit::Edge(ResizeDirection::NorthWest));
        assert_eq!(r.hit(500.0, 2.0, size, false), Hit::Edge(ResizeDirection::North), "the edge before the bar under it");
        assert_eq!(r.hit(998.0, 300.0, size, false), Hit::Edge(ResizeDirection::East));
        assert_eq!(r.hit(500.0, 698.0, size, false), Hit::Edge(ResizeDirection::South));
        assert_eq!(r.hit(500.0, 2.0, size, true), Hit::Caption, "a maximized window has no edges to drag");
        assert_eq!(r.hit(998.0, 300.0, size, true), Hit::Client);
    }

    /// A real window hears of a new taskbar while another program sends it
    /// messages, as a window manager does that moves it. One that waits for
    /// itself never answers, so it has a thread of its own. (Without a
    /// taskbar to tell anything there is nothing to wait for, and this says
    /// nothing.)
    #[cfg(windows)]
    #[test]
    fn a_taskbar_that_starts_does_not_stop_the_window() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, RegisterWindowMessageW, SMTO_NORMAL, SendMessageTimeoutW, SendMessageW, WM_SETCURSOR};
        use winit::platform::windows::{EventLoopBuilderExtWindows, WindowAttributesExtWindows};
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let (done, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let event_loop = winit::event_loop::EventLoop::builder().with_any_thread(true).build().unwrap();
            #[allow(deprecated)] // the loop is never run here
            let window = event_loop.create_window(Window::default_attributes().with_visible(false).with_skip_taskbar(true)).unwrap();
            let _regions = install(&window);
            let RawWindowHandle::Win32(handle) = window.window_handle().unwrap().as_raw() else { unreachable!() };
            let hwnd = handle.hwnd.get();
            std::thread::spawn(move || {
                // Any message winit looks at the window's state for.
                while unsafe { IsWindow(hwnd as _) } != 0 {
                    unsafe { SendMessageTimeoutW(hwnd as _, WM_SETCURSOR, 0, 0, SMTO_NORMAL, 100, std::ptr::null_mut()) };
                }
            });
            let created = unsafe { RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")) };
            assert_ne!(created, 0);
            for _ in 0..500 {
                unsafe { SendMessageW(hwnd as _, created, 0, 0) };
            }
            done.send(()).unwrap();
        });
        answered.recv_timeout(std::time::Duration::from_secs(10)).expect("the window answers");
    }

    #[test]
    fn nothing_is_the_title_bar_until_a_frame_says_where_it_is() {
        assert_eq!(Regions::default().hit(50.0, 10.0, (1000.0, 700.0), false), Hit::Client);
    }
}
