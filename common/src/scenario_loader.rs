//! Loading scenario files from a directory, with `main.yaml` as a shared base.
//!
//! A directory without `main.yaml` loads exactly as before: every `.yaml`/`.yml` file is
//! one standalone scenario. A directory with one is a *group*: its other files inherit
//! from it, so common parameters, variables, actions and the like are written once.
//! Subdirectories are separate groups (they do not inherit from their parent).
//!
//! Inheritance is applied to the raw YAML before it is turned into a [`TestScenario`], so
//! the scenario types and their required-field rules are unchanged:
//!
//! | Field | Rule |
//! |---|---|
//! | `parameters`, `variables` | recursive map merge; lists, scalars and null replace |
//! | `files`, `required_variables`, `default_profiles` | base entries, then the file's entries not already present |
//! | `actions` | by `name`: the file's replaces the base's in place, new ones are appended |
//! | `machine_profiles` | by key, the file's profile replaces the base's |
//! | `scene_preparation` | one level: the file's bucket (`before`, `cleanup`, …) replaces the base's |
//! | `laboratories` | by `id`, the file's lab replaces the base's wholesale |
//! | `retain_installs` | scalar: the file's value wins, otherwise the base's |
//! | `phase_groups` | by name: the file's group replaces the base's |
//! | `name`, `description`, `scenes`, `triggers`, `builds` | the file's own only, never inherited |
//!
//! # Phase groups
//!
//! A sequence of phases that several scenes share is written once under `phase_groups` and
//! referenced from a scene's `phases` with `- group: Name`:
//!
//! ```yaml
//! phase_groups:
//!   Prepare: [Clean, Install, Start]
//!   Ready: [{ group: Prepare }, Verify]   # groups may use other groups
//! scenes:
//!   - name: smoke
//!     phases:
//!       - group: Ready
//!       - { action: Cleanup, ignore_failure: true }
//! ```
//!
//! Groups are expanded on the raw YAML right after the base is merged, so the scenario
//! that is built (and everything that runs it) only ever sees flat phases. A `group` entry
//! takes no other keys: flags such as `ignore_failure` or `timeout` go on the phases inside
//! the group. An unknown group, groups that refer to each other, and groups nested deeper
//! than [`MAX_GROUP_DEPTH`] are load errors of the file that uses them.
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_yaml::{Mapping, Value};

use crate::{api::ScenarioLoadError, scenario::TestScenario};

pub type LoadError = ScenarioLoadError;

/// Deepest directory level that is read. Guards against runaway trees.
const MAX_DEPTH: usize = 8;

const BASE_FILE_NAMES: [&str; 2] = ["main.yaml", "main.yml"];

/// Top-level keys of a scenario. Files in a group may not use others: a typo such as
/// `paramters:` would otherwise be dropped silently.
const KNOWN_KEYS: [&str; 16] = [
    "name",
    "description",
    "variables",
    "parameters",
    "scenes",
    "actions",
    "scene_preparation",
    "machine_profiles",
    "files",
    "triggers",
    "laboratories",
    "builds",
    "required_variables",
    "default_profiles",
    "retain_installs",
    "phase_groups",
];

