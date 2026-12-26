//! An explicit input is scoped to the tray process. Neither CPAL device IDs nor
//! the list of other inputs belongs in settings, recordings or diagnostics.
use super::{CaptureRuntimeError, WalCaptureRuntime};
use cpal::traits::{DeviceTrait, HostTrait};
use serde::Serialize;
use std::collections::HashSet;
use std::path::PathBuf;

#[cfg(target_os = "macos")]
mod macos;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    id: cpal::DeviceId,
    label: String,
}

// Only offer explicitly named ALSA hardware. Default/Pulse/PipeWire routes
// can follow a new input without changing their name. Numeric card indices
// can be reused after a hot-plug. System default remains an explicit choice.
#[cfg(any(test, not(target_os = "macos")))]
fn named_alsa_hardware(id: &str) -> bool {
    let Some((card, device)) = id
        .strip_prefix("hw:CARD=")
        .or_else(|| id.strip_prefix("plughw:CARD="))
        .and_then(|tail| tail.split_once(",DEV="))
    else {
        return false;
    };
    card.bytes().any(|b| b.is_ascii_alphabetic())
        && card
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && !device.is_empty()
        && device.bytes().all(|b| b.is_ascii_digit())
}

fn display_label(id: &str, name: &str) -> Option<String> {
    let name = name.trim();
    // CPAL's ALSA backend substitutes the PCM ID when no description exists.
    if id.is_empty() || name.is_empty() || name.contains(id) || name.chars().any(char::is_control) {
        return None;
    }
    Some(name.to_owned())
}

#[cfg(not(target_os = "macos"))]
fn described(device: &cpal::Device) -> Option<Endpoint> {
    let id = device.id().ok()?;
    let label = display_label(&id.1, device.description().ok()?.name())?;
    Some(Endpoint { id, label })
}

#[cfg(not(target_os = "macos"))]
fn endpoint(device: &cpal::Device) -> Option<Endpoint> {
    let result = described(device)?;
    if result.id.0.name() == "Alsa" && !named_alsa_hardware(&result.id.1) {
        return None;
    }
    Some(result)
}

pub(super) fn status_label(device: &cpal::Device, selected: Option<&Endpoint>) -> String {
    if let Some(selected) = selected {
        return selected.label.clone();
    }
    described(device)
        .map(|source| source.label)
        .unwrap_or_else(|| "System default".into())
}

#[cfg(target_os = "macos")]
use endpoint as described;
#[cfg(target_os = "macos")]
pub(crate) use macos::enumerate;

