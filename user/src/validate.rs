//! `moxidize-cli validate`: checks scenario and profile files without a server.
//!
//! Everything here is offline: it loads the files with the same loader the server uses and
//! runs the pure checks of `moxidize_core::scenario_check`. Only names are ever printed,
//! never variable values, so credentials kept in profiles cannot leak into CI logs.

use std::{collections::BTreeSet, path::Path};

use moxidize_core::{
    parameters::TestParameter,
    profile::{load_profiles, OsBuckets, ProfileSet},
    scenario::TestScenario,
    scenario_check::{
        externally_required_variables, http_call_problems, http_call_unresolved,
        missing_required_params, profile_variable_gaps, unknown_custom_actions,
        unresolved_references,
    },
    scenario_loader::load_scenarios,
    variables::ScenarioVariables,
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Serialize)]
pub struct Diagnostic {
    pub level: Level,
    pub file: String,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub ok: bool,
    pub scenarios_checked: usize,
    pub profiles_checked: usize,
    pub diagnostics: Vec<Diagnostic>,
}

impl Report {
    fn add(&mut self, level: Level, file: &str, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            level,
            file: file.to_string(),
            message: message.into(),
        });
    }

    pub fn count(&self, level: Level) -> usize {
        self.diagnostics.iter().filter(|d| d.level == level).count()
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for d in &self.diagnostics {
            let tag = match d.level {
                Level::Error => "error",
                Level::Warning => "warning",
                Level::Info => "info",
            };
            out.push_str(&format!("{}: {}: {}\n", d.file, tag, d.message));
        }
        out.push_str(&format!(
            "{} scenario(s), {} profile(s) checked: {} error(s), {} warning(s)\n",
            self.scenarios_checked,
            self.profiles_checked,
            self.count(Level::Error),
            self.count(Level::Warning)
        ));
        out
    }
}

/// One line per scene: `file :: scenario :: scene :: phase, phase, ...`, with every phase
/// flag shown (`{ignore_failure}`, `{critical}`, `{timeout=Ns}`). The phases are the flat
/// ones the scene runs, so phase groups are already expanded. Meant for `diff` between
/// two versions of the scenario files; load errors go to stderr and give exit code 1.
pub fn run_phases_command(dir: &Path) -> i32 {
    let loaded = load_scenarios(dir);
    for e in &loaded.errors {
        eprintln!("{}: error: {}", e.file, e.message);
    }
    for l in &loaded.scenarios {
        for scene in &l.scenario.scenes {
            let phases: Vec<String> = scene
                .phases
                .iter()
                .map(|p| {
                    let name: &str = p.action().into();
                    let mut out = name.to_string();
                    if p.is_critical() {
                        out.push_str("{critical}");
                    }
                    if p.ignore_failure() {
                        out.push_str("{ignore_failure}");
                    }
                    if let Some(t) = p.timeout() {
                        out.push_str(&format!("{{timeout={}s}}", t.as_secs()));
                    }
                    out
                })
                .collect();
            println!(
                "{} :: {} :: {} :: {}",
                l.source,
                l.scenario.name,
                scene.name,
                phases.join(", ")
            );
        }
    }
    i32::from(!loaded.errors.is_empty())
}

/// Validates the scenarios under `dir`, and the profiles under `profiles` when given.
pub fn validate(dir: &Path, profiles: Option<&Path>) -> Report {
    let mut report = Report::default();
    if !dir.is_dir() {
        report.add(
            Level::Error,
            &dir.to_string_lossy(),
            "scenarios directory does not exist",
        );
        return report;
    }

    let mut set = ProfileSet::default();
    if let Some(pdir) = profiles {
        if !pdir.is_dir() {
            report.add(
                Level::Error,
                &pdir.to_string_lossy(),
                "profiles directory does not exist",
            );
        } else {
            let load = load_profiles(pdir);
            for e in &load.errors {
                report.add(Level::Error, &e.file, &e.message);
            }
            report.profiles_checked = load.set.len();
            set = load.set;
        }
    }

    let loaded = load_scenarios(dir);
    for e in &loaded.errors {
        report.add(Level::Error, &e.file, &e.message);
    }
    report.scenarios_checked = loaded.scenarios.len();
    for l in &loaded.scenarios {
        check_scenario(
            &mut report,
            &l.scenario,
            &l.source,
            profiles.is_some(),
            &set,
        );
    }
    report.ok = report.count(Level::Error) == 0;
    report
}

