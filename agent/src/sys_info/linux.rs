use std::fs;

use moxidize_core::err::{MoxidizeError, MoxidizeResult};

pub fn get_hostname() -> MoxidizeResult<String> {
    fs::read_to_string("/etc/hostname")
        .map(|value| value.trim().to_string())
        .map_err(|err| MoxidizeError::Other(err.to_string()))
}

pub fn get_system_uuid() -> MoxidizeResult<String> {
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(value) = fs::read_to_string(path) {
            let value = value.trim();
            if !value.is_empty() {
                return Ok(value.to_string());
            }
        }
    }

    Err(MoxidizeError::Other("Cannot find machine-id".to_string()))
}

pub(crate) fn parse_os_release_version(contents: &str) -> Option<String> {
    contents
        .lines()
        .find_map(|line| line.strip_prefix("VERSION_ID="))
        .map(|value| value.trim_matches('"').trim().to_string())
        .filter(|value| !value.is_empty())
}

pub fn get_os_version() -> MoxidizeResult<String> {
    let contents = fs::read_to_string("/etc/os-release")
        .map_err(|err| MoxidizeError::Other(err.to_string()))?;
    parse_os_release_version(&contents)
        .ok_or_else(|| MoxidizeError::Other("VERSION_ID not found in /etc/os-release".to_string()))
}
