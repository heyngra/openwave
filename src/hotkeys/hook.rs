use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, SetThreadPriority,
    THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_CHAR, MOD_NOREPEAT, MapVirtualKeyW, RegisterHotKey,
    SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION,
    KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_HOTKEY, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use super::{ALT, CTRL, Key, MOUSE, SCAN, SHIFT, WHEEL, WIN};

const REREGISTER: u32 = WM_APP + 1;
const MASK_KEY: u16 = 0xE8;
const ESCAPE: u32 = 0x1B;
const BACKSPACE: u32 = 0x08;
const WHEEL_NOTCH: u32 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Pressed { key: Key, repeat: bool },
    Recorded(Key),
    Cleared,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Watch {
    pub key: Key,
    pub repeats: bool,
}

struct Shared {
    watched: Mutex<Vec<Watch>>,
    events: Sender<Event>,
    recording: AtomicBool,
    state: Mutex<State>,
    notify: fn(),
}

impl Shared {
    fn send(&self, event: Event) {
        if self.events.send(event).is_ok() {
            (self.notify)();
        }
    }
}

static SHARED: OnceLock<Shared> = OnceLock::new();

pub struct Hook {
    thread: u32,
    events: Receiver<Event>,
}

impl Hook {
    pub fn start(notify: fn()) -> Option<Self> {
        let (sender, events) = channel();
        let shared = Shared {
            watched: Mutex::new(Vec::new()),
            events: sender,
            recording: AtomicBool::new(false),
            state: Mutex::new(State::default()),
            notify,
        };
        SHARED.set(shared).ok()?;
        release_raw_input();
        let (made, ready) = channel();
        std::thread::Builder::new().name("key hook".into()).spawn(move || run(made)).ok()?;
        let thread = ready.recv().ok()??;
        Some(Self { thread, events })
    }

    pub fn next(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    pub fn watch(&self, watches: Vec<Watch>) {
        let Some(shared) = SHARED.get() else { return };
        {
            let mut watched = shared.watched.lock().unwrap_or_else(|e| e.into_inner());
            if *watched == watches {
                return;
            }
            *watched = watches;
        }
        let _ = unsafe { PostThreadMessageW(self.thread, REREGISTER, WPARAM(0), LPARAM(0)) };
    }

    pub fn record(&self, recording: bool) {
        if let Some(shared) = SHARED.get() {
            shared.recording.store(recording, Ordering::Relaxed);
        }
    }
}

pub fn typed_char(vk: u16) -> Option<char> {
    let code = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_CHAR) } & 0xFFFF;
    char::from_u32(code).filter(|typed| typed.is_ascii_graphic() || typed.is_alphanumeric())
}

fn release_raw_input() {
    let devices = [2, 6].map(|usage| RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: RIDEV_REMOVE,
        hwndTarget: Default::default(),
    });
    let _ = unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) };
}

fn run(made: Sender<Option<u32>>) {
    let mut message = MSG::default();
    let hook = unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let module = GetModuleHandleW(None).ok().map(|module| HINSTANCE(module.0));
        let _ = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_callback), module, 0);
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_callback), module, 0)
    };
    if hook.is_err() {
        let _ = made.send(None);
        return;
    }
    let _ = made.send(Some(unsafe { GetCurrentThreadId() }));
    let mut registered = 0;
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        match message.message {
            REREGISTER => registered = register(registered),
            WM_HOTKEY => {
                let packed = message.lParam.0 as u32;
                let key = Key { vk: (packed >> 16) as u16, mods: (packed & 0xF) as u8 };
                if let Some(shared) = SHARED.get() {
                    shared.send(Event::Pressed { key, repeat: false });
                }
            }
            _ => {}
        }
    }
}

fn register(previous: i32) -> i32 {
    for id in 0..previous {
        let _ = unsafe { UnregisterHotKey(None, id) };
    }
    let Some(shared) = SHARED.get() else { return 0 };
    let watched = shared.watched.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut id = 0;
    for watch in watched.into_iter().filter(|watch| watch.key.vk < MOUSE) {
        let mut modifiers = HOT_KEY_MODIFIERS(u32::from(watch.key.mods));
        if !watch.repeats {
            modifiers |= MOD_NOREPEAT;
        }
        let _ = unsafe { RegisterHotKey(None, id, modifiers, u32::from(watch.key.vk)) };
        id += 1;
    }
    id
}

#[derive(Default)]
struct State {
    held: u32,
    recorded: u32,
    swallowed_buttons: Vec<u32>,
    wheel: u32,
}

#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Pass,
    Swallow(Option<Event>),
}

