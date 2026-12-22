use super::*;
use openwave::effect_presets::{EffectPreset, Parts, PresetLibrary};
use slint::{Model, ModelRc, VecModel};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Store {
    library: PresetLibrary,
    path: Option<PathBuf>,
    pending: Option<(String, u64)>,
}

impl Store {
    fn change<T>(
        &mut self,
        edit: impl FnOnce(&mut PresetLibrary) -> Result<T, String>,
    ) -> Result<T, String> {
        let path = self.path.as_ref().ok_or("The preset file could not be read")?;
        let mut next = self.library.clone();
        let result = edit(&mut next)?;
        next.save(path)?;
        self.library = next;
        Ok(result)
    }

    fn id_at(&self, index: i32) -> Option<u64> {
        let index = usize::try_from(index).ok()?;
        Some(self.library.presets().get(index)?.id)
    }
}

fn channel_key(virtual_id: &str, index: usize) -> String {
    if virtual_id.is_empty() {
        format!("input:{}", driver_mix::CHANNELS[index])
    } else {
        format!("virtual:{virtual_id}")
    }
}

fn selected_key(m: &Mixer) -> String {
    channel_key(m.rack_virtual_target.as_deref().unwrap_or_default(), m.rack_target)
}

fn selected_dsp(m: &Mixer) -> BuiltinEffectConfig {
    let default_mix = crate::vdev_mixer::ChannelMix::default();
    channel_dsp(m, m.rack_target, &default_mix).clone()
}

fn linked(m: &Mixer, key: &str) -> Option<u64> {
    let id = *m.config.preset_links.get(key)?;
    m.rack_actions.presets.library.get(id).map(|preset| preset.id)
}

fn load(m: &mut Mixer, preset: &EffectPreset) {
    let key = selected_key(m);
    edit_channel_dsp(m, |dsp| preset.apply(dsp));
    m.config.preset_links.insert(key, preset.id);
}

fn pending_target(m: &Mixer) -> Option<u64> {
    let (channel, id) = m.rack_actions.presets.pending.as_ref()?;
    (*channel == selected_key(m)).then_some(*id)
}

fn load_pending(m: &mut Mixer) {
    let pending = pending_target(m);
    m.rack_actions.presets.pending = None;
    if let Some(preset) = pending.and_then(|id| m.rack_actions.presets.library.get(id)).cloned() {
        load(m, &preset);
    }
}

fn save_linked(m: &mut Mixer) -> Result<(), String> {
    let key = selected_key(m);
    let Some(id) = linked(m, &key) else { return Ok(()) };
    let dsp = selected_dsp(m);
    let old = m.rack_actions.presets.change(|library| Ok(library.update(id, &dsp)))?;
    let (Some(old), Some(new)) = (old, m.rack_actions.presets.library.get(id).cloned()) else {
        return Ok(());
    };

    let others: Vec<String> = m
        .config
        .preset_links
        .iter()
        .filter(|&(other, &linked)| linked == id && *other != key)
        .map(|(other, _)| other.clone())
        .collect();
    let mut inputs_changed = false;
    for other in others {
        if let Some(virtual_id) = other.strip_prefix("virtual:") {
            let follows = m
                .config
                .virtual_channel_mix
                .get(virtual_id)
                .is_some_and(|mix| old.matches(&mix.dsp));
            if follows {
                edit_virtual_channel(m, virtual_id, |mix| new.apply(&mut mix.dsp));
            }
        } else if let Some(index) =
            (0..driver_mix::CHANNELS.len()).find(|&index| channel_key("", index) == other)
        {
            let dsp = &mut m.config.strips[index].builtin_dsp;
            if old.matches(dsp) {
                new.apply(dsp);
                inputs_changed = true;
            }
        }
    }
    if inputs_changed {
        m.sync_builtin_dsp();
    }
    Ok(())
}

