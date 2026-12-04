use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    api::agent::{native_arch_str, Os},
    common::deserialize_null_default,
    parameters::TestParameter,
};

pub const ARCH_VAR: &str = "arch";
pub const OS_VAR: &str = "os";
pub const HOSTNAME_VAR: &str = "hostname";

#[cfg(not(target_os = "windows"))]
pub const HOSTNAME_ENV_VAR: &str = "HOSTNAME";
#[cfg(target_os = "windows")]
pub const HOSTNAME_ENV_VAR: &str = "COMPUTERNAME";

/// The machine's name: the environment variable first, then (Linux) the kernel's value, because
/// a systemd service normally has no `HOSTNAME` in its environment.
fn local_hostname() -> Option<String> {
    let clean = |v: String| Some(v.trim().to_string()).filter(|v| !v.is_empty());
    if let Some(v) = std::env::var(HOSTNAME_ENV_VAR).ok().and_then(clean) {
        return Some(v);
    }
    #[cfg(not(target_os = "windows"))]
    {
        return std::fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .and_then(clean);
    }
    #[cfg(target_os = "windows")]
    None
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Hash)]
#[serde(transparent)]
pub struct TestVariables(pub BTreeMap<String, TestParameter>);

#[derive(Clone, Debug, Default, Serialize, Deserialize, Hash)]
pub struct ScenarioVariables {
    #[serde(flatten)]
    pub global: TestVariables,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub windows: TestVariables,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub linux: TestVariables,
}

impl TestVariables {
    pub fn new() -> Self {
        let mut map = BTreeMap::new();
        map.insert(ARCH_VAR.into(), native_arch_str().to_string().into());
        map.insert(
            OS_VAR.into(),
            Into::<&str>::into(Os::default()).to_string().into(),
        );
        if let Some(v) = local_hostname() {
            map.insert(HOSTNAME_VAR.into(), v.into());
        }
        Self(map)
    }
    pub fn inner(&self) -> &BTreeMap<String, TestParameter> {
        &self.0
    }

