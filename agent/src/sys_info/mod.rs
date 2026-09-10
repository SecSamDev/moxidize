#[cfg(target_os = "windows")]
pub mod win;
#[cfg(target_os = "windows")]
pub use win::*;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use super::linux::parse_os_release_version;
    #[cfg(target_os = "windows")]
    use super::win::normalize_windows_version;

    #[cfg(target_os = "linux")]
    #[test]
    fn should_parse_linux_version_id() {
        let version = parse_os_release_version("NAME=Ubuntu\nVERSION_ID=\"22.04\"\n").unwrap();
        assert_eq!(version, "22.04");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn should_normalize_windows_builds() {
        assert_eq!(normalize_windows_version(10, 0, 19045), "10");
        assert_eq!(normalize_windows_version(10, 0, 22621), "11");
        assert_eq!(normalize_windows_version(6, 1, 7601), "7");
    }
}
