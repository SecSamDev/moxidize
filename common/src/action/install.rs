use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    err::{MoxidizeError, MoxidizeResult},
    parameters::{TestParameter, TestParameters},
};

use super::{get_timeout_field, names::*};

const SKIP_FIELDS: [&str; 6] = [
    INSTALLER_LOCATION,
    INSTALL_ERROR,
    INSTALL_UPGRADE,
    INSTALL_REPLACES,
    INSTALL_ARGS,
    UNINSTALL_ARGS,
];

/// Installation parameters: installer (msi/exe in windows, package or script in linux) and parameters to be passed to the installer program
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InstallParameters {
    /// Location of the aplication to be installed
    pub installer: String,
    /// List of parameters to pass to the installer (msi properties, script env vars)
    pub parameters: BTreeMap<String, String>,
    /// 60 seconds by default
    pub timeout: Duration,
    /// The installer replaces an already installed version (rpm -Uvh)
    #[serde(default)]
    pub upgrade: bool,
    /// Command line arguments for a Windows `.exe` installer
    #[serde(default)]
    pub install_args: Vec<String>,
    /// Command line arguments to uninstall a Windows `.exe` installer
    #[serde(default)]
    pub uninstall_args: Option<Vec<String>>,
    /// File names of installers this install supersedes
    #[serde(default)]
    pub replaces: Vec<String>,
}

/// Installation parameters: installer in windows or package in linux and parameters to be passed to the installer program
/// The installation must fail
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InstallWithErrorParameters {
    /// Location of the aplication to be installed
    pub installer: String,
    /// List of parameters to pass to the installer
    pub parameters: BTreeMap<String, String>,
    pub error: i32,
    /// 60 seconds by default
    pub timeout: Duration,
    /// Command line arguments for a Windows `.exe` installer
    #[serde(default)]
    pub install_args: Vec<String>,
}

fn string_list(params: &TestParameters, name: &str) -> MoxidizeResult<Option<Vec<String>>> {
    match params.get(name) {
        None | Some(TestParameter::Null) => Ok(None),
        Some(TestParameter::Text(s)) => Ok(Some(s.split_whitespace().map(String::from).collect())),
        Some(TestParameter::Vec(items)) => items
            .iter()
            .map(|item| {
                String::try_from(item).map_err(|_| {
                    MoxidizeError::from(format!("Invalid {name} entry, expected String"))
                })
            })
            .collect::<MoxidizeResult<Vec<_>>>()
            .map(Some),
        Some(_) => Err(format!("Invalid {name} type, expected list of String").into()),
    }
}

fn install_properties(params: &TestParameters) -> MoxidizeResult<BTreeMap<String, String>> {
    let mut parameters = BTreeMap::new();
    let Some(install_parameters) = get_install_parameters_field(params)? else {
        return Ok(parameters);
    };
    for (name, param) in install_parameters {
        if SKIP_FIELDS.into_iter().any(|v| v == name.as_str()) {
            continue;
        }
        let str_param: String = param
            .try_into()
            .map_err(|_| "Invalid installer parameter type, expected String".to_string())?;
        parameters.insert(name.clone(), str_param);
    }
    Ok(parameters)
}

impl TryFrom<&TestParameters> for InstallParameters {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let upgrade = match params.get(INSTALL_UPGRADE) {
            None | Some(TestParameter::Null) => false,
            Some(TestParameter::Bool(b)) => *b,
            Some(TestParameter::Text(t)) if t == "true" => true,
            Some(TestParameter::Text(t)) if t == "false" => false,
            Some(_) => return Err(format!("Invalid {INSTALL_UPGRADE} type, expected bool").into()),
        };
        Ok(InstallParameters {
            installer: get_installer_field(params)?,
            parameters: install_properties(params)?,
            timeout: get_timeout_field(params).unwrap_or_else(|_| Duration::from_secs(60)),
            upgrade,
            install_args: string_list(params, INSTALL_ARGS)?.unwrap_or_default(),
            uninstall_args: string_list(params, UNINSTALL_ARGS)?,
            replaces: string_list(params, INSTALL_REPLACES)?.unwrap_or_default(),
        })
    }
}

impl TryFrom<TestParameters> for InstallWithErrorParameters {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}