    /// Replaces `${name}` inside text values with the other variables' values, repeatedly (a
    /// variable may refer to one that refers to another), so a value such as
    /// `app-${version}.msi` is final. A variable never expands itself, and a name nothing
    /// defines stays as written (the agent still knows `${arch}` and the like).
    pub fn resolve_references(&mut self) {
        for _ in 0..8 {
            let snapshot = self.0.clone();
            let mut changed = false;
            for (name, value) in self.0.iter_mut() {
                let TestParameter::Text(text) = value else {
                    continue;
                };
                if !text.contains("${") {
                    continue;
                }
                let mut others = TestVariables(snapshot.clone());
                others.0.remove(name);
                let mut expanded = text.clone();
                crate::parameters::interpolate_text(&mut expanded, &others);
                if expanded != *text {
                    *text = expanded;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }
    pub fn get(&self, name: &str) -> Option<&TestParameter> {
        self.0.get(name)
    }
    pub fn insert(&mut self, name: &str, value: TestParameter) {
        self.0.insert(name.into(), value);
    }
    pub fn contains_key(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
}

impl ScenarioVariables {
    /// Every text value with the variables it refers to filled in, scope by scope: a Windows or
    /// Linux value sees the global ones too, as it does when a task runs.
    pub fn resolve_references(&self) -> ScenarioVariables {
        let mut global = self.global.clone();
        global.resolve_references();
        let scoped = |bucket: &TestVariables| {
            let mut view = global.clone();
            view.0.extend(bucket.0.clone());
            view.resolve_references();
            TestVariables(
                bucket
                    .0
                    .keys()
                    .filter_map(|k| Some((k.clone(), view.0.get(k)?.clone())))
                    .collect(),
            )
        };
        ScenarioVariables {
            windows: scoped(&self.windows),
            linux: scoped(&self.linux),
            global,
        }
    }

    /// These variables with `values` (one machine's own, as text) laid on top. A name an OS bucket
    /// also defines is replaced there too, since the bucket would otherwise win over the global one.
    pub fn overlay_text(&self, values: &BTreeMap<String, String>) -> ScenarioVariables {
        let mut merged = self.clone();
        for (k, v) in values {
            merged.global.insert(k, v.clone().into());
            if merged.windows.0.contains_key(k) {
                merged.windows.insert(k, v.clone().into());
            }
            if merged.linux.0.contains_key(k) {
                merged.linux.insert(k, v.clone().into());
            }
        }
        merged
    }

    pub fn merge_with(&self, overrides: &ScenarioVariables) -> ScenarioVariables {
        let mut merged = self.clone();
        for (k, v) in &overrides.global.0 {
            merged.global.insert(k, v.clone());
        }
        for (k, v) in &overrides.windows.0 {
            merged.windows.insert(k, v.clone());
        }
        for (k, v) in &overrides.linux.0 {
            merged.linux.insert(k, v.clone());
        }
        merged
    }
}

impl From<&ScenarioVariables> for TestVariables {
    fn from(value: &ScenarioVariables) -> Self {
        let mut params = Self::new();
        for (k, v) in &value.global.0 {
            params.insert(k, v.clone());
        }
        #[cfg(target_os = "windows")]
        for (k, v) in &value.windows.0 {
            params.insert(k, v.clone());
        }
        #[cfg(target_os = "linux")]
        for (k, v) in &value.linux.0 {
            params.insert(k, v.clone());
        }
        params
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;

    fn vars(global: &[(&str, &str)], linux: &[(&str, &str)]) -> ScenarioVariables {
        let mut v = ScenarioVariables::default();
        for (k, val) in global {
            v.global.insert(k, (*val).to_string().into());
        }
        for (k, val) in linux {
            v.linux.insert(k, (*val).to_string().into());
        }
        v
    }

    fn text(v: &TestVariables, k: &str) -> Option<String> {
        v.get(k).and_then(|p| String::try_from(p).ok())
    }

    #[test]
    fn a_machines_values_win_over_the_run_in_every_scope_that_has_the_name() {
        let run = vars(
            &[("installer", ""), ("keep", "k")],
            &[("installer", "linux-default")],
        );
        let mut machine = BTreeMap::new();
        machine.insert("installer".to_string(), "el8.rpm".to_string());
        machine.insert("only_machine".to_string(), "x".to_string());
        let merged = run.overlay_text(&machine);
        assert_eq!(
            text(&merged.global, "installer").as_deref(),
            Some("el8.rpm")
        );
        assert_eq!(text(&merged.linux, "installer").as_deref(), Some("el8.rpm"));
        assert_eq!(text(&merged.global, "keep").as_deref(), Some("k"));
        assert_eq!(text(&merged.global, "only_machine").as_deref(), Some("x"));
        assert!(
            !merged.windows.contains_key("installer"),
            "no bucket is invented"
        );
        // The run's own variables are untouched.
        assert_eq!(text(&run.global, "installer").as_deref(), Some(""));
    }

    #[test]
    fn variables_that_refer_to_variables_are_resolved_scope_by_scope() {
        let mut v = vars(
            &[
                ("version", "2.14.0"),
                ("name", "app-${version}"),
                ("installer", "${name}-x64.msi"),
                ("self", "${self}"),
                ("unknown", "x-${nobody}"),
            ],
            &[("pkg", "${name}.deb")],
        );
        let resolved = v.resolve_references();
        assert_eq!(
            text(&resolved.global, "installer").as_deref(),
            Some("app-2.14.0-x64.msi")
        );
        assert_eq!(
            text(&resolved.linux, "pkg").as_deref(),
            Some("app-2.14.0.deb")
        );
        assert_eq!(text(&resolved.global, "self").as_deref(), Some("${self}"));
        assert_eq!(
            text(&resolved.global, "unknown").as_deref(),
            Some("x-${nobody}")
        );
        // The input is untouched, and resolving twice changes nothing.
        assert_eq!(
            text(&v.global, "installer").as_deref(),
            Some("${name}-x64.msi")
        );
        let again = resolved.resolve_references();
        assert_eq!(
            text(&again.global, "installer"),
            text(&resolved.global, "installer")
        );
        v.global.insert("version", "3".to_string().into());
        assert_eq!(
            text(&v.resolve_references().global, "installer").as_deref(),
            Some("app-3-x64.msi")
        );
    }
}
