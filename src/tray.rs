use crate::sl_ui::{MainWindow, TrayCommand, WindowActions};
use raw_window_handle::RawWindowHandle;
use slint::ComponentHandle;
use std::cell::Cell;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE, HINSTANCE, HWND,
    LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{GetWindowRgnBox, RGN_ERROR};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_SETFOCUS, NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
    RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, EnumWindows, FindWindowW, GWL_EXSTYLE, GetCursorPos,
    GetSystemMetrics, GetWindowLongPtrW, HICON, ICON_BIG, ICON_SMALL, IDI_APPLICATION, IMAGE_ICON,
    IsIconic, IsWindowVisible, LR_SHARED, LoadIconW, LoadImageW, MF_STRING, PBT_APMRESUMEAUTOMATIC,
    PostMessageW, RegisterWindowMessageW, SIZE_MINIMIZED, SM_CXICON, SM_CXSMICON, SM_CYICON,
    SM_CYSMICON, SW_HIDE, SW_RESTORE, SW_SHOW, SendMessageW, SetForegroundWindow, ShowWindow,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK,
    WM_NCDESTROY, WM_NULL, WM_POWERBROADCAST, WM_SETICON, WM_SIZE, WS_EX_LAYERED,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, PCWSTR, w};

const ID: usize = 1;
const APP_ICON_RESOURCE_ID: u16 = 1;
const CALLBACK: u32 = WM_APP + 31;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const STARTUP: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const STARTUP_APP: PCWSTR = w!("OpenWave");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupMode {
    Off,
    Tray,
    MixOnly,
}

pub fn startup_mode() -> Result<StartupMode, String> {
    let mut size = 0u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            STARTUP,
            STARTUP_APP,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(StartupMode::Off);
    }
    result.ok().map_err(|error| error.to_string())?;
    let mut buf = vec![0u16; (size as usize).div_ceil(2).max(1)];
    let mut read_size = (buf.len() * 2) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            STARTUP,
            STARTUP_APP,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut read_size),
        )
    };
    result.ok().map_err(|error| error.to_string())?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let value = String::from_utf16_lossy(&buf[..len]);
    if value.contains("--apply-routing") { Ok(StartupMode::MixOnly) } else { Ok(StartupMode::Tray) }
}

pub fn set_startup_mode(mode: StartupMode, stream_deck: bool) -> Result<(), String> {
    let result = match mode {
        StartupMode::Off => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, STARTUP, STARTUP_APP) },
        StartupMode::Tray | StartupMode::MixOnly => {
            let exe = std::env::current_exe().map_err(|error| error.to_string())?;
            let mut command = vec![b'"' as u16];
            command.extend(exe.as_os_str().encode_wide());
            if mode == StartupMode::MixOnly {
                command.extend("\" --apply-routing".encode_utf16());
            } else {
                command.extend("\" --start-hidden".encode_utf16());
                if stream_deck {
                    command.extend(" --experimental-stream-deck".encode_utf16());
                }
            }
            command.push(0);
            if command.len() > 260 {
                return Err("The executable path is too long for Windows sign-in startup".into());
            }
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    STARTUP,
                    STARTUP_APP,
                    REG_SZ.0,
                    Some(command.as_ptr().cast()),
                    size_of_val(command.as_slice()) as u32,
                )
            }
        }
    };
    if mode == StartupMode::Off && result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        result.ok().map_err(|error| error.to_string())
    }
}

pub struct MixerInstance(HANDLE);

impl MixerInstance {
    pub fn open() -> windows::core::Result<Option<Self>> {
        Self::open_with_wait(std::time::Duration::ZERO)
    }

    pub fn open_with_wait(wait: std::time::Duration) -> windows::core::Result<Option<Self>> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            let handle = unsafe { CreateMutexW(None, false, w!("Local\\OpenWaveMixer"))? };
            if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
                return Ok(Some(Self(handle)));
            }
            let _ = unsafe { CloseHandle(handle) };
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if let Ok(window) = unsafe { FindWindowW(PCWSTR::null(), w!("OpenWave")) } {
            unsafe {
                let _ = ShowWindow(window, SW_RESTORE);
                let _ = SetForegroundWindow(window);
                let _ =
                    PostMessageW(Some(window), CALLBACK, WPARAM(1), LPARAM(NIN_SELECT as isize));
            }
        }
        Ok(None)
    }
}

