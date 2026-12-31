//! Whether anybody can see a window: not minimized, hidden, on another virtual desktop, behind the
//! lock screen or fully covered by other windows.
//!
//! Windows tells a program none of this by itself (it keeps composing a covered window, and winit
//! has no `Occluded` event there), so an app that draws on a timer asks here first. In doubt the
//! answer is "in sight": drawing for nobody costs a little, a frozen picture is a bug.

/// In physical screen pixels; right and bottom are outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Rect {
    fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    fn and(self, o: Self) -> Self {
        Self {
            left: self.left.max(o.left),
            top: self.top.max(o.top),
            right: self.right.min(o.right),
            bottom: self.bottom.min(o.bottom),
        }
    }

    /// What is left of `self` outside `o`: up to four pieces that don't overlap.
    fn minus(self, o: Self) -> impl Iterator<Item = Self> {
        let cut = self.and(o);
        let pieces = if cut.is_empty() {
            [Some(self), None, None, None]
        } else {
            [
                Some(Self { bottom: cut.top, ..self }),
                Some(Self { top: cut.bottom, ..self }),
                Some(Self { right: cut.left, ..cut_rows(self, cut) }),
                Some(Self { left: cut.right, ..cut_rows(self, cut) }),
            ]
        };
        pieces.into_iter().flatten().filter(|r| !r.is_empty())
    }
}

/// The full width of `r`, in the rows of `cut`.
fn cut_rows(r: Rect, cut: Rect) -> Rect {
    Rect { top: cut.top, bottom: cut.bottom, ..r }
}

/// The parts of a window still in view, as the windows above it are taken off one by one.
#[cfg_attr(not(windows), allow(dead_code))]
struct InView(Vec<Rect>);

#[cfg_attr(not(windows), allow(dead_code))]
impl InView {
    fn new(window: Rect, monitors: &[Rect]) -> Self {
        Self(monitors.iter().map(|m| window.and(*m)).filter(|r| !r.is_empty()).collect())
    }

    fn cover(&mut self, by: Rect) {
        self.0 = self.0.iter().flat_map(|r| r.minus(by)).collect();
    }

    fn touches(&self, r: Rect) -> bool {
        self.0.iter().any(|v| !v.and(r).is_empty())
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Whether some of the window `hwnd` (a raw HWND) can be seen. True for 0 (no window yet).
#[cfg(not(windows))]
pub fn in_sight(_hwnd: isize) -> bool {
    true
}

#[cfg(windows)]
pub use win::in_sight;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetWindowRgnBox, HDC, HMONITOR, RGN_ERROR, SIMPLEREGION,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
        WTSSessionInfoEx,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetLayeredWindowAttributes, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
        IsIconic, IsWindow, IsWindowVisible, LWA_ALPHA, LWA_COLORKEY, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TRANSPARENT,
    };
    use windows_sys::core::BOOL;

    use super::{InView, Rect};

    impl From<RECT> for Rect {
        fn from(r: RECT) -> Self {
            Self { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
        }
    }

    const NO_RECT: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };

    pub fn in_sight(hwnd: isize) -> bool {
        let h = hwnd as HWND;
        // SAFETY: these only read a window's state, and answer 0 for a handle that is gone.
        unsafe {
            if h.is_null() || IsWindow(h) == 0 {
                return true;
            }
            if IsWindowVisible(h) == 0 || IsIconic(h) != 0 {
                return false;
            }
        }
        !cloaked(h) && !locked() && !covered(h)
    }

