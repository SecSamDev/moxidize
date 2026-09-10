use std::{
    io::Read,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc,
    },
};

use moxidize_core::{
    action::watchlog::WatchLogParameters,
    api::agent::AppLog,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{state::AgentState, sys_info::get_system_uuid};

pub fn start_listening_to_file_changes(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let parameters: WatchLogParameters = parameters.try_into()?;
    let is_new_file = !state.watch_handles.contains_key(&parameters.file);
    if is_new_file && state.watch_handles.len() >= crate::state::MAX_WATCH_HANDLES {
        return Err(MoxidizeError::Other(format!(
            "WatchLog limit ({}) reached: cannot start new watcher for {}",
            crate::state::MAX_WATCH_HANDLES,
            parameters.file
        )));
    }
    let agent = get_system_uuid()
        .map_err(|e| MoxidizeError::Other(format!("Cannot get system UUID: {}", e)))?;
    let file = std::fs::File::open(&parameters.file).map_err(|e| {
        MoxidizeError::Other(format!("Cannot open log file {}: {}", parameters.file, e))
    })?;
    start_file_watcher(parameters, state, agent, file);
    Ok(())
}

pub fn stop_listening_to_file_changes(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let parameters: WatchLogParameters = parameters.try_into()?;
    if let Some(stopper) = state.watch_handles.get(&parameters.file) {
        stopper.store(false, Ordering::Relaxed);
    }
    state.watch_handles.remove(&parameters.file);
    Ok(())
}

fn start_file_watcher(
    parameters: WatchLogParameters,
    state: &mut AgentState,
    agent: String,
    mut file: std::fs::File,
) {
    let file_name = parameters.file.clone();
    let stopper = Arc::new(AtomicBool::new(true));
    let stpr = stopper.clone();
    let channel = state.app_log_sender();
    // M6: Share the current-task atomic so log lines are attributed to whichever
    // task is active at emission time, not the task that started the watcher.
    let current_task_id: Arc<AtomicU32> = state.current_task_id.clone();

    // Stop the previous watcher for this file before replacing it.
    if let Some(old) = state.watch_handles.get(&file_name) {
        old.store(false, Ordering::Relaxed);
    }
    state.watch_handles.insert(file_name.clone(), stpr);

    log::debug!(
        "WatchLog: starting watcher thread for '{}' ({} active)",
        file_name,
        state.watch_handles.len()
    );
    std::thread::spawn(move || {
        let mut buffer = vec![0u8; 1024];
        let mut str_to_send = Vec::with_capacity(1024);
        loop {
            if !stopper.load(Ordering::Relaxed) {
                // Flush any partial (non-newline-terminated) buffer before stopping.
                if !str_to_send.is_empty() {
                    let raw = current_task_id.load(Ordering::Relaxed);
                    let task_id = if raw == u32::MAX { None } else { Some(raw) };
                    let _ = channel.try_send(AppLog {
                        file: parameters.file.clone(),
                        msg: String::from_utf8_lossy(&str_to_send).into(),
                        agent: agent.clone(),
                        task_id,
                    });
                }
                break;
            }
            let ln = match file.read(&mut buffer) {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("WatchLog: read error on '{}': {}", parameters.file, e);
                    return;
                }
            };
            if ln == 0 {
                std::thread::sleep(parameters.step);
                continue;
            }
            let mut p_buffer = &buffer[0..ln];
            loop {
                let pos = match p_buffer.iter().position(|&v| v == b'\n') {
                    Some(pos) => {
                        for &v in p_buffer[0..pos + 1].iter() {
                            str_to_send.push(v);
                        }
                        let raw = current_task_id.load(Ordering::Relaxed);
                        let task_id = if raw == u32::MAX { None } else { Some(raw) };
                        let _ = channel.try_send(AppLog {
                            file: parameters.file.clone(),
                            msg: String::from_utf8_lossy(&str_to_send).into(),
                            agent: agent.clone(),
                            task_id,
                        });
                        str_to_send.clear();
                        pos
                    }
                    None => {
                        for &v in p_buffer.iter() {
                            str_to_send.push(v);
                        }
                        break;
                    }
                };
                p_buffer = &p_buffer[pos + 1..];
            }
        }
    });
}