impl Drop for MixerInstance {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub struct Tray {
    window: HWND,
    state: Box<State>,
}

struct State {
    ui: slint::Weak<MainWindow>,
    rebuild: u32,
    has_icon: Cell<bool>,
    resumed: Cell<bool>,
    minimized: Cell<bool>,
}

impl Tray {
    pub fn open_raw(raw: RawWindowHandle, ui: &MainWindow) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = raw else {
            return None;
        };
        let window = HWND(handle.hwnd.get() as _);
        set_window_icon(window);
        let state = Box::new(State {
            ui: ui.as_weak(),
            rebuild: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            has_icon: Cell::new(false),
            resumed: Cell::new(false),
            minimized: Cell::new(unsafe { IsIconic(window) }.as_bool()),
        });
        if !unsafe {
            SetWindowSubclass(window, Some(event), ID, (&*state as *const State) as usize)
        }
        .as_bool()
        {
            return None;
        }
        state.has_icon.set(add_icon(window));
        Some(Self { window, state })
    }

    pub fn has_icon(&self) -> bool {
        self.state.has_icon.get()
    }

    pub fn apply_window_icon(&self) {
        set_window_icon(self.window);
    }

    pub fn take_resume(&self) -> bool {
        self.state.resumed.replace(false)
    }

    pub fn hide_window(&self) {
        unsafe {
            let _ = ShowWindow(self.window, SW_HIDE);
        }
    }

    pub fn show_window(&self) {
        unsafe {
            let _ = ShowWindow(self.window, SW_SHOW);
            let _ = ShowWindow(self.window, SW_RESTORE);
            let _ = SetForegroundWindow(self.window);
        }
    }

    pub fn begin_drag_move(&self) {
        drag_move_hwnd(self.window);
    }

    pub fn begin_drag_move_raw(raw: RawWindowHandle) {
        if let RawWindowHandle::Win32(handle) = raw {
            drag_move_hwnd(HWND(handle.hwnd.get() as _));
        }
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.window).as_bool() && !IsIconic(self.window).as_bool() }
    }

    /// Whether other windows hide every part of this one.
    pub fn is_covered(&self) -> bool {
        is_covered(self.window)
    }

    pub fn display_refresh_hz(&self) -> u32 {
        monitor_refresh_hz(Some(self.window))
    }
}

fn is_covered(window: HWND) -> bool {
    let Some(bounds) = frame_bounds(window) else { return false };
    let mut search = CoverSearch { window, exposed: vec![bounds] };
    // Stopping the enumeration early is reported as an error.
    let _ = unsafe {
        EnumWindows(Some(cover_window), LPARAM(&mut search as *mut CoverSearch as isize))
    };
    search.exposed.is_empty()
}

struct CoverSearch {
    window: HWND,
    exposed: Vec<RECT>,
}

/// Visits windows from the top down and removes what each one hides, until it reaches ours.
unsafe extern "system" fn cover_window(window: HWND, data: LPARAM) -> BOOL {
    let search = unsafe { &mut *(data.0 as *mut CoverSearch) };
    if window == search.window {
        return false.into();
    }
    if is_opaque(window)
        && let Some(cover) = frame_bounds(window)
    {
        search.exposed =
            search.exposed.iter().flat_map(|&rect| subtract_rect(rect, cover)).collect();
    }
    (!search.exposed.is_empty()).into()
}

/// Windows that could show what is behind them do not count as covering anything.
fn is_opaque(window: HWND) -> bool {
    let see_through = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
    let mut cloaked = 0u32;
    let mut shape = RECT::default();
    unsafe {
        IsWindowVisible(window).as_bool()
            && !IsIconic(window).as_bool()
            && GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & see_through.0 == 0
            && GetWindowRgnBox(window, &mut shape) == RGN_ERROR
            && DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                size_of::<u32>() as u32,
            )
            .is_ok()
            && cloaked == 0
    }
}

/// The window's visible frame, without the invisible resize borders.
fn frame_bounds(window: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    (rect.left < rect.right && rect.top < rect.bottom).then_some(rect)
}

