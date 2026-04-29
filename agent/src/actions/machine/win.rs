use moxidize_core::{parameters::TestParameters, err::MoxidizeResult};
use windows::{Win32::{System::Shutdown::{InitiateShutdownA, SHUTDOWN_RESTART, SHUTDOWN_FORCE_OTHERS, SHUTDOWN_FORCE_SELF, SHTDN_REASON_MINOR_RECONFIG}, Foundation::ERROR_SUCCESS}, core::PCSTR};


pub fn restart_host(_parameters : &TestParameters) -> MoxidizeResult<()> {
    let ret = unsafe { InitiateShutdownA(PCSTR::null(), PCSTR("Testing with Moxidize\0".as_ptr()), 30, SHUTDOWN_RESTART |SHUTDOWN_FORCE_OTHERS | SHUTDOWN_FORCE_SELF, SHTDN_REASON_MINOR_RECONFIG) };
    if ret == ERROR_SUCCESS.0 {
        return Ok(())
    }
    Err(moxidize_core::err::MoxidizeError::Other(format!("Cannot shutdown system: {}", ret)))
}