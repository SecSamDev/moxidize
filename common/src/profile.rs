//! Profiles: named sets of values (a product version, a target environment) chosen when a
//! run starts, so scenario templates carry none of them.
//!
//! ```yaml
//! # profiles/release-1.2.0.yaml
//! description: Release 1.2.0
//! variables:
//!   version: "1.2.0"        # same shape as a scenario's `variables` (global/windows/linux)
//! parameters: {}            # same shape as a scenario's `parameters`
//! extends: []               # profiles applied before this one
//! ```
//! Precedence, low to high: scenario, laboratory, profiles in the order given, explicit
//! overrides. A profile value really wins: it is written into the scenario's global bucket
//! *and* every OS bucket that already holds the key, and removed from the laboratory.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::{Deserialize, Serialize};

use crate::{
    api::ScenarioLoadError,
    common::deserialize_null_default,
    parameters::{ScenarioParameters, TestParameter},
    scenario::TestScenario,
    variables::ScenarioVariables,
};

type Values = BTreeMap<String, TestParameter>;

/// The three value buckets a scenario keeps variables and parameters in.
pub trait OsBuckets {
    fn buckets(&self) -> [&Values; 3];
    fn buckets_mut(&mut self) -> [&mut Values; 3];
}

impl OsBuckets for ScenarioVariables {
    fn buckets(&self) -> [&Values; 3] {
        [&self.global.0, &self.windows.0, &self.linux.0]
    }
    fn buckets_mut(&mut self) -> [&mut Values; 3] {
        [&mut self.global.0, &mut self.windows.0, &mut self.linux.0]
    }
}

impl OsBuckets for ScenarioParameters {
    fn buckets(&self) -> [&Values; 3] {
        [&self.global.0, &self.windows.0, &self.linux.0]
    }
    fn buckets_mut(&mut self) -> [&mut Values; 3] {
        [&mut self.global.0, &mut self.windows.0, &mut self.linux.0]
    }
}

/// Writes `source` over `target` so that it wins against everything already there, and
/// removes the same keys from `lab` (a laboratory is merged after the scenario and would
/// otherwise win). A global value also replaces the same key in an OS bucket, which the
/// agent applies after global.
pub fn overlay<T: OsBuckets>(target: &mut T, lab: Option<&mut T>, source: &T) {
    let [src_global, src_windows, src_linux] = source.buckets();
    {
        let [global, windows, linux] = target.buckets_mut();
        for (k, v) in src_global {
            global.insert(k.clone(), v.clone());
            for os in [&mut *windows, &mut *linux] {
                if os.contains_key(k) {
                    os.insert(k.clone(), v.clone());
                }
            }
        }
        for (k, v) in src_windows {
            windows.insert(k.clone(), v.clone());
        }
        for (k, v) in src_linux {
            linux.insert(k.clone(), v.clone());
        }
    }
    if let Some(lab) = lab {
        let [global, windows, linux] = lab.buckets_mut();
        for k in src_global.keys() {
            global.remove(k);
            windows.remove(k);
            linux.remove(k);
        }
        for k in src_windows.keys() {
            windows.remove(k);
        }
        for k in src_linux.keys() {
            linux.remove(k);
        }
    }
}

