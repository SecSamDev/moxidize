use moxidize_core::{
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};
use windows_erg::system::{restart, PowerActionOptions};

pub fn restart_host(_parameters: &TestParameters) -> MoxidizeResult<()> {
    let options = PowerActionOptions {
        force_apps_closed: true,
        timeout_secs: 30,
        comment: Some("Testing with Moxidize".to_string()),
        ..PowerActionOptions::default()
    };

    restart(&options).map_err(|e| MoxidizeError::Other(format!("Cannot restart system: {e}")))
}
