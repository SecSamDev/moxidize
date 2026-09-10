use moxidize_core::{
    action::names::SESSION_USERNAME,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{DuplicateTokenEx, SecurityIdentification, TokenPrimary, SECURITY_ATTRIBUTES},
        System::{
            RemoteDesktop::{
                WTSActive, WTSEnumerateSessionsW, WTSFreeMemory, WTSLogoffSession,
                WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName,
                WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW,
            },
            Threading::{
                CreateProcessAsUserW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
            },
        },
    },
};

// `_token` is accepted for signature parity with the Linux implementation
// (which shells out via the cancellable `run_bounded` helper) — the WTS/token
// APIs used here are direct syscalls with no child process to bound.
pub fn start_user_session(
    parameters: &TestParameters,
    _token: &crate::common::CancellationToken,
) -> MoxidizeResult<()> {
    let username = get_username(parameters)?;
    let session_id = find_session_id_for_user(&username)?;
    launch_process_in_session(session_id, "cmd.exe /c exit")
}

pub fn close_user_session(
    parameters: &TestParameters,
    _token: &crate::common::CancellationToken,
) -> MoxidizeResult<()> {
    let username = get_username(parameters)?;
    let session_id = find_session_id_for_user(&username)?;
    unsafe {
        WTSLogoffSession(Some(WTS_CURRENT_SERVER_HANDLE), session_id, false).map_err(|e| {
            MoxidizeError::Other(format!(
                "WTSLogoffSession failed for session {session_id}: {e}"
            ))
        })
    }
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn get_username(parameters: &TestParameters) -> MoxidizeResult<String> {
    parameters
        .get(SESSION_USERNAME)
        .ok_or_else(|| {
            MoxidizeError::InvalidInput(format!("StartUserSession: missing '{SESSION_USERNAME}'"))
        })?
        .try_into()
        .map_err(|_| {
            MoxidizeError::InvalidInput(format!(
                "StartUserSession: '{SESSION_USERNAME}' must be a string"
            ))
        })
}

/// Enumerates active WTS sessions on the local server and returns the session
/// id whose logged-on username matches (case-insensitively).
fn find_session_id_for_user(username: &str) -> MoxidizeResult<u32> {
    unsafe {
        let mut session_info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        WTSEnumerateSessionsW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            0,
            1,
            &mut session_info,
            &mut count,
        )
        .map_err(|e| MoxidizeError::Other(format!("WTSEnumerateSessionsW failed: {e}")))?;

        let sessions = std::slice::from_raw_parts(session_info, count as usize);
        let mut found: Option<u32> = None;
        for session in sessions {
            if session.State != WTSActive {
                continue;
            }
            if let Some(name) = query_session_username(session.SessionId) {
                if name.eq_ignore_ascii_case(username) {
                    found = Some(session.SessionId);
                    break;
                }
            }
        }
        WTSFreeMemory(session_info as *mut _);

        found.ok_or_else(|| {
            MoxidizeError::NotFound(format!("No active session found for user '{username}'"))
        })
    }
}

/// Reads the `WTSUserName` info class for a session id. Returns `None` on any failure.
unsafe fn query_session_username(session_id: u32) -> Option<String> {
    let mut buffer: PWSTR = PWSTR::null();
    let mut bytes_returned: u32 = 0;
    WTSQuerySessionInformationW(
        Some(WTS_CURRENT_SERVER_HANDLE),
        session_id,
        WTSUserName,
        &mut buffer,
        &mut bytes_returned,
    )
    .ok()?;
    let name = buffer.to_string().ok();
    WTSFreeMemory(buffer.0 as *mut _);
    name.filter(|n| !n.is_empty())
}

/// `TOKEN_ALL_ACCESS`-equivalent `MAXIMUM_ALLOWED` desired-access value, defined
/// locally to avoid pulling in `Win32_System_SystemServices` for one constant.
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

/// Queries `session_id`'s logged-on-user token and returns a primary token
/// duplicated from it, suitable for `CreateProcessAsUserW`. The caller owns
/// the returned handle and must close it.
unsafe fn duplicate_user_token(session_id: u32) -> MoxidizeResult<HANDLE> {
    let mut user_token = HANDLE::default();
    WTSQueryUserToken(session_id, &mut user_token).map_err(|e| {
        MoxidizeError::Other(format!(
            "WTSQueryUserToken failed for session {session_id}: {e}"
        ))
    })?;

    let mut primary_token = HANDLE::default();
    let sec_attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: windows::Win32::Foundation::BOOL(0),
    };
    let dup_result = DuplicateTokenEx(
        user_token,
        windows::Win32::Security::TOKEN_ACCESS_MASK(MAXIMUM_ALLOWED),
        Some(&sec_attrs as *const SECURITY_ATTRIBUTES),
        SecurityIdentification,
        TokenPrimary,
        &mut primary_token,
    );
    let _ = CloseHandle(user_token);
    dup_result.map_err(|e| MoxidizeError::Other(format!("DuplicateTokenEx failed: {e}")))?;
    Ok(primary_token)
}

/// Duplicates the target session's user token and launches `command_line`
/// inside that interactive session via `CreateProcessAsUserW`.
fn launch_process_in_session(session_id: u32, command_line: &str) -> MoxidizeResult<()> {
    unsafe {
        let primary_token = duplicate_user_token(session_id)?;

        let mut cmd_wide: Vec<u16> = command_line
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut desktop_wide: Vec<u16> = "winsta0\\default"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut startup_info = STARTUPINFOW::default();
        startup_info.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        startup_info.lpDesktop = windows::core::PWSTR(desktop_wide.as_mut_ptr());
        let mut process_info = PROCESS_INFORMATION::default();

        let create_result = CreateProcessAsUserW(
            Some(primary_token),
            None,
            Some(windows::core::PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            None,
            None,
            &startup_info,
            &mut process_info,
        );
        let _ = CloseHandle(primary_token);
        create_result
            .map_err(|e| MoxidizeError::Other(format!("CreateProcessAsUserW failed: {e}")))?;

        let _ = CloseHandle(process_info.hProcess);
        let _ = CloseHandle(process_info.hThread);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_return_error_for_missing_username_on_start_user_session() {
        let parameters = TestParameters::new();

        let result = get_username(&parameters);

        assert!(matches!(result, Err(MoxidizeError::InvalidInput(_))));
    }
}