/// The parts of `rect` outside `cover`: above, below, left and right of it.
fn subtract_rect(rect: RECT, cover: RECT) -> impl Iterator<Item = RECT> {
    let top = cover.top.clamp(rect.top, rect.bottom);
    let bottom = cover.bottom.clamp(top, rect.bottom);
    let left = cover.left.clamp(rect.left, rect.right);
    let right = cover.right.clamp(left, rect.right);
    [
        RECT { bottom: top, ..rect },
        RECT { top: bottom, ..rect },
        RECT { top, bottom, right: left, ..rect },
        RECT { top, bottom, left: right, ..rect },
    ]
    .into_iter()
    .filter(|part| part.left < part.right && part.top < part.bottom)
}

#[test]
#[ignore = "briefly opens windows on the desktop"]
fn finds_real_windows_covering_another() -> windows::core::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_POPUP,
        WS_VISIBLE,
    };
    let open = |style: WINDOW_EX_STYLE, x, width| unsafe {
        let style = style | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let visible = WS_POPUP | WS_VISIBLE;
        let class = w!("STATIC");
        CreateWindowExW(style, class, None, visible, x, 200, width, 200, None, None, None, None)
    };
    let normal = WINDOW_EX_STYLE::default();
    let window = open(normal, 200, 200)?;
    let covered_by = |covers: &[(WINDOW_EX_STYLE, i32, i32)]| -> windows::core::Result<bool> {
        let covers = covers
            .iter()
            .map(|&(style, x, width)| open(style, x, width))
            .collect::<windows::core::Result<Vec<_>>>()?;
        let covered = is_covered(window);
        for cover in covers {
            unsafe { DestroyWindow(cover)? };
        }
        Ok(covered)
    };
    assert!(!covered_by(&[])?);
    assert!(covered_by(&[(normal, 200, 200)])?);
    assert!(covered_by(&[(normal, 200, 100), (normal, 300, 100)])?);
    assert!(!covered_by(&[(normal, 200, 199)])?);
    assert!(!covered_by(&[(WS_EX_LAYERED, 200, 200)])?);
    assert!(!covered_by(&[])?);
    let started = std::time::Instant::now();
    for _ in 0..100 {
        is_covered(window);
    }
    eprintln!("Cover check: {:?}", started.elapsed() / 100);
    Ok(())
}

#[test]
fn window_is_covered_only_when_nothing_is_exposed() {
    let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
    let exposed = |covers: &[RECT]| {
        covers.iter().fold(vec![rect(0, 0, 100, 100)], |exposed, &cover| {
            exposed.into_iter().flat_map(|part| subtract_rect(part, cover)).collect()
        })
    };
    let area = |covers: &[RECT]| {
        exposed(covers).iter().map(|r| (r.right - r.left) * (r.bottom - r.top)).sum::<i32>()
    };
    assert_eq!(area(&[]), 10_000);
    assert_eq!(area(&[rect(0, 0, 100, 100)]), 0);
    assert_eq!(area(&[rect(-10, -10, 200, 200)]), 0);
    assert_eq!(area(&[rect(0, 0, 100, 99)]), 100);
    assert_eq!(area(&[rect(25, 25, 75, 75)]), 7_500);
    for outside in [
        rect(100, 0, 200, 100),
        rect(-50, 0, 0, 100),
        rect(0, -50, 100, 0),
        rect(0, 100, 100, 200),
        rect(150, 150, 200, 200),
    ] {
        assert_eq!(area(&[outside]), 10_000);
    }
    assert_eq!(area(&[rect(0, 0, 60, 100), rect(40, 0, 100, 100)]), 0);
    assert_eq!(area(&[rect(0, 0, 50, 100), rect(51, 0, 100, 100)]), 100);
}

pub fn primary_refresh_hz() -> u32 {
    monitor_refresh_hz(None)
}

fn monitor_refresh_hz(hwnd: Option<HWND>) -> u32 {
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
        MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
    };

    let device_name: Option<[u16; 32]> = hwnd.and_then(|w| {
        let monitor = unsafe { MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST) };
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
            Some(info.szDevice)
        } else {
            None
        }
    });

    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let name_ptr = device_name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    let ok = unsafe { EnumDisplaySettingsW(name_ptr, ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool();
    if ok && dm.dmDisplayFrequency >= 30 && dm.dmDisplayFrequency <= 360 {
        dm.dmDisplayFrequency
    } else {
        60
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(self.window));
            let _ = RemoveWindowSubclass(self.window, Some(event), ID);
        }
    }
}

