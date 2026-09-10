#[cfg(target_os = "windows")]
pub mod win;
#[cfg(target_os = "windows")]
pub use win::*;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

pub(super) fn poll_until_or_timeout(
    timeout: std::time::Duration,
    error_msg: &str,
    check: impl Fn() -> moxidize_core::err::MoxidizeResult<bool>,
) -> moxidize_core::err::MoxidizeResult<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(moxidize_core::err::MoxidizeError::Timeout(
                error_msg.to_string(),
            ));
        }
        match check() {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => return Err(e),
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}