/// Applies variable and parameter values to the scenario (and to its laboratory
/// `lab_id`, if any) with the precedence described in the module docs.
pub fn apply_values(
    scenario: &mut TestScenario,
    lab_id: Option<&str>,
    variables: &ScenarioVariables,
    parameters: &ScenarioParameters,
) {
    let lab = lab_id.and_then(|id| scenario.laboratories.iter_mut().find(|l| l.id == id));
    match lab {
        Some(lab) => {
            overlay(&mut scenario.variables, Some(&mut lab.variables), variables);
            overlay(
                &mut scenario.parameters,
                Some(&mut lab.overrides),
                parameters,
            );
            // A laboratory file is exposed as a variable of the same name.
            for k in variables.global.0.keys() {
                lab.files.remove(k);
            }
        }
        None => {
            overlay(&mut scenario.variables, None, variables);
            overlay(&mut scenario.parameters, None, parameters);
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Defaults to the file name without extension.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub variables: ScenarioVariables,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub parameters: ScenarioParameters,
    /// Profiles applied before this one.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub extends: Vec<String>,
}

impl Profile {
    /// Variables are substituted as text. Whole numbers and booleans are converted;
    /// a decimal is refused because `8.10` would silently become `8.1`.
    fn normalise_variables(&mut self) -> Result<(), String> {
        for bucket in self.variables.buckets_mut() {
            for (key, value) in bucket.iter_mut() {
                match value {
                    TestParameter::F64(_) => {
                        return Err(format!(
                            "variable '{key}' is a decimal number; write it in quotes (\"1.10\") so no digit is lost"
                        ))
                    }
                    TestParameter::I64(n) => *value = TestParameter::Text(n.to_string()),
                    TestParameter::U64(n) => *value = TestParameter::Text(n.to_string()),
                    TestParameter::Bool(b) => *value = TestParameter::Text(b.to_string()),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// The text variables of the profile, for recording which values a run used.
    pub fn text_variables(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for bucket in self.variables.buckets() {
            for (k, v) in bucket {
                if let TestParameter::Text(t) = v {
                    out.insert(k.clone(), t.clone());
                }
            }
        }
        out
    }
}

/// Applies the profiles in order.
pub fn apply_profiles(scenario: &mut TestScenario, lab_id: Option<&str>, profiles: &[&Profile]) {
    for p in profiles {
        apply_values(scenario, lab_id, &p.variables, &p.parameters);
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProfileSet {
    profiles: BTreeMap<String, Profile>,
}

#[derive(Debug, Clone, Default)]
pub struct ProfileLoad {
    pub set: ProfileSet,
    pub errors: Vec<ScenarioLoadError>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !name.starts_with('.')
}

/// Reads every `.yaml`/`.yml` file directly inside `dir` (not recursively). A file that
/// does not parse, or whose `extends` cannot be resolved, is reported and left out.
pub fn load_profiles(dir: &Path) -> ProfileLoad {
    let mut out = ProfileLoad::default();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out; // no profiles directory is not an error
    };
    let mut files: Vec<_> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let lower = name.to_ascii_lowercase();
            !name.starts_with('.') && (lower.ends_with(".yaml") || lower.ends_with(".yml"))
        })
        .collect();
    files.sort();
    let mut err = |file: &str, message: String| {
        out.errors.push(ScenarioLoadError {
            file: file.to_string(),
            message,
        })
    };
    let mut loaded: BTreeMap<String, Profile> = BTreeMap::new();
    for path in files {
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                err(&file, format!("cannot read: {e}"));
                continue;
            }
        };
        let mut profile: Profile = match serde_yaml::from_str(&text) {
            Ok(p) => p,
            Err(e) => {
                err(&file, format!("not a valid profile: {e}"));
                continue;
            }
        };
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = profile.name.clone().unwrap_or(stem);
        if !valid_name(&name) {
            err(
                &file,
                format!("profile name '{name}' may only use letters, digits, '-', '_' and '.'"),
            );
            continue;
        }
        if let Err(e) = profile.normalise_variables() {
            err(&file, e);
            continue;
        }
        if loaded.contains_key(&name) {
            err(&file, format!("a profile named '{name}' already exists"));
            continue;
        }
        loaded.insert(name, profile);
    }
    // Drop profiles whose `extends` chain is broken, until nothing changes.
    loop {
        let candidate = ProfileSet {
            profiles: loaded.clone(),
        };
        let bad: Vec<(String, String)> = loaded
            .keys()
            .filter_map(|n| {
                candidate
                    .resolve(&[n.clone()])
                    .err()
                    .map(|e| (n.clone(), e))
            })
            .collect();
        if bad.is_empty() {
            break;
        }
        for (name, message) in bad {
            loaded.remove(&name);
            out.errors.push(ScenarioLoadError {
                file: format!("{name} (profile)"),
                message,
            });
        }
    }
    out.set = ProfileSet { profiles: loaded };
    out
}

impl ProfileSet {
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
    pub fn len(&self) -> usize {
        self.profiles.len()
    }
    pub fn names(&self) -> Vec<String> {
        self.profiles.keys().cloned().collect()
    }
    pub fn get(&self, name: &str) -> Option<&Profile> {
        self.profiles.get(name)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Profile)> {
        self.profiles.iter()
    }

    /// The profiles to apply for `names`, in application order: each profile's `extends`
    /// first, then the profile itself.
    pub fn resolve(&self, names: &[String]) -> Result<Vec<&Profile>, String> {
        let mut out = Vec::new();
        for name in names {
            self.visit(name, &mut Vec::new(), &mut out)?;
        }
        Ok(out)
    }

    fn visit<'a>(
        &'a self,
        name: &str,
        stack: &mut Vec<String>,
        out: &mut Vec<&'a Profile>,
    ) -> Result<(), String> {
        if stack.iter().any(|s| s == name) {
            stack.push(name.to_string());
            return Err(format!(
                "profiles extend each other in a loop: {}",
                stack.join(" -> ")
            ));
        }
        let profile = self.profiles.get(name).ok_or_else(|| {
            let available: BTreeSet<&String> = self.profiles.keys().collect();
            format!(
                "unknown profile '{name}' (available: {})",
                if available.is_empty() {
                    "none".to_string()
                } else {
                    available
                        .into_iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            )
        })?;
        stack.push(name.to_string());
        for parent in &profile.extends {
            self.visit(parent, stack, out)?;
        }
        stack.pop();
        out.push(profile);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario(yaml: &str) -> TestScenario {
        serde_yaml::from_str(yaml).unwrap()
    }

    const BASE: &str = r#"
name: s
description: t
variables:
  version: "0.0.1"
  windows:
    version: "0.0.2"
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes: []
laboratories:
  - id: lab
    variables:
      version: "0.0.3"
      linux:
        version: "0.0.4"
    files:
      version: lab-file
"#;

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mox-prof-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_profile_value_beats_the_os_bucket_the_laboratory_and_the_lab_file() {
        let mut s = scenario(BASE);
        let p: Profile = serde_yaml::from_str("variables:\n  version: \"9.9.9\"\n").unwrap();
        apply_profiles(&mut s, Some("lab"), &[&p]);
        let text = |v: Option<&TestParameter>| match v {
            Some(TestParameter::Text(t)) => t.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(text(s.variables.global.0.get("version")), "9.9.9");
        assert_eq!(text(s.variables.windows.0.get("version")), "9.9.9");
        let lab = &s.laboratories[0];
        assert!(lab.variables.global.0.get("version").is_none());
        assert!(lab.variables.linux.0.get("version").is_none());
        assert!(lab.files.get("version").is_none());
        // The merge the server does at dispatch now yields the profile's value.
        let merged = s.merge_variables_with_lab(Some(lab));
        assert_eq!(text(merged.global.0.get("version")), "9.9.9");
        assert_eq!(text(merged.windows.0.get("version")), "9.9.9");
        assert!(
            merged.linux.0.get("version").is_none()
                || text(merged.linux.0.get("version")) == "9.9.9"
        );
    }

    #[test]
    fn an_os_specific_profile_value_only_touches_that_os() {
        let mut s = scenario(BASE);
        let p: Profile =
            serde_yaml::from_str("variables:\n  windows:\n    version: \"7.0\"\n").unwrap();
        apply_profiles(&mut s, None, &[&p]);
        assert!(
            matches!(s.variables.windows.0.get("version"), Some(TestParameter::Text(t)) if t == "7.0")
        );
        assert!(
            matches!(s.variables.global.0.get("version"), Some(TestParameter::Text(t)) if t == "0.0.1")
        );
    }

    #[test]
    fn later_profiles_win_and_extends_apply_first() {
        let d = dir("order");
        std::fs::write(
            d.join("base.yaml"),
            "variables:\n  version: \"1\"\n  env: base\n",
        )
        .unwrap();
        std::fs::write(
            d.join("rc.yml"),
            "extends: [base]\nvariables:\n  version: \"2\"\n",
        )
        .unwrap();
        let load = load_profiles(&d);
        assert!(load.errors.is_empty(), "{:?}", load.errors);
        let chain = load.set.resolve(&["rc".to_string()]).unwrap();
        assert_eq!(chain.len(), 2);
        let mut s = scenario(BASE);
        apply_profiles(&mut s, None, &chain);
        assert!(
            matches!(s.variables.global.0.get("version"), Some(TestParameter::Text(t)) if t == "2")
        );
        assert!(
            matches!(s.variables.global.0.get("env"), Some(TestParameter::Text(t)) if t == "base")
        );
    }

    #[test]
    fn broken_profiles_are_reported_and_left_out() {
        let d = dir("broken");
        std::fs::write(d.join("good.yaml"), "variables:\n  v: \"1\"\n").unwrap();
        std::fs::write(d.join("typo.yaml"), "varibles:\n  v: \"1\"\n").unwrap();
        std::fs::write(d.join("a.yaml"), "extends: [b]\n").unwrap();
        std::fs::write(d.join("b.yaml"), "extends: [a]\n").unwrap();
        std::fs::write(d.join("orphan.yaml"), "extends: [nothing]\n").unwrap();
        std::fs::write(d.join("decimal.yaml"), "variables:\n  version: 1.10\n").unwrap();
        std::fs::write(d.join("bad name.yaml"), "{}\n").unwrap();
        std::fs::write(d.join("notes.txt"), "ignored").unwrap();
        let load = load_profiles(&d);
        assert_eq!(load.set.names(), vec!["good".to_string()]);
        let all = load
            .errors
            .iter()
            .map(|e| format!("{}: {}", e.file, e.message))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all.contains("typo.yaml") && all.contains("varibles"),
            "{all}"
        );
        assert!(all.contains("loop"), "{all}");
        assert!(all.contains("unknown profile 'nothing'"), "{all}");
        assert!(
            all.contains("decimal.yaml") && all.contains("quotes"),
            "{all}"
        );
        assert!(all.contains("bad name.yaml"), "{all}");
    }

    #[test]
    fn whole_numbers_and_booleans_become_text() {
        let d = dir("scalars");
        std::fs::write(d.join("p.yaml"), "variables:\n  build: 42\n  debug: true\n").unwrap();
        let load = load_profiles(&d);
        let vars = load.set.get("p").unwrap().text_variables();
        assert_eq!(vars.get("build").map(String::as_str), Some("42"));
        assert_eq!(vars.get("debug").map(String::as_str), Some("true"));
    }

    #[test]
    fn an_unknown_profile_names_the_available_ones() {
        let d = dir("unknown");
        std::fs::write(d.join("one.yaml"), "{}\n").unwrap();
        std::fs::write(d.join("two.yaml"), "{}\n").unwrap();
        let load = load_profiles(&d);
        let err = load.set.resolve(&["three".to_string()]).unwrap_err();
        assert!(
            err.contains("unknown profile 'three'") && err.contains("one, two"),
            "{err}"
        );
        assert!(load_profiles(&d.join("missing")).set.is_empty());
    }
}