    /// Not shown although "visible": on another virtual desktop, or a suspended Store app.
    fn cloaked(h: HWND) -> bool {
        let mut v = 0u32;
        // SAFETY: the attribute is a DWORD; `v` is one, valid for writes.
        let hr = unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED as u32, (&raw mut v).cast::<c_void>(), 4) };
        hr >= 0 && v != 0
    }

    /// The window's edges as drawn, without the invisible resize border.
    fn frame(h: HWND) -> Option<Rect> {
        let mut r = NO_RECT;
        // SAFETY: the attribute is a RECT; `r` is one, valid for writes.
        let hr = unsafe {
            DwmGetWindowAttribute(
                h,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&raw mut r).cast::<c_void>(),
                size_of::<RECT>() as u32,
            )
        };
        (hr >= 0).then(|| r.into())
    }

    /// The lock screen is up in this session.
    fn locked() -> bool {
        let mut buf = null_mut();
        let mut len = 0;
        // SAFETY: on success `buf` points to `len` bytes that are ours to free; they are read only
        // when they hold a whole WTSINFOEXW at the level asked for.
        unsafe {
            if WTSQuerySessionInformationW(null_mut(), WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buf, &mut len) == 0
                || buf.is_null()
            {
                return false;
            }
            let info = buf.cast::<WTSINFOEXW>();
            let locked = len as usize >= size_of::<WTSINFOEXW>() && {
                let info = info.read_unaligned();
                info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK
            };
            WTSFreeMemory(buf.cast::<c_void>());
            locked
        }
    }

    unsafe extern "system" fn add_monitor(_m: HMONITOR, _dc: HDC, r: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the Vec that `monitors` passes, alive for the whole enumeration, and
        // Windows passes a valid rectangle.
        unsafe { (*(list as *mut Vec<Rect>)).push((*r).into()) };
        1
    }

    fn monitors() -> Vec<Rect> {
        let mut v: Vec<Rect> = Vec::new();
        // SAFETY: the callback gets the pointer to `v`, which outlives the call.
        unsafe { EnumDisplayMonitors(null_mut(), null(), Some(add_monitor), &raw mut v as LPARAM) };
        v
    }

    struct Walk {
        window: HWND,
        process: u32,
        view: InView,
        /// Got down to the window itself: everything above it has been looked at.
        reached: bool,
    }

    unsafe extern "system" fn step(h: HWND, walk: LPARAM) -> BOOL {
        // SAFETY: `walk` is the Walk that `covered` passes, alive for the whole enumeration.
        let w = unsafe { &mut *(walk as *mut Walk) };
        if h == w.window {
            w.reached = true;
            return 0;
        }
        if let Some(r) = opaque_part(h, w) {
            w.view.cover(r);
        }
        // Nothing left to cover: done.
        i32::from(!w.view.is_empty())
    }

    /// What `h` hides for sure of the windows below it. None for one that can be seen through, or may be.
    fn opaque_part(h: HWND, w: &Walk) -> Option<Rect> {
        // SAFETY: these only read a window's state into the locals passed to them.
        unsafe {
            if IsWindowVisible(h) == 0 || IsIconic(h) != 0 {
                return None;
            }
            let mut r = NO_RECT;
            if GetWindowRect(h, &mut r) == 0 || !w.view.touches(r.into()) {
                return None;
            }
            let mut process = 0;
            GetWindowThreadProcessId(h, &mut process);
            if process == w.process {
                return None;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            // WS_EX_NOREDIRECTIONBITMAP: composed by the program itself, often with transparency
            // (Windows Terminal's see-through background).
            if ex & (WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP) != 0 {
                return None;
            }
            if ex & WS_EX_LAYERED != 0 {
                let (mut key, mut alpha, mut flags) = (0, 0u8, 0);
                if GetLayeredWindowAttributes(h, &mut key, &mut alpha, &mut flags) == 0
                    || flags & LWA_COLORKEY != 0
                    || (flags & LWA_ALPHA != 0 && alpha != 255)
                {
                    return None;
                }
            }
            if cloaked(h) {
                return None;
            }
            let seen = frame(h)?;
            // A window cut to a shape: a plain rectangle counts, anything else doesn't.
            let mut shape = NO_RECT;
            match GetWindowRgnBox(h, &mut shape) {
                RGN_ERROR => Some(seen),
                SIMPLEREGION => Some(seen.and(Rect {
                    left: r.left + shape.left,
                    top: r.top + shape.top,
                    right: r.left + shape.right,
                    bottom: r.top + shape.bottom,
                })),
                _ => None,
            }
        }
    }

    fn covered(h: HWND) -> bool {
        let Some(window) = frame(h) else { return false };
        let monitors = monitors();
        if monitors.is_empty() || window.is_empty() {
            return false;
        }
        // SAFETY: no arguments.
        let process = unsafe { GetCurrentProcessId() };
        let mut w = Walk { window: h, process, view: InView::new(window, &monitors), reached: false };
        if w.view.is_empty() {
            return true; // off every screen
        }
        // From the topmost window down. SAFETY: the callback gets the pointer to `w`, which
        // outlives the call.
        unsafe { EnumWindows(Some(step), &raw mut w as LPARAM) };
        !w.reached && w.view.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }

    fn view(window: Rect, above: &[Rect]) -> InView {
        let mut v = InView::new(window, &[r(0, 0, 1920, 1080), r(1920, 0, 3840, 1080)]);
        above.iter().for_each(|a| v.cover(*a));
        v
    }

    #[test]
    fn one_window_over_another() {
        let w = r(100, 100, 900, 700);
        assert!(!view(w, &[]).is_empty());
        assert!(view(w, &[w]).is_empty());
        assert!(view(w, &[r(0, 0, 1920, 1040)]).is_empty());
        // One column or row of pixels is still in view.
        assert!(!view(w, &[r(100, 100, 899, 700)]).is_empty());
        assert!(!view(w, &[r(100, 101, 900, 700)]).is_empty());
        // Beside it, only touching.
        assert_eq!(view(w, &[r(900, 100, 1200, 700)]).0, [w]);
    }

    #[test]
    fn several_windows_together() {
        let w = r(100, 100, 900, 700);
        let (left, right) = (r(0, 0, 500, 1080), r(500, 0, 1920, 1080));
        assert!(!view(w, &[left]).is_empty());
        assert!(view(w, &[left, right]).is_empty());
        // A ring around the middle leaves the middle.
        let ring = [r(0, 0, 1920, 300), r(0, 500, 1920, 1080), r(0, 300, 400, 500), r(600, 300, 1920, 500)];
        assert_eq!(view(w, &ring).0, [r(400, 300, 600, 500)]);
    }

    #[test]
    fn only_what_is_on_a_screen_counts() {
        // Hanging off the left edge: the part outside needs no cover.
        assert!(view(r(-400, 100, 300, 700), &[r(0, 0, 300, 1080)]).is_empty());
        assert!(view(r(-900, 100, -100, 700), &[]).is_empty());
        // Across two screens, covered on one of them.
        assert_eq!(view(r(1800, 100, 2000, 200), &[r(0, 0, 1920, 1080)]).0, [r(1920, 100, 2000, 200)]);
    }

    #[test]
    fn pieces_add_up() {
        let w = r(0, 0, 100, 100);
        let area = |v: &InView| v.0.iter().map(|r| (r.right - r.left) * (r.bottom - r.top)).sum::<i32>();
        let v = view(w, &[r(10, 10, 60, 60), r(40, 40, 90, 90)]);
        assert_eq!(area(&v), 10_000 - (2_500 + 2_500 - 400));
        assert!(v.touches(r(65, 0, 70, 5)) && !v.touches(r(41, 41, 59, 59)));
    }
}
