use cpal::ErrorKind;

pub const NONFATAL: &[ErrorKind] = &[
    ErrorKind::Xrun,
    ErrorKind::DeviceChanged,
    ErrorKind::RealtimeDenied,
];

pub fn alsa_errors() {
    #[cfg(not(target_os = "macos"))]
    let _ = alsa::Output::local_error_handler();
}
