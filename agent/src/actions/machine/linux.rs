use moxidize_core::{
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

pub fn restart_host(_parameters: &TestParameters) -> MoxidizeResult<()> {
    std::process::Command::new("systemctl")
        .arg("reboot")
        .status()
        .map_err(|e| MoxidizeError::Other(format!("Failed to run systemctl reboot: {}", e)))?;
    Ok(())
}
