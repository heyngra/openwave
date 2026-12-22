use std::io::{Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::builtin_dsp::{
    BuiltinEffectConfig, CompressorConfig, EqConfig, EqPreset, NoiseGateConfig,
};

pub const MAX_PRESETS: usize = 200;
const MAX_NAME_CHARS: usize = 64;
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parts {
    pub gate: bool,
    pub eq: bool,
    pub compressor: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectPreset {
    pub id: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<NoiseGateConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq: Option<EqConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor: Option<CompressorConfig>,
}

fn same_eq(a: &EqConfig, b: &EqConfig) -> bool {
    a.enabled == b.enabled && a.same_curve(b)
}

impl EffectPreset {
    pub fn parts(&self) -> Parts {
        Parts {
            gate: self.gate.is_some(),
            eq: self.eq.is_some(),
            compressor: self.compressor.is_some(),
        }
    }

    fn set(&mut self, dsp: &BuiltinEffectConfig, parts: Parts) {
        self.gate = parts.gate.then(|| dsp.noise_gate.sanitize());
        self.eq = parts.eq.then(|| dsp.eq.sanitize());
        self.compressor = parts.compressor.then(|| dsp.compressor.sanitize());
    }

    pub fn apply(&self, dsp: &mut BuiltinEffectConfig) {
        if let Some(gate) = &self.gate {
            dsp.noise_gate = gate.clone();
        }
        if let Some(eq) = &self.eq {
            dsp.eq = eq.clone();
        }
        if let Some(compressor) = &self.compressor {
            dsp.compressor = compressor.clone();
        }
    }

    pub fn matches(&self, dsp: &BuiltinEffectConfig) -> bool {
        self.gate.as_ref().is_none_or(|gate| *gate == dsp.noise_gate)
            && self.eq.as_ref().is_none_or(|eq| same_eq(eq, &dsp.eq))
            && self.compressor.as_ref().is_none_or(|comp| *comp == dsp.compressor)
    }

    fn sanitized(mut self) -> Self {
        self.gate = self.gate.map(|gate| gate.sanitize());
        self.eq = self.eq.map(|eq| eq.sanitize());
        self.compressor = self.compressor.map(|comp| comp.sanitize());
        self
    }
}

#[derive(Serialize, Deserialize)]
struct PresetFile {
    version: u32,
    presets: Vec<EffectPreset>,
}

fn clean_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("Use a name of 1 to {MAX_NAME_CHARS} characters"));
    }
    Ok(name.to_owned())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresetLibrary {
    presets: Vec<EffectPreset>,
}

impl PresetLibrary {
    pub fn presets(&self) -> &[EffectPreset] {
        &self.presets
    }

    pub fn get(&self, id: u64) -> Option<&EffectPreset> {
        self.presets.iter().find(|preset| preset.id == id)
    }

