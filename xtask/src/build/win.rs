use std::path::PathBuf;

use signtool::{
    params::{FileCertParams, SignParams, ThumbprintParams, TimestampUrl},
    signtool::SignTool,
};

use crate::params::BuildParameters;

static AGENT_BINARIES: [&'static str; 1] = ["moxidize-agent.exe"];
static SERVER_BINARIES: [&'static str; 1] = ["moxidize-server.exe"];
static USER_BINARIES: [&'static str; 1] = ["moxidize-cli.exe"];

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

pub fn build_server(params: BuildParameters) {
    let target_dir = std::path::PathBuf::from(super::target_dir(&params));
    super::valid_directory(&target_dir);
    // Build in two phases: Compiling each individual exe sign them and wix them

    let project_dir = super::server_dir();
    for binary in SERVER_BINARIES {
        // Clean up first old binaries. Necessary for signing
        let executable = project_dir.join(super::executable_path(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
        let executable = project_dir.join(super::executable_path_release(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
    }

    let args = server_args(&params);
    let cargo_build = super::cargo_command(&params, &project_dir, &args);
    assert!(cargo_build.success());
    if !params.sign {
        return;
    }
    let signtool: SignTool = SignTool::new().expect("Cannot locate SignTool");
    let sign_params = sign_parameters(&params).expect("Invalid parameters");
    for binary in AGENT_BINARIES {
        let executable = super::executable_path(binary, &params);
        if !executable.exists() {
            panic!("Executable {} not located", binary);
        }
        signtool
            .sign(&executable, &sign_params)
            .expect("Cannot sign executable");
    }
}

pub fn build_installer(params: BuildParameters) {
    let target_dir = std::path::PathBuf::from(super::target_dir(&params));
    super::valid_directory(&target_dir);
    // Build in two phases: Compiling each individual exe sign them and wix them

    let project_dir = super::agent_dir();
    for binary in AGENT_BINARIES {
        // Clean up first old binaries. Necessary for signing
        let executable = project_dir.join(super::executable_path(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
        let executable = project_dir.join(super::executable_path_release(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
    }

    build_agent(params.clone());
    // Copy to release — anchored to project_dir since that's the cargo build
    // subprocess's own current_dir, which is where CARGO_TARGET_DIR's
    // relative "./target" actually resolved to.
    for binary in AGENT_BINARIES {
        let from = project_dir.join(super::executable_path(binary, &params));
        let to = project_dir.join(super::executable_path_release(binary, &params));
        if from.exists() {
            let _ = std::fs::copy(from, to);
        }
    }

    let args = agent_installer_args(&params);
    let cargo_build = super::cargo_command(&params, &project_dir, &args);
    assert!(cargo_build.success());
    if !params.sign {
        return;
    }
    let signtool: SignTool = SignTool::new().expect("Cannot locate SignTool");
    let sign_params = sign_parameters(&params).expect("Invalid parameters");
    for binary in AGENT_BINARIES {
        let executable = super::executable_path(binary, &params);
        if !executable.exists() {
            panic!("Executable {} not located", binary);
        }
        signtool
            .sign(&executable, &sign_params)
            .expect("Cannot sign executable");
    }
}

pub fn build_agent(params: BuildParameters) {
    let target_dir = std::path::PathBuf::from(super::target_dir(&params));
    super::valid_directory(&target_dir);
    // Build in two phases: Compiling each individual exe sign them and wix them

    let project_dir = super::agent_dir();
    for binary in AGENT_BINARIES {
        // Clean up first old binaries. Necessary for signing
        let executable = project_dir.join(super::executable_path(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
        let executable = project_dir.join(super::executable_path_release(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
    }

    let args = agent_args(&params);
    let cargo_build = super::cargo_command(&params, &project_dir, &args);
    assert!(cargo_build.success());
    if !params.sign {
        return;
    }
    let signtool: SignTool = SignTool::new().expect("Cannot locate SignTool");
    let sign_params = sign_parameters(&params).expect("Invalid parameters");
    for binary in AGENT_BINARIES {
        let executable = super::executable_path(binary, &params);
        if !executable.exists() {
            panic!("Executable {} not located", binary);
        }
        signtool
            .sign(&executable, &sign_params)
            .expect("Cannot sign executable");
    }
}

pub fn build_user(params: BuildParameters) {
    let target_dir = std::path::PathBuf::from(super::target_dir(&params));
    super::valid_directory(&target_dir);
    // Build in two phases: Compiling each individual exe sign them and wix them

    let project_dir = super::user_dir();
    for binary in USER_BINARIES {
        // Clean up first old binaries. Necessary for signing
        let executable = project_dir.join(super::executable_path(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
        let executable = project_dir.join(super::executable_path_release(binary, &params));
        if executable.exists() {
            let _ = std::fs::remove_file(&executable);
        }
    }

    let args = user_args(&params);
    let cargo_build = super::cargo_command(&params, &project_dir, &args);
    assert!(cargo_build.success());
    if !params.sign {
        return;
    }
    let signtool: SignTool = SignTool::new().expect("Cannot locate SignTool");
    let sign_params = sign_parameters(&params).expect("Invalid parameters");
    for binary in AGENT_BINARIES {
        let executable = super::executable_path(binary, &params);
        if !executable.exists() {
            panic!("Executable {} not located", binary);
        }
        signtool
            .sign(&executable, &sign_params)
            .expect("Cannot sign executable");
    }
}

fn agent_args(params: &BuildParameters) -> Vec<String> {
    let mut features: Vec<String> = Vec::with_capacity(64);
    if params.no_service {
        features.push("no_service".into());
    }
    let mut res: Vec<String> = ["build", "--release", "--features"]
        .into_iter()
        .map(|v| v.to_string())
        .collect();
    res.push(features.join(","));
    res
}

fn user_args(params: &BuildParameters) -> Vec<String> {
    let mut res: Vec<String> = ["build", "--release"]
        .into_iter()
        .map(|v| v.to_string())
        .collect();
    res
}

fn agent_installer_args(params: &BuildParameters) -> Vec<String> {
    let mut res: Vec<String> = ["wix", "--package", "moxidize-agent", "--nocapture"]
        .into_iter()
        .map(|v| v.to_string())
        .collect();
    res
}

fn server_args(params: &BuildParameters) -> Vec<String> {
    let mut res: Vec<String> = ["build", "--release"]
        .into_iter()
        .map(|v| v.to_string())
        .collect();
    res
}

pub fn out_directories(params: &BuildParameters) -> (PathBuf, PathBuf, PathBuf) {
    let resolved = super::target_dir(params);
    let x64 = PathBuf::from(&resolved).join("x64");
    let x86 = PathBuf::from(&resolved).join("x86");
    let arm64: PathBuf = PathBuf::from(&resolved).join("arm64");
    (x86, x64, arm64)
}

pub fn sign_parameters(params: &BuildParameters) -> Result<SignParams, anyhow::Error> {
    let timestamp_url = params
        .timestamp_url
        .as_ref()
        .and_then(|v| Some(v.clone().into()))
        .unwrap_or_else(|| TimestampUrl::Comodo);
    if let Some(thumbprint) = &params.certificate_thumbprint {
        return Ok(SignParams::Thumbprint(ThumbprintParams {
            certificate_thumbprint: thumbprint.to_string(),
            digest_algorithm: signtool::params::SignAlgorithm::Sha256,
            timestamp_url,
        }));
    }
    if let Some(location) = &params.certificate_location {
        return Ok(SignParams::File(FileCertParams {
            certificate_location: location.clone(),
            certificate_password: params.certificate_password.clone(),
            digest_algorithm: signtool::params::SignAlgorithm::Sha256,
            timestamp_url,
        }));
    }
    return Err(anyhow::Error::msg("Cannot parse signing parameters"));
}
