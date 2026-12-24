use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::{
    ACTIVE_UI, MainWindow, MixerState, Page, ShortcutGroup, ShortcutRow, ShortcutState, Ui,
    edit_channel_level, publish_channel, publish_master, sync_quick_controls,
};
use crate::Mixer;
use crate::driver_mix::{self, Bus};
use crate::hotkeys::hook::{Event, Hook, Watch};
use crate::hotkeys::{self, Action, Key, MASTER};
use crate::level::Level;

const ROW_BOTH: i32 = 2;

#[derive(Clone, PartialEq)]
struct Group {
    target: String,
    name: String,
    linked: bool,
    locked: bool,
    rows: Vec<(i32, [String; 3])>,
}

#[derive(Clone, PartialEq)]
struct Place {
    page: Page,
    sheet: bool,
    channel: i32,
}

struct Recording {
    target: String,
    stream: bool,
    action: Action,
    place: Place,
}

#[derive(Default)]
struct State {
    hook: Option<Hook>,
    recording: Option<Recording>,
    groups: Vec<Group>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn notify() {
    let _ = slint::invoke_from_event_loop(process);
}

pub(super) fn wire(window: &MainWindow, mixer: &Rc<RefCell<Mixer>>) {
    let hook = Hook::start(notify);
    STATE.with_borrow_mut(|state| state.hook = hook);
    watch(&mixer.borrow());

    let shortcuts = window.global::<ShortcutState>();
    let weak = window.as_weak();
    shortcuts.on_record(move |target, stream, action| {
        let Some(window) = weak.upgrade() else { return };
        let Some(&action) = Action::ALL.get(action as usize) else { return };
        let started = STATE.with_borrow_mut(|state| {
            let Some(hook) = &state.hook else { return false };
            let again = state.recording.as_ref().is_some_and(|r| {
                r.target == target.as_str() && r.stream == stream && r.action == action
            });
            hook.record(!again);
            state.recording = (!again).then(|| Recording {
                target: target.into(),
                stream,
                action,
                place: place(&window),
            });
            true
        });
        if !started {
            let ui = window.global::<Ui>();
            ui.set_toast_text("Windows refused the keyboard hook".into());
            ui.set_toast_is_error(true);
            ui.set_toast_visible(true);
        }
        show_recording(&window);
    });

    let weak = window.as_weak();
    let m = mixer.clone();
    shortcuts.on_clear(move |target, stream, action| {
        let Some(window) = weak.upgrade() else { return };
        let Some(&action) = Action::ALL.get(action as usize) else { return };
        stop_recording(&window);
        let mut m = m.borrow_mut();
        m.config.hotkeys.set(&target, stream, action, None);
        changed(&window, &mut m);
    });

    let weak = window.as_weak();
    let m = mixer.clone();
    shortcuts.on_link_toggled(move |target| {
        let Some(window) = weak.upgrade() else { return };
        stop_recording(&window);
        let mut m = m.borrow_mut();
        m.config.hotkeys.toggle_link(&target);
        changed(&window, &mut m);
    });
}

fn changed(window: &MainWindow, m: &mut Mixer) {
    m.persist_config();
    publish(window, m);
}

fn place(window: &MainWindow) -> Place {
    let ui = window.global::<Ui>();
    Place {
        page: ui.get_page(),
        sheet: ui.get_sheet_open(),
        channel: ui.get_sheet_channel(),
    }
}

fn show_recording(window: &MainWindow) {
    let shortcuts = window.global::<ShortcutState>();
    STATE.with_borrow(|state| match &state.recording {
        Some(recording) => {
            shortcuts.set_recording_target(recording.target.as_str().into());
            shortcuts.set_recording_stream(recording.stream);
            shortcuts.set_recording_action(recording.action as i32);
        }
        None => shortcuts.set_recording_action(-1),
    });
}

fn stop_recording(window: &MainWindow) {
    STATE.with_borrow_mut(|state| {
        if let Some(hook) = &state.hook {
            hook.record(false);
        }
        state.recording = None;
    });
    show_recording(window);
}

fn faders_linked(m: &Mixer, target: &str) -> Option<bool> {
    if target == MASTER {
        return Some(false);
    }
    if let Some(index) = driver_mix::CHANNELS.iter().position(|name| *name == target) {
        return Some(m.config.strips[index].link_faders);
    }
    m.config
        .virtual_mixer
        .devices
        .iter()
        .any(|device| {
            device.spec.id == target
                && device.spec.direction == openwave::vdev::VirtualDirection::Input
        })
        .then(|| m.config.virtual_channel_mix.get(target).is_some_and(|mix| mix.linked))
}

fn watch(m: &Mixer) {
    let mut watches: Vec<Watch> = Vec::new();
    for binding in &m.config.hotkeys.bindings {
        let Some(faders) = faders_linked(m, &binding.target) else { continue };
        if binding.stream && (faders || m.config.hotkeys.linked.contains(&binding.target)) {
            continue;
        }
        let repeats = binding.action != Action::Mute;
        match watches.iter_mut().find(|watch| watch.key == binding.key) {
            Some(watch) => watch.repeats &= repeats,
            None => watches.push(Watch { key: binding.key, repeats }),
        }
    }
    STATE.with_borrow(|state| {
        if let Some(hook) = &state.hook {
            hook.watch(watches);
        }
    });
}

pub(super) fn process() {
    ACTIVE_UI.with_borrow(|ui| {
        let Some(ui) = ui else { return };
        let (Some(window), Some(mixer)) = (ui.window.upgrade(), ui.mixer.upgrade()) else {
            return;
        };
        let Ok(mut m) = mixer.try_borrow_mut() else { return };
        let mut levels_changed = false;
        while let Some(event) = STATE.with_borrow(|state| state.hook.as_ref()?.next()) {
            match event {
                Event::Pressed { key, repeat } => {
                    press(&window, &mut m, key, repeat);
                    levels_changed = true;
                }
                Event::Recorded(key) => finish_recording(&window, &mut m, Some(key)),
                Event::Cleared => finish_recording(&window, &mut m, None),
                Event::Cancelled => stop_recording(&window),
            }
        }
        if levels_changed && let Some(quick) = ui.quick.upgrade() {
            sync_quick_controls(&quick, &m);
        }
    });
}

fn finish_recording(window: &MainWindow, m: &mut Mixer, key: Option<Key>) {
    let recording = STATE.with_borrow_mut(|state| state.recording.take());
    show_recording(window);
    if let Some(recording) = recording
        && recording.place == place(window)
    {
        m.config.hotkeys.set(&recording.target, recording.stream, recording.action, key);
        changed(window, m);
    }
}

fn press(window: &MainWindow, m: &mut Mixer, key: Key, repeat: bool) {
    let bindings: Vec<_> = m
        .config
        .hotkeys
        .bindings
        .iter()
        .filter(|binding| binding.key == key && !(repeat && binding.action == Action::Mute))
        .cloned()
        .collect();
    for binding in bindings {
        let Some(faders) = faders_linked(m, &binding.target) else { continue };
        let keys_linked = m.config.hotkeys.linked.contains(&binding.target);
        if binding.stream && (faders || keys_linked) {
            continue;
        }
        let buses: &[bool] = if keys_linked && !faders {
            &[false, true]
        } else if binding.stream {
            &[true]
        } else {
            &[false]
        };
        if binding.target == MASTER {
            press_master(window, m, binding.action, buses);
        } else {
            press_channel(window, m, &binding.target, binding.action, buses, faders);
        }
    }
}

fn apply(level: &mut Level, action: Action, mute: bool) {
    if action == Action::Mute {
        level.muted = mute;
    } else {
        level.gain = hotkeys::stepped(level.gain, action);
    }
}

fn bus(stream: bool) -> Bus {
    if stream { Bus::Stream } else { Bus::Monitor }
}

fn press_master(window: &MainWindow, m: &mut Mixer, action: Action, buses: &[bool]) {
    let mute = !buses.iter().all(|&stream| m.config.masters[bus(stream) as usize].muted);
    for &stream in buses {
        let bus = bus(stream);
        apply(&mut m.config.masters[bus as usize], action, mute);
        m.apply_master(bus);
        publish_master(&window.global::<MixerState>(), bus, &m.config);
    }
}

fn channel_muted(m: &Mixer, index: usize, id: &str, stream: bool) -> bool {
    if id.is_empty() {
        let strip = &m.config.strips[index];
        if stream { strip.stream.muted } else { strip.monitor.muted }
    } else {
        m.config
            .virtual_channel_mix
            .get(id)
            .is_some_and(|mix| mix.levels[bus(stream) as usize].muted)
    }
}

fn press_channel(
    window: &MainWindow,
    m: &mut Mixer,
    target: &str,
    action: Action,
    buses: &[bool],
    follow_links: bool,
) {
    let strip = driver_mix::CHANNELS.iter().position(|name| *name == target);
    let id = if strip.is_some() { "" } else { target };
    let index = strip.unwrap_or_default();
    let mute = !buses.iter().all(|&stream| channel_muted(m, index, id, stream));
    for &stream in buses {
        edit_channel_level(m, index as i32, id, stream, follow_links, |level| {
            apply(level, action, mute);
        });
    }
    let rows = window.global::<MixerState>().get_channels();
    let row = match strip {
        Some(index) => Some(index),
        None => (0..rows.row_count())
            .find(|&row| rows.row_data(row).is_some_and(|r| r.virtual_id == id)),
    };
    if let Some(row) = row {
        publish_channel(&rows, row, id, &m.config);
    }
}

fn group(m: &Mixer, target: &str, name: &str, faders: bool) -> Group {
    let linked = faders || m.config.hotkeys.linked.contains(target);
    let row = |stream: bool| {
        Action::ALL.map(|action| {
            m.config.hotkeys.key(target, stream, action).map(hotkeys::key_name).unwrap_or_default()
        })
    };
    let rows =
        if linked { vec![(ROW_BOTH, row(false))] } else { vec![(0, row(false)), (1, row(true))] };
    Group {
        target: target.to_owned(),
        name: name.to_owned(),
        linked,
        locked: faders,
        rows,
    }
}

fn slint_group(group: &Group) -> ShortcutGroup {
    let rows: Vec<_> = group
        .rows
        .iter()
        .map(|(bus, [down, up, mute])| ShortcutRow {
            bus: *bus,
            down: down.into(),
            up: up.into(),
            mute: mute.into(),
        })
        .collect();
    ShortcutGroup {
        target: group.target.as_str().into(),
        name: group.name.as_str().into(),
        linked: group.linked,
        locked: group.locked,
        rows: ModelRc::new(VecModel::from(rows)),
    }
}

pub(super) fn publish(window: &MainWindow, m: &Mixer) {
    let moved = STATE
        .with_borrow(|state| state.recording.as_ref().is_some_and(|r| r.place != place(window)));
    if moved {
        stop_recording(window);
    }
    watch(m);
    let channels = window.global::<MixerState>().get_channels();
    let shortcuts = window.global::<ShortcutState>();
    let groups: Vec<Group> = std::iter::once(group(m, MASTER, "", false))
        .chain(channels.iter().filter(|row| !row.absent).filter_map(|row| {
            let faders = faders_linked(m, &row.raw_name)?;
            Some(group(m, &row.raw_name, &row.name, faders))
        }))
        .collect();
    STATE.with_borrow_mut(|state| {
        if state.groups != groups {
            let models: Vec<_> = groups.iter().map(slint_group).collect();
            shortcuts.set_groups(ModelRc::new(VecModel::from(models)));
            state.groups = groups;
        }
    });
}