fn pick(m: &mut Mixer, index: i32) -> PresetSheet {
    let key = selected_key(m);
    let Some(id) = m.rack_actions.presets.id_at(index - 1) else {
        m.config.preset_links.remove(&key);
        return PresetSheet::None;
    };
    let Some(target) = m.rack_actions.presets.library.get(id).cloned() else {
        return PresetSheet::None;
    };
    let dsp = selected_dsp(m);
    if m.rack_actions.presets.library.would_lose(&dsp, linked(m, &key), &target) {
        m.rack_actions.presets.pending = Some((key, id));
        PresetSheet::Unsaved
    } else {
        load(m, &target);
        PresetSheet::None
    }
}

fn keep(m: &mut Mixer) -> Result<PresetSheet, String> {
    let key = selected_key(m);
    let pending = pending_target(m);
    let store = &m.rack_actions.presets;
    let target = pending.and_then(|id| store.library.get(id));
    let (Some(id), Some(target)) = (linked(m, &key), target) else {
        return Ok(PresetSheet::SaveAs);
    };
    let dsp = selected_dsp(m);
    let mut updated = store.library.clone();
    updated.update(id, &dsp);
    if updated.would_lose(&dsp, Some(id), target) {
        return Ok(PresetSheet::SaveAs);
    }
    save_linked(m)?;
    load_pending(m);
    Ok(PresetSheet::None)
}

fn save_as(m: &mut Mixer, name: &str, parts: Parts) -> Result<(), String> {
    let key = selected_key(m);
    let dsp = selected_dsp(m);
    let id = m.rack_actions.presets.change(|library| library.add(name, &dsp, parts))?;
    m.config.preset_links.insert(key, id);
    load_pending(m);
    Ok(())
}

fn export(mixer: &RefCell<Mixer>, index: i32) -> Result<Option<String>, String> {
    let bytes = {
        let m = mixer.borrow();
        let store = &m.rack_actions.presets;
        store.library.export(store.id_at(index))?
    };
    let Some(path) = preset::dialog(true, preset::FileKind::EffectPresets)? else {
        return Ok(None);
    };
    PresetLibrary::write_file(&path, &bytes)?;
    Ok(Some("Presets exported".into()))
}

fn import(mixer: &RefCell<Mixer>) -> Result<Option<String>, String> {
    let Some(path) = preset::dialog(false, preset::FileKind::EffectPresets)? else {
        return Ok(None);
    };
    let bytes = PresetLibrary::read_file(&path)?;
    let count = mixer.borrow_mut().rack_actions.presets.change(|library| library.import(&bytes))?;
    Ok(Some(format!("Imported presets: {count}")))
}

pub(super) fn show(window: &MainWindow, m: &Mixer) {
    let fx = window.global::<EffectsState>();
    let library = &m.rack_actions.presets.library;
    let dsp = selected_dsp(m);
    let current = linked(m, &selected_key(m));
    let dirty = current.and_then(|id| library.get(id)).is_some_and(|preset| !preset.matches(&dsp));

    let mut names = vec![SharedString::new()];
    let mut selected = 0;
    for (index, preset) in library.presets().iter().enumerate() {
        let mark = if current == Some(preset.id) {
            selected = index as i32 + 1;
            if dirty { " *" } else { "" }
        } else {
            ""
        };
        names.push(format!("{}{mark}", preset.name).into());
    }

    let channels = window.global::<MixerState>().get_channels();
    let rows: Vec<PresetRow> = library
        .presets()
        .iter()
        .map(|preset| {
            let used_by: Vec<String> = channels
                .iter()
                .filter(|channel| !channel.absent)
                .filter(|channel| {
                    let index = (channel.index.max(0) as usize).min(driver_mix::CHANNELS.len() - 1);
                    let key = channel_key(&channel.virtual_id, index);
                    m.config.preset_links.get(&key) == Some(&preset.id)
                })
                .map(|channel| channel.name.to_string())
                .collect();
            let parts = preset.parts();
            PresetRow {
                name: preset.name.as_str().into(),
                gate: parts.gate,
                eq: parts.eq,
                compressor: parts.compressor,
                used_by: used_by.join(", ").into(),
            }
        })
        .collect();

    if let Some(model) = fx.get_preset_names().as_any().downcast_ref::<VecModel<SharedString>>() {
        sync_vec_model(model, &names);
    }
    if let Some(model) = fx.get_preset_rows().as_any().downcast_ref::<VecModel<PresetRow>>() {
        sync_vec_model(model, &rows);
    }
    fx.set_preset_index(selected);
    fx.set_preset_dirty(dirty);
}

