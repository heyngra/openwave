use super::{
    AUTOMATIC_OUTPUT, AudioEndpoint, Bus, Capture, Device, DeviceEnumerator, Direction, Reading,
    Selection, StreamFormat, WINDOWS_DEFAULT, WasapiError, driver_mix, wave_endpoints,
};
use std::sync::Arc;

const CHANNEL_ORDER: &[&str] =
    &["Mic In", "System", "Game", "Voice Chat", "Music", "Browser", "SFX", "Aux 1", "Aux 2"];

pub(super) struct Endpoints {
    pub sources: Vec<(Reading, Option<Capture>)>,
    pub outputs: Vec<(AudioEndpoint, Device)>,
    pub external_inputs: Vec<(AudioEndpoint, Device)>,
    pub output_choices: Arc<[AudioEndpoint]>,
    pub external_choices: Arc<[AudioEndpoint]>,
    pub mix_inputs: [Option<Device>; 2],
    pub channel_outputs: [Option<Device>; driver_mix::CHANNELS.len()],
    pub microphone: Option<Device>,
    pub headphones_id: Option<String>,
    pub automatic_output: Option<usize>,
    pub universal_mode: bool,
    /// Mic In is a regular Windows microphone although Elgato's virtual channels are present.
    pub external_mic: bool,
    /// Extra microphones that have no channel yet and are not captured.
    pub unassigned_inputs: Arc<[String]>,
    /// The automatic output is whatever Windows uses by default.
    pub follow_default: bool,
}

