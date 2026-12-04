use std::path::PathBuf;
use std::process::ExitStatus;

use crate::params::BuildParameters;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
use linux::{
    build_agent as build_agent_os, build_full as build_full_os,
    build_installer as build_installer_os, build_server as build_server_os,
    build_user as build_user_os,
};

#[cfg(target_os = "windows")]
pub mod win;
#[cfg(target_os = "windows")]
use win::{
    build_agent as build_agent_os, build_full as build_full_os,
    build_installer as build_installer_os, build_server as build_server_os,
    build_user as build_user_os,
};

pub fn build_full(params: BuildParameters) {
    println!("Building full project");
    build_full_os(params);
}

pub fn build_server(params: BuildParameters) {
    build_server_os(params);
}

pub fn build_agent(params: BuildParameters) {
    build_agent_os(params);
}

pub fn build_installer(params: BuildParameters) {
    build_installer_os(params);
}

pub fn build_user(params: BuildParameters) {
    build_user_os(params);
}

pub fn build_agent_installer(params: BuildParameters) {
    #[cfg(target_os = "linux")]
    linux::build_agent_installer(params);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = params;
        panic!("build-agent-installer is only supported on Linux; use build-installer");
    }
}

pub fn valid_directory(dir: &PathBuf) -> bool {
    dir.has_root() && dir.is_dir()
}

pub fn agent_version(params: &BuildParameters) -> String {
    if let Some(version) = &params.version {
        std::env::set_var("CARGO_PKG_VERSION", version);
    }
    std::env::var("CARGO_PKG_VERSION").unwrap()
}

pub fn cargo_target(params: &BuildParameters) -> &'static str {
    match params.target_os {
        crate::params::TargetOs::Windows => cargo_target_win(params),
        crate::params::TargetOs::Linux => cargo_target_linux(params),
        crate::params::TargetOs::MacOS => cargo_target_macos(params),
    }
}

pub fn rust_toolchain(params: &BuildParameters) -> String {
    match params.target_os {
        crate::params::TargetOs::Windows => rust_toolchain_win(params),
        crate::params::TargetOs::Linux => rust_toolchain_linux(params).to_string(),
        crate::params::TargetOs::MacOS => rust_toolchain_macos(params).to_string(),
    }
}

// The Windows agent targets the Tier-3 *-win7-windows-msvc targets through a pinned nightly
// toolchain and `-Z build-std`, instead of the official *-pc-windows-msvc targets. Since rustc
// 1.78 the official targets' std imports WaitOnAddress/WakeByAddress* from
// api-ms-win-core-synch-l1-2-0.dll, which only exists on Windows 8+, so a stable build does not
// load on Windows 7. The Tier-3 targets keep the Vista-era synchronization primitives. Tier-3
// has no prebuilt std via rustup, so std is compiled from source (needs `rust-src`). Bump the
// date deliberately and re-validate on a real Windows 7 machine (it is the date validated for
// the same setup in another project). Windows 7 never shipped on ARM64, so ARM64 stays stable.
pub(crate) const WIN7_NIGHTLY_DATE: &str = "2026-08-19";

/// rustup name of the pinned nightly toolchain for a host triple.
pub(crate) fn win7_nightly_toolchain_name(host_triple: &str) -> String {
    format!("nightly-{WIN7_NIGHTLY_DATE}-{host_triple}")
}

/// True when the build must target Windows 7 (pinned nightly + `*-win7-windows-msvc` + build-std).
pub fn win7_agent_build(params: &BuildParameters) -> bool {
    params.legacy_windows
        && params.target_os == crate::params::TargetOs::Windows
        && params.architecture != crate::params::Architecture::ARM64
}

pub fn cargo_target_win(params: &BuildParameters) -> &'static str {
    let win7 = win7_agent_build(params);
    match params.architecture {
        crate::params::Architecture::X64 if win7 => "x86_64-win7-windows-msvc",
        crate::params::Architecture::X86 if win7 => "i686-win7-windows-msvc",
        crate::params::Architecture::X64 => "x86_64-pc-windows-msvc",
        crate::params::Architecture::X86 => "i686-pc-windows-msvc",
        crate::params::Architecture::ARM64 => "aarch64-pc-windows-msvc",
    }
}

pub fn cargo_target_linux(params: &BuildParameters) -> &'static str {
    // The toolchain stays the gnu host one (see `rust_toolchain_linux`): musl is only a target.
    if params.musl {
        return match params.architecture {
            crate::params::Architecture::X64 => "x86_64-unknown-linux-musl",
            crate::params::Architecture::X86 => "i686-unknown-linux-musl",
            crate::params::Architecture::ARM64 => "aarch64-unknown-linux-musl",
        };
    }
    match params.architecture {
        crate::params::Architecture::X64 => "x86_64-unknown-linux-gnu",
        crate::params::Architecture::X86 => "i686-unknown-linux-gnu",
        crate::params::Architecture::ARM64 => "aarch64-unknown-linux-gnu",
    }
}

pub fn rust_toolchain_linux(params: &BuildParameters) -> &'static str {
    match params.architecture {
        crate::params::Architecture::X64 => "stable-x86_64-unknown-linux-gnu",
        crate::params::Architecture::X86 => "stable-i686-unknown-linux-gnu",
        crate::params::Architecture::ARM64 => "stable-aarch64-unknown-linux-gnu",
    }
}

