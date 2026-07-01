use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{err::MoxidizeError, parameters::TestParameters};

use super::get_duration_field;

/// Required parameters:
/// duration: Sleep duration
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WaitParameters {
    /// Watch the file periodically each x seconds
    pub duration: Duration,
}


impl TryFrom<&TestParameters> for WaitParameters {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let duration = match get_duration_field(params, "wait_duration") {
            Ok(d) => d,
            Err(_) => {
                log::warn!("Wait action: 'wait_duration' parameter not set; defaulting to 0s");
                Duration::ZERO
            }
        };
        Ok(Self { duration })
    }
}

impl TryFrom<TestParameters> for WaitParameters {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}