use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{err::MoxidizeError, parameters::{TestParameter, TestParameters}};

use super::{get_string_field, get_timeout_field, names::*};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExecuteParameters {
    /// Executable path or script to run.
    pub command: String,
    /// Arguments to pass to the command.
    pub args: Vec<String>,
    /// Optional working directory; defaults to the agent workspace.
    pub working_dir: Option<String>,
    /// Expected exit code. Non-matching exit codes cause the action to fail.
    pub expected_exit: i32,
    pub timeout: Duration,
}

impl TryFrom<&TestParameters> for ExecuteParameters {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let command = get_string_field(params, EXECUTE_COMMAND)?;
        let args: Vec<String> = params
            .get(EXECUTE_ARGS)
            .and_then(|p| {
                if let TestParameter::Vec(v) = p {
                    Some(
                        v.iter()
                            .filter_map(|s| {
                                let r: Result<&str, _> = s.try_into();
                                r.ok().map(|v| v.to_string())
                            })
                            .collect(),
                    )
                } else if let TestParameter::Text(s) = p {
                    Some(
                        s.split_whitespace()
                            .map(|v| v.to_string())
                            .collect(),
                    )
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let working_dir: Option<String> = params
            .get(EXECUTE_WORKING_DIR)
            .and_then(|p| {
                let r: Result<&str, _> = p.try_into();
                r.ok().map(|v: &str| v.to_string())
            })
            .filter(|s| !s.is_empty());
        let expected_exit: i32 = params
            .get(EXECUTE_EXPECTED_EXIT)
            .and_then(|p| p.try_into().ok())
            .unwrap_or(0);
        let timeout = get_timeout_field(params).unwrap_or_else(|_| Duration::from_secs(60));
        Ok(ExecuteParameters {
            command,
            args,
            working_dir,
            expected_exit,
            timeout,
        })
    }
}

impl TryFrom<TestParameters> for ExecuteParameters {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}
