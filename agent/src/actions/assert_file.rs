use moxidize_core::{
    action::names::{ASSERT_FILE_ASSERTION, ASSERT_FILE_PATH, ASSERT_FILE_VALUE},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

pub fn assert_file(parameters: &TestParameters) -> MoxidizeResult<()> {
    let path_str = parameters.get(ASSERT_FILE_PATH).ok_or_else(|| {
        MoxidizeError::InvalidInput(format!("AssertFile: missing '{ASSERT_FILE_PATH}'"))
    })?;
    let path_str: String = path_str.try_into().map_err(|_| {
        MoxidizeError::InvalidInput(format!("AssertFile: '{ASSERT_FILE_PATH}' must be a string"))
    })?;
    let path = std::path::Path::new(&path_str);

    let assertion = parameters
        .get(ASSERT_FILE_ASSERTION)
        .and_then(|v| String::try_from(v).ok())
        .unwrap_or_else(|| "exists".to_string());

    match assertion.as_str() {
        "exists" => {
            if !path.exists() {
                return Err(MoxidizeError::Other(format!(
                    "AssertFile(exists): path not found: {}",
                    path.display()
                )));
            }
        }
        "not_exists" => {
            if path.exists() {
                return Err(MoxidizeError::Other(format!(
                    "AssertFile(not_exists): path exists but should not: {}",
                    path.display()
                )));
            }
        }
        "contains" => {
            let value = parameters.get(ASSERT_FILE_VALUE).ok_or_else(|| {
                MoxidizeError::InvalidInput(format!(
                    "AssertFile(contains): missing '{ASSERT_FILE_VALUE}'"
                ))
            })?;
            let value: String = value.try_into().map_err(|_| {
                MoxidizeError::InvalidInput(format!(
                    "AssertFile: '{ASSERT_FILE_VALUE}' must be a string"
                ))
            })?;

            let content = std::fs::read_to_string(path).map_err(|e| {
                MoxidizeError::Other(format!(
                    "AssertFile(contains): cannot read '{}': {}",
                    path.display(),
                    e
                ))
            })?;
            if !content.contains(value.as_str()) {
                return Err(MoxidizeError::Other(format!(
                    "AssertFile(contains): '{}' does not contain {:?}",
                    path.display(),
                    value
                )));
            }
        }
        other => {
            return Err(MoxidizeError::InvalidInput(format!(
                "AssertFile: unknown assertion '{}' — expected: exists, not_exists, contains",
                other
            )));
        }
    }

    Ok(())
}