fn report(window: &slint::Weak<MainWindow>, mixer: &RefCell<Mixer>, message: Option<String>) {
    let Some(window) = window.upgrade() else { return };
    window.global::<EffectsState>().set_preset_message(message.unwrap_or_default().into());
    show(&window, &mixer.borrow());
}

fn set_sheet(window: &slint::Weak<MainWindow>, sheet: PresetSheet) {
    if let Some(window) = window.upgrade() {
        window.global::<EffectsState>().set_preset_sheet(sheet);
    }
}

pub(super) fn wire_callbacks(window: &MainWindow, mixer: &Rc<RefCell<Mixer>>) {
    let fx = window.global::<EffectsState>();
    fx.set_preset_names(ModelRc::from(Rc::new(VecModel::<SharedString>::default())));
    fx.set_preset_rows(ModelRc::from(Rc::new(VecModel::<PresetRow>::default())));

    if let Some(path) =
        openwave_config_path().map(|path| path.with_file_name("effect-presets.json"))
    {
        let mut m = mixer.borrow_mut();
        match PresetLibrary::load(&path) {
            Ok(library) => {
                m.rack_actions.presets.library = library;
                m.rack_actions.presets.path = Some(path);
            }
            Err(error) => {
                m.rack_actions.error =
                    Some(format!("Presets were not loaded. {error} ({})", path.display()));
            }
        }
    }

    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_pick(move |index| {
        let sheet = pick(&mut m.borrow_mut(), index);
        set_sheet(&w, sheet);
        report(&w, &m, None);
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_save(move || {
        let result = save_linked(&mut m.borrow_mut());
        report(&w, &m, result.err());
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_open(move |sheet| {
        m.borrow_mut().rack_actions.presets.pending = None;
        set_sheet(&w, sheet);
        report(&w, &m, None);
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_close(move || {
        m.borrow_mut().rack_actions.presets.pending = None;
        set_sheet(&w, PresetSheet::None);
        report(&w, &m, None);
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_discard(move || {
        load_pending(&mut m.borrow_mut());
        set_sheet(&w, PresetSheet::None);
        report(&w, &m, None);
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_keep(move || {
        let result = keep(&mut m.borrow_mut());
        let error = match result {
            Ok(sheet) => {
                set_sheet(&w, sheet);
                None
            }
            Err(error) => Some(error),
        };
        report(&w, &m, error);
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_save_as(move |name, gate, eq, compressor| {
        let parts = Parts { gate, eq, compressor };
        let result = save_as(&mut m.borrow_mut(), &name, parts);
        if result.is_ok() {
            set_sheet(&w, PresetSheet::None);
        }
        report(&w, &m, result.err());
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_rename(move |index, name| {
        let result = {
            let mut m = m.borrow_mut();
            let store = &mut m.rack_actions.presets;
            match store.id_at(index) {
                Some(id) => store.change(|library| library.rename(id, &name)),
                None => Ok(()),
            }
        };
        report(&w, &m, result.err());
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_duplicate(move |index| {
        let result = {
            let mut m = m.borrow_mut();
            let store = &mut m.rack_actions.presets;
            match store.id_at(index) {
                Some(id) => store.change(|library| library.duplicate(id)),
                None => Ok(()),
            }
        };
        report(&w, &m, result.err());
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_delete(move |index| {
        let result = {
            let mut m = m.borrow_mut();
            match m.rack_actions.presets.id_at(index) {
                Some(id) => {
                    let removed = m.rack_actions.presets.change(|library| {
                        library.remove(id);
                        Ok(())
                    });
                    if removed.is_ok() {
                        m.config.preset_links.retain(|_, linked| *linked != id);
                    }
                    removed
                }
                None => Ok(()),
            }
        };
        report(&w, &m, result.err());
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_export(move |index| {
        let message = export(&m, index).unwrap_or_else(Some);
        report(&w, &m, message);
    });
    let (w, m) = (window.as_weak(), mixer.clone());
    fx.on_preset_import(move || {
        let message = import(&m).unwrap_or_else(Some);
        report(&w, &m, message);
    });
}
