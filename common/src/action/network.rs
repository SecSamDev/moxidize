use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{err::MoxidizeError, parameters::TestParameters};

use super::{
    get_duration_field, get_string_field,
    names::{NETWORK_INTERFACE, NETWORK_MODE, TASK_TIMEOUT},
};

/// How the network disruption is applied on the agent host.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    /// Bring the network interface(s) fully down at the OS level.
    #[default]
    Disable,
    /// Keep the interface up but block all inbound and outbound traffic via firewall rules.
    Firewall,
}

impl TryFrom<&str> for NetworkMode {
    type Error = MoxidizeError;
    fn try_from(value: &str) -> Result<Self, MoxidizeError> {
        match value.to_lowercase().as_str() {
            "disable" => Ok(NetworkMode::Disable),
            "firewall" => Ok(NetworkMode::Firewall),
            other => Err(MoxidizeError::Other(format!(
                "Unknown network mode '{}'. Expected 'disable' or 'firewall'.",
                other
            ))),
        }
    }
}

/// Parameters for `DisruptNetworkStart` and `DisruptNetworkStop`.
#[derive(Clone, Debug)]
pub struct NetworkParameters {
    /// Name of the network interface to target. `None` means all non-loopback interfaces.
    pub interface: Option<String>,
    /// How the disruption is applied.
    pub mode: NetworkMode,
    /// When set on `DisruptNetworkStart`, the agent blocks for this duration then
    /// automatically restores connectivity, making a paired `DisruptNetworkStop` optional.
    pub duration: Option<Duration>,
}

impl TryFrom<&TestParameters> for NetworkParameters {
    type Error = MoxidizeError;

    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let interface = get_string_field(params, NETWORK_INTERFACE).ok();

        let mode = match get_string_field(params, NETWORK_MODE) {
            Ok(s) => NetworkMode::try_from(s.as_str())?,
            Err(_) => NetworkMode::default(),
        };

        let duration = get_duration_field(params, TASK_TIMEOUT).ok();

        Ok(NetworkParameters {
            interface,
            mode,
            duration,
        })
    }
}
