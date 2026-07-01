use moxidize_core::{action::names::{APP_FOLDER_PATH, ENV_VAR_NAME, ENV_VAR_VALUE, ENV_VARS_MAP}, err::{MoxidizeError, MoxidizeResult}, parameters::{TestParameter, TestParameters}};

use crate::common::{create_file_in_app_temp, create_file_in_temp};

pub fn clean_tmp_folder() -> MoxidizeResult<()> {
    let temp_dir = create_file_in_temp("").parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().join("temp"));
    if temp_dir.exists() {
        std::fs::remove_dir_all(&temp_dir)
            .map_err(|e| MoxidizeError::Io(format!("Cannot clean temp folder {}: {}", temp_dir.display(), e)))?;
    }
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| MoxidizeError::Io(format!("Cannot recreate temp folder: {}", e)))?;
    log::info!("Cleaned temp folder: {}", temp_dir.display());
    Ok(())
}

pub fn clean_app_folder(parameters: &TestParameters) -> MoxidizeResult<()> {
    let folder = parameters
        .get(APP_FOLDER_PATH)
        .and_then(|p| { let r: Result<&str, _> = p.try_into(); r.ok().map(|v: &str| v.to_string()) })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            create_file_in_app_temp("")
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        });
    let path = std::path::PathBuf::from(&folder);
    if path.exists() {
        std::fs::remove_dir_all(&path)
            .map_err(|e| MoxidizeError::Io(format!("Cannot clean app folder {}: {}", path.display(), e)))?;
    }
    std::fs::create_dir_all(&path)
        .map_err(|e| MoxidizeError::Io(format!("Cannot recreate app folder: {}", e)))?;
    log::info!("Cleaned app folder: {}", path.display());
    Ok(())
}

pub fn set_env_var(parameters: &TestParameters) -> MoxidizeResult<()> {
    let name = get_string(parameters, ENV_VAR_NAME)?;
    let value = get_string(parameters, ENV_VAR_VALUE)?;
    std::env::set_var(&name, &value);
    log::info!("Set env var {}={}", name, value);
    Ok(())
}

pub fn set_app_env_vars(parameters: &TestParameters) -> MoxidizeResult<()> {
    let vars = parameters
        .get(ENV_VARS_MAP)
        .ok_or_else(|| MoxidizeError::Other(format!("Missing '{}' parameter", ENV_VARS_MAP)))?;
    let map: &std::collections::BTreeMap<String, TestParameter> = vars
        .try_into()
        .map_err(|_| MoxidizeError::Other("'vars' must be an object".to_string()))?;
    for (k, v) in map {
        let value: String = v.try_into()
            .map(|s: &str| s.to_string())
            .unwrap_or_default();
        std::env::set_var(k, &value);
        log::info!("Set env var {}={}", k, value);
    }
    Ok(())
}

pub fn delete_env_var(parameters: &TestParameters) -> MoxidizeResult<()> {
    let name = get_string(parameters, ENV_VAR_NAME)?;
    std::env::remove_var(&name);
    log::info!("Deleted env var {}", name);
    Ok(())
}

pub fn reset_app_env_vars(parameters: &TestParameters) -> MoxidizeResult<()> {
    let vars = parameters.get(ENV_VARS_MAP);
    let Some(vars) = vars else {
        return Ok(());
    };
    let map: &std::collections::BTreeMap<String, TestParameter> = vars
        .try_into()
        .map_err(|_| MoxidizeError::Other("'vars' must be an object".to_string()))?;
    for k in map.keys() {
        std::env::remove_var(k);
        log::info!("Reset (deleted) env var {}", k);
    }
    Ok(())
}

fn get_string<'a>(params: &'a TestParameters, field: &str) -> MoxidizeResult<String> {
    params
        .get(field)
        .ok_or_else(|| MoxidizeError::Other(format!("Missing '{}' parameter", field)))?
        .try_into()
        .map(|s: &str| s.to_string())
        .map_err(|_| MoxidizeError::Other(format!("'{}' must be a string", field)))
}