fn profile_parameter_keys(set: &ProfileSet) -> BTreeSet<String> {
    set.iter()
        .flat_map(|(_, p)| {
            p.parameters
                .buckets()
                .into_iter()
                .flat_map(|b| b.keys().cloned().collect::<Vec<_>>())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn check_scenario(
    report: &mut Report,
    scenario: &TestScenario,
    file: &str,
    have_profiles: bool,
    set: &ProfileSet,
) {
    for name in unknown_custom_actions(scenario) {
        report.add(
            Level::Error,
            file,
            format!("uses action '{name}' that is not built in and not declared under `actions:`"),
        );
    }

    // Required parameters may come from the scenario, from any laboratory, or from a profile.
    let supplied_by_profiles = profile_parameter_keys(set);
    let mut candidates = vec![scenario.merge_parameters_with_lab(None)];
    candidates.extend(
        scenario
            .laboratories
            .iter()
            .map(|l| scenario.merge_parameters_with_lab(Some(l))),
    );
    let mut missing: Option<BTreeSet<String>> = None;
    for params in &candidates {
        let these: BTreeSet<String> = missing_required_params(scenario, params)
            .into_iter()
            .collect();
        missing = Some(match missing {
            None => these,
            Some(prev) => prev.intersection(&these).cloned().collect(),
        });
    }
    for msg in missing.unwrap_or_default() {
        // "<context>: '<Action>' requires parameter '<key>'"
        let key = msg.rsplit('\'').nth(1).unwrap_or("");
        if supplied_by_profiles.contains(key) {
            continue;
        }
        let hint = if have_profiles {
            ""
        } else {
            " (a profile or --param can supply it at run time; pass --profiles to check profiles)"
        };
        report.add(Level::Error, file, format!("{msg}{hint}"));
    }

    // `${name}` references: a name listed in required_variables or defined by a profile is
    // expected to arrive at run time.
    let mut vars: ScenarioVariables = scenario.variables.clone();
    for lab in &scenario.laboratories {
        vars = vars.merge_with(&lab.variables);
    }
    for (_, p) in set.iter() {
        vars = vars.merge_with(&p.variables);
    }
    // A machine environment's own variables are defined for the machines it matches.
    for spec in scenario.machine_profiles.values() {
        for environment in &spec.environments {
            vars = vars.overlay_text(&environment.variables);
        }
    }
    for name in &scenario.required_variables {
        vars.global.insert(name, TestParameter::Text(String::new()));
    }
    for msg in unresolved_references(scenario, &vars) {
        report.add(Level::Warning, file, msg);
    }
    for msg in http_call_problems(scenario) {
        report.add(Level::Error, file, msg);
    }
    let defined: BTreeSet<String> = [&vars.global, &vars.windows, &vars.linux]
        .iter()
        .flat_map(|b| b.inner().keys().cloned().collect::<Vec<_>>())
        .collect();
    for msg in http_call_unresolved(scenario, &defined) {
        report.add(Level::Warning, file, msg);
    }

    let external = externally_required_variables(scenario);
    if !external.is_empty() {
        if !have_profiles {
            report.add(
                Level::Warning,
                file,
                format!(
                    "requires variable(s) {} from a profile or --var; not checked (no --profiles given)",
                    external.join(", ")
                ),
            );
        } else {
            for (profile, missing) in profile_variable_gaps(scenario, set) {
                report.add(
                    Level::Info,
                    file,
                    format!(
                        "profile '{profile}' does not provide required variable(s): {}",
                        missing.join(", ")
                    ),
                );
            }
            let provided_somewhere: BTreeSet<String> = external
                .iter()
                .filter(|r| {
                    set.iter().any(|(_, p)| {
                        p.variables
                            .buckets()
                            .iter()
                            .any(|b| b.contains_key(r.as_str()))
                    })
                })
                .cloned()
                .collect();
            let none: Vec<&String> = external
                .iter()
                .filter(|r| !provided_somewhere.contains(r.as_str()))
                .collect();
            if !none.is_empty() {
                report.add(
                    Level::Warning,
                    file,
                    format!(
                        "no profile provides required variable(s): {} (only --var can)",
                        none.iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                );
            }
        }
    }

    if have_profiles {
        for name in &scenario.default_profiles {
            if set.get(name).is_none() {
                report.add(
                    Level::Error,
                    file,
                    format!("default_profiles names unknown profile '{name}'"),
                );
            }
        }
    }
}

/// Entry point: prints the report and returns the process exit code.
pub fn run_validate_command(dir: &Path, profiles: Option<&Path>, as_json: bool) -> i32 {
    let report = validate(dir, profiles);
    if as_json {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("cannot encode report: {e}");
                return 1;
            }
        }
    } else {
        print!("{}", report.to_text());
    }
    if report.ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "mox-validate-{}-{}-{}",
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

    const GOOD: &str = "name: good\ndescription: d\nvariables: {}\nactions: []\nscene_preparation:\n  phase_timeout: 10s\nparameters:\n  $installer: myapp.deb\nscenes:\n  - name: s\n    phases: [Install]\n";

    fn errors(r: &Report) -> Vec<&Diagnostic> {
        r.diagnostics
            .iter()
            .filter(|d| d.level == Level::Error)
            .collect()
    }

    #[test]
    fn valid_scenario_and_multi_file_group_pass() {
        let d = temp_dir("good");
        write(&d, "good.yaml", GOOD);
        write(
            &d,
            "group/main.yaml",
            "description: shared\nparameters:\n  $installer: myapp.deb\n",
        );
        write(
            &d,
            "group/one.yaml",
            "name: one\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = validate(&d, None);
        assert!(r.ok, "{}", r.to_text());
        assert_eq!(r.scenarios_checked, 2);
        assert_eq!(r.count(Level::Error), 0);
    }

    #[test]
    fn unknown_action_is_an_error() {
        let d = temp_dir("unknown");
        write(
            &d,
            "bad.yaml",
            &GOOD.replace("phases: [Install]", "phases: [Install, FrobnicateAll]"),
        );
        let r = validate(&d, None);
        assert!(!r.ok);
        let e = errors(&r);
        assert_eq!(e[0].file, "bad.yaml");
        assert!(e[0].message.contains("FrobnicateAll"));
    }

    #[test]
    fn unknown_key_is_reported_with_its_file() {
        let d = temp_dir("badkey");
        // Standalone files ignore unknown keys; a file in a group must not use them.
        write(&d, "group/main.yaml", "description: shared\n");
        write(
            &d,
            "group/bad.yaml",
            "name: bad\nbogus_key: 1\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = validate(&d, None);
        assert!(!r.ok);
        assert_eq!(errors(&r)[0].file, "group/bad.yaml");
    }

    #[test]
    fn missing_required_parameter_is_an_error_unless_a_profile_supplies_it() {
        let d = temp_dir("param");
        let p = temp_dir("param-profiles");
        write(
            &d,
            "s.yaml",
            "name: s\nvariables: {}\nactions: []\nscene_preparation:\n  phase_timeout: 10s\nparameters: {}\nscenes:\n  - name: s\n    phases: [Install]\n",
        );
        let r = validate(&d, None);
        assert!(!r.ok);
        assert!(errors(&r)[0].message.contains("$installer"));
        write(&p, "rel.yaml", "parameters:\n  $installer: myapp.deb\n");
        assert!(validate(&d, Some(&p)).ok);
    }

    #[test]
    fn broken_profile_is_an_error() {
        let d = temp_dir("p-scen");
        let p = temp_dir("p-prof");
        write(&d, "good.yaml", GOOD);
        write(&p, "broken.yaml", "variables: [not, a, map]\n");
        let r = validate(&d, Some(&p));
        assert!(!r.ok);
        assert_eq!(errors(&r)[0].file, "broken.yaml");
    }

    #[test]
    fn required_variables_are_a_warning_without_profiles_and_info_with_them() {
        let d = temp_dir("req");
        let p = temp_dir("req-prof");
        write(
            &d,
            "s.yaml",
            &format!("{GOOD}required_variables: [version]\n"),
        );
        write(&p, "a.yaml", "variables:\n  version: \"1\"\n");
        write(&p, "b.yaml", "variables:\n  other: x\n");
        let r = validate(&d, None);
        assert!(r.ok);
        assert_eq!(r.count(Level::Warning), 1);
        let r = validate(&d, Some(&p));
        assert!(r.ok, "{}", r.to_text());
        let infos: Vec<_> = r
            .diagnostics
            .iter()
            .filter(|x| x.level == Level::Info)
            .collect();
        assert_eq!(infos.len(), 1);
        assert!(infos[0].message.contains("'b'") && infos[0].message.contains("version"));
        assert_eq!(r.count(Level::Warning), 0);
    }

    #[test]
    fn variable_values_are_never_printed() {
        let d = temp_dir("secret");
        let p = temp_dir("secret-prof");
        write(
            &d,
            "s.yaml",
            &format!(
                "{GOOD}required_variables: [version]\nvariables:\n  api_key: hunter2hunter2\n"
            ),
        );
        write(
            &p,
            "a.yaml",
            "variables:\n  admin_password: s3cretvalue\n  version: v9\n",
        );
        let r = validate(&d, Some(&p));
        let text = r.to_text() + &serde_json::to_string(&r).unwrap();
        assert!(!text.contains("hunter2") && !text.contains("s3cret"));
    }

    #[test]
    fn missing_directory_is_an_error_and_is_not_created() {
        let d = temp_dir("gone").join("nope");
        let r = validate(&d, None);
        assert!(!r.ok);
        assert!(!d.exists());
    }

    #[test]
    fn every_shipped_scenario_validates_without_errors() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let r = validate(&root.join("scenarios"), Some(&root.join("profiles")));
        assert!(r.scenarios_checked >= 12, "{}", r.to_text());
        assert_eq!(r.count(Level::Error), 0, "{}", r.to_text());
        assert!(r.ok);
    }
}
