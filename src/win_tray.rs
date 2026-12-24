#[cfg(target_os = "windows")]
mod imp {
    use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};
    use std::sync::OnceLock;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        ExtractIconW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DispatchMessageW, GetClassNameW, GetCursorPos, GetMessageW, GetWindowLongW, LoadIconW,
        RegisterClassW, SetForegroundWindow, SetWindowLongW, ShowWindow, TrackPopupMenu,
        TranslateMessage, GWL_EXSTYLE, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE,
        SW_RESTORE, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, WM_LBUTTONDBLCLK,
        WM_LBUTTONUP, WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    const WM_TRAY_CALLBACK: u32 = WM_USER + 42;
    const CMD_OPEN: u32 = 1001;
    const CMD_PLAY_PAUSE: u32 = 1002;
    const CMD_NEXT: u32 = 1003;
    const CMD_PREV: u32 = 1004;
    const CMD_QUIT: u32 = 1005;

    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TRAY_CMD: AtomicU8 = AtomicU8::new(0);
    static TRAY_STARTED: OnceLock<()> = OnceLock::new();

    pub fn is_tray_hwnd(hwnd: HWND) -> bool {
        let th = TRAY_HWND.load(Ordering::Relaxed);
        if th != 0 && (hwnd.0 as isize) == th {
            return true;
        }
        let mut cls_buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
        if len > 0 {
            let name = String::from_utf16_lossy(&cls_buf[..len as usize]);
            if name == "TelfityRustTrayClass" || name == "TeltifyRustTrayClass" {
                return true;
            }
        }
        false
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY_CALLBACK {
            let ev = (lparam.0 as u32) & 0xFFFF;
            if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                let target = MAIN_HWND.load(Ordering::Relaxed);
                if target != 0 {
                    let th = HWND(target as *mut _);
                    let _ = ShowWindow(th, SW_RESTORE);
                    let _ = SetForegroundWindow(th);
                }
            } else if ev == WM_RBUTTONUP {
                if let Ok(menu) = CreatePopupMenu() {
                    let open_w: Vec<u16> = "Abrir Teltify\0".encode_utf16().collect();
                    let pp_w: Vec<u16> = "Play / Pausa\0".encode_utf16().collect();
                    let next_w: Vec<u16> = "Siguiente canción\0".encode_utf16().collect();
                    let prev_w: Vec<u16> = "Canción anterior\0".encode_utf16().collect();
                    let quit_w: Vec<u16> = "Cerrar Teltify\0".encode_utf16().collect();

                    let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN as usize, PCWSTR(open_w.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, CMD_PLAY_PAUSE as usize, PCWSTR(pp_w.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, CMD_NEXT as usize, PCWSTR(next_w.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, CMD_PREV as usize, PCWSTR(prev_w.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, PCWSTR(quit_w.as_ptr()));

                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = SetForegroundWindow(hwnd);
                    let cmd = TrackPopupMenu(
                        menu,
                        TPM_RETURNCMD | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                        pt.x,
                        pt.y,
                        0,
                        hwnd,
                        None,
                    );
                    let _ = DestroyMenu(menu);
                    match cmd.0 as u32 {
                        CMD_OPEN => {
                            let target = MAIN_HWND.load(Ordering::Relaxed);
                            if target != 0 {
                                let th = HWND(target as *mut _);
                                let _ = ShowWindow(th, SW_RESTORE);
                                let _ = SetForegroundWindow(th);
                            }
                        }
                        CMD_PLAY_PAUSE => TRAY_CMD.store(1, Ordering::Relaxed),
                        CMD_NEXT => TRAY_CMD.store(2, Ordering::Relaxed),
                        CMD_PREV => TRAY_CMD.store(3, Ordering::Relaxed),
                        CMD_QUIT => TRAY_CMD.store(4, Ordering::Relaxed),
                        _ => {}
                    }
                }
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub fn ensure_tray_started(main_hwnd: HWND) {
        MAIN_HWND.store(main_hwnd.0 as isize, Ordering::Relaxed);
        TRAY_STARTED.get_or_init(|| {
            std::thread::spawn(move || unsafe {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let cls_name: Vec<u16> = "TelfityRustTrayClass\0".encode_utf16().collect();
                let win_title: Vec<u16> = "Telfity Tray\0".encode_utf16().collect();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(tray_wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(cls_name.as_ptr()),
                    ..Default::default()
                };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    PCWSTR(cls_name.as_ptr()),
                    PCWSTR(win_title.as_ptr()),
                    WS_POPUP,
                    -32000,
                    -32000,
                    0,
                    0,
                    None,
                    None,
                    hinst,
                    None,
                )
                .unwrap_or_default();
                if hwnd.0.is_null() {
                    return;
                }
                TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
                let cur_ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let fixed_ex = (cur_ex & !WS_EX_APPWINDOW.0) | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
                if fixed_ex != cur_ex {
                    SetWindowLongW(hwnd, GWL_EXSTYLE, fixed_ex as i32);
                }

                let mut icon = None;
                if let Ok(exe) = std::env::current_exe() {
                    let mut exe_w: Vec<u16> = exe.to_string_lossy().encode_utf16().collect();
                    exe_w.push(0);
                    let h = ExtractIconW(hinst, PCWSTR(exe_w.as_ptr()), 0);
                    if (h.0 as usize) > 1 {
                        icon = Some(h);
                    }
                }
                let hicon = icon.unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());

                let mut nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: 1,
                    uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                    uCallbackMessage: WM_TRAY_CALLBACK,
                    hIcon: hicon,
                    ..Default::default()
                };
                let tip: Vec<u16> = "Teltify Rust — Clic derecho para controles\0".encode_utf16().collect();
                let n = tip.len().min(nid.szTip.len());
                nid.szTip[..n].copy_from_slice(&tip[..n]);
                let _ = Shell_NotifyIconW(NIM_ADD, &nid);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            });
        });
    }

    pub fn hide_to_tray(main_hwnd: HWND) {
        ensure_tray_started(main_hwnd);
        unsafe {
            let _ = ShowWindow(main_hwnd, SW_HIDE);
        }
    }

    pub fn poll_tray_cmd() -> u8 {
        TRAY_CMD.swap(0, Ordering::Relaxed)
    }
}

#[cfg(target_os = "windows")]
pub use imp::{ensure_tray_started, hide_to_tray, is_tray_hwnd, poll_tray_cmd};
