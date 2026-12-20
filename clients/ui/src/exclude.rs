//! Keeping Freefall's own overlay windows out of the screen frames it sends
//! to the brain.
//!
//! Windows: each overlay toplevel window (title "Freefall Overlay N") of this
//! process is marked `WDA_EXCLUDEFROMCAPTURE`, so Windows.Graphics.Capture
//! leaves it out (Windows 10 2004 and later). When the user lets the model see
//! the drawings (`draw_visible`), the mark is removed so the drawings are in
//! the frames (and the companion too, since they share the window).
//!
//! Linux X11 has no per-window capture exclusion for a root-window grab; the
//! call is a no-op there and the documentation says the overlay is in the
//! frames.

/// Mark this process's "Freefall Overlay" windows as excluded from capture
/// (`exclude = true`) or visible in it (`exclude = false`). Cheap and
/// idempotent: call it when the setting or the set of overlay viewports
/// changes.
pub fn set_overlays_excluded(exclude: bool) {
    #[cfg(windows)]
    {
        win::set_overlays_excluded(exclude);
    }
    #[cfg(not(windows))]
    {
        let _ = exclude;
    }
}

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        WDA_NONE,
    };
    use windows::core::BOOL;

    struct Search {
        pid: u32,
        exclude: bool,
        changed: usize,
    }

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: lparam is the &mut Search passed to EnumWindows below.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        // SAFETY: plain queries on a window handle the system just gave us.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid != search.pid {
            return BOOL(1);
        }
        let mut title = [0u16; 64];
        // SAFETY: title is a writable buffer of 64 u16.
        let n = unsafe { GetWindowTextW(hwnd, &mut title) };
        let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
        if title.starts_with("Freefall Overlay ") {
            let want = if search.exclude {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            };
            // SAFETY: a display affinity call on one of our own windows.
            if unsafe { SetWindowDisplayAffinity(hwnd, want) }.is_err() {
                // Before Windows 10 2004 the call fails: nothing else to do.
            }
            search.changed += 1;
        }
        BOOL(1)
    }

    pub fn set_overlays_excluded(exclude: bool) {
        // SAFETY: a plain process id read and an EnumWindows over our own
        // toplevel windows.
        unsafe {
            let mut search = Search {
                pid: GetCurrentProcessId(),
                exclude,
                changed: 0,
            };
            let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize));
        }
    }
}
