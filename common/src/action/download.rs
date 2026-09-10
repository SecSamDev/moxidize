use serde::{Deserialize, Serialize};

use crate::{action::names::EXPECTED_SHA256, err::MoxidizeError, parameters::TestParameters};

use super::get_string_field;

pub const ARTIFACT_NAME: &str = "artifact_name";
pub const DESTINATION_DIR: &str = "destination_dir";

pub const WAIT_FOR_BUILD: &str = "wait_for_build";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DownloadParameters {
    /// Name of the artifact to fetch from the server's file store
    pub artifact_name: String,
    /// Optional local directory to place the file in (defaults to current working directory)
    pub destination_dir: String,
    /// Optional hex-encoded SHA-256 digest to verify after download
    pub expected_sha256: Option<String>,
    /// If set, the server will not dispatch this task until the named build has completed.
    pub wait_for_build: Option<String>,
}

impl TryFrom<&TestParameters> for DownloadParameters {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let artifact_name = get_string_field(params, ARTIFACT_NAME)?;
        let destination_dir = get_string_field(params, DESTINATION_DIR).unwrap_or_default();
        let expected_sha256 = get_string_field(params, EXPECTED_SHA256)
            .ok()
            .filter(|s| !s.is_empty());
        let wait_for_build = get_string_field(params, WAIT_FOR_BUILD)
            .ok()
            .filter(|s| !s.is_empty());
        Ok(DownloadParameters {
            artifact_name,
            destination_dir,
            expected_sha256,
            wait_for_build,
        })
    }
}

impl TryFrom<TestParameters> for DownloadParameters {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}