#[derive(Debug, Clone)]
pub struct LoadedScenario {
    pub scenario: TestScenario,
    /// Path relative to the scenarios directory, `/`-separated.
    pub source: String,
    /// The `main.yaml` it inherited from, if any.
    pub base: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct LoadReport {
    pub scenarios: Vec<LoadedScenario>,
    pub errors: Vec<LoadError>,
}

fn key(name: &str) -> Value {
    Value::String(name.to_string())
}

fn err(file: &str, message: impl Into<String>) -> LoadError {
    LoadError {
        file: file.to_string(),
        message: message.into(),
    }
}

// ── Merging ───────────────────────────────────────────────────────────────────

/// Maps are merged key by key, recursively. Anything else (scalar, list, null) from
/// `derived` replaces the base value.
fn deep_merge(base: &Value, derived: &Value) -> Value {
    match (base, derived) {
        (Value::Mapping(b), Value::Mapping(d)) => {
            let mut out = b.clone();
            for (k, v) in d {
                let merged = match out.get(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Mapping(out)
        }
        (_, d) => d.clone(),
    }
}

/// Map merge one level deep: the derived entry replaces the base entry of the same key.
fn shallow_merge(base: &Value, derived: &Value) -> Value {
    match (base, derived) {
        (Value::Mapping(b), Value::Mapping(d)) => {
            let mut out = b.clone();
            for (k, v) in d {
                out.insert(k.clone(), v.clone());
            }
            Value::Mapping(out)
        }
        (_, d) => d.clone(),
    }
}

/// Lists of strings: base entries first, then the derived ones not already present.
fn union_list(base: &Value, derived: &Value) -> Value {
    match (base, derived) {
        (Value::Sequence(b), Value::Sequence(d)) => {
            let mut out = b.clone();
            for v in d {
                if !out.contains(v) {
                    out.push(v.clone());
                }
            }
            Value::Sequence(out)
        }
        (_, d) => d.clone(),
    }
}

/// Lists of maps identified by `id_key`: a derived entry replaces the base entry with the
/// same identifier in place, new ones are appended.
fn merge_by_id(base: &Value, derived: &Value, id_key: &str) -> Value {
    let (Value::Sequence(b), Value::Sequence(d)) = (base, derived) else {
        return derived.clone();
    };
    let id_of = |v: &Value| v.get(id_key).cloned();
    let mut out = b.clone();
    for item in d {
        let existing =
            id_of(item).and_then(|id| out.iter().position(|o| id_of(o).as_ref() == Some(&id)));
        match existing {
            Some(i) => out[i] = item.clone(),
            None => out.push(item.clone()),
        }
    }
    Value::Sequence(out)
}

/// The scenario a derived file describes once it has inherited from `base`.
/// Both must be mappings; anything else is returned as `derived`.
pub fn merge_scenario_values(base: &Value, derived: &Value) -> Value {
    let (Value::Mapping(_), Value::Mapping(d)) = (base, derived) else {
        return derived.clone();
    };
    let mut out: Mapping = d.clone();
    let merge = |name: &str, f: &dyn Fn(&Value, &Value) -> Value, out: &mut Mapping| match (
        base.get(name),
        d.get(name),
    ) {
        (Some(b), Some(dv)) => {
            out.insert(key(name), f(b, dv));
        }
        (Some(b), None) => {
            out.insert(key(name), b.clone());
        }
        _ => {}
    };
    merge("parameters", &deep_merge, &mut out);
    merge("variables", &deep_merge, &mut out);
    merge("files", &union_list, &mut out);
    merge("required_variables", &union_list, &mut out);
    merge("default_profiles", &union_list, &mut out);
    merge("actions", &|b, d| merge_by_id(b, d, "name"), &mut out);
    merge("machine_profiles", &shallow_merge, &mut out);
    merge("scene_preparation", &shallow_merge, &mut out);
    merge("laboratories", &|b, d| merge_by_id(b, d, "id"), &mut out);
    merge("retain_installs", &|_, d| d.clone(), &mut out);
    merge("phase_groups", &shallow_merge, &mut out);
    Value::Mapping(out)
}

// ── Phase groups ──────────────────────────────────────────────────────────────

/// Deepest chain of groups that use other groups. Guards against runaway definitions.
pub const MAX_GROUP_DEPTH: usize = 8;

const GROUPS_KEY: &str = "phase_groups";
const GROUP_REF_KEY: &str = "group";

/// Whether the scenario value defines or uses phase groups. Files that do neither keep
/// the exact parsing path they always had.
fn uses_phase_groups(value: &Value) -> bool {
    if value.get(GROUPS_KEY).is_some() {
        return true;
    }
    value
        .get("scenes")
        .and_then(Value::as_sequence)
        .is_some_and(|scenes| {
            scenes.iter().any(|scene| {
                scene
                    .get("phases")
                    .and_then(Value::as_sequence)
                    .is_some_and(|phases| phases.iter().any(|p| p.get(GROUP_REF_KEY).is_some()))
            })
        })
}

/// Replaces every `- group: Name` phase of every scene with the phases of that group and
/// removes the `phase_groups` key. A value without groups is left as it is.
pub fn expand_phase_groups(value: &mut Value) -> Result<(), String> {
    let Value::Mapping(top) = value else {
        return Ok(());
    };
    let defined = top.remove(GROUPS_KEY);
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    match defined {
        None | Some(Value::Null) => {}
        Some(Value::Mapping(m)) => {
            for (name, phases) in m {
                let Some(name) = name.as_str() else {
                    return Err("`phase_groups` names must be text".to_string());
                };
                match phases {
                    Value::Sequence(items) => groups.push((name.to_string(), items)),
                    _ => return Err(format!("phase group `{name}` must be a list of phases")),
                }
            }
        }
        Some(_) => {
            return Err("`phase_groups` must be a map of group name to list of phases".to_string())
        }
    }
    let Some(Value::Sequence(scenes)) = top.get_mut("scenes") else {
        return Ok(());
    };
    for scene in scenes.iter_mut() {
        let Some(Value::Sequence(phases)) = scene.get_mut("phases") else {
            continue;
        };
        let expanded = expand_phase_list(phases, &groups, &mut Vec::new())?;
        *phases = expanded;
    }
    Ok(())
}

fn expand_phase_list(
    items: &[Value],
    groups: &[(String, Vec<Value>)],
    chain: &mut Vec<String>,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Value::Mapping(map) = item else {
            out.push(item.clone());
            continue;
        };
        let Some(reference) = map.get(GROUP_REF_KEY) else {
            out.push(item.clone());
            continue;
        };
        if map.len() > 1 {
            let others: Vec<&str> = map
                .keys()
                .filter_map(Value::as_str)
                .filter(|k| *k != GROUP_REF_KEY)
                .collect();
            return Err(format!(
                "a `group` phase takes no other keys (found: {}); put flags on the phases inside the group",
                others.join(", ")
            ));
        }
        let Some(name) = reference.as_str() else {
            return Err("the name of a `group` phase must be text".to_string());
        };
        let Some((_, members)) = groups.iter().find(|(n, _)| n == name) else {
            return Err(format!("unknown phase group `{name}`"));
        };
        if chain.iter().any(|c| c == name) {
            chain.push(name.to_string());
            return Err(format!(
                "phase groups refer to each other: {}",
                chain.join(" -> ")
            ));
        }
        if chain.len() >= MAX_GROUP_DEPTH {
            return Err(format!(
                "phase groups are nested deeper than {MAX_GROUP_DEPTH} levels at `{name}`"
            ));
        }
        chain.push(name.to_string());
        out.extend(expand_phase_list(members, groups, chain)?);
        chain.pop();
    }
    Ok(out)
}

/// Fields every `TestScenario` requires even when empty. Files in a group may omit them.
fn fill_required(value: &mut Value) {
    if let Value::Mapping(m) = value {
        for (name, empty) in [
            ("variables", Value::Mapping(Mapping::new())),
            ("parameters", Value::Mapping(Mapping::new())),
            ("actions", Value::Sequence(Vec::new())),
            ("scene_preparation", Value::Mapping(Mapping::new())),
        ] {
            let missing = match m.get(name) {
                None => true,
                // `variables:` with nothing under it is null; the types accept that too,
                // but a derived file that inherited nothing should still be complete.
                Some(Value::Null) => true,
                Some(_) => false,
            };
            if missing {
                m.insert(key(name), empty);
            }
        }
    }
}

fn unknown_keys(value: &Value) -> Vec<String> {
    match value {
        Value::Mapping(m) => m
            .keys()
            .filter_map(|k| k.as_str())
            .filter(|k| !KNOWN_KEYS.contains(k))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

// ── Reading ───────────────────────────────────────────────────────────────────

fn is_scenario_file(path: &Path) -> bool {
    let hidden = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|n| n.starts_with('.'));
    let yaml = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("yaml") || e.eq_ignore_ascii_case("yml"));
    !hidden && yaml
}

fn is_base_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| BASE_FILE_NAMES.contains(&n.to_ascii_lowercase().as_str()))
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn read_value(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("cannot read file: {e}"))?;
    serde_yaml::from_str::<Value>(&text).map_err(|e| format!("invalid YAML: {e}"))
}

