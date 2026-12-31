//! The CPAL 0.17 Core Audio description and format queries both configure
//! an AudioUnit. Only use read-only HAL metadata in the input picker.
use super::{display_label, Endpoint};
use objc2_core_audio::{
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyStreams, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectSystemObject, AudioDeviceID,
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioStreamID,
};
use objc2_core_foundation::{CFRetained, CFString};
use std::{
    mem::size_of,
    ptr::{null, null_mut, NonNull},
};

fn property(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn bytes(object: AudioObjectID, address: &AudioObjectPropertyAddress) -> Option<u32> {
    let mut size = 0;
    // SAFETY: a valid property address, no qualifiers, and one writable UInt32.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(address),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    (status == 0).then_some(size)
}

enum DeviceString {
    Name,
    Uid,
}

fn string_property(device: AudioDeviceID, key: DeviceString) -> Option<String> {
    let selector = match key {
        DeviceString::Name => kAudioObjectPropertyName,
        DeviceString::Uid => kAudioDevicePropertyDeviceUID,
    };
    let address = property(selector, kAudioObjectPropertyScopeGlobal);
    let mut value: *mut CFString = null_mut();
    let capacity = size_of::<*mut CFString>() as u32;
    let mut size = capacity;
    // SAFETY: these two selectors return a retained CFStringRef. Pass a
    // pointer-sized buffer, check both the status and the written length.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    if status != 0 || size != capacity {
        return None;
    }
    let value = NonNull::new(value)?;
    // SAFETY: consume exactly the caller-owned retain from HAL.
    Some(unsafe { CFRetained::from_raw(value) }.to_string())
}

fn count(bytes: u32) -> Option<usize> {
    let width = size_of::<AudioDeviceID>();
    let size = bytes as usize;
    (size % width == 0 && size / width <= 4096).then_some(size / width)
}

fn devices() -> Option<Vec<AudioDeviceID>> {
    let address = property(
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    );
    let system = kAudioObjectSystemObject as AudioObjectID;
    let mut size = bytes(system, &address)?;
    let mut ids = vec![0; count(size)?];
    if ids.is_empty() {
        return Some(ids);
    }
    // SAFETY: capacity in bytes is exactly the validated size. A device
    // change between the two queries can shrink the result or fail the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            system,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new(ids.as_mut_ptr())?.cast(),
        )
    };
    if status != 0 || count(size)? > ids.len() {
        return None;
    }
    ids.truncate(count(size)?);
    Some(ids)
}

fn input(device: AudioDeviceID) -> Option<Endpoint> {
    let streams = property(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput);
    let size = bytes(device, &streams)? as usize;
    if size == 0 || size % size_of::<AudioStreamID>() != 0 {
        return None;
    }
    let uid = string_property(device, DeviceString::Uid)?;
    let label = display_label(&uid, &string_property(device, DeviceString::Name)?)?;
    Some(Endpoint {
        id: cpal::DeviceId(cpal::HostId::CoreAudio, uid),
        label,
    })
}

pub(crate) fn enumerate() -> Result<Vec<Endpoint>, String> {
    let list = devices().ok_or("Could not list microphones. Check audio settings.")?;
    Ok(list.into_iter().filter_map(input).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_buffer_requires_complete_ids_and_a_bounded_size() {
        assert_eq!(count(0), Some(0));
        assert_eq!(count(3), None);
        assert_eq!(count(8), Some(2));
        assert_eq!(count(u32::MAX - 3), None);
    }

    #[test]
    #[ignore = "manual Mac test on a silent input picker, no recording"]
    fn input_menu_and_choice_resolve_without_configuring_streams() {
        let inputs = enumerate().unwrap();
        assert!(!inputs.is_empty());
        assert!(super::super::diagnostic_count() > 0);
        for choice in inputs {
            assert!(super::super::available(&choice));
        }
    }
}