impl Endpoints {
    pub fn discover(
        enumerator: &DeviceEnumerator,
        buffers: StreamFormat,
        selection: &Selection,
    ) -> Result<Self, WasapiError> {
        let mut sources = Vec::new();
        let mut outputs = Vec::new();
        let mut selected = None;
        let mut headphones_id: Option<String> = None;
        let mut mix_inputs: [Option<Device>; 2] = [None, None];
        let mut external_inputs = Vec::new();
        let mut microphone = None;
        let mut channel_outputs: [Option<Device>; driver_mix::CHANNELS.len()] =
            std::array::from_fn(|_| None);
        let mut endpoints = Vec::new();
        for direction in [Direction::Capture, Direction::Render] {
            let collection = enumerator.get_device_collection(direction)?;
            for device in (&collection).into_iter().flatten() {
                if wave_endpoints::virtual_serial(&device).is_some() {
                    continue;
                }
                let path = wave_endpoints::ks_path(&device);
                let channel = path.as_deref().and_then(wave_endpoints::channel_name_from_ks_path);
                let instance =
                    channel.and_then(|_| wave_endpoints::wave_instance(path.as_deref()?));
                endpoints.push((device, direction, channel, instance));
            }
        }
        let primary = primary_instance(
            endpoints.iter().filter_map(|e| e.3.as_deref()),
            selection.primary.as_deref(),
        );
        wave_endpoints::set_primary(primary);
        let owner = |name: &str| {
            endpoints
                .iter()
                .filter(|e| e.1 == Direction::Render && e.2 == Some(name))
                .filter_map(|e| e.3.as_deref())
                .min_by_key(|instance| wave_endpoints::instance_rank(instance))
        };
        let mut additional = 0;
        for (device, direction, channel, instance) in &endpoints {
            let direction = *direction;
            let device = device.clone();
            let Ok(label) = device.get_friendlyname() else { continue };
            if instance.as_deref() != primary && instance.is_some() {
                match (direction, channel) {
                    (Direction::Capture, Some("Mic In")) if additional < 3 => {
                        additional += 1;
                        let id = device.get_id()?;
                        external_inputs.push((AudioEndpoint { id, label }, device));
                    }
                    (Direction::Render, Some("Headphones")) => {
                        outputs.push((AudioEndpoint { id: device.get_id()?, label }, device));
                    }
                    // The primary device has no such channel, so use the next best one.
                    (Direction::Render, Some(name)) if owner(name) == instance.as_deref() => {
                        let (reading, capture) = open_source(
                            &device,
                            buffers,
                            name,
                            wave_endpoints::name_from_label(&label),
                        );
                        if let Some(channel) = reading.channel {
                            channel_outputs[channel] = Some(device);
                        }
                        sources.push((reading, capture));
                    }
                    _ => (),
                }
                continue;
            }
            let name = match (direction, *channel) {
                (Direction::Capture, Some("Wave Link Stream")) => {
                    mix_inputs[Bus::Stream as usize] = Some(device);
                    continue;
                }
                (Direction::Capture, Some("Wave Link Monitor")) => {
                    mix_inputs[Bus::Monitor as usize] = Some(device);
                    continue;
                }
                (Direction::Capture, None) => {
                    let id = device.get_id()?;
                    external_inputs.push((AudioEndpoint { id, label }, device));
                    continue;
                }
                (Direction::Capture, Some("Mic In")) => {
                    microphone = Some(device.clone());
                    "Mic In"
                }
                (Direction::Capture, _) => continue,
                (Direction::Render, channel @ (None | Some("Headphones"))) => {
                    let id = device.get_id()?;
                    if channel.is_some() {
                        selected = Some(outputs.len());
                        headphones_id = Some(id.clone());
                    }
                    outputs.push((AudioEndpoint { id, label }, device));
                    continue;
                }
                (Direction::Render, Some(name)) => name,
            };
            let (reading, capture) =
                open_source(&device, buffers, name, wave_endpoints::name_from_label(&label));
            if direction == Direction::Render
                && let Some(channel) = reading.channel
            {
                channel_outputs[channel] = Some(device);
            }
            sources.push((reading, capture));
        }
        let external_choices: Arc<[_]> =
            external_inputs.iter().map(|(input, _)| input.clone()).collect();
        let universal_mode = sources.is_empty();
        let external_mic = !universal_mode
            && !external_inputs.is_empty()
            && !sources.iter().any(|(reading, _)| reading.name == "Mic In")
            && primary.and_then(crate::wave3::DeviceModel::from_instance_id)
                == Some(crate::wave3::DeviceModel::VirtualAudio);
        let mut unassigned_inputs = Vec::new();
        if (universal_mode && !external_inputs.is_empty()) || external_mic {
            // Hardware mute and gain act on a connected Wave FX microphone, so it has to be Mic In.
            let mic_id = external_choices
                .iter()
                .map(|input| &input.id)
                .find(|id| wave_endpoints::is_wave_fx_endpoint(id))
                .cloned()
                .or_else(|| enumerator.get_default_device(Direction::Capture).ok()?.get_id().ok());
            let slots = if external_mic { &[][..] } else { &selection.capture_slots };
            let (plan, unassigned) =
                plan_universal_sources(&external_choices, mic_id.as_deref(), slots);
            if universal_mode {
                unassigned_inputs = unassigned;
            }
            for (input_index, channel_name) in plan {
                let (endpoint, device) = &external_inputs[input_index];
                if channel_name == "Mic In" {
                    microphone = Some(device.clone());
                }
                sources.push(open_source(device, buffers, channel_name, &endpoint.label));
            }
        }
        sources.sort_by_key(|(reading, _)| {
            CHANNEL_ORDER
                .iter()
                .position(|name| *name == reading.name)
                .unwrap_or(CHANNEL_ORDER.len())
        });
        let mut follow_default = false;
        if selected.is_none() {
            selected = enumerator
                .get_default_device(Direction::Render)
                .ok()
                .and_then(|device| device.get_id().ok())
                .and_then(|id| outputs.iter().position(|(output, _)| output.id == id));
            follow_default = selected.is_some();
            selected = selected.or_else(|| (!outputs.is_empty()).then_some(0));
        }
        let automatic_output = selected;

        let output_choices: Arc<[_]> = outputs.iter().map(|(output, _)| output.clone()).collect();

        Ok(Self {
            sources,
            outputs,
            external_inputs,
            output_choices,
            external_choices,
            mix_inputs,
            channel_outputs,
            microphone,
            headphones_id,
            automatic_output,
            universal_mode,
            external_mic,
            unassigned_inputs: unassigned_inputs.into(),
            follow_default,
        })
    }
}