    fn next_id(&self) -> u64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_micros() as u64);
        self.presets.iter().map(|preset| preset.id + 1).max().unwrap_or(1).max(now)
    }

    fn name_taken(&self, name: &str, except: Option<u64>) -> bool {
        let name = name.to_lowercase();
        self.presets
            .iter()
            .any(|preset| Some(preset.id) != except && preset.name.to_lowercase() == name)
    }

    fn free_name(&self, name: &str) -> String {
        if !self.name_taken(name, None) {
            return name.to_owned();
        }
        let mut number = 2;
        loop {
            let suffix = format!(" ({number})");
            let keep = MAX_NAME_CHARS - suffix.chars().count();
            let next = name.chars().take(keep).collect::<String>() + &suffix;
            if !self.name_taken(&next, None) {
                return next;
            }
            number += 1;
        }
    }

    fn room_for(&self, count: usize) -> Result<(), String> {
        if self.presets.len() + count > MAX_PRESETS {
            return Err(format!("There is room for at most {MAX_PRESETS} presets"));
        }
        Ok(())
    }

    pub fn add(
        &mut self,
        name: &str,
        dsp: &BuiltinEffectConfig,
        parts: Parts,
    ) -> Result<u64, String> {
        let name = clean_name(name)?;
        if parts == Parts::default() {
            return Err("Choose at least one effect to save".into());
        }
        if self.name_taken(&name, None) {
            return Err("A preset with that name already exists".into());
        }
        self.room_for(1)?;
        let id = self.next_id();
        let mut preset = EffectPreset { id, name, gate: None, eq: None, compressor: None };
        preset.set(dsp, parts);
        self.presets.push(preset);
        Ok(id)
    }

    pub fn update(&mut self, id: u64, dsp: &BuiltinEffectConfig) -> Option<EffectPreset> {
        let preset = self.presets.iter_mut().find(|preset| preset.id == id)?;
        let old = preset.clone();
        preset.set(dsp, old.parts());
        Some(old)
    }

    pub fn rename(&mut self, id: u64, name: &str) -> Result<(), String> {
        let name = clean_name(name)?;
        if self.name_taken(&name, Some(id)) {
            return Err("A preset with that name already exists".into());
        }
        let preset = self.presets.iter_mut().find(|preset| preset.id == id);
        preset.ok_or("Preset no longer available")?.name = name;
        Ok(())
    }

    pub fn duplicate(&mut self, id: u64) -> Result<(), String> {
        let mut copy = self.get(id).ok_or("Preset no longer available")?.clone();
        self.room_for(1)?;
        copy.id = self.next_id();
        copy.name = self.free_name(&copy.name);
        self.presets.push(copy);
        Ok(())
    }

    pub fn remove(&mut self, id: u64) {
        self.presets.retain(|preset| preset.id != id);
    }

    pub fn would_lose(
        &self,
        current: &BuiltinEffectConfig,
        linked: Option<u64>,
        target: &EffectPreset,
    ) -> bool {
        let linked = linked.and_then(|id| self.get(id));
        let default = BuiltinEffectConfig::default();

        let gate = target.gate.as_ref().is_some_and(|next| {
            let now = &current.noise_gate;
            let same = |other: &NoiseGateConfig| {
                NoiseGateConfig { enabled: now.enabled, ..other.clone() } == *now
            };
            *next != *now
                && match linked.and_then(|preset| preset.gate.as_ref()) {
                    Some(saved) => saved != now,
                    None => {
                        !same(&default.noise_gate)
                            && !self.presets.iter().filter_map(|p| p.gate.as_ref()).any(same)
                    }
                }
        });
        let compressor = target.compressor.as_ref().is_some_and(|next| {
            let now = &current.compressor;
            let same = |other: &CompressorConfig| {
                CompressorConfig { enabled: now.enabled, ..other.clone() } == *now
            };
            *next != *now
                && match linked.and_then(|preset| preset.compressor.as_ref()) {
                    Some(saved) => saved != now,
                    None => {
                        !same(&default.compressor)
                            && !self.presets.iter().filter_map(|p| p.compressor.as_ref()).any(same)
                    }
                }
        });
        let eq = target.eq.as_ref().is_some_and(|next| {
            let now = &current.eq;
            !same_eq(next, now)
                && match linked.and_then(|preset| preset.eq.as_ref()) {
                    Some(saved) => !same_eq(saved, now),
                    None => {
                        !default.eq.same_curve(now)
                            && !EqPreset::ALL.iter().any(|p| p.config().same_curve(now))
                            && !self
                                .presets
                                .iter()
                                .filter_map(|p| p.eq.as_ref())
                                .any(|saved| saved.same_curve(now))
                    }
                }
        });
        gate || eq || compressor
    }

    pub fn export(&self, only: Option<u64>) -> Result<Vec<u8>, String> {
        let presets = self
            .presets
            .iter()
            .filter(|preset| only.is_none_or(|id| preset.id == id))
            .cloned()
            .collect();
        serde_json::to_vec_pretty(&PresetFile { version: VERSION, presets })
            .map_err(|error| error.to_string())
    }

    fn parse(bytes: &[u8]) -> Result<Vec<EffectPreset>, String> {
        let file: PresetFile = serde_json::from_slice(bytes)
            .map_err(|_| "This is not an OpenWave preset file".to_owned())?;
        if file.version != VERSION {
            return Err("This preset file is from a newer OpenWave".into());
        }
        Ok(file.presets.into_iter().map(EffectPreset::sanitized).collect())
    }

    pub fn import(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let presets = Self::parse(bytes)?;
        self.room_for(presets.len())?;
        let mut next = self.clone();
        let count = presets.len();
        for mut preset in presets {
            let name = clean_name(&preset.name)?;
            preset.name = next.free_name(&name);
            preset.id = next.next_id();
            next.presets.push(preset);
        }
        *self = next;
        Ok(count)
    }

    pub fn read_file(path: &Path) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(FILE_LIMIT + 1).read_to_end(&mut bytes))
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > FILE_LIMIT {
            return Err("The preset file is too large".into());
        }
        Ok(bytes)
    }

    pub fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
        let parent =
            path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let mut staging =
            tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
        staging
            .write_all(bytes)
            .and_then(|()| staging.as_file().sync_all())
            .map_err(|error| error.to_string())?;
        staging.persist(path).map_err(|error| error.error.to_string())?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.try_exists().map_err(|error| error.to_string())? {
            return Ok(Self::default());
        }
        Ok(Self { presets: Self::parse(&Self::read_file(path)?)? })
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        Self::write_file(path, &self.export(None)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EQ_ONLY: Parts = Parts { gate: false, eq: true, compressor: false };

    fn voiced() -> BuiltinEffectConfig {
        let mut dsp = BuiltinEffectConfig { eq: EqPreset::Warmth.config(), ..Default::default() };
        dsp.eq.bands[1].as_mut().unwrap().gain_db = 5.0;
        dsp.compressor.enabled = true;
        dsp.compressor.ratio = 6.0;
        dsp
    }

    #[test]
    fn a_preset_changes_only_the_effects_it_holds() {
        let mut library = PresetLibrary::default();
        let id = library.add("Mic", &voiced(), EQ_ONLY).unwrap();
        let preset = library.get(id).unwrap();

        let mut other = BuiltinEffectConfig::default();
        other.noise_gate.enabled = true;
        preset.apply(&mut other);
        assert!(preset.matches(&other));
        assert!(other.noise_gate.enabled);
        assert_eq!(other.compressor, BuiltinEffectConfig::default().compressor);

        other.eq.bands[0].as_mut().unwrap().gain_db += 1.0;
        assert!(!preset.matches(&other));
    }

    #[test]
    fn names_are_unique_and_at_least_one_effect_is_required() {
        let mut library = PresetLibrary::default();
        let dsp = voiced();
        assert!(library.add("  ", &dsp, EQ_ONLY).is_err());
        assert!(library.add("Mic", &dsp, Parts::default()).is_err());
        let id = library.add(" My mic ", &dsp, EQ_ONLY).unwrap();
        assert!(library.add("my MIC", &dsp, EQ_ONLY).is_err());
        library.duplicate(id).unwrap();
        library.duplicate(id).unwrap();
        let names: Vec<_> = library.presets().iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["My mic", "My mic (2)", "My mic (3)"]);
        let copy = library.presets()[1].id;
        assert!(library.rename(copy, "My mic").is_err());
        library.rename(copy, "Desk").unwrap();
        library.rename(id, "my mic").unwrap();
    }

    #[test]
    fn asks_only_before_losing_unsaved_work() {
        let mut library = PresetLibrary::default();
        let saved = library.add("Mic", &voiced(), EQ_ONLY).unwrap();
        let mut flat = BuiltinEffectConfig { eq: EqPreset::Flat.config(), ..Default::default() };
        let target = library.add("Flat one", &flat, EQ_ONLY).unwrap();
        let target = library.get(target).unwrap().clone();

        assert!(!library.would_lose(&BuiltinEffectConfig::default(), None, &target));
        assert!(!library.would_lose(&voiced(), None, &target));
        assert!(!library.would_lose(&voiced(), Some(saved), &target));

        let mut edited = voiced();
        edited.eq.bands[0].as_mut().unwrap().gain_db = -9.0;
        assert!(library.would_lose(&edited, Some(saved), &target));
        assert!(library.would_lose(&edited, None, &target));
        flat.compressor.ratio = 9.0;
        assert!(!library.would_lose(&flat, None, &target));
    }

    #[test]
    fn export_and_import_rename_clashes_and_reject_other_files() {
        let mut library = PresetLibrary::default();
        let id = library.add("Mic", &voiced(), EQ_ONLY).unwrap();
        library.add("Desk", &voiced(), Parts { gate: true, ..EQ_ONLY }).unwrap();
        let one = library.export(Some(id)).unwrap();

        assert_eq!(library.import(&one), Ok(1));
        assert_eq!(library.presets()[2].name, "Mic (2)");
        assert_ne!(library.presets()[2].id, id);
        assert_eq!(library.presets()[2].eq, library.presets()[0].eq);
        assert!(library.import(b"{}").is_err());
        assert!(library.import(br#"{"version":9,"presets":[]}"#).is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("presets.json");
        assert_eq!(PresetLibrary::load(&path).unwrap(), PresetLibrary::default());
        library.save(&path).unwrap();
        assert_eq!(PresetLibrary::load(&path).unwrap(), library);
    }
}
