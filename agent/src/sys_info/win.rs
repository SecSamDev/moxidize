use moxidize_core::err::{MoxidizeError, MoxidizeResult};
use uuid::Uuid;
use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

#[cfg(target_os = "windows")]
#[repr(C)]
struct OsVersionInfo {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform_id: u32,
    service_pack: [u16; 128],
}

#[cfg(target_os = "windows")]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
}

pub fn get_hostname() -> MoxidizeResult<String> {
    windows_erg::system::hostname().map_err(|e| MoxidizeError::Other(e.to_string()))
}

pub(crate) fn normalize_windows_version(major: u32, minor: u32, build: u32) -> String {
    match (major, minor) {
        (10, 0) if build >= 22_000 => "11".to_string(),
        (10, 0) => "10".to_string(),
        (6, 3) => "8.1".to_string(),
        (6, 2) => "8".to_string(),
        (6, 1) => "7".to_string(),
        _ => format!("{major}.{minor}.{build}"),
    }
}

pub fn get_os_version() -> MoxidizeResult<String> {
    let mut info = OsVersionInfo {
        size: std::mem::size_of::<OsVersionInfo>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform_id: 0,
        service_pack: [0; 128],
    };

    let status = unsafe { RtlGetVersion(&mut info) };
    if status < 0 {
        return Err(MoxidizeError::Other(format!(
            "RtlGetVersion failed with status {status}"
        )));
    }

    Ok(normalize_windows_version(
        info.major, info.minor, info.build,
    ))
}

pub fn get_system_uuid() -> MoxidizeResult<String> {
    // windows-erg doesn't yet expose firmware UUID, use raw Windows API
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, None) };
    let mut buffer = vec![0; size as usize];
    let writed = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut buffer)) };
    let buffer = &buffer[0..writed as usize];
    let length = u32::from_le_bytes(buffer[4..8].try_into().unwrap());
    let table_data = &buffer[8..8 + length as usize];
    let mut pos = 0;
    while pos < table_data.len() {
        let header_type = buffer[pos];
        let struct_size = buffer[pos + 1];
        if header_type == 0x1 {
            // SystemInformation
            let uuid = &buffer[pos + 8..pos + 24];
            let id = Uuid::from_bytes_le(uuid.try_into().unwrap());
            return Ok(id.to_string());
        }
        let termination_location = match buffer[pos + 4 + struct_size as usize..]
            .windows(2)
            .position(|subslice| subslice == [0, 0])
        {
            Some(v) => v,
            None => break,
        };
        pos += struct_size as usize + 6 + termination_location;
    }
    Err(moxidize_core::err::MoxidizeError::Other(
        "Cannot find ProductId".to_string(),
    ))
}

#[test]
fn system_uuid_must_be_obtained() {
    let system_uuid = get_system_uuid().unwrap();
    assert!(!system_uuid.is_empty());
}

#[test]
fn os_version_must_be_obtained() {
    let version = get_os_version().unwrap();
    assert!(!version.is_empty());
}
