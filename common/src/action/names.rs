pub const TASK_TIMEOUT: &str = "$timeout";

pub const INSTALLER_LOCATION: &str = "$installer";

/// Numeric error code expected: https://learn.microsoft.com/en-us/windows/win32/msi/error-codes
pub const INSTALL_ERROR: &str = "install_error";

pub const INSTALL_PARAMETERS: &str = "install_parameters";

/// Install: the installer replaces an already installed version (bool, default false).
pub const INSTALL_UPGRADE: &str = "$upgrade";

/// Install: file names of installers this install supersedes (list of strings).
pub const INSTALL_REPLACES: &str = "$replaces";

/// Install: command line arguments for a Windows `.exe` installer (list of strings).
pub const INSTALL_ARGS: &str = "install_args";

/// Install/Uninstall: command line arguments to uninstall a Windows `.exe` installer (list of strings).
pub const UNINSTALL_ARGS: &str = "uninstall_args";

pub const APP_SERVICE_NAME: &str = "$service";

/// Optional name of the network interface to target. When absent, all interfaces are affected.
pub const NETWORK_INTERFACE: &str = "$network_interface";

/// Network disruption mode: "disable" (NIC down) or "firewall" (block traffic via rules).
/// Defaults to "disable" when absent.
pub const NETWORK_MODE: &str = "$network_mode";

/// StartUserSession / CloseUserSession: username to start/close the interactive session for.
pub const SESSION_USERNAME: &str = "$session_username";

/// Execute action: path to the binary or script to run.
pub const EXECUTE_COMMAND: &str = "command";
/// Execute action: optional list of string arguments.
pub const EXECUTE_ARGS: &str = "args";
/// Execute action: optional working directory override.
pub const EXECUTE_WORKING_DIR: &str = "working_dir";
/// Execute action: expected process exit code (defaults to 0).
pub const EXECUTE_EXPECTED_EXIT: &str = "expected_exit";

/// SetEnvVar / DeleteEnvVar: variable name.
pub const ENV_VAR_NAME: &str = "name";
/// SetEnvVar: variable value.
pub const ENV_VAR_VALUE: &str = "value";
/// SetAppEnvVars / ResetAppEnvVars: map of name → value pairs (Obj parameter).
pub const ENV_VARS_MAP: &str = "vars";

/// CleanAppFolder: path of the application folder to wipe.
pub const APP_FOLDER_PATH: &str = "app_folder";

/// Download action: optional hex-encoded SHA-256 checksum to verify after download.
pub const EXPECTED_SHA256: &str = "expected_sha256";

/// WaitForCondition: shell command to poll until exit code 0.
pub const CONDITION_COMMAND: &str = "command";
/// WaitForCondition: polling interval in milliseconds (default: 2000).
pub const CONDITION_INTERVAL_MS: &str = "interval_ms";
/// WaitForCondition: maximum time to wait in milliseconds before failing.
pub const CONDITION_TIMEOUT_MS: &str = "timeout_ms";

/// AssertFile: path to the file to check.
pub const ASSERT_FILE_PATH: &str = "path";
/// AssertFile: assertion type — "exists", "not_exists", or "contains".
pub const ASSERT_FILE_ASSERTION: &str = "assertion";
/// AssertFile: substring to search for (used with "contains").
pub const ASSERT_FILE_VALUE: &str = "value";

/// RunScript: shell interpreter to use — "sh", "bash", "cmd", "powershell" (platform default if absent).
pub const SCRIPT_SHELL: &str = "shell";
/// RunScript: inline script body to execute.
pub const SCRIPT_BODY: &str = "script";
/// RunScript: maximum run time as a duration string such as "120s" (default: generous backstop).
pub const SCRIPT_TIMEOUT: &str = "timeout";
/// RunScript: write stdout and stderr to the agent log (bool, default false).
pub const SCRIPT_CAPTURE_OUTPUT: &str = "capture_output";
/// RunScript: the phase fails when stdout does not contain this text.
pub const SCRIPT_STDOUT_CONTAINS: &str = "stdout_contains";
/// RunScript: name under which the captured output is uploaded (lands in the run bundle's uploads/).
pub const SCRIPT_SAVE_OUTPUT: &str = "save_output";

/// SetRegistryKey: registry hive — "HKLM", "HKCU", "HKCR", "HKU", "HKCC".
pub const REG_HIVE: &str = "hive";
/// SetRegistryKey: registry key path (e.g. "SOFTWARE\\MyApp\\Settings").
pub const REG_KEY_PATH: &str = "key_path";
/// SetRegistryKey: value name within the key.
pub const REG_VALUE_NAME: &str = "value_name";
/// SetRegistryKey: value data (string). Absent for delete operations.
pub const REG_VALUE: &str = "value";
/// SetRegistryKey: value type — "REG_SZ" (default), "REG_DWORD", "REG_EXPAND_SZ".
pub const REG_VALUE_TYPE: &str = "value_type";

/// DisruptProcessKill: name of the process to kill (matched by executable name).
pub const PROCESS_NAME: &str = "process_name";
/// DisruptProcessKill: optional signal to send — platform-specific (e.g. "SIGKILL",
/// "SIGTERM" on Linux). Defaults to a forceful kill when absent.
pub const PROCESS_SIGNAL: &str = "signal";