fn drag_move_hwnd(window: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{
        HTCAPTION, SendMessageW, WM_LBUTTONUP, WM_NCLBUTTONDOWN,
    };
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            window,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(LPARAM(0)),
        );
        let _ = PostMessageW(Some(window), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
    }
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ID as u32,
        ..Default::default()
    }
}

fn load_app_icon(width: i32, height: i32) -> Option<HICON> {
    unsafe {
        if let Ok(module) = GetModuleHandleW(None) {
            let instance = Some(HINSTANCE(module.0));
            let resource = PCWSTR(APP_ICON_RESOURCE_ID as usize as *const u16);
            if let Ok(handle) = LoadImageW(instance, resource, IMAGE_ICON, width, height, LR_SHARED)
                && !handle.is_invalid()
            {
                return Some(HICON(handle.0));
            }
            if let Ok(icon) = LoadIconW(instance, resource) {
                return Some(icon);
            }
        }
        LoadIconW(None, IDI_APPLICATION).ok()
    }
}

fn load_tray_icon() -> Option<HICON> {
    unsafe { load_app_icon(GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) }
}

fn set_window_icon(window: HWND) {
    unsafe {
        if let Some(big) = load_app_icon(GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON)) {
            let _ = SendMessageW(
                window,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big.0 as isize)),
            );
        }
        if let Some(small) = load_tray_icon() {
            let _ = SendMessageW(
                window,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small.0 as isize)),
            );
        }
    }
}

fn add_icon(window: HWND) -> bool {
    let Some(icon) = load_tray_icon() else {
        return false;
    };
    let mut data = icon_data(window);
    data.hIcon = icon;
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = CALLBACK;
    for (out, character) in data.szTip.iter_mut().zip("OpenWave".encode_utf16()) {
        *out = character;
    }
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            return false;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool() {
            return true;
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        false
    }
}

unsafe extern "system" fn event(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    let state = unsafe { &*(data as *const State) };
    if message == CALLBACK {
        let ui = state.ui.clone();
        let command = match lparam.0 as u32 & 0xFFFF {
            NIN_SELECT | NIN_KEYSELECT if wparam.0 == 1 => TrayCommand::Restore,
            WM_LBUTTONDBLCLK => TrayCommand::Restore,
            NIN_SELECT | NIN_KEYSELECT => TrayCommand::ToggleMiniMixer,
            WM_CONTEXTMENU => match menu(window) {
                1 => TrayCommand::Restore,
                2 => TrayCommand::ToggleMiniMixer,
                3 => TrayCommand::Quit,
                _ => return LRESULT(0),
            },
            _ => return LRESULT(0),
        };
        let _ = ui.upgrade_in_event_loop(move |win| {
            win.global::<WindowActions>().invoke_tick(command);
        });
        return LRESULT(0);
    }
    if message == WM_SIZE {
        let minimized = wparam.0 == SIZE_MINIMIZED as usize;
        if state.minimized.replace(minimized) && !minimized {
            let _ = state.ui.upgrade_in_event_loop(|win| {
                win.global::<WindowActions>().invoke_tick(TrayCommand::None);
            });
        }
    }
    if message == WM_POWERBROADCAST && wparam.0 == PBT_APMRESUMEAUTOMATIC as usize {
        state.resumed.set(true);
        return LRESULT(1);
    }
    if message == WM_NCDESTROY {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(window));
            let _ = RemoveWindowSubclass(window, Some(event), ID);
        }
    } else if message == state.rebuild && state.rebuild != 0 {
        state.has_icon.set(add_icon(window));
    }
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

fn menu(window: HWND) -> i32 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        let mut point = POINT::default();
        let choice = if AppendMenuW(menu, MF_STRING, 1, w!("Show OpenWave")).is_ok()
            && AppendMenuW(menu, MF_STRING, 2, w!("Quick Mixer")).is_ok()
            && AppendMenuW(menu, MF_STRING, 3, w!("Quit")).is_ok()
            && GetCursorPos(&mut point).is_ok()
        {
            let _ = SetForegroundWindow(window);
            let result = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                window,
                None,
            );
            let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
            result.0
        } else {
            0
        };
        let _ = DestroyMenu(menu);
        let _ = Shell_NotifyIconW(NIM_SETFOCUS, &icon_data(window));
        choice
    }
}