struct Walker<'a> {
    root: &'a Path,
    report: LoadReport,
}

impl Walker<'_> {
    fn push(&mut self, scenario: TestScenario, source: String, base: Option<String>) {
        // Names are the identity of a scenario, so two files may not share one. The first
        // in traversal order wins, which is the same on every machine and every reload.
        if let Some(first) = self
            .report
            .scenarios
            .iter()
            .find(|l| l.scenario.name == scenario.name)
        {
            self.report.errors.push(err(
                &source,
                format!(
                    "duplicate scenario name '{}' (already defined in {})",
                    scenario.name, first.source
                ),
            ));
            return;
        }
        self.report.scenarios.push(LoadedScenario {
            scenario,
            source,
            base,
        });
    }

    fn walk(&mut self, dir: &Path, depth: usize) {
        if depth > MAX_DEPTH {
            self.report.errors.push(err(
                &relative(self.root, dir),
                format!("directory is nested deeper than {MAX_DEPTH} levels, not read"),
            ));
            return;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        let mut dirs: Vec<PathBuf> = Vec::new();
        match fs::read_dir(dir) {
            Ok(rd) => {
                for entry in rd.flatten() {
                    let path = entry.path();
                    let Ok(ft) = entry.file_type() else { continue };
                    if ft.is_dir() {
                        let hidden = entry.file_name().to_string_lossy().starts_with('.');
                        if !hidden {
                            dirs.push(path);
                        }
                    } else if ft.is_symlink() && path.is_dir() {
                        // A link to a directory could point back up the tree.
                    } else if is_scenario_file(&path) {
                        files.push(path);
                    }
                }
            }
            Err(e) => {
                self.report.errors.push(err(
                    &relative(self.root, dir),
                    format!("cannot read directory: {e}"),
                ));
                return;
            }
        }
        files.sort();
        dirs.sort();

        let bases: Vec<PathBuf> = files.iter().filter(|p| is_base_file(p)).cloned().collect();
        let siblings: Vec<PathBuf> = files.iter().filter(|p| !is_base_file(p)).cloned().collect();

        match bases.len() {
            0 => {
                for f in &siblings {
                    self.load_standalone(f);
                }
            }
            1 => self.load_group(&bases[0], &siblings),
            _ => {
                let names: Vec<String> = bases.iter().map(|p| relative(self.root, p)).collect();
                for f in bases.iter().chain(siblings.iter()) {
                    self.report.errors.push(err(
                        &relative(self.root, f),
                        format!(
                            "ambiguous base: found {}; keep only one main file per directory",
                            names.join(" and ")
                        ),
                    ));
                }
            }
        }
        for d in &dirs {
            self.walk(d, depth + 1);
        }
    }

    /// No base in this directory: the file is a whole scenario, parsed as before.
    fn load_standalone(&mut self, path: &Path) {
        let rel = relative(self.root, path);
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                self.report
                    .errors
                    .push(err(&rel, format!("cannot read file: {e}")));
                return;
            }
        };
        // A file that uses no phase groups is parsed exactly as before (same errors, with
        // line numbers); one that does is expanded on its raw YAML first.
        let parsed = match serde_yaml::from_str::<Value>(&text) {
            Ok(mut v) if uses_phase_groups(&v) => expand_phase_groups(&mut v)
                .map_err(|m| m.to_string())
                .and_then(|_| serde_yaml::from_value::<TestScenario>(v).map_err(|e| e.to_string())),
            _ => serde_yaml::from_str::<TestScenario>(&text).map_err(|e| e.to_string()),
        };
        match parsed {
            Ok(s) => self.push(s, rel, None),
            Err(e) => self.report.errors.push(err(&rel, e)),
        }
    }

    fn load_group(&mut self, base_path: &Path, siblings: &[PathBuf]) {
        let base_rel = relative(self.root, base_path);
        let base = match read_value(base_path).and_then(|v| match &v {
            Value::Mapping(_) => {
                let unknown = unknown_keys(&v);
                if unknown.is_empty() {
                    Ok(v)
                } else {
                    Err(format!("unknown top-level key(s): {}", unknown.join(", ")))
                }
            }
            _ => Err("a scenario file must be a YAML mapping".to_string()),
        }) {
            Ok(v) => v,
            Err(message) => {
                self.report.errors.push(err(&base_rel, message.clone()));
                for f in siblings {
                    self.report.errors.push(err(
                        &relative(self.root, f),
                        format!("base {base_rel} is invalid: {message}"),
                    ));
                }
                return;
            }
        };

        // The base is a scenario in its own right only if it says so.
        let has_scenes = base
            .get("scenes")
            .and_then(Value::as_sequence)
            .is_some_and(|s| !s.is_empty());
        if base.get("name").is_some() && has_scenes {
            let mut own = base.clone();
            fill_required(&mut own);
            match expand_phase_groups(&mut own).and_then(|_| {
                serde_yaml::from_value::<TestScenario>(own).map_err(|e| e.to_string())
            }) {
                Ok(s) => self.push(s, base_rel.clone(), None),
                Err(e) => self.report.errors.push(err(&base_rel, e)),
            }
        }

        for f in siblings {
            let rel = relative(self.root, f);
            let derived = match read_value(f) {
                Ok(v @ Value::Mapping(_)) => v,
                Ok(_) => {
                    self.report
                        .errors
                        .push(err(&rel, "a scenario file must be a YAML mapping"));
                    continue;
                }
                Err(m) => {
                    self.report.errors.push(err(&rel, m));
                    continue;
                }
            };
            let unknown = unknown_keys(&derived);
            if !unknown.is_empty() {
                self.report.errors.push(err(
                    &rel,
                    format!("unknown top-level key(s): {}", unknown.join(", ")),
                ));
                continue;
            }
            let mut merged = merge_scenario_values(&base, &derived);
            fill_required(&mut merged);
            // The identity and the steps are the file's own; make sure none leaked in.
            if let (Value::Mapping(m), Value::Mapping(d)) = (&mut merged, &derived) {
                for own in ["name", "description", "scenes", "triggers", "builds"] {
                    match d.get(own) {
                        Some(v) => {
                            m.insert(key(own), v.clone());
                        }
                        None => {
                            m.remove(own);
                        }
                    }
                }
            }
            match expand_phase_groups(&mut merged).and_then(|_| {
                serde_yaml::from_value::<TestScenario>(merged).map_err(|e| e.to_string())
            }) {
                Ok(s) => self.push(s, rel, Some(base_rel.clone())),
                Err(e) => self.report.errors.push(err(&rel, e)),
            }
        }
    }
}