fn primary_instance<'a>(
    ids: impl Iterator<Item = &'a str>,
    preferred: Option<&str>,
) -> Option<&'a str> {
    ids.min_by_key(|id| {
        let priority = crate::wave3::DeviceModel::from_instance_id(id)
            .map_or(u8::MAX, |model| model.selection_priority());
        (!preferred.is_some_and(|p| id.eq_ignore_ascii_case(p)), priority)
    })
}

#[test]
fn primary_wave_matches_user_selection_before_model_priority() {
    let mic = r"USB\VID_0FD9&PID_0070\123";
    let xlr = r"USB\VID_0FD9&PID_007D\456";
    let ids = [xlr, mic];
    assert_eq!(primary_instance(ids.into_iter(), None), Some(mic));
    assert_eq!(primary_instance(ids.into_iter(), Some(xlr)), Some(xlr));
    assert_eq!(
        wave_endpoints::wave_instance(r"\\?\usb#vid_0fd9&pid_007d&ks#456#{guid}\pcm_in_01_c_00")
            .as_deref(),
        Some(xlr)
    );
}

fn open_source(
    device: &Device,
    buffers: StreamFormat,
    name: &str,
    label: &str,
) -> (Reading, Option<Capture>) {
    match Capture::open(device, buffers) {
        Ok(capture) => (Reading::new(name, label, None), Some(capture)),
        Err(error) => (Reading::new(name, label, Some(error.to_string())), None),
    }
}

