use std::{path::Path, process::Command, sync::mpsc::SyncSender, time::Duration};

use moxidize_core::{
    action::install::{InstallParameters, InstallWithErrorParameters},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{
    actions::process,
    common::{create_file_path_in_workspace, CancellationToken, StateEffect},
    db::TrackedInstaller,
};

use super::shared;

/// Upper bound on how long a single msiexec invocation may run. Windows
/// Installer normally exits on its own well before this; the bound exists so a
/// custom action that pops UI on a non-interactive window station (msiexec
/// inherits this agent's stdio by default, and this agent runs as a Windows
/// service in Session 0) can't leave the spawned process — and the background
/// thread waiting on it — running forever.
const MSI_TIMEOUT: Duration = Duration::from_secs(600);

/// Run `command` (an msiexec or installer `.exe` invocation) to completion via
/// the shared bounded/cancellable runner, so a hung child gets killed on
/// `timeout` or as soon as the task itself is cancelled — either way it no
/// longer leaks the process and this thread forever.
fn run_installer_command(
    program: &str,
    args: &[String],
    timeout: Duration,
    token: &CancellationToken,
) -> MoxidizeResult<i32> {
    let mut command = Command::new(program);
    command.args(args);
    let output = process::run_bounded(command, timeout, token, false)?;
    Ok(output.code.unwrap_or_default())
}

/// Install `file_location` (msi or exe) and return its exit code. An `.exe`
/// gets at least `MSI_TIMEOUT`, since installers routinely outlast the 60s default.
fn run_install(
    file_location: &Path,
    log_location: &Path,
    properties: &std::collections::BTreeMap<String, String>,
    install_args: &[String],
    requested_timeout: Duration,
    token: &CancellationToken,
) -> MoxidizeResult<i32> {
    let (program, args) =
        shared::windows_install_command(file_location, log_location, properties, install_args)?;
    let timeout = if shared::extension_of(file_location) == "exe" {
        requested_timeout.max(MSI_TIMEOUT)
    } else {
        MSI_TIMEOUT
    };
    run_installer_command(&program, &args, timeout, token)
}

pub fn execute_install(
    parameters: &TestParameters,
    effects_tx: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let parameters: InstallParameters = parameters.try_into()?;
    let log_location = create_file_path_in_workspace("install.log");
    let _ = effects_tx.send(StateEffect::RecordManagedFile(log_location.clone()));
    let file_location = shared::download_and_track(effects_tx, &parameters.installer, token)?;
    // An MSI over an existing version is just `/i`; nothing is uninstalled first.
    let status = run_install(
        &file_location,
        &log_location,
        &parameters.parameters,
        &parameters.install_args,
        parameters.timeout,
        token,
    )?;
    ensure_install_success(&file_location, status)?;
    let tracked = TrackedInstaller {
        uninstall_args: parameters.uninstall_args.clone(),
        ..TrackedInstaller::new(parameters.installer.clone())
    };
    shared::record_install(effects_tx, tracked, parameters.upgrade, parameters.replaces);
    log::info!("Installed {}", parameters.installer);
    Ok(())
}

pub fn execute_uninstall(
    parameters: &TestParameters,
    effects_tx: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let parameters: InstallParameters = parameters.try_into()?;
    let log_location = create_file_path_in_workspace("uninstall.log");
    let _ = effects_tx.send(StateEffect::RecordManagedFile(log_location.clone()));
    let file_location = shared::download_and_track(effects_tx, &parameters.installer, token)?;
    if !uninstall_installer_at_path(
        &file_location,
        &log_location,
        parameters.uninstall_args.as_deref(),
        true,
        parameters.timeout,
        token,
    )? {
        return Err(MoxidizeError::Other(format!(
            "Cannot uninstall '{}': an .exe installer needs uninstall_args",
            parameters.installer
        )));
    }
    log::info!("Uninstalled {}", parameters.installer);
    Ok(())
}

pub fn execute_install_with_error(
    parameters: &TestParameters,
    effects_tx: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let parameters: InstallWithErrorParameters = parameters.try_into()?;
    let log_location = create_file_path_in_workspace("install_with_error.log");
    let _ = effects_tx.send(StateEffect::RecordManagedFile(log_location.clone()));
    let file_location = shared::download_and_track(effects_tx, &parameters.installer, token)?;
    let install_status = run_install(
        &file_location,
        &log_location,
        &parameters.parameters,
        &parameters.install_args,
        parameters.timeout,
        token,
    )?;
    if install_status != parameters.error {
        return Err(MoxidizeError::Other(format!(
            "Expected install error code {} but got {} ({})",
            parameters.error,
            install_status,
            parse_msi_result(install_status)
        )));
    }
    log::info!(
        "InstallWithError '{}' produced expected exit code {}",
        parameters.installer,
        install_status
    );
    Ok(())
}

pub fn cleanup_tracked_installer(tracked: &TrackedInstaller) -> MoxidizeResult<()> {
    // Runs synchronously on the main loop during a phase transition, not on a
    // spawn_action background thread — there's nothing external to cancel it,
    // so a fresh token that's never signalled just leaves the timeout as the bound.
    let token = CancellationToken::new();
    let (file_location, log_location) = shared::download_for_cleanup(&tracked.installer, &token)?;
    let result = uninstall_installer_at_path(
        &file_location,
        &log_location,
        tracked.uninstall_args.as_deref(),
        false,
        MSI_TIMEOUT,
        &token,
    );
    shared::remove_cleanup_files(&file_location, &log_location);
    match result {
        Ok(true) => Ok(()),
        Ok(false) => {
            log::warn!(
                "Skipping uninstall of '{}': an .exe installer has no uninstall_args",
                tracked.installer
            );
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Returns `Ok(false)` when there is nothing to run (an `.exe` without `uninstall_args`).
fn uninstall_installer_at_path(
    installer_path: &Path,
    log_location: &Path,
    uninstall_args: Option<&[String]>,
    fail_on_missing: bool,
    requested_timeout: Duration,
    token: &CancellationToken,
) -> MoxidizeResult<bool> {
    let Some((program, args)) =
        shared::windows_uninstall_command(installer_path, log_location, uninstall_args)?
    else {
        return Ok(false);
    };
    let timeout = if shared::extension_of(installer_path) == "exe" {
        requested_timeout.max(MSI_TIMEOUT)
    } else {
        MSI_TIMEOUT
    };
    let status = run_installer_command(&program, &args, timeout, token)?;
    ensure_uninstall_status(status, fail_on_missing)?;
    Ok(true)
}

fn ensure_install_success(installer_path: &Path, status: i32) -> MoxidizeResult<()> {
    if shared::is_install_success(status) {
        Ok(())
    } else if shared::extension_of(installer_path) == "exe" {
        Err(MoxidizeError::Other(format!(
            "Installer exited with status {}",
            status
        )))
    } else {
        Err(MoxidizeError::Other(parse_msi_result(status).to_string()))
    }
}

fn ensure_uninstall_status(status: i32, fail_on_missing: bool) -> MoxidizeResult<()> {
    match status {
        0 | 1605 | 1614 | 1641 | 3010 if !fail_on_missing => Ok(()),
        0 | 1641 | 3010 => Ok(()),
        _ => Err(MoxidizeError::Other(parse_msi_result(status).to_string())),
    }
}

pub fn parse_msi_result(status: i32) -> &'static str {
    match status {
        0 => "The action completed successfully.",
        1 => "Incorrect function",
        2 => "The system cannot find the file specified",
        3 => "The system cannot find the path specified",
        4 => "The system cannot open the file",
        5 => "Access denied",
        6 => "The handle is invalid",
        7 => "The storage control blocks were destroyed",
        8 => "Not enough storage is available to process this command.",
        9 => "The storage control block address is invalid.",
        10 => "The environment is incorrect.",
        11 => "An attempt was made to load a program with an incorrect format.",
        12 => "The access code is invalid.",
        13 => "The data is invalid.",
        14 => "Not enough storage is available to complete this operation.",
        // TODO: add more error codes
        87 => "One of the parameters was invalid.",
        120 => "This value is returned when a custom action attempts to call a function that can't be called from custom actions. The function returns the value ERROR_CALL_NOT_IMPLEMENTED.",
        1259 => "If Windows Installer determines a product might be incompatible with the current operating system, it displays a dialog box informing the user and asking whether to try to install anyway. This error code is returned if the user chooses not to try the installation.",
        1601 => "The Windows Installer service couldn't be accessed. Contact your support personnel to verify that the Windows Installer service is properly registered.",
        1602 => "The user canceled installation.",
        1603 => "A fatal error occurred during installation.",
        1604 => "Installation suspended, incomplete.",
        1605 => "This action is only valid for products that are currently installed.",
        1606 => "The feature identifier isn't registered.",
        1607 => "The component identifier isn't registered.",
        1608 => "This is an unknown property.",
        1609 => "The handle is in an invalid state.",
        1610 => "The configuration data for this product is corrupt. Contact your support personnel.",
        1611 => "The component qualifier not present.",
        1612 => "The installation source for this product isn't available. Verify that the source exists and that you can access it.",
        1613 => "This installation package can't be installed by the Windows Installer service. You must install a Windows service pack that contains a newer version of the Windows Installer service.",
        1614 => "The product is uninstalled.",
        1615 => "The SQL query syntax is invalid or unsupported.",
        1616 => "The record field does not exist.",
        1618 => "Another installation is already in progress. Complete that installation before proceeding with this install. For information about the mutex, see _MSIExecute Mutex.",
        1619 => "This installation package couldn't be opened. Verify that the package exists and is accessible, or contact the application vendor to verify that this is a valid Windows Installer package.",
        1620 => "This installation package couldn't be opened. Contact the application vendor to verify that this is a valid Windows Installer package.",
        1621 => "There was an error starting the Windows Installer service user interface. Contact your support personnel.",
        1622 => "There was an error opening installation log file. Verify that the specified log file location exists and is writable.",
        1623 => "This language of this installation package isn't supported by your system.",
        1624 => "There was an error applying transforms. Verify that the specified transform paths are valid.",
        1625 => "This installation is forbidden by system policy. Contact your system administrator.",
        1626 => "The function couldn't be executed.",
        1627 => "The function failed during execution.",
        1628 => "An invalid or unknown table was specified.",
        1629 => "The data supplied is the wrong type.",
        1630 => "Data of this type isn't supported.",
        1631 => "The Windows Installer service failed to start. Contact your support personnel.",
        1632 => "The Temp folder is either full or inaccessible. Verify that the Temp folder exists and that you can write to it.",
        1633 => "This installation package isn't supported on this platform. Contact your application vendor.",
        1634 => "Component isn't used on this machine.",
        1635 => "This patch package couldn't be opened. Verify that the patch package exists and is accessible, or contact the application vendor to verify that this is a valid Windows Installer patch package.",
        1636 => "This patch package couldn't be opened. Contact the application vendor to verify that this is a valid Windows Installer patch package.",
        1637 => "This patch package can't be processed by the Windows Installer service. You must install a Windows service pack that contains a newer version of the Windows Installer service.",
        1638 => "Another version of this product is already installed. Installation of this version can't continue. To configure or remove the existing version of this product, use Add/Remove Programs in Control Panel.",
        1639 => "Invalid command line argument. Consult the Windows Installer SDK for detailed command-line help.",
        1640 => "The current user isn't permitted to perform installations from a client session of a server running the Terminal Server role service.",
        1641 => "The installer has initiated a restart. This message indicates success.",
        1642 => "The installer can't install the upgrade patch because the program being upgraded may be missing or the upgrade patch updates a different version of the program. Verify that the program to be upgraded exists on your computer and that you have the correct upgrade patch.",
        1643 => "The patch package isn't permitted by system policy.",
        1644 => "One or more customizations aren't permitted by system policy.",
        1645 => "Windows Installer doesn't permit installation from a Remote Desktop Connection.",
        1646 => "The patch package isn't a removable patch package.",
        1647 => "The patch isn't applied to this product.",
        1648 => "No valid sequence could be found for the set of patches.",
        1649 => "Patch removal was disallowed by policy.",
        1650 => "The XML patch data is invalid.",
        1651 => "Administrative user failed to apply patch for a per-user managed or a per-machine application that'is in advertised state.",
        1652 => "Windows Installer isn't accessible when the computer is in Safe Mode. Exit Safe Mode and try again or try using system restore to return your computer to a previous state. Available beginning with Windows Installer version 4.0.",
        1653 => "Couldn't perform a multiple-package transaction because rollback has been disabled. Multiple-package installations can't run if rollback is disabled. Available beginning with Windows Installer version 4.5.",
        1654 => "The app that you're trying to run isn't supported on this version of Windows. A Windows Installer package, patch, or transform that has not been signed by Microsoft can't be installed on an ARM computer.",
        3010 => "A restart is required to complete the install. This message indicates success. This does not include installs where the ForceReboot action is run.",
        _ => "Unknown MsiExec status code"
    }
}
