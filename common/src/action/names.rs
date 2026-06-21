
pub const TASK_TIMEOUT : &str = "$timeout";

pub const INSTALLER_LOCATION : &str = "$installer";

/// Numeric error code expected: https://learn.microsoft.com/en-us/windows/win32/msi/error-codes
pub const INSTALL_ERROR : &str = "install_error";

pub const INSTALL_PARAMETERS : &str = "install_parameters";

pub const APP_SERVICE_NAME : &str = "$service";

/// Optional name of the network interface to target. When absent, all interfaces are affected.
pub const NETWORK_INTERFACE : &str = "$network_interface";

/// Network disruption mode: "disable" (NIC down) or "firewall" (block traffic via rules).
/// Defaults to "disable" when absent.
pub const NETWORK_MODE : &str = "$network_mode";