/// Picks the channel for each microphone, and lists the ones that still need a channel.
pub(super) fn plan_universal_sources(
    endpoints: &[AudioEndpoint],
    mic_id: Option<&str>,
    slots: &[(String, usize)],
) -> (Vec<(usize, &'static str)>, Vec<String>) {
    let mic = mic_id
        .and_then(|id| endpoints.iter().position(|endpoint| endpoint.id == id))
        .or_else(|| (!endpoints.is_empty()).then_some(0));
    let mut plan: Vec<_> = mic.map(|index| (index, driver_mix::CHANNELS[0])).into_iter().collect();
    let mut unassigned = Vec::new();
    for (index, endpoint) in endpoints.iter().enumerate().filter(|(i, _)| Some(*i) != mic) {
        let channel = slots
            .iter()
            .find(|(id, _)| *id == endpoint.id)
            .and_then(|(_, channel)| driver_mix::CHANNELS.get(*channel).copied())
            .filter(|name| plan.iter().all(|(_, used)| used != name));
        match channel {
            Some(name) => plan.push((index, name)),
            None => unassigned.push(endpoint.id.clone()),
        }
    }
    (plan, unassigned)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MonitorTarget {
    Default,
    Selected(Option<usize>),
}

impl MonitorTarget {
    pub fn resolve(selected: Option<usize>, follow_default: bool, fallback: bool) -> Self {
        if follow_default || (fallback && selected.is_none()) {
            Self::Default
        } else {
            Self::Selected(selected)
        }
    }
}

pub(super) struct MonitorOutput {
    pub selected_id: Option<Arc<str>>,
    pub fallback: bool,
    selected: Option<usize>,
    target: MonitorTarget,
    default_device: Option<Device>,
    default_id: Option<String>,
    /// Stay on the last physical device when Windows switches to an OpenWave channel.
    keep_last: bool,
}

impl MonitorOutput {
    pub fn new(devices: &Endpoints) -> Self {
        let selected = devices.automatic_output;
        Self {
            selected_id: selected.map(|i| Arc::from(devices.outputs[i].0.id.as_str())),
            fallback: false,
            selected,
            target: MonitorTarget::Selected(selected),
            default_device: None,
            default_id: None,
            keep_last: false,
        }
    }

    pub fn select(
        &mut self,
        id: String,
        outputs: &[(AudioEndpoint, Device)],
        automatic: Option<usize>,
        follow_default: bool,
    ) {
        self.keep_last = id == AUTOMATIC_OUTPUT && follow_default;
        if id == WINDOWS_DEFAULT || self.keep_last {
            self.selected_id = Some(Arc::from(WINDOWS_DEFAULT));
            return;
        }
        self.selected =
            if id == AUTOMATIC_OUTPUT { automatic } else { resolved_output(outputs, &id) };
        self.selected_id = self
            .selected
            .map(|i| Arc::from(outputs[i].0.id.as_str()))
            .or_else(|| (id != AUTOMATIC_OUTPUT).then(|| Arc::from(id)));
    }

    pub fn refresh(
        &mut self,
        enumerator: &DeviceEnumerator,
        default_changed: bool,
        retry: bool,
    ) -> bool {
        let follow_default = self.selected_id.as_deref() == Some(WINDOWS_DEFAULT);
        let target = MonitorTarget::resolve(self.selected, follow_default, self.fallback);
        let changed = self.target != target;
        self.target = target;
        if target != MonitorTarget::Default || !(changed || default_changed || retry) {
            return changed;
        }
        let device = default_monitor_device(enumerator);
        if device.is_none() && self.keep_last && self.default_device.is_some() && !changed {
            return false;
        }
        self.default_device = device;
        let id = self.default_device.as_ref().and_then(|device| device.get_id().ok());
        let reopen = changed || id != self.default_id || id.is_none();
        self.default_id = id;
        reopen
    }

    pub fn uses_default(&self) -> bool {
        self.target == MonitorTarget::Default
    }

    pub fn current<'a>(
        &'a self,
        outputs: &'a [(AudioEndpoint, Device)],
    ) -> (Option<&'a Device>, Option<&'a str>) {
        match self.target {
            MonitorTarget::Default => (self.default_device.as_ref(), self.default_id.as_deref()),
            MonitorTarget::Selected(Some(index)) => {
                let (endpoint, device) = &outputs[index];
                (Some(device), Some(endpoint.id.as_str()))
            }
            MonitorTarget::Selected(None) => (None, None),
        }
    }

    #[cfg(test)]
    pub fn fallback_active(&self) -> bool {
        self.selected_id.as_deref() != Some(WINDOWS_DEFAULT)
            && self.fallback
            && self.selected.is_none()
            && self.default_device.is_some()
    }
}

pub(super) fn default_monitor_device(enumerator: &DeviceEnumerator) -> Option<Device> {
    let device = enumerator.get_default_device(Direction::Render).ok()?;
    if wave_endpoints::virtual_serial(&device).is_some() {
        return None;
    }
    match wave_endpoints::channel_name(&device) {
        None | Some("Headphones") => Some(device),
        _ => None,
    }
}

pub(super) fn resolved_output<D>(outputs: &[(AudioEndpoint, D)], id: &str) -> Option<usize> {
    let mut matching = outputs.iter().enumerate().filter(|(_, (output, _))| output.matches(id));
    let (index, _) = matching.next()?;
    matching.next().is_none().then_some(index)
}

pub(super) fn stream_suppressed<D>(
    outputs: &[(AudioEndpoint, D)],
    listening: bool,
    playing_id: Option<&str>,
    stream: Option<&str>,
) -> bool {
    let stream = stream.and_then(|id| resolved_output(outputs, id));
    !listening || stream.is_some_and(|index| playing_id == Some(outputs[index].0.id.as_str()))
}

pub(super) fn is_wave_headphones(render_id: Option<&str>, headphones_id: Option<&str>) -> bool {
    render_id.is_some() && render_id == headphones_id
}
