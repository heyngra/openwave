use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use openwave::vdev::{UsbipVirtualBackend, VirtualBackend, VirtualDeviceSpec, VirtualDirection};

use crate::driver_mix::Bus;
use crate::usbip_installer::{self, SetupOutcome};
use crate::vdev_failsafe::PlaybackSelection;
use crate::vdev_mixer::{Config, Endpoint, Graph};

pub(crate) struct Request {
    pub config: Config,
    pub restore_default: bool,
}

pub(crate) enum Response {
    /// The attached devices, and a message about any that could not be attached.
    Active(Graph, Option<String>),
    RestartRequired(Config, Option<String>),
}

enum ApplyError {
    Attach(String),
    Other(String),
}

impl From<String> for ApplyError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

pub(crate) struct Controller {
    send: Option<Sender<Request>>,
    pub read: Receiver<Result<Response, String>>,
    thread: Option<thread::JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
}

impl Controller {
    pub fn start(wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let (send, requests) = mpsc::channel::<Request>();
        let (replies, read) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let worker_stopping = stopping.clone();
        let thread =
            thread::Builder::new().name("openwave-virtual-devices".into()).spawn(move || {
                if let Err(error) = wasapi::initialize_mta().ok() {
                    let _ = replies.send(Err(error.to_string()));
                    wake();
                    return;
                }
                {
                    let mut backend = None;
                    let mut defaults = None;
                    let mut pcm = Vec::new();
                    let mut unattached = HashSet::new();
                    for request in requests {
                        if let Some(defaults) = &mut defaults {
                            crate::vdev_failsafe::PlaybackDefaults::set_restore(
                                defaults,
                                request.restore_default,
                            );
                        }
                        let result = (|| {
                            let config = request.config;
                            config.validate()?;
                            if config.devices.is_empty() && backend.is_none() {
                                return Ok(Response::Active(
                                    Graph { config, ..Default::default() },
                                    None,
                                ));
                            }
                            let mut restart_requested = false;
                            if backend.is_none() {
                                match usbip_installer::ensure_installed(&worker_stopping)? {
                                    SetupOutcome::Ready { restart_requested: requested } => {
                                        restart_requested = requested
                                    }
                                    SetupOutcome::RestartRequired => {
                                        return Ok(Response::RestartRequired(config, None));
                                    }
                                }
                                let started = UsbipVirtualBackend::start(
                                    crate::wave_endpoints::rename_virtual_endpoint,
                                )?;
                                let sentinel = crate::config::config_path()
                                    .ok_or("App data folder unavailable")?
                                    .with_file_name("active_session.json");
                                defaults = Some(
                                    crate::vdev_failsafe::PlaybackDefaults::begin(
                                        sentinel,
                                        request.restore_default,
                                    )
                                    .map_err(|error| error.to_string())?,
                                );
                                backend = Some(started);
                            }
                            let started = backend
                                .as_mut()
                                .ok_or("Virtual audio device backend unavailable")?;
                            let warning = match apply(
                                started,
                                &mut pcm,
                                &mut unattached,
                                &config,
                                restart_requested,
                            ) {
                                Ok(warning) => warning,
                                Err(ApplyError::Attach(error)) if restart_requested => {
                                    drop(defaults.take());
                                    drop(backend.take());
                                    return Ok(Response::RestartRequired(config, Some(error)));
                                }
                                Err(ApplyError::Attach(error) | ApplyError::Other(error)) => {
                                    return Err(error);
                                }
                            };
                            Ok(Response::Active(
                                Graph { config, pcm: pcm.clone(), ..Default::default() },
                                warning,
                            ))
                        })();
                        if replies.send(result).is_err() {
                            break;
                        }
                        wake();
                    }
                    drop(defaults);
                    drop(backend);
                }
                unsafe { wasapi::deinitialize() };
            })?;
        Ok(Self { send: Some(send), read, thread: Some(thread), stopping })
    }

