use super::*;
use windows::core::{BOOL, PWSTR};
use windows::Win32::Graphics::Dwm::DWMWA_CLOAKED;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

fn remote_client(path: &str) -> bool {
    let name = path.rsplit('\\').next().unwrap_or_default();
    ["mstsc.exe", "msrdc.exe", "rdclient.windows.exe"]
        .iter()
        .any(|client| name.eq_ignore_ascii_case(client))
}

fn remote_window(hwnd: HWND) -> bool {
    if native_interop::window_class_name(hwnd).as_deref() == Some("TscShellContainerClass") {
        return true;
    }
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        result.is_ok()
            && path
                .get(..length as usize)
                .is_some_and(|name| remote_client(&String::from_utf16_lossy(name)))
    }
}

fn session_covers(hwnd: HWND, monitor: RECT) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let Some(bounds) = native_interop::get_window_rect_safe(hwnd) else {
            return false;
        };
        if !rect_covers_monitor(bounds, monitor) {
            return false;
        }
        // a maximized client with a local title bar is still windowed.
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client).is_err() {
            return false;
        }
        let mut origin = POINT::default();
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return false;
        }
        let _ = OffsetRect(&mut client, origin.x, origin.y);
        if !rect_covers_monitor(client, monitor) || !remote_window(hwnd) {
            return false;
        }
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked == 0
    }
}

struct Search {
    monitor: RECT,
    covered: bool,
}

unsafe extern "system" fn check_window(hwnd: HWND, param: LPARAM) -> BOOL {
    let search = &mut *(param.0 as *mut Search);
    search.covered = session_covers(hwnd, search.monitor);
    BOOL::from(!search.covered)
}

pub(super) fn covers_widget(hwnd: HWND) -> bool {
    // focus can move to another display or to the connection bar without
    // minimizing the session. spanning sessions may cover several monitors.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let mut search = Search {
            monitor: info.rcMonitor,
            covered: false,
        };
        let _ = EnumWindows(
            Some(check_window),
            LPARAM((&mut search as *mut Search) as isize),
        );
        search.covered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "system" fn session_proc(
        hwnd: HWND,
        message: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, message, w, l)
    }

    #[test]
    fn client_names_match_complete_executables_only() {
        assert!(remote_client(r"C:\Windows\System32\MSTSC.EXE"));
        assert!(remote_client("msrdc.exe"));
        assert!(remote_client("RdClient.Windows.exe"));
        assert!(!remote_client("other-mstsc.exe"));
        assert!(!remote_client("explorer.exe"));
    }

    #[test]
    fn spanning_session_covers_only_complete_monitors() {
        let primary = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1080,
        };
        let upper = RECT {
            top: -1080,
            bottom: 0,
            ..primary
        };
        let spanning = RECT {
            top: upper.top,
            ..primary
        };
        assert!(rect_covers_monitor(spanning, primary));
        assert!(rect_covers_monitor(spanning, upper));
        assert!(!rect_covers_monitor(upper, primary));
        assert!(!rect_covers_monitor(RECT { top: 30, ..primary }, primary));
        assert!(!rect_covers_monitor(
            RECT {
                bottom: 1032,
                ..primary
            },
            primary
        ));
    }

    #[test]
    fn session_visibility_tracks_window_state() {
        unsafe {
            let class = native_interop::wide_str("TscShellContainerClass");
            let instance = GetModuleHandleW(PCWSTR::null()).unwrap();
            let registration = WNDCLASSW {
                lpfnWndProc: Some(session_proc),
                hInstance: instance.into(),
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&registration), 0);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                registration.lpszClassName,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                320,
                180,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA).unwrap();
            let bounds = native_interop::get_window_rect_safe(hwnd).unwrap();
            assert!(!session_covers(hwnd, bounds));
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            assert!(session_covers(hwnd, bounds));
            assert!(!session_covers(
                hwnd,
                RECT {
                    right: bounds.right + 100,
                    ..bounds
                }
            ));
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            assert!(!session_covers(hwnd, bounds));
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            assert!(session_covers(hwnd, bounds));
            let displays = native_interop::find_monitors();
            for display in &displays {
                let area = display.rect;
                SetWindowPos(
                    hwnd,
                    Some(HWND_BOTTOM),
                    area.left,
                    area.top,
                    area.right - area.left,
                    area.bottom - area.top,
                    SWP_NOACTIVATE,
                )
                .unwrap();
                assert!(covers_widget(hwnd));
                for other in &displays {
                    assert_eq!(
                        session_covers(hwnd, other.rect),
                        display.handle == other.handle
                    );
                }
            }
            DestroyWindow(hwnd).unwrap();
            UnregisterClassW(registration.lpszClassName, Some(instance.into())).unwrap();
            assert!(!session_covers(hwnd, bounds));
        }
    }
}
