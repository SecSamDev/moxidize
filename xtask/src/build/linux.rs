use std::path::PathBuf;

use crate::params::BuildParameters;

pub fn build_full(params: BuildParameters) {
    let resolved = super::target_dir(&params);
    let mut a_params = params.clone();
    a_params.target_dir = Some(
        PathBuf::from(&resolved)
            .join("Agent")
            .to_string_lossy()
            .to_string(),
    );
    build_agent(a_params);
    let mut s_params = params.clone();
    s_params.target_dir = Some(
        PathBuf::from(&resolved)
            .join("Server")
            .to_string_lossy()
            .to_string(),
    );
    build_server(s_params.clone());
    let mut u_params = params.clone();
    u_params.target_dir = Some(
        PathBuf::from(&resolved)
            .join("User")
            .to_string_lossy()
            .to_string(),
    );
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

/// Agent only (no server/user): what the musl packaging container needs.
pub fn build_agent_installer(params: BuildParameters) {
    build_agent(params.clone());
    build_deb(&params, &super::agent_dir());
    build_rpm(&params, &super::agent_dir());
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

pub fn build_installer(params: BuildParameters) {
    build_agent(params.clone());
    build_deb(&params, &super::agent_dir());
    build_rpm(&params, &super::agent_dir());
    build_server(params.clone());
    build_deb(&params, &super::server_dir());
    build_rpm(&params, &super::server_dir());
    build_user(params.clone());
    build_deb(&params, &super::user_dir());
    build_rpm(&params, &super::user_dir());
}

fn build_deb(params: &BuildParameters, project_dir: &PathBuf) {
    let cargo_target = super::cargo_target(params);
    let target_dir = super::target_dir(params);
    let mut args = vec![
        "deb".to_string(),
        "--no-build".to_string(),
        "--target".to_string(),
        cargo_target.to_string(),
    ];
    if let Some(version) = &params.version {
        args.push("--deb-version".to_string());
        args.push(version.clone());
    }
    let status = std::process::Command::new("cargo")
        .current_dir(project_dir)
        .env("CARGO_TARGET_DIR", &target_dir)
        .args(&args)
        .status();
    warn_on_package_failure(status, "cargo-deb", "cargo install cargo-deb", project_dir);
}

fn build_rpm(params: &BuildParameters, project_dir: &PathBuf) {
    let cargo_target = super::cargo_target(params);
    let target_dir = super::target_dir(params);
    let mut args = vec![
        "generate-rpm".to_string(),
        "--target".to_string(),
        cargo_target.to_string(),
        // EL7's rpm (4.11) cannot read the zstd payload used by default.
        "--payload-compress".to_string(),
        "gzip".to_string(),
    ];
    if let Some(version) = &params.version {
        args.push("-s".to_string());
        args.push(format!("version = \"{}\"", version));
    }
    let status = std::process::Command::new("cargo")
        .current_dir(project_dir)
        .env("CARGO_TARGET_DIR", &target_dir)
        .args(&args)
        .status();
    warn_on_package_failure(
        status,
        "cargo-generate-rpm",
        "cargo install cargo-generate-rpm",
        project_dir,
    );
}

fn warn_on_package_failure(
    status: std::io::Result<std::process::ExitStatus>,
    tool_name: &str,
    install_hint: &str,
    project_dir: &PathBuf,
) {
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            eprintln!(
                "Warning: {tool_name} failed for {} (exit status: {status}). Skipping this package. Is it installed? `{install_hint}`",
                project_dir.display()
            );
        }
        Err(err) => {
            eprintln!(
                "Warning: could not run {tool_name} for {} ({err}). Skipping this package. Is it installed? `{install_hint}`",
                project_dir.display()
            );
        }
    }
}

pub fn build_user(params: BuildParameters) {
    let project_dir = super::user_dir();
    let cargo_build = super::cargo_command(
        &params,
        &project_dir,
        &["build".to_string(), "--release".to_string()],
    );
    assert!(cargo_build.success());
}
