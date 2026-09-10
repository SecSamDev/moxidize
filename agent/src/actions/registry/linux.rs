use moxidize_core::{
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

pub fn set_registry_key(_parameters: &TestParameters) -> MoxidizeResult<()> {
    Err(MoxidizeError::InvalidInput(
        "SetRegistryKey is not supported on Linux".into(),
    ))
}
