use moxidize_core::{
    action::names::{REG_HIVE, REG_KEY_PATH, REG_VALUE, REG_VALUE_NAME, REG_VALUE_TYPE},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};
use winreg::{enums::*, RegKey};

pub fn set_registry_key(parameters: &TestParameters) -> MoxidizeResult<()> {
    let hive_str = parameters
        .get(REG_HIVE)
        .and_then(|v| String::try_from(v).ok())
        .unwrap_or_else(|| "HKLM".to_string());

    let key_path: String = parameters
        .get(REG_KEY_PATH)
        .ok_or_else(|| {
            MoxidizeError::InvalidInput(format!("SetRegistryKey: missing '{REG_KEY_PATH}'"))
        })?
        .try_into()
        .map_err(|_| {
            MoxidizeError::InvalidInput(format!(
                "SetRegistryKey: '{REG_KEY_PATH}' must be a string"
            ))
        })?;

    let value_name: String = parameters
        .get(REG_VALUE_NAME)
        .ok_or_else(|| {
            MoxidizeError::InvalidInput(format!("SetRegistryKey: missing '{REG_VALUE_NAME}'"))
        })?
        .try_into()
        .map_err(|_| {
            MoxidizeError::InvalidInput(format!(
                "SetRegistryKey: '{REG_VALUE_NAME}' must be a string"
            ))
        })?;

    let hive = match hive_str.to_uppercase().as_str() {
        "HKLM" | "HKEY_LOCAL_MACHINE" => RegKey::predef(HKEY_LOCAL_MACHINE),
        "HKCU" | "HKEY_CURRENT_USER" => RegKey::predef(HKEY_CURRENT_USER),
        "HKCR" | "HKEY_CLASSES_ROOT" => RegKey::predef(HKEY_CLASSES_ROOT),
        "HKU" | "HKEY_USERS" => RegKey::predef(HKEY_USERS),
        "HKCC" | "HKEY_CURRENT_CONFIG" => RegKey::predef(HKEY_CURRENT_CONFIG),
        other => {
            return Err(MoxidizeError::InvalidInput(format!(
                "SetRegistryKey: unknown hive '{}' — expected HKLM, HKCU, HKCR, HKU, or HKCC",
                other
            )));
        }
    };

    let (key, _disp) = hive.create_subkey(&key_path).map_err(|e| {
        MoxidizeError::Other(format!(
            "SetRegistryKey: cannot open/create key '{}': {}",
            key_path, e
        ))
    })?;

    // Absent value → delete the named value
    if parameters.get(REG_VALUE).is_none() {
        key.delete_value(&value_name).map_err(|e| {
            MoxidizeError::Other(format!(
                "SetRegistryKey: cannot delete '{}': {}",
                value_name, e
            ))
        })?;
        log::info!(
            "SetRegistryKey: deleted {}\\{}:{}",
            hive_str,
            key_path,
            value_name
        );
        return Ok(());
    }

    let value_data: String = parameters.get(REG_VALUE).unwrap().try_into().map_err(|_| {
        MoxidizeError::InvalidInput(format!("SetRegistryKey: '{REG_VALUE}' must be a string"))
    })?;

    let value_type = parameters
        .get(REG_VALUE_TYPE)
        .and_then(|v| String::try_from(v).ok())
        .unwrap_or_else(|| "REG_SZ".to_string());

    match value_type.to_uppercase().as_str() {
        "REG_SZ" => {
            key.set_value(&value_name, &value_data).map_err(|e| {
                MoxidizeError::Other(format!(
                    "SetRegistryKey: cannot set REG_SZ '{}': {}",
                    value_name, e
                ))
            })?;
        }
        "REG_EXPAND_SZ" => {
            use winreg::types::ToRegValue;
            let reg_val = value_data.to_reg_value();
            // winreg doesn't expose REG_EXPAND_SZ directly; set via raw value with type override
            let raw = winreg::RegValue {
                bytes: reg_val.bytes,
                vtype: REG_EXPAND_SZ,
            };
            key.set_raw_value(&value_name, &raw).map_err(|e| {
                MoxidizeError::Other(format!(
                    "SetRegistryKey: cannot set REG_EXPAND_SZ '{}': {}",
                    value_name, e
                ))
            })?;
        }
        "REG_DWORD" => {
            let dword: u32 = value_data.parse().map_err(|_| {
                MoxidizeError::InvalidInput(format!(
                    "SetRegistryKey: REG_DWORD value '{}' is not a valid u32",
                    value_data
                ))
            })?;
            key.set_value(&value_name, &dword).map_err(|e| {
                MoxidizeError::Other(format!(
                    "SetRegistryKey: cannot set REG_DWORD '{}': {}",
                    value_name, e
                ))
            })?;
        }
        other => {
            return Err(MoxidizeError::InvalidInput(format!(
                "SetRegistryKey: unsupported value_type '{}' — expected REG_SZ, REG_EXPAND_SZ, or REG_DWORD",
                other
            )));
        }
    }

    log::info!(
        "SetRegistryKey: set {}\\{}:{} ({})",
        hive_str,
        key_path,
        value_name,
        value_type
    );
    Ok(())
}