impl TryFrom<&TestParameters> for InstallWithErrorParameters {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        Ok(InstallWithErrorParameters {
            installer: get_installer_field(params)?,
            parameters: install_properties(params)?,
            error: get_install_error(params)?,
            timeout: get_timeout_field(params).unwrap_or_else(|_| Duration::from_secs(60)),
            install_args: string_list(params, INSTALL_ARGS)?.unwrap_or_default(),
        })
    }
}

impl TryFrom<TestParameters> for InstallParameters {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}

pub fn get_installer_field(parameters: &TestParameters) -> MoxidizeResult<String> {
    Ok(parameters
        .get(INSTALLER_LOCATION)
        .ok_or(format!("Installer name {:?} not found", INSTALLER_LOCATION))?
        .try_into()
        .map_err(|_| "Invalid parameter type, expected String".to_string())?)
}

/// The optional `install_parameters` map; `None` when absent.
pub fn get_install_parameters_field(
    parameters: &TestParameters,
) -> MoxidizeResult<Option<&BTreeMap<String, TestParameter>>> {
    match parameters.get(INSTALL_PARAMETERS) {
        None | Some(TestParameter::Null) => Ok(None),
        Some(p) => {
            Ok(Some(p.try_into().map_err(|_| {
                "Invalid parameter type, expected Obj".to_string()
            })?))
        }
    }
}

pub fn get_install_error(parameters: &TestParameters) -> MoxidizeResult<i32> {
    Ok(parameters
        .get(INSTALL_ERROR)
        .ok_or(format!(
            "Install error parameter {:?} not found",
            INSTALL_ERROR
        ))?
        .try_into()
        .map_err(|_| "Invalid parameter type, expected i32".to_string())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> TestParameters {
        let mut p = TestParameters::new();
        p.insert(INSTALLER_LOCATION, TestParameter::Text("setup.exe".into()));
        p
    }

    #[test]
    fn exe_without_install_parameters_uses_defaults() {
        let parsed = InstallParameters::try_from(&base()).expect("parses");
        assert_eq!(parsed.installer, "setup.exe");
        assert!(parsed.parameters.is_empty());
        assert_eq!(parsed.timeout, Duration::from_secs(60));
        assert!(!parsed.upgrade);
        assert!(parsed.install_args.is_empty());
        assert_eq!(parsed.uninstall_args, None);
        assert!(parsed.replaces.is_empty());
    }

    #[test]
    fn upgrade_args_and_replaces_are_parsed() {
        let mut p = base();
        p.insert(INSTALL_UPGRADE, TestParameter::Bool(true));
        p.insert(
            INSTALL_ARGS,
            TestParameter::Vec(vec![
                TestParameter::Text("/S".into()),
                TestParameter::Text("/D=C:\\app".into()),
            ]),
        );
        p.insert(
            UNINSTALL_ARGS,
            TestParameter::Vec(vec![TestParameter::Text("/S".into())]),
        );
        p.insert(
            INSTALL_REPLACES,
            TestParameter::Vec(vec![TestParameter::Text("old.exe".into())]),
        );
        let parsed = InstallParameters::try_from(&p).expect("parses");
        assert!(parsed.upgrade);
        assert_eq!(parsed.install_args, vec!["/S", "/D=C:\\app"]);
        assert_eq!(parsed.uninstall_args, Some(vec!["/S".to_string()]));
        assert_eq!(parsed.replaces, vec!["old.exe"]);
    }

    #[test]
    fn new_names_are_not_msi_properties() {
        let mut inner = BTreeMap::new();
        inner.insert(
            INSTALL_UPGRADE.to_string(),
            TestParameter::Text("true".into()),
        );
        inner.insert("PROP".to_string(), TestParameter::Text("1".into()));
        let mut p = base();
        p.insert(INSTALL_PARAMETERS, TestParameter::Obj(inner));
        let parsed = InstallParameters::try_from(&p).expect("parses");
        assert_eq!(parsed.parameters.len(), 1);
        assert_eq!(parsed.parameters["PROP"], "1");
    }

    #[test]
    fn invalid_upgrade_type_is_rejected() {
        let mut p = base();
        p.insert(INSTALL_UPGRADE, TestParameter::U64(3));
        assert!(InstallParameters::try_from(&p).is_err());
    }

    #[test]
    fn install_with_error_accepts_missing_install_parameters() {
        let mut p = base();
        p.insert(INSTALL_ERROR, TestParameter::I64(1603));
        let parsed = InstallWithErrorParameters::try_from(&p).expect("parses");
        assert_eq!(parsed.error, 1603);
    }
}