fn is_modifier(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn is_mouse_button(vk: u32) -> bool {
    (u32::from(MOUSE)..u32::from(WHEEL)).contains(&vk)
}

fn is_primary_button(vk: u32) -> bool {
    vk == u32::from(MOUSE) + 1 || vk == u32::from(MOUSE) + 2
}

fn seen(
    state: &mut State,
    vk: u32,
    down: bool,
    mods: u8,
    recording: bool,
    watched: &[Watch],
) -> Seen {
    if vk == u32::from(MASK_KEY) {
        return Seen::Pass;
    }
    if !down {
        if state.held == vk {
            state.held = 0;
        }
        if state.recorded == vk {
            state.recorded = 0;
        }
        if let Some(index) = state.swallowed_buttons.iter().position(|button| *button == vk) {
            state.swallowed_buttons.swap_remove(index);
            return Seen::Swallow(None);
        }
        return Seen::Pass;
    }
    if state.recorded == vk {
        return Seen::Swallow(None);
    }
    if recording {
        if is_modifier(vk) || (mods == 0 && is_primary_button(vk)) {
            return Seen::Pass;
        }
        state.recorded = vk;
        let event = match vk {
            ESCAPE if mods == 0 => Event::Cancelled,
            BACKSPACE if mods == 0 => Event::Cleared,
            _ => Event::Recorded(Key { vk: vk as u16, mods }),
        };
        return Seen::Swallow(Some(event));
    }
    let key = Key { vk: vk as u16, mods };
    if !watched.iter().any(|watch| watch.key == key) {
        if !is_modifier(vk) {
            state.held = 0;
        }
        return Seen::Pass;
    }
    let repeat = std::mem::replace(&mut state.held, vk) == vk;
    Seen::Swallow(Some(Event::Pressed { key, repeat }))
}

fn down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(i32::from(key.0)) as u16 & 0x8000 != 0 }
}

fn held_mods() -> u8 {
    [
        (down(VK_MENU), ALT),
        (down(VK_CONTROL), CTRL),
        (down(VK_SHIFT), SHIFT),
        (down(VK_LWIN) || down(VK_RWIN), WIN),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |mods, (_, bit)| mods | bit)
}

fn foreground_is_ours() -> bool {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)) };
    process == unsafe { GetCurrentProcessId() }
}

fn press_mask_key() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(MASK_KEY),
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

fn handle(vk: u32, down: bool) -> bool {
    let Some(shared) = SHARED.get() else { return false };
    let mods = if down { held_mods() } else { 0 };
    let mut recording = shared.recording.load(Ordering::Relaxed);
    if recording && down && !foreground_is_ours() {
        recording = false;
        shared.recording.store(false, Ordering::Relaxed);
        shared.send(Event::Cancelled);
    }
    let what = {
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let watched = shared.watched.lock().unwrap_or_else(|e| e.into_inner());
        let what = seen(&mut state, vk, down, mods, recording, &watched);
        if down && is_mouse_button(vk) && matches!(what, Seen::Swallow(_)) {
            state.swallowed_buttons.push(vk);
        }
        what
    };
    let Seen::Swallow(event) = what else { return false };
    if let Some(event) = event {
        if !matches!(event, Event::Pressed { .. }) {
            shared.recording.store(false, Ordering::Relaxed);
        }
        shared.send(event);
    }
    if mods & (ALT | WIN) != 0 {
        press_mask_key();
    }
    true
}

fn key_code(key: &KBDLLHOOKSTRUCT) -> u32 {
    if key.vkCode != 0 && key.vkCode != 0xFF {
        return key.vkCode;
    }
    u32::from(SCAN) | (key.scanCode & 0xFF) | ((key.flags.0 & 1) << 8)
}

unsafe extern "system" fn keyboard_callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let down = match wparam.0 as u32 {
        WM_KEYDOWN | WM_SYSKEYDOWN => Some(true),
        WM_KEYUP | WM_SYSKEYUP => Some(false),
        _ => None,
    };
    if code == HC_ACTION as i32
        && let Some(down) = down
        && handle(key_code(unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) }), down)
    {
        return LRESULT(1);
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn mouse_button(message: u32, data: u32) -> Option<(u32, bool)> {
    let (number, down) = match message {
        WM_LBUTTONDOWN => (1, true),
        WM_LBUTTONUP => (1, false),
        WM_RBUTTONDOWN => (2, true),
        WM_RBUTTONUP => (2, false),
        WM_MBUTTONDOWN => (3, true),
        WM_MBUTTONUP => (3, false),
        WM_XBUTTONDOWN => (3 + (data >> 16), true),
        WM_XBUTTONUP => (3 + (data >> 16), false),
        _ => return None,
    };
    Some((u32::from(MOUSE) + number, down))
}

fn wheel_turn(message: u32, data: u32) -> Option<(u32, u32)> {
    let delta = (data >> 16) as i16;
    let direction = match message {
        WM_MOUSEWHEEL if delta > 0 => 0,
        WM_MOUSEWHEEL => 1,
        WM_MOUSEHWHEEL if delta < 0 => 2,
        WM_MOUSEHWHEEL => 3,
        _ => return None,
    };
    Some((u32::from(WHEEL) + direction, u32::from(delta.unsigned_abs())))
}

fn click(vk: u32) -> bool {
    let swallowed = handle(vk, true);
    handle(vk, false);
    swallowed
}

fn turn(vk: u32, delta: u32) -> bool {
    let Some(shared) = SHARED.get() else { return false };
    if shared.recording.load(Ordering::Relaxed) {
        return click(vk);
    }
    let key = Key { vk: vk as u16, mods: held_mods() };
    let bound = shared
        .watched
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|watch| watch.key == key);
    if !bound {
        return false;
    }
    let notches = {
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.wheel += delta;
        let notches = state.wheel / WHEEL_NOTCH;
        state.wheel %= WHEEL_NOTCH;
        notches
    };
    for _ in 0..notches {
        click(vk);
    }
    true
}

