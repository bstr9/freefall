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

/// The self-test's capture-affinity check: a hidden own window titled
/// "Freefall Overlay 99" is created, marked excluded, its affinity read back,
/// unmarked and destroyed. Returns `{"ok": bool, "excluded": value, "restored": value}`.
/// On Linux (no per-window exclusion) it checks the no-op path only.
pub fn self_test_affinity() -> serde_json::Value {
    #[cfg(windows)]
    {
        win::self_test()
    }
    #[cfg(not(windows))]
    {
        set_overlays_excluded(true);
        set_overlays_excluded(false);
        serde_json::json!({
            "ok": true, "excluded": null, "restored": null,
            "note": "no per-window capture exclusion on this system; the calls are a safe no-op"
        })
    }
}

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowDisplayAffinity, GetWindowTextW, GetWindowThreadProcessId, SetWindowDisplayAffinity,
        WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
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

    /// Read the display affinity of the first own window titled
    /// "Freefall Overlay ..." (None when there is none).
    fn affinity() -> Option<u32> {
        struct Find {
            pid: u32,
            hwnd: Option<isize>,
        }
        unsafe extern "system" fn find(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: lparam is the &mut Find passed to EnumWindows below.
            let f = unsafe { &mut *(lparam.0 as *mut Find) };
            let mut pid = 0u32;
            // SAFETY: plain queries on a window handle the system just gave us.
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if pid != f.pid || f.hwnd.is_some() {
                return BOOL(1);
            }
            let mut title = [0u16; 64];
            // SAFETY: title is a writable buffer of 64 u16.
            let n = unsafe { GetWindowTextW(hwnd, &mut title) };
            let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
            if title.starts_with("Freefall Overlay ") {
                f.hwnd = Some(hwnd.0 as isize);
            }
            BOOL(1)
        }
        // SAFETY: a plain pid read, EnumWindows over our own windows and one
        // affinity query on the handle found.
        unsafe {
            let mut f = Find {
                pid: GetCurrentProcessId(),
                hwnd: None,
            };
            let _ = EnumWindows(Some(find), LPARAM(&mut f as *mut Find as isize));
            let h = HWND(f.hwnd? as *mut core::ffi::c_void);
            let mut aff = 0u32;
            GetWindowDisplayAffinity(h, &mut aff).ok()?;
            Some(aff)
        }
    }

    pub fn self_test() -> serde_json::Value {
        // Create a hidden own window with the overlay title, then let the
        // real set_overlays_excluded mark it and read the affinity back.
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
        };
        use windows::core::PCWSTR;
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        // SAFETY: the class and window are created, used and destroyed on this
        // thread; the strings outlive the calls.
        unsafe {
            let hinst = match GetModuleHandleW(None) {
                Ok(h) => h,
                Err(e) => return serde_json::json!({"ok": false, "why": format!("module: {e}")}),
            };
            let class_name = wide("FreefallSelfTestWindow");
            // SAFETY: DefWindowProcW is the default window procedure; the
            // class is only used for this one hidden window.
            unsafe extern "system" fn wndproc(
                hwnd: HWND,
                msg: u32,
                wparam: windows::Win32::Foundation::WPARAM,
                lparam: LPARAM,
            ) -> windows::Win32::Foundation::LRESULT {
                unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let title = wide("Freefall Overlay 99");
            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(hinst.into()),
                None,
            ) {
                Ok(h) => h,
                Err(e) => return serde_json::json!({"ok": false, "why": format!("create window: {e}")}),
            };
            // Before any mark the affinity is WDA_NONE (0).
            let before = affinity();
            set_overlays_excluded(true);
            let excluded = affinity();
            set_overlays_excluded(false);
            let restored = affinity();
            let _ = DestroyWindow(hwnd);
            let want = WDA_EXCLUDEFROMCAPTURE.0;
            let ok = excluded == Some(want) && restored == Some(WDA_NONE.0);
            serde_json::json!({
                "ok": ok,
                "before": before,
                "excluded": excluded,
                "restored": restored,
                "wda_exclude": want,
            })
        }
    }
}