#[cfg(target_os = "macos")]
fn endpoint(device: &cpal::Device) -> Option<Endpoint> {
    let id = device.id().ok()?;
    enumerate().ok()?.into_iter().find(|source| source.id == id)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn enumerate() -> Result<Vec<Endpoint>, String> {
    let devices = cpal::default_host()
        .input_devices()
        .map_err(|_| "Could not list microphones. Check audio settings.")?;
    Ok(devices.filter_map(|device| endpoint(&device)).collect())
}

/// Diagnostics return only a count. Avoid CPAL's input stream probe on
/// macOS here just as in the chooser. Other platforms count all routes,
/// including routes offered only through System default.
pub(crate) fn diagnostic_count() -> usize {
    #[cfg(target_os = "macos")]
    {
        enumerate().map(|inputs| inputs.len()).unwrap_or(0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        cpal::default_host()
            .input_devices()
            .map(|devices| devices.count())
            .unwrap_or(0)
    }
}

fn resolve_with<T>(
    selected: Option<&Endpoint>,
    default: impl FnOnce() -> Option<T>,
    lookup: impl FnOnce(&cpal::DeviceId) -> Option<T>,
    identify: impl FnOnce(&T) -> Option<Endpoint>,
) -> Result<T, CaptureRuntimeError> {
    let Some(endpoint) = selected else {
        return default().ok_or(CaptureRuntimeError::NoInputDevice);
    };
    // Device indices can be recycled. Check the original endpoint and label
    // again before opening the stream or creating a recording file.
    let device = lookup(&endpoint.id).ok_or(CaptureRuntimeError::SelectedInputUnavailable)?;
    if identify(&device).as_ref() != Some(endpoint) {
        return Err(CaptureRuntimeError::SelectedInputUnavailable);
    }
    Ok(device)
}

pub(super) fn resolve(selected: Option<&Endpoint>) -> Result<cpal::Device, CaptureRuntimeError> {
    let host = cpal::default_host();
    resolve_with(
        selected,
        || host.default_input_device(),
        |id| {
            let device = host.device_by_id(id)?;
            #[cfg(not(target_os = "macos"))]
            if !device.supports_input() {
                return None;
            }
            Some(device)
        },
        endpoint,
    )
}

pub(crate) fn available(choice: &Endpoint) -> bool {
    #[cfg(target_os = "macos")]
    return resolve(Some(choice)).is_ok();
    #[cfg(not(target_os = "macos"))]
    resolve(Some(choice)).is_ok_and(|device| super::choose_input_config(&device).is_ok())
}

impl WalCaptureRuntime {
    pub(crate) fn practice_recorder(&self, root: PathBuf) -> Self {
        let mut practice = Self::new(root);
        practice.selected_input.clone_from(&self.selected_input);
        practice
    }

    pub(crate) fn selected_label(&self) -> Option<&str> {
        self.selected_input.as_ref().map(|s| s.label.as_str())
    }
}

#[derive(Default)]
pub(crate) struct Menu(Vec<(String, Endpoint)>);

#[derive(Serialize)]
pub(crate) struct Choice {
    token: String,
    label: String,
    selected: bool,
}

impl Menu {
    pub(crate) fn refresh(
        &mut self,
        devices: Vec<Endpoint>,
        recorder: &WalCaptureRuntime,
    ) -> Vec<Choice> {
        self.0.clear();
        let mut ids = HashSet::new();
        let mut choices = Vec::new();
        for device in devices {
            if !ids.insert(device.id.clone()) {
                continue;
            }
            let token = ulid::Ulid::new().to_string();
            choices.push(Choice {
                token: token.clone(),
                label: device.label.clone(),
                selected: Some(&device) == recorder.selected_input.as_ref(),
            });
            self.0.push((token, device));
        }
        choices
    }

    pub(crate) fn candidate(&self, token: &str) -> Result<Option<Endpoint>, String> {
        if token == "system" {
            return Ok(None);
        }
        self.0
            .iter()
            .find(|(key, _)| key == token)
            .map(|(_, source)| Some(source.clone()))
            .ok_or_else(|| "Microphone list changed. Refresh and choose again.".into())
    }

    pub(crate) fn choose(
        &mut self,
        token: &str,
        recorder: &mut WalCaptureRuntime,
    ) -> Result<(), String> {
        if recorder.active.is_some() {
            return Err("Finish recording before changing the microphone.".into());
        }
        // The only request that can unpin the selected endpoint is explicit.
        recorder.selected_input = self.candidate(token)?;
        self.0.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(id: &str, label: &str) -> Endpoint {
        Endpoint {
            id: cpal::DeviceId(cpal::ALL_HOSTS[0], id.to_owned()),
            label: label.to_owned(),
        }
    }

    #[test]
    fn virtual_and_numeric_alsa_routes_are_not_pinned_as_hardware() {
        for alias in [
            "default",
            "pulse",
            "pipewire",
            "sysdefault:CARD=Mic",
            "hw:CARD=1,DEV=0",
            "hw:2,0",
            "plughw:CARD=00,DEV=4",
            "hw:CARD=USB,DEV=",
            "hw:CARD=USB,DEV=0,FOO=1",
        ] {
            assert!(!named_alsa_hardware(alias));
        }
        assert!(named_alsa_hardware("hw:CARD=PCH,DEV=0"));
        assert!(named_alsa_hardware("plughw:CARD=USB_1,DEV=12"));
    }

    #[test]
    fn device_labels_hide_backend_identifiers_in_both_the_picker_and_status() {
        for label in [" ", "hw:1,2", "ALSA:hw:1,2", "a\nb"] {
            assert!(display_label("hw:1,2", label).is_none());
        }
        assert_eq!(
            display_label("hw:1,2", " USB microphone ").as_deref(),
            Some("USB microphone")
        );
    }

    #[test]
    fn an_unplugged_or_replaced_device_never_falls_back_to_the_default() {
        let selected = fake("pinned", "Headset");
        for replacement in [
            None,
            Some(fake("pinned", "Webcam")),
            Some(fake("another", "Headset")),
        ] {
            let result = resolve_with(
                Some(&selected),
                || panic!("opened default"),
                |_| replacement,
                |d| Some(d.clone()),
            );
            assert!(matches!(
                result,
                Err(CaptureRuntimeError::SelectedInputUnavailable)
            ));
        }
        let explicit = resolve_with(
            Some(&selected),
            || None,
            |_| Some(1),
            |_| Some(selected.clone()),
        );
        assert_eq!(explicit.unwrap(), 1);
        assert_eq!(
            resolve_with(None, || Some(2), |_| panic!(), |_| panic!()).unwrap(),
            2
        );
    }

    #[test]
    fn opaque_menu_tokens_expire_and_practice_uses_the_selected_endpoint() {
        let mut recorder = WalCaptureRuntime::new("unused");
        let mut menu = Menu::default();
        let inputs = vec![
            fake("private-A", "USB"),
            fake("private-B", "USB"),
            fake("private-A", "USB"),
        ];
        let old = menu.refresh(inputs.clone(), &recorder);
        assert_eq!(old.len(), 2);
        assert!(!serde_json::to_string(&old).unwrap().contains("private-"));
        let current = menu.refresh(inputs.clone(), &recorder);
        assert!(menu.choose(&old[0].token, &mut recorder).is_err());
        menu.choose(&current[1].token, &mut recorder).unwrap();
        assert!(menu.choose(&current[0].token, &mut recorder).is_err());
        let practice = recorder.practice_recorder("practice".into());
        assert!(practice.selected_input == Some(inputs[1].clone()));
        let next = menu.refresh(inputs, &recorder);
        assert!(!next[0].selected && next[1].selected);
        assert!(menu.choose("", &mut recorder).is_err());
        assert!(recorder.selected_input.is_some());
        menu.choose("system", &mut recorder).unwrap();
        assert!(recorder.selected_input.is_none());
        assert!(WalCaptureRuntime::new("unused").selected_input.is_none());
    }

    #[test]
    fn input_cannot_change_while_a_capture_is_open() {
        let root = std::env::temp_dir().join(ulid::Ulid::new().to_string());
        let mut recorder = WalCaptureRuntime::new_wal_only(&root);
        let mut menu = Menu::default();
        let choices = menu.refresh(vec![fake("test", "Headset")], &recorder);
        recorder.start_capture(0).unwrap();
        assert!(menu.choose(&choices[0].token, &mut recorder).is_err());
        assert!(recorder.selected_input.is_none());
        recorder.discard_capture(10).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