/// Loads every scenario under `dir` (created if missing). Files that fail are reported
/// and skipped; the rest still load.
pub fn load_scenarios(dir: &Path) -> LoadReport {
    let mut walker = Walker {
        root: dir,
        report: LoadReport::default(),
    };
    if !dir.exists() {
        if let Err(e) = fs::create_dir_all(dir) {
            walker.report.errors.push(err(
                &dir.to_string_lossy(),
                format!("cannot create scenarios directory: {e}"),
            ));
            return walker.report;
        }
    }
    walker.walk(dir, 0);
    walker.report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "mox-loader-{}-{}-{}",
            tag,
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(dir: &Path, rel: &str, content: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn yaml(s: &str) -> Value {
        serde_yaml::from_str(s).unwrap()
    }

    fn names(r: &LoadReport) -> Vec<String> {
        r.scenarios
            .iter()
            .map(|l| l.scenario.name.clone())
            .collect()
    }

    fn error_for<'a>(r: &'a LoadReport, file: &str) -> &'a str {
        r.errors
            .iter()
            .find(|e| e.file == file)
            .unwrap_or_else(|| panic!("no error for {file}: {:?}", r.errors))
            .message
            .as_str()
    }

    /// A complete standalone scenario, as every file had to be before.
    const STANDALONE: &str = "name: solo\ndescription: d\nvariables: {}\nparameters: {}\nactions: []\nscene_preparation: {}\nscenes:\n  - name: s\n    phases: [Install]\n";

    const MAIN: &str = r#"
description: shared
parameters:
  app_name: myapp
  linux:
    $installer: myapp.deb
    install_parameters:
      SERVER: 10.0.0.1:443
      MODE: normal
    application_folders: [/opt/myapp, /etc/myapp]
variables:
  linux:
    app_folder: /opt/myapp
files: [myapp.deb]
actions:
  - name: CleanFolders
    action: CleanAppFolder
    parameters: {}
  - name: Verify
    action: Execute
    parameters:
      linux:
        command: /opt/myapp/bin
machine_profiles:
  any_linux:
    strategy: singleton
    environments:
      - os: Linux
scene_preparation:
  phase_timeout: 30s
  before:
    actions: [CleanFolders]
  cleanup:
    actions: [Uninstall]
laboratories:
  - id: staging
    description: base staging
    agents:
      - role: RunExecutor
        required: true
