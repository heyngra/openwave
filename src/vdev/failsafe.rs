use std::path::PathBuf;

use wasapi::{Device, DeviceEnumerator, DeviceState, Direction, Role};

const ROLES: [Role; 3] = [Role::Console, Role::Multimedia, Role::Communications];
type Defaults = [Option<String>; 3];

pub(crate) struct PlaybackSelection {
    enumerator: DeviceEnumerator,
    saved: Defaults,
}

impl PlaybackSelection {
    pub(crate) fn snapshot() -> Result<Self, String> {
        let enumerator = DeviceEnumerator::new().map_err(|error| error.to_string())?;
        let saved = std::array::from_fn(|index| {
            enumerator
                .get_default_device_for_role(Direction::Render, ROLES[index])
                .ok()
                .and_then(|device| device.get_id().ok())
        });
        Ok(Self { enumerator, saved })
    }

    pub(crate) fn restore_if_replaced_by(&self, attached: &Device) -> Result<(), String> {
        let attached_id = attached.get_id().map_err(|error| error.to_string())?;
        if restore_defaults(&self.enumerator, &self.saved, |device| {
            device.get_id().is_ok_and(|id| id == attached_id)
        }) {
            Ok(())
        } else {
            Err("Could not restore the previous Windows playback device".into())
        }
    }
}

pub(crate) struct PlaybackDefaults {
    physical: Defaults,
    sentinel: PathBuf,
    restore: bool,
}

impl PlaybackDefaults {
    pub(crate) fn set_restore(&mut self, restore: bool) {
        self.restore = restore;
    }

    pub(crate) fn restore_now(&self) -> bool {
        !self.restore
            || DeviceEnumerator::new()
                .is_ok_and(|enumerator| restore_non_openwave_defaults(&enumerator, &self.physical))
    }

    pub(crate) fn begin(
        sentinel: PathBuf,
        restore: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let enumerator = DeviceEnumerator::new()?;
        let previous: Defaults = std::fs::read(&sentinel)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if restore {
            restore_non_openwave_defaults(&enumerator, &previous);
        }
        let physical = std::array::from_fn(|index| {
            enumerator
                .get_default_device_for_role(Direction::Render, ROLES[index])
                .ok()
                .filter(|device| crate::wave_endpoints::virtual_serial(device).is_none())
                .and_then(|device| device.get_id().ok())
                .or_else(|| previous[index].clone())
        });
        if let Some(parent) = sentinel.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut temporary = tempfile::NamedTempFile::new_in(
            sentinel.parent().ok_or("Session directory unavailable")?,
        )?;
        serde_json::to_writer(&mut temporary, &physical)?;
        temporary.persist(&sentinel)?;
        Ok(Self { physical, sentinel, restore })
    }
}

impl Drop for PlaybackDefaults {
    fn drop(&mut self) {
        if self.restore_now() {
            let _ = std::fs::remove_file(&self.sentinel);
        }
    }
}

fn restore_non_openwave_defaults(enumerator: &DeviceEnumerator, saved: &Defaults) -> bool {
    restore_defaults(enumerator, saved, |device| {
        crate::wave_endpoints::virtual_serial(device).is_some()
    })
}

fn restore_defaults(
    enumerator: &DeviceEnumerator,
    saved: &Defaults,
    replaced_by: impl Fn(&Device) -> bool,
) -> bool {
    let mut restored = true;
    for (role, saved) in ROLES.into_iter().zip(saved) {
        let Some(id) = saved else { continue };
        if enumerator.get_default_device_for_role(Direction::Render, role).is_ok_and(|device| {
            replaced_by(&device) && device.get_id().is_ok_and(|current| current != *id)
        }) && enumerator
            .get_device(id)
            .is_ok_and(|device| matches!(device.get_state(), Ok(DeviceState::Active)))
        {
            restored &= crate::wave_endpoints::set_default_playback(id, role).is_ok();
        }
    }
    restored
}