pub fn rust_toolchain_win(params: &BuildParameters) -> String {
    if win7_agent_build(params) {
        // Host toolchain is x64 for both architectures: the output architecture comes from the
        // target triple, so the x86 agent is a plain cross-compile.
        return win7_nightly_toolchain_name("x86_64-pc-windows-msvc");
    }
    match params.architecture {
        crate::params::Architecture::X64 => "stable-x86_64-pc-windows-msvc",
        crate::params::Architecture::X86 => "stable-i686-pc-windows-msvc",
        crate::params::Architecture::ARM64 => "stable-aarch64-pc-windows-msvc",
    }
    .to_string()
}

pub fn cargo_target_macos(params: &BuildParameters) -> &'static str {
    match params.architecture {
        crate::params::Architecture::X64 => "x86_64-apple-darwin",
        crate::params::Architecture::ARM64 => "aarch64-apple-darwin",
        crate::params::Architecture::X86 => panic!("macOS X86 is not supported"),
    }
}

pub fn rust_toolchain_macos(params: &BuildParameters) -> &'static str {
    match params.architecture {
        crate::params::Architecture::X64 => "stable-x86_64-apple-darwin",
        crate::params::Architecture::ARM64 => "stable-aarch64-apple-darwin",
        crate::params::Architecture::X86 => panic!("macOS X86 is not supported"),
    }
}

pub fn build_rustflags(params: &BuildParameters) -> String {
    let mut rustflags: Vec<String> = vec![
        "-C",
        "target-feature=+crt-static",
        "-Ctarget-feature=+crt-static",
    ]
    .iter()
    .map(|v| v.to_string())
    .collect();
    if params.no_service && params.target_os == crate::params::TargetOs::Windows {
        rustflags.push("-C".into());
        rustflags.push("link-args=-mwindows".into());
    }
    rustflags.join(" ")
}

pub fn target_dir(params: &BuildParameters) -> String {
    params
        .target_dir
        .clone()
        .unwrap_or_else(|| "./target".to_string())
}

pub fn cargo_command(params: &BuildParameters, dir: &PathBuf, args: &[String]) -> ExitStatus {
    let rust_toolchain = rust_toolchain(&params);
    let cargo_target = cargo_target(&params);
    let package_version = agent_version(&params);
    let rustflags = build_rustflags(&params);
    let target_dir = target_dir(&params);
    let mut cmd = std::process::Command::new("cargo");
    cmd.current_dir(&dir);
    cmd.env("CARGO_PKG_VERSION", &package_version);
    cmd.env("RUSTUP_TOOLCHAIN", &rust_toolchain);
    cmd.env("CARGO_BUILD_TARGET", &cargo_target);
    cmd.env("CARGO_TARGET_DIR", &target_dir);
    cmd.env("RUSTFLAGS", &rustflags);
    cmd.args(args);
    cmd.status().expect("Failed to run cargo command")
}
pub fn user_dir() -> PathBuf {
    std::env::current_dir().unwrap().join("user")
}
pub fn agent_dir() -> PathBuf {
    std::env::current_dir().unwrap().join("agent")
}
pub fn server_dir() -> PathBuf {
    std::env::current_dir().unwrap().join("server")
}

pub fn executable_path(exec: &str, params: &BuildParameters) -> PathBuf {
    PathBuf::from(target_dir(params))
        .join(cargo_target(params))
        .join("release")
        .join(exec)
}
pub fn executable_path_release(exec: &str, params: &BuildParameters) -> PathBuf {
    PathBuf::from(target_dir(params)).join("release").join(exec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{Architecture, TargetOs};

    fn params(arch: Architecture, legacy: bool) -> BuildParameters {
        BuildParameters {
            architecture: arch,
            target_os: TargetOs::Windows,
            legacy_windows: legacy,
            ..Default::default()
        }
    }

    #[test]
    fn legacy_x64_and_x86_use_win7_nightly() {
        let x64 = params(Architecture::X64, true);
        assert_eq!(cargo_target(&x64), "x86_64-win7-windows-msvc");
        assert_eq!(
            rust_toolchain(&x64),
            "nightly-2026-08-19-x86_64-pc-windows-msvc"
        );
        let x86 = params(Architecture::X86, true);
        assert_eq!(cargo_target(&x86), "i686-win7-windows-msvc");
        assert_eq!(rust_toolchain(&x86), rust_toolchain(&x64));
    }

    #[test]
    fn musl_switches_only_the_linux_target() {
        let p = BuildParameters {
            target_os: TargetOs::Linux,
            musl: true,
            ..Default::default()
        };
        assert_eq!(cargo_target(&p), "x86_64-unknown-linux-musl");
        assert_eq!(rust_toolchain(&p), "stable-x86_64-unknown-linux-gnu");
        let gnu = BuildParameters {
            target_os: TargetOs::Linux,
            ..Default::default()
        };
        assert_eq!(cargo_target(&gnu), "x86_64-unknown-linux-gnu");
    }

    #[test]
    fn arm64_and_non_legacy_stay_stable() {
        let arm = params(Architecture::ARM64, true);
        assert!(!win7_agent_build(&arm));
        assert_eq!(cargo_target(&arm), "aarch64-pc-windows-msvc");
        assert_eq!(rust_toolchain(&arm), "stable-aarch64-pc-windows-msvc");
        let server = params(Architecture::X64, false);
        assert_eq!(cargo_target(&server), "x86_64-pc-windows-msvc");
        assert_eq!(rust_toolchain(&server), "stable-x86_64-pc-windows-msvc");
    }
}