"#;

    // ── merge rules ──

    #[test]
    fn maps_are_merged_deeply_and_lists_and_null_replace() {
        let base =
            yaml("a: 1\nm:\n  x: 1\n  y: 2\n  deep:\n    p: 1\n    q: 2\nl: [1, 2]\nz: keep");
        let derived = yaml("m:\n  y: 9\n  deep:\n    q: 7\nl: [3]\nz: ~");
        let m = deep_merge(&base, &derived);
        assert_eq!(m["a"], yaml("1"));
        assert_eq!(m["m"]["x"], yaml("1"), "sibling kept");
        assert_eq!(m["m"]["y"], yaml("9"));
        assert_eq!(m["m"]["deep"]["p"], yaml("1"));
        assert_eq!(m["m"]["deep"]["q"], yaml("7"));
        assert_eq!(m["l"], yaml("[3]"), "lists replaced whole");
        assert_eq!(m["z"], Value::Null, "~ unsets");
    }

    #[test]
    fn parameters_merge_per_scope() {
        let base = yaml(&format!("{MAIN}\nname: x\nscenes: []"));
        let derived = yaml("name: d\nparameters:\n  linux:\n    install_parameters:\n      MODE: strict\n  windows:\n    $installer: myapp.msi\n");
        let m = merge_scenario_values(&base, &derived);
        let p = &m["parameters"];
        assert_eq!(p["app_name"], yaml("myapp"), "global inherited");
        assert_eq!(p["linux"]["install_parameters"]["MODE"], yaml("strict"));
        assert_eq!(
            p["linux"]["install_parameters"]["SERVER"],
            yaml("10.0.0.1:443"),
            "nested sibling kept"
        );
        assert_eq!(p["linux"]["$installer"], yaml("myapp.deb"));
        assert_eq!(
            p["windows"]["$installer"],
            yaml("myapp.msi"),
            "new scope added"
        );
    }

    #[test]
    fn files_are_a_union_in_order() {
        let m = union_list(&yaml("[a, b]"), &yaml("[b, c, a, d]"));
        assert_eq!(m, yaml("[a, b, c, d]"));
    }

    #[test]
    fn actions_are_merged_by_name() {
        let base = yaml("[{name: A, action: X}, {name: B, action: Y}]");
        let derived = yaml("[{name: B, action: Z}, {name: C, action: W}]");
        let m = merge_by_id(&base, &derived, "name");
        assert_eq!(
            m,
            yaml("[{name: A, action: X}, {name: B, action: Z}, {name: C, action: W}]")
        );
    }

    #[test]
    fn labs_are_replaced_wholesale_by_id() {
        let base =
            yaml("[{id: staging, description: base, agents: [1]}, {id: prod, description: p}]");
        let derived = yaml("[{id: staging, description: mine}]");
        let m = merge_by_id(&base, &derived, "id");
        assert_eq!(
            m[0],
            yaml("{id: staging, description: mine}"),
            "not deep-merged"
        );
        assert_eq!(m[1]["id"], yaml("prod"));
    }

    #[test]
    fn machine_profiles_and_scene_preparation_replace_by_key() {
        let base = yaml("{a: {strategy: singleton}, b: {strategy: broadcast}}");
        let derived = yaml("{b: {strategy: iterate}}");
        let m = shallow_merge(&base, &derived);
        assert_eq!(m["a"]["strategy"], yaml("singleton"));
        assert_eq!(m["b"]["strategy"], yaml("iterate"));

        let sp = shallow_merge(
            &yaml("phase_timeout: 30s\nbefore: {actions: [A]}\ncleanup: {actions: [U]}"),
            &yaml("cleanup: {actions: [V, W]}\nphase_timeout: 5s"),
        );
        assert_eq!(
            sp["before"]["actions"],
            yaml("[A]"),
            "untouched bucket inherited"
        );
        assert_eq!(
            sp["cleanup"]["actions"],
            yaml("[V, W]"),
            "bucket replaced, not appended"
        );
        assert_eq!(sp["phase_timeout"], yaml("5s"));
    }

    #[test]
    fn a_field_only_the_base_has_is_inherited_and_one_only_the_file_has_is_kept() {
        let base = yaml("files: [a]\nactions: [{name: A}]");
        let derived = yaml("name: d\nmachine_profiles: {p: {strategy: singleton}}");
        let m = merge_scenario_values(&base, &derived);
        assert_eq!(m["files"], yaml("[a]"));
        assert_eq!(m["actions"][0]["name"], yaml("A"));
        assert!(m["machine_profiles"]["p"].is_mapping());
    }

    // ── loading ──

    #[test]
    fn a_directory_without_main_loads_every_file_standalone_as_before() {
        let d = temp_dir("standalone");
        write(&d, "one.yaml", &STANDALONE.replace("solo", "one"));
        write(&d, "two.yml", &STANDALONE.replace("solo", "two"));
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(names(&r), ["one", "two"]);
        assert!(r.scenarios.iter().all(|l| l.base.is_none()));
    }

    #[test]
    fn standalone_files_stay_strict_and_tolerant_exactly_as_before() {
        let d = temp_dir("strict");
        // Missing required fields: still an error.
        write(&d, "bad.yaml", "name: bad\nscenes: []\n");
        // Unknown key: still ignored, so existing files keep working.
        write(
            &d,
            "ok.yaml",
            &format!("{STANDALONE}extra_key: 1\n").replace("solo", "ok"),
        );
        let r = load_scenarios(&d);
        assert_eq!(names(&r), ["ok"]);
        assert!(error_for(&r, "bad.yaml").contains("missing field"));
    }

    #[test]
    fn derived_files_inherit_and_may_omit_the_required_fields() {
        let d = temp_dir("group");
        write(&d, "main.yaml", MAIN);
        write(
            &d,
            "smoke.yaml",
            "name: smoke\nscenes:\n  - name: s\n    phases: [Install, Verify]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(
            names(&r),
            ["smoke"],
            "main has no name/scenes so it is not a scenario"
        );
        let s = &r.scenarios[0];
        assert_eq!(s.base.as_deref(), Some("main.yaml"));
        assert_eq!(s.scenario.description, "", "description is not inherited");
        assert!(s.scenario.actions.iter().any(|a| a.name == "CleanFolders"));
        assert_eq!(s.scenario.files, ["myapp.deb"]);
        assert!(s.scenario.machine_profiles.contains_key("any_linux"));
        assert_eq!(s.scenario.laboratories[0].id, "staging");
        assert_eq!(s.scenario.scene_preparation.phase_timeout.as_secs(), 30);
        assert_eq!(s.scenario.scene_preparation.before.actions.len(), 1);
    }

    // ── phase groups ──

    fn standalone_with(groups: &str, phases: &str) -> String {
        format!(
            "name: solo\ndescription: d\nvariables: {{}}\nparameters: {{}}\nactions: []\nscene_preparation: {{}}\n{groups}scenes:\n  - name: s\n    phases: {phases}\n"
        )
    }

    fn scene_actions(r: &LoadReport, scenario: &str) -> Vec<Vec<String>> {
        r.scenarios
            .iter()
            .find(|l| l.scenario.name == scenario)
            .unwrap_or_else(|| panic!("no scenario {scenario}: {:?}", r.errors))
            .scenario
            .scenes
            .iter()
            .map(|sc| {
                sc.phases
                    .iter()
                    .map(|p| {
                        let name: &str = p.action().into();
                        name.to_string()
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn a_standalone_file_expands_groups_in_place_and_keeps_phase_flags() {
        let d = temp_dir("groups-standalone");
        write(
            &d,
            "a.yaml",
            &standalone_with(
                "phase_groups:\n  Prepare: [Clean, Install]\n  Ready: [{ group: Prepare }, Start]\n",
                "[Before, { group: Ready }, { action: Cleanup, ignore_failure: true }]",
            ),
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(
            scene_actions(&r, "solo"),
            [["Before", "Clean", "Install", "Start", "Cleanup"]]
        );
        let last = r.scenarios[0].scenario.scenes[0].phases.last().unwrap();
        assert!(last.ignore_failure(), "flags on a plain phase survive");
    }

    #[test]
    fn flags_inside_a_group_are_kept_on_the_expanded_phases() {
        let d = temp_dir("groups-flags");
        write(
            &d,
            "a.yaml",
            &standalone_with(
                "phase_groups:\n  Tidy:\n    - { action: Cleanup, ignore_failure: true, timeout: 5m }\n",
                "[Run, { group: Tidy }]",
            ),
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let p = &r.scenarios[0].scenario.scenes[0].phases[1];
        assert!(p.ignore_failure());
        assert_eq!(p.timeout().unwrap().as_secs(), 300);
    }

    #[test]
    fn groups_come_from_main_and_a_file_can_replace_one_by_name() {
        let d = temp_dir("groups-base");
        write(
            &d,
            "main.yaml",
            &format!("phase_groups:\n  Prepare: [Clean, Install]\n  Check: [Verify]\n{MAIN}"),
        );
        write(
            &d,
            "uses.yaml",
            "name: uses\nscenes:\n  - name: s\n    phases: [{ group: Prepare }, { group: Check }]\n",
        );
        write(
            &d,
            "overrides.yaml",
            "name: overrides\nphase_groups:\n  Check: [VerifyMore, VerifyEvenMore]\nscenes:\n  - name: s\n    phases: [{ group: Prepare }, { group: Check }]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(scene_actions(&r, "uses"), [["Clean", "Install", "Verify"]]);
        assert_eq!(
            scene_actions(&r, "overrides"),
            [["Clean", "Install", "VerifyMore", "VerifyEvenMore"]],
            "the file's group replaces the base's of the same name"
        );
    }

    #[test]
    fn a_group_entry_with_other_keys_an_unknown_group_and_a_cycle_are_load_errors() {
        let d = temp_dir("groups-errors");
        write(
            &d,
            "flags.yaml",
            &standalone_with(
                "phase_groups:\n  G: [A]\n",
                "[{ group: G, ignore_failure: true }]",
            ),
        );
        write(
            &d,
            "unknown.yaml",
            &standalone_with("phase_groups:\n  G: [A]\n", "[{ group: Missing }]"),
        );
        write(
            &d,
            "cycle.yaml",
            &standalone_with(
                "phase_groups:\n  A: [{ group: B }]\n  B: [{ group: A }]\n",
                "[{ group: A }]",
            ),
        );
        write(
            &d,
            "notlist.yaml",
            &standalone_with("phase_groups:\n  G: nope\n", "[{ group: G }]"),
        );
        let r = load_scenarios(&d);
        assert!(r.scenarios.is_empty(), "{:?}", names(&r));
        assert!(error_for(&r, "flags.yaml").contains("no other keys"));
        assert!(error_for(&r, "flags.yaml").contains("ignore_failure"));
        assert!(error_for(&r, "unknown.yaml").contains("unknown phase group `Missing`"));
        assert!(error_for(&r, "cycle.yaml").contains("A -> B -> A"));
        assert!(error_for(&r, "notlist.yaml").contains("must be a list"));
    }

    #[test]
    fn groups_nested_deeper_than_the_limit_are_refused_and_the_limit_itself_works() {
        let chain = |levels: usize| {
            let mut g = String::from("phase_groups:\n");
            for i in 0..levels {
                let next = if i + 1 < levels {
                    format!("{{ group: G{} }}", i + 1)
                } else {
                    "Leaf".to_string()
                };
                g.push_str(&format!("  G{i}: [{next}]\n"));
            }
            g
        };
        let d = temp_dir("groups-depth");
        write(
            &d,
            "ok.yaml",
            &standalone_with(&chain(MAX_GROUP_DEPTH), "[{ group: G0 }]"),
        );
        write(
            &d,
            "deep.yaml",
            &standalone_with(&chain(MAX_GROUP_DEPTH + 1), "[{ group: G0 }]"),
        );
        let r = load_scenarios(&d);
        assert_eq!(scene_actions(&r, "solo"), [["Leaf"]]);
        assert!(error_for(&r, "deep.yaml").contains("nested deeper"));
    }

    #[test]
    fn a_value_without_groups_is_left_untouched() {
        let mut v =
            yaml("name: x\nscenes:\n  - name: s\n    phases: [A, { action: B, critical: true }]\n");
        let before = v.clone();
        expand_phase_groups(&mut v).unwrap();
        assert_eq!(v, before);
        assert!(!uses_phase_groups(&before));
    }

    #[test]
    fn retain_installs_is_a_known_key_inherited_from_main() {
        let d = temp_dir("retain");
        write(&d, "main.yaml", &format!("retain_installs: true\n{MAIN}"));
        write(
            &d,
            "inherits.yaml",
            "name: inherits\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        write(
            &d,
            "overrides.yaml",
            "name: overrides\nretain_installs: false\nscenes:\n  - name: s\n    phases: [Install]\n    execution:\n      retain_installs: true\n",
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let get = |n: &str| {
            &r.scenarios
                .iter()
                .find(|s| s.scenario.name == n)
                .unwrap()
                .scenario
        };
        assert!(get("inherits").retain_installs);
        let own = get("overrides");
        assert!(!own.retain_installs, "the file's own value wins");
        assert_eq!(own.scenes[0].execution.retain_installs, Some(true));
    }

    #[test]
    fn a_derived_file_overrides_what_it_redefines() {
        let d = temp_dir("override");
        write(&d, "main.yaml", MAIN);
        write(
            &d,
            "strict.yaml",
            "name: strict\nparameters:\n  linux:\n    install_parameters:\n      MODE: strict\nactions:\n  - name: Verify\n    action: Execute\n    parameters:\n      linux:\n        command: /opt/myapp/verify\nscene_preparation:\n  cleanup:\n    actions: [CleanTmpFolder]\nscenes:\n  - name: s\n    phases: [Verify]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let s = &r.scenarios[0].scenario;
        let linux = &s.parameters.linux;
        let ip: &std::collections::BTreeMap<String, crate::parameters::TestParameter> =
            linux.get("install_parameters").unwrap().try_into().unwrap();
        assert!(ip.contains_key("SERVER"), "sibling key inherited");
        assert_eq!(String::try_from(ip.get("MODE").unwrap()).unwrap(), "strict");
        assert_eq!(s.actions.len(), 2, "Verify replaced in place, not added");
        assert_eq!(s.scene_preparation.cleanup.actions.len(), 1);
        assert_eq!(
            s.scene_preparation.before.actions.len(),
            1,
            "other bucket inherited"
        );
    }

    #[test]
    fn name_scenes_triggers_and_builds_are_never_inherited() {
        let d = temp_dir("own");
        write(
            &d,
            "main.yaml",
            &format!("{MAIN}\ntriggers:\n  - software: myapp\nbuilds:\n  - name: b\n    source: s\n    build_command: c\n    output_artifact: o\nscenes:\n  - name: base-scene\n    phases: [Install]\nname: base-name\n"),
        );
        write(
            &d,
            "child.yaml",
            "name: child\nscenes:\n  - name: s\n    phases: [Verify]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let child = r
            .scenarios
            .iter()
            .find(|l| l.scenario.name == "child")
            .unwrap();
        assert!(child.scenario.triggers.is_empty() && child.scenario.builds.is_empty());
        assert_eq!(child.scenario.scenes.len(), 1);
        assert_eq!(child.scenario.scenes[0].name, "s");
        // The base has a name and scenes, so it is listed as a scenario too.
        assert!(names(&r).contains(&"base-name".to_string()));
    }

    #[test]
    fn a_derived_file_without_a_name_or_scenes_is_an_error() {
        let d = temp_dir("incomplete");
        write(&d, "main.yaml", MAIN);
        write(
            &d,
            "noname.yaml",
            "scenes:\n  - name: s\n    phases: [Install]\n",
        );
        write(&d, "noscenes.yaml", "name: noscenes\n");
        let r = load_scenarios(&d);
        assert!(r.scenarios.is_empty());
        assert!(error_for(&r, "noname.yaml").contains("name"));
        assert!(error_for(&r, "noscenes.yaml").contains("scenes"));
    }

    #[test]
    fn unknown_keys_are_rejected_in_a_group() {
        let d = temp_dir("typo");
        write(&d, "main.yaml", MAIN);
        write(
            &d,
            "typo.yaml",
            "name: typo\nparamters:\n  a: 1\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.scenarios.is_empty());
        assert!(error_for(&r, "typo.yaml").contains("paramters"));
    }

    #[test]
    fn a_broken_derived_file_does_not_stop_the_others() {
        let d = temp_dir("partial");
        write(&d, "main.yaml", MAIN);
        write(
            &d,
            "a_good.yaml",
            "name: good\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        write(&d, "b_bad.yaml", "name: [unclosed\n");
        write(
            &d,
            "c_good.yaml",
            "name: good2\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = load_scenarios(&d);
        assert_eq!(names(&r), ["good", "good2"]);
        assert!(error_for(&r, "b_bad.yaml").contains("invalid YAML"));
    }

    #[test]
    fn a_broken_main_skips_its_group_and_says_so_for_every_file() {
        let d = temp_dir("badmain");
        write(&d, "main.yaml", "parameters: [not, a, map\n");
        write(
            &d,
            "x.yaml",
            "name: x\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        write(
            &d,
            "y.yaml",
            "name: y\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.scenarios.is_empty());
        assert_eq!(r.errors.len(), 3);
        assert!(error_for(&r, "x.yaml").contains("base main.yaml is invalid"));
        assert!(error_for(&r, "y.yaml").contains("base main.yaml is invalid"));
    }

    #[test]
    fn a_main_that_is_not_a_mapping_or_has_unknown_keys_is_invalid() {
        let d = temp_dir("badshape");
        write(&d, "main.yaml", "- just\n- a list\n");
        write(
            &d,
            "x.yaml",
            "name: x\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = load_scenarios(&d);
        assert!(error_for(&r, "main.yaml").contains("mapping"));

        let d = temp_dir("badkey");
        write(&d, "main.yaml", "bogus: 1\n");
        write(
            &d,
            "x.yaml",
            "name: x\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        assert!(error_for(&load_scenarios(&d), "main.yaml").contains("bogus"));
    }

    #[test]
    fn two_base_files_in_one_directory_are_ambiguous() {
        let d = temp_dir("twomain");
        write(&d, "main.yaml", MAIN);
        write(&d, "main.yml", MAIN);
        write(
            &d,
            "x.yaml",
            "name: x\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.scenarios.is_empty());
        assert_eq!(r.errors.len(), 3);
        assert!(r
            .errors
            .iter()
            .all(|e| e.message.contains("ambiguous base")));
    }

    #[test]
    fn nested_directories_are_separate_groups() {
        let d = temp_dir("nested");
        write(&d, "main.yaml", MAIN);
        write(
            &d,
            "top.yaml",
            "name: top\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        // No main here: standalone, and it does NOT inherit the parent's main.
        write(&d, "sub/solo.yaml", STANDALONE);
        // Its own group with its own base.
        write(&d, "grp/main.yaml", "parameters:\n  who: grp\n");
        write(
            &d,
            "grp/in.yaml",
            "name: in-group\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let get = |n: &str| r.scenarios.iter().find(|l| l.scenario.name == n).unwrap();
        assert_eq!(get("top").base.as_deref(), Some("main.yaml"));
        assert_eq!(get("solo").source, "sub/solo.yaml");
        assert!(get("solo").base.is_none());
        let g = get("in-group");
        assert_eq!(g.base.as_deref(), Some("grp/main.yaml"));
        assert!(
            g.scenario.actions.is_empty(),
            "the parent's actions must not leak into a subgroup"
        );
    }

    #[test]
    fn non_yaml_hidden_files_and_symlinked_directories_are_ignored() {
        let d = temp_dir("ignored");
        write(&d, "notes.txt", "not yaml: [");
        write(&d, ".swp.yaml", "garbage: [");
        write(&d, "real.YAML", &STANDALONE.replace("solo", "real"));
        write(&d, ".hidden/h.yaml", &STANDALONE.replace("solo", "hidden"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&d, d.join("loop")).unwrap();
        let r = load_scenarios(&d);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(names(&r), ["real"]);
    }

    #[test]
    fn duplicate_names_are_rejected_deterministically() {
        let d = temp_dir("dup");
        write(&d, "a.yaml", &STANDALONE.replace("solo", "same"));
        write(&d, "b.yaml", &STANDALONE.replace("solo", "same"));
        for _ in 0..3 {
            let r = load_scenarios(&d);
            assert_eq!(r.scenarios.len(), 1);
            assert_eq!(
                r.scenarios[0].source, "a.yaml",
                "first in sorted order wins"
            );
            let m = error_for(&r, "b.yaml");
            assert!(
                m.contains("duplicate scenario name 'same'") && m.contains("a.yaml"),
                "{m}"
            );
        }
    }

    #[test]
    fn order_is_the_same_on_every_load() {
        let d = temp_dir("order");
        for n in ["zeta", "alpha", "mid"] {
            write(&d, &format!("{n}.yaml"), &STANDALONE.replace("solo", n));
        }
        let first = names(&load_scenarios(&d));
        assert_eq!(first, ["alpha", "mid", "zeta"]);
        assert_eq!(first, names(&load_scenarios(&d)));
    }

    #[test]
    fn a_missing_directory_is_created_and_loads_nothing() {
        let d = temp_dir("missing").join("not-yet");
        let r = load_scenarios(&d);
        assert!(r.scenarios.is_empty() && r.errors.is_empty());
        assert!(d.is_dir());
    }

    #[test]
    fn going_through_a_yaml_value_gives_the_same_scenario_as_parsing_text() {
        // Group files are deserialised from a Value; make sure that path agrees with the
        // text path for every shipped sample, so inheritance cannot change semantics.
        let dir = Path::new("../scenarios");
        let mut checked = 0;
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if !path.is_file() || !is_scenario_file(&path) {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            let direct: TestScenario = serde_yaml::from_str(&text).unwrap();
            let via: TestScenario =
                serde_yaml::from_value(serde_yaml::from_str::<Value>(&text).unwrap()).unwrap();
            assert_eq!(
                serde_json::to_string(&direct).unwrap(),
                serde_json::to_string(&via).unwrap(),
                "{} differs between the text and Value paths",
                path.display()
            );
            checked += 1;
        }
        assert!(
            checked >= 9,
            "expected the shipped samples, found {checked}"
        );
    }
}

#[cfg(test)]
mod inherited_list_tests {
    use super::*;

    fn yaml(text: &str) -> Value {
        serde_yaml::from_str(text).unwrap()
    }

    #[test]
    fn default_profiles_and_required_variables_are_combined_with_the_base() {
        let base = yaml("default_profiles: [env]\nrequired_variables: [a]\n");
        let derived = yaml("default_profiles: [extra]\n");

        let merged = merge_scenario_values(&base, &derived);

        assert_eq!(merged["default_profiles"], yaml("[env, extra]"));
        assert_eq!(merged["required_variables"], yaml("[a]"));
    }
}
