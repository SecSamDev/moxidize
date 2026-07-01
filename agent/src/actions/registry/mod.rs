#[cfg(target_os = "windows")]
mod win;
#[cfg(not(target_os = "windows"))]
mod linux;

#[cfg(target_os = "windows")]
pub use win::set_registry_key;
#[cfg(not(target_os = "windows"))]
pub use linux::set_registry_key;
