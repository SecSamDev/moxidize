use super::super::*;
use crate::repository::memory::{Database, MemoryRepository};
use std::sync::{Arc, Mutex, RwLock};

const SOLO: &str = "name: NAME\ndescription: d\nvariables: {}\nparameters: {}\nactions: []\nscene_preparation: {}\nscenes:\n  - name: s\n    phases: [Install]\n";

fn dir(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!(
        "mox-reload-{}-{}-{}",
        tag,
        std::process::id(),
        crate::utils::generate_trace_id()
    ));
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn service() -> (ProductionService, Arc<RwLock<Vec<TestScenario>>>) {
    let db = Arc::new(Mutex::new(Database::default()));
    let scenarios = Arc::new(RwLock::new(Vec::<TestScenario>::new()));
    (
        ProductionService::new(MemoryRepository::new(&db, &scenarios)),
        scenarios,
    )
}

fn names(s: &Arc<RwLock<Vec<TestScenario>>>) -> Vec<String> {
    s.read().unwrap().iter().map(|x| x.name.clone()).collect()
}

#[test]
fn a_reload_replaces_the_scenarios_and_reports_skipped_files() {
    let d = dir("partial");
    std::fs::write(d.join("a.yaml"), SOLO.replace("NAME", "alpha")).unwrap();
    std::fs::write(d.join("b.yaml"), "name: [broken\n").unwrap();
    let (svc, scenarios) = service();

    let out = svc.reload_scenarios_from(&d);

    assert_eq!(out.loaded, 1);
    assert!(!out.kept_previous);
    assert_eq!(out.errors.len(), 1);
    assert_eq!(out.errors[0].file, "b.yaml");
    assert_eq!(names(&scenarios), ["alpha"]);
}

#[test]
fn a_reload_where_every_file_is_broken_keeps_the_previous_scenarios() {
    let d = dir("allbroken");
    std::fs::write(d.join("a.yaml"), SOLO.replace("NAME", "alpha")).unwrap();
    let (svc, scenarios) = service();
    assert_eq!(svc.reload_scenarios_from(&d).loaded, 1);

    std::fs::write(d.join("a.yaml"), "name: [oops\n").unwrap();
    let out = svc.reload_scenarios_from(&d);

    assert!(out.kept_previous);
    assert_eq!(out.loaded, 1);
    assert_eq!(out.errors.len(), 1);
    assert_eq!(
        names(&scenarios),
        ["alpha"],
        "a typo must not empty the list"
    );
}

#[test]
fn deleting_every_file_cleanly_does_empty_the_list() {
    let d = dir("emptied");
    std::fs::write(d.join("a.yaml"), SOLO.replace("NAME", "alpha")).unwrap();
    let (svc, scenarios) = service();
    svc.reload_scenarios_from(&d);
    std::fs::remove_file(d.join("a.yaml")).unwrap();

    let out = svc.reload_scenarios_from(&d);

    assert_eq!(
        (out.loaded, out.errors.len(), out.kept_previous),
        (0, 0, false)
    );
    assert!(names(&scenarios).is_empty());
}

#[test]
fn a_reload_follows_a_main_yaml_edit() {
    let d = dir("group");
    std::fs::write(d.join("main.yaml"), "parameters:\n  app: one\n").unwrap();
    std::fs::write(
        d.join("x.yaml"),
        "name: x\nscenes:\n  - name: s\n    phases: [Install]\n",
    )
    .unwrap();
    let (svc, scenarios) = service();
    svc.reload_scenarios_from(&d);
    let app = |s: &Arc<RwLock<Vec<TestScenario>>>| {
        String::try_from(s.read().unwrap()[0].parameters.global.get("app").unwrap()).unwrap()
    };
    assert_eq!(app(&scenarios), "one");

    std::fs::write(d.join("main.yaml"), "parameters:\n  app: two\n").unwrap();
    svc.reload_scenarios_from(&d);

    assert_eq!(app(&scenarios), "two");
}
