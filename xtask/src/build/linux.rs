use std::path::PathBuf;

use crate::params::BuildParameters;

pub fn build_full(params: BuildParameters) {
    let resolved = super::target_dir(&params);
    let mut a_params = params.clone();
    a_params.target_dir = Some(PathBuf::from(&resolved).join("Agent").to_string_lossy().to_string());
    build_agent(a_params);
    let mut s_params = params.clone();
    s_params.target_dir = Some(PathBuf::from(&resolved).join("Server").to_string_lossy().to_string());
    build_server(s_params.clone());
    let mut u_params = params.clone();
    u_params.target_dir = Some(PathBuf::from(&resolved).join("User").to_string_lossy().to_string());
    build_user(u_params.clone());
}

pub fn build_agent(params: BuildParameters) {
    let project_dir = super::agent_dir();
    let mut args = vec!["build".to_string(), "--release".to_string()];
    if params.no_service {
        args.extend(["--features".to_string(), "no_service".to_string()]);
    }
    let cargo_build = super::cargo_command(&params, &project_dir, &args);
    assert!(cargo_build.success());
}

pub fn build_server(params: BuildParameters) {
    let project_dir = super::server_dir();
    let cargo_build = super::cargo_command(
        &params,
        &project_dir,
        &["build".to_string(), "--release".to_string()],
    );
    assert!(cargo_build.success());
}

pub fn build_installer(_params: BuildParameters) {}

pub fn build_user(params: BuildParameters) {
    let project_dir = super::user_dir();
    let cargo_build = super::cargo_command(
        &params,
        &project_dir,
        &["build".to_string(), "--release".to_string()],
    );
    assert!(cargo_build.success());
}
