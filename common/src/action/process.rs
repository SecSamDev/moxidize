use serde::{Deserialize, Serialize};

use crate::{err::MoxidizeError, parameters::TestParameters};

use super::{
    get_string_field,
    names::{PROCESS_NAME, PROCESS_SIGNAL},
};

/// Parameters for `DisruptProcessKill`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ProcessKillParameters {
    /// Executable name of the process to kill.
    pub process_name: String,
    /// Optional platform-specific signal (e.g. "SIGKILL", "SIGTERM"). `None`
    /// means the platform's default forceful termination.
    pub signal: Option<String>,
}

impl TryFrom<&TestParameters> for ProcessKillParameters {
    type Error = MoxidizeError;

    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let process_name = get_string_field(params, PROCESS_NAME).map_err(|_| {
            MoxidizeError::InvalidInput(format!("DisruptProcessKill: missing '{PROCESS_NAME}'"))
        })?;
        let signal = get_string_field(params, PROCESS_SIGNAL).ok();

        Ok(ProcessKillParameters {
            process_name,
            signal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_return_error_for_missing_process_name() {
        let empty_test_parameters = TestParameters::new();

        let result = ProcessKillParameters::try_from(&empty_test_parameters);

        assert!(matches!(result, Err(MoxidizeError::InvalidInput(_))));
    }

    #[test]
    fn should_build_parameters_with_default_signal_when_absent() {
        let mut params = TestParameters::new();
        params.insert(
            PROCESS_NAME,
            crate::parameters::TestParameter::Text("nginx".to_string()),
        );

        let result = ProcessKillParameters::try_from(&params).expect("should parse");

        assert_eq!(result.process_name, "nginx");
        assert_eq!(result.signal, None);
    }

    #[test]
    fn should_build_parameters_with_explicit_signal() {
        let mut params = TestParameters::new();
        params.insert(
            PROCESS_NAME,
            crate::parameters::TestParameter::Text("nginx".to_string()),
        );
        params.insert(
            PROCESS_SIGNAL,
            crate::parameters::TestParameter::Text("SIGTERM".to_string()),
        );

        let result = ProcessKillParameters::try_from(&params).expect("should parse");

        assert_eq!(result.process_name, "nginx");
        assert_eq!(result.signal, Some("SIGTERM".to_string()));
    }
}