unsafe extern "system" fn mouse_callback(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let message = wparam.0 as u32;
        let data = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) }.mouseData;
        let swallowed = if let Some((vk, down)) = mouse_button(message, data) {
            handle(vk, down)
        } else if let Some((vk, delta)) = wheel_turn(message, data) {
            turn(vk, delta)
        } else {
            false
        };
        if swallowed {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F13: u32 = 0x7C;

    fn watched() -> [Watch; 1] {
        [Watch { key: Key { vk: F13 as u16, mods: CTRL }, repeats: true }]
    }

    fn pressed(repeat: bool) -> Seen {
        Seen::Swallow(Some(Event::Pressed { key: watched()[0].key, repeat }))
    }

    #[test]
    fn bound_keys_are_swallowed_and_report_repeats() {
        let mut state = State::default();
        assert_eq!(seen(&mut state, F13, true, 0, false, &watched()), Seen::Pass);
        assert_eq!(seen(&mut state, F13, true, CTRL, false, &watched()), pressed(false));
        assert_eq!(seen(&mut state, F13, true, CTRL, false, &watched()), pressed(true));
        assert_eq!(seen(&mut state, F13, false, 0, false, &watched()), Seen::Pass);
        assert_eq!(seen(&mut state, F13, true, CTRL, false, &watched()), pressed(false));
    }

    #[test]
    fn every_mouse_button_gets_its_own_code() {
        let code = |message, data| mouse_button(message, data).map(|(vk, _)| vk);
        assert_eq!(code(WM_LBUTTONDOWN, 0), Some(u32::from(MOUSE) + 1));
        assert_eq!(code(WM_XBUTTONDOWN, 1 << 16), Some(u32::from(MOUSE) + 4));
        assert_eq!(code(WM_XBUTTONDOWN, 7 << 16), Some(u32::from(MOUSE) + 10));
    }

    #[test]
    fn a_plain_left_or_right_click_is_not_recorded() {
        let left = u32::from(MOUSE) + 1;
        let mut state = State::default();
        assert_eq!(seen(&mut state, left, true, 0, true, &[]), Seen::Pass);
        assert_eq!(
            seen(&mut state, left, true, CTRL, true, &[]),
            Seen::Swallow(Some(Event::Recorded(Key { vk: left as u16, mods: CTRL })))
        );
    }

    #[test]
    fn a_swallowed_mouse_button_keeps_its_release_from_other_apps() {
        let side = u32::from(MOUSE) + 4;
        let mut state = State::default();
        assert_eq!(seen(&mut state, side, false, 0, false, &[]), Seen::Pass);
        state.swallowed_buttons.push(side);
        assert_eq!(seen(&mut state, side, false, 0, false, &[]), Seen::Swallow(None));
        assert_eq!(seen(&mut state, side, false, 0, false, &[]), Seen::Pass);
    }

    #[test]
    fn recording_takes_one_key_and_swallows_its_repeats() {
        let mut state = State::default();
        assert_eq!(seen(&mut state, 0xA2, true, CTRL, true, &[]), Seen::Pass);
        assert_eq!(
            seen(&mut state, F13, true, CTRL, true, &[]),
            Seen::Swallow(Some(Event::Recorded(Key { vk: F13 as u16, mods: CTRL })))
        );
        assert_eq!(seen(&mut state, F13, true, CTRL, false, &watched()), Seen::Swallow(None));
        assert_eq!(seen(&mut state, F13, false, 0, false, &watched()), Seen::Pass);
        assert_eq!(seen(&mut state, F13, true, CTRL, false, &watched()), pressed(false));
    }

    #[test]
    fn escape_cancels_and_backspace_clears_a_recording() {
        let mut state = State::default();
        assert_eq!(
            seen(&mut state, ESCAPE, true, 0, true, &[]),
            Seen::Swallow(Some(Event::Cancelled))
        );
        assert_eq!(
            seen(&mut state, BACKSPACE, true, 0, true, &[]),
            Seen::Swallow(Some(Event::Cleared))
        );
    }
}
