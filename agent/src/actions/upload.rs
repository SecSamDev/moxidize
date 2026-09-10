use moxidize_core::{
    action::upload::UploadArtifactParameters, err::MoxidizeResult, parameters::TestParameters,
};

use crate::api::upload_file;

pub fn upload_artifact(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: UploadArtifactParameters = parameters.try_into()?;
    upload_file(
        &parameters.name,
        std::path::PathBuf::from(&parameters.location),
    )?;
    Ok(())
}