    pub fn send(&self, request: Request) -> Result<(), String> {
        self.send
            .as_ref()
            .ok_or("Virtual device worker stopped")?
            .send(request)
            .map_err(|_| "Virtual device worker stopped".into())
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.send.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn each_virtual_device_reply_is_ready_when_the_ui_is_notified() {
    let (wake, notifications) = mpsc::channel();
    let controller = Controller::start(move || {
        let _ = wake.send(());
    })
    .unwrap();
    for setup_finished in [false, true, false] {
        controller
            .send(Request {
                config: Config { setup_finished, ..Default::default() },
                restore_default: false,
            })
            .unwrap();
        notifications.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let Response::Active(graph, None) = controller.read.try_recv().unwrap().unwrap() else {
            panic!("empty configuration requested a restart");
        };
        assert_eq!(graph.config.setup_finished, setup_finished);
        assert!(notifications.try_recv().is_err());
    }
}

fn apply(
    backend: &mut UsbipVirtualBackend,
    pcm: &mut Vec<(String, std::sync::Arc<openwave::vdev::Pcm>)>,
    unattached: &mut HashSet<String>,
    config: &Config,
    verify_endpoints: bool,
) -> Result<Option<String>, ApplyError> {
    let previous = backend.list_devices();
    let mut created = Vec::<(String, std::sync::Arc<openwave::vdev::Pcm>)>::new();
    let mut renamed = Vec::<&VirtualDeviceSpec>::new();
    let mut failed = Vec::<(String, String)>::new();
    let mut warnings = Vec::new();
    let change = (|| {
        for endpoint in &config.devices {
            let spec = &endpoint.spec;
            if let Some(old) = previous.iter().find(|old| old.id == spec.id) {
                if old.direction != spec.direction
                    || old.sample_rate != spec.sample_rate
                    || old.channels != spec.channels
                {
                    return Err(ApplyError::Other(
                        "An existing virtual device has a different audio format or direction"
                            .into(),
                    ));
                }
                if old.name != spec.name {
                    backend.rename_device(&spec.id, &spec.name)?;
                    renamed.push(old);
                }
            } else {
                let playback = (spec.direction == VirtualDirection::Input)
                    .then(PlaybackSelection::snapshot)
                    .transpose()?;
                let pcm = match backend.create_device(spec.clone()) {
                    Ok(pcm) => pcm,
                    Err(error) if verify_endpoints => return Err(ApplyError::Attach(error)),
                    Err(error) => {
                        failed.push((spec.id.clone(), format!("{}: {error}", spec.name)));
                        continue;
                    }
                };
                created.push((spec.id.clone(), pcm));
                if verify_endpoints || playback.is_some() {
                    match crate::wave_endpoints::wait_virtual_attachment(spec) {
                        Ok(Some(attached)) => {
                            if let Some(playback) = playback {
                                playback.restore_if_replaced_by(&attached)?;
                            }
                        }
                        Ok(None) => warnings
                            .push(format!("{} is turned off in Windows Sound settings", spec.name)),
                        Err(error) if verify_endpoints => return Err(ApplyError::Attach(error)),
                        Err(error) => {
                            created.pop();
                            let _ = backend.remove_device(&spec.id);
                            failed.push((spec.id.clone(), error));
                        }
                    }
                }
            }
        }
        // Keep the devices that work, but reject a request whose only new devices all failed.
        if created.is_empty()
            && let Some((_, error)) = failed.iter().find(|(id, _)| !unattached.contains(id))
        {
            return Err(ApplyError::Attach(error.clone()));
        }
        Ok(())
    })();
    if let Err(error) = change {
        for (id, _) in &created {
            let _ = backend.remove_device(id);
        }
        for original in renamed {
            let _ = backend.rename_device(&original.id, &original.name);
        }
        return Err(error);
    }
    for spec in previous {
        if !config.devices.iter().any(|endpoint| endpoint.spec.id == spec.id) {
            backend.remove_device(&spec.id)?;
            pcm.retain(|(id, _)| id != &spec.id);
        }
    }
    pcm.extend(created);
    warnings.extend(failed.iter().map(|(_, error)| error.clone()));
    *unattached = failed.into_iter().map(|(id, _)| id).collect();
    Ok((!warnings.is_empty()).then(|| warnings.join(". ")))
}

pub(crate) fn new_endpoint(
    name: &str,
    direction: VirtualDirection,
    bus: Option<Bus>,
) -> Result<Endpoint, String> {
    let id = unsafe { windows::Win32::System::Com::CoCreateGuid() }
        .map_err(|error| error.to_string())?;
    Ok(Endpoint {
        spec: VirtualDeviceSpec {
            id: format!("{id:?}").trim_matches(['{', '}']).to_ascii_lowercase(),
            name: name.trim().into(),
            direction,
            sample_rate: crate::audio::SAMPLE_RATE as u32,
            channels: 2,
        },
        bus,
        master: (direction == VirtualDirection::Output && bus.is_none())
            .then(|| crate::level::Level::new(1.0)),
        playback: None,
    })
}

pub(crate) fn add_preset(config: &mut Config, preset: i32) -> Result<(), String> {
    let (inputs, outputs): (&[&str], &[Bus]) = match preset {
        0 => (&["System", "Game", "Voice Chat", "Music", "Browser"], &Bus::ALL),
        1 => (&["System", "Game"], &[Bus::Stream]),
        2 => (&[], &[]),
        _ => return Err("Unknown virtual device preset".into()),
    };
    for name in inputs {
        config.devices.push(new_endpoint(name, VirtualDirection::Input, None)?);
    }
    for &bus in outputs {
        config.devices.push(new_endpoint(bus.name(), VirtualDirection::Output, Some(bus))?);
    }
    config.setup_finished = true;
    Ok(())
}
