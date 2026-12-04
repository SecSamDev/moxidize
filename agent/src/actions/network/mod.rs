mod netsh;

#[cfg(target_os = "windows")]
pub mod win;

#[cfg(target_os = "linux")]
pub mod linux;

use std::{
    sync::mpsc::SyncSender,
    time::{Duration, Instant},
};

use moxidize_core::{
    action::network::NetworkParameters,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{
    common::{CancellationToken, StateEffect},
    db::ActiveDisruption,
};

#[cfg(target_os = "linux")]
use linux::{apply_disruption, restore_connectivity};
#[cfg(target_os = "windows")]
use win::{apply_disruption, restore_connectivity};

/// How often a disruption waiting for its duration checks whether the task was cancelled.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

fn record_of(params: &NetworkParameters) -> ActiveDisruption {
    ActiveDisruption {
        interface: params.interface.clone(),
        mode: params.mode.clone(),
    }
}

fn params_of(record: &ActiveDisruption) -> NetworkParameters {
    NetworkParameters {
        interface: record.interface.clone(),
        mode: record.mode.clone(),
        duration: None,
    }
}

/// Starts a disruption. Runs on an action thread, not the main loop: with a `duration` it
/// waits that long (or until `token` is cancelled) and then restores the network itself.
/// The disruption is recorded in the agent's state while it is in force, so a restart
/// can undo it.
pub fn disrupt_network_start(
    parameters: &TestParameters,
    effects: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let params: NetworkParameters = parameters.try_into()?;
    disrupt(
        record_of(&params),
        params.duration,
        || apply_disruption(&params),
        || restore_connectivity(&params),
        effects,
        token,
    )
}

fn disrupt(
    record: ActiveDisruption,
    duration: Option<Duration>,
    apply: impl FnOnce() -> MoxidizeResult<()>,
    restore: impl FnOnce() -> MoxidizeResult<()>,
    effects: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    apply()?;
    let _ = effects.send(StateEffect::RecordDisruption(record.clone()));
    let Some(duration) = duration else {
        return Ok(());
    };
    let deadline = Instant::now() + duration;
    let cancelled = loop {
        if token.is_cancelled() {
            break true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break false;
        }
        std::thread::sleep(left.min(POLL_INTERVAL));
    };
    let restored = restore();
    if restored.is_ok() {
        let _ = effects.send(StateEffect::ClearDisruption(record));
    }
    restored?;
    if cancelled {
        return Err(MoxidizeError::Other(
            "Action was cancelled; the network was restored".into(),
        ));
    }
    Ok(())
}

/// Restores what `DisruptNetworkStart` changed. Returns the record to clear from the
/// agent's state.
pub fn disrupt_network_stop(parameters: &TestParameters) -> MoxidizeResult<ActiveDisruption> {
    let params: NetworkParameters = parameters.try_into()?;
    restore_connectivity(&params)?;
    Ok(record_of(&params))
}

/// Puts the network back after a restart that interrupted a disruption. Returns the
/// disruptions that could not be undone, to be tried again on the next start.
pub fn restore_recorded(records: Vec<ActiveDisruption>) -> Vec<ActiveDisruption> {
    restore_with(records, |record| restore_connectivity(&params_of(record)))
}

fn restore_with(
    records: Vec<ActiveDisruption>,
    mut restore: impl FnMut(&ActiveDisruption) -> MoxidizeResult<()>,
) -> Vec<ActiveDisruption> {
    records
        .into_iter()
        .filter(|record| match restore(record) {
            Ok(()) => {
                log::warn!("Restored the network after an interrupted disruption: {record:?}");
                false
            }
            Err(e) => {
                log::error!("Cannot restore the network for {record:?}: {e}");
                true
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use moxidize_core::action::network::NetworkMode;
    use std::sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::sync_channel,
    };

    fn record() -> ActiveDisruption {
        ActiveDisruption {
            interface: Some("eth0".into()),
            mode: NetworkMode::Firewall,
        }
    }

    fn kinds(rx: &std::sync::mpsc::Receiver<StateEffect>) -> Vec<&'static str> {
        rx.try_iter()
            .map(|e| match e {
                StateEffect::RecordDisruption(_) => "record",
                StateEffect::ClearDisruption(_) => "clear",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn should_record_a_timed_disruption_while_it_lasts_and_clear_it_after_the_restore() {
        let (tx, rx) = sync_channel(8);
        let restored = AtomicU32::new(0);
        let started = Instant::now();
        disrupt(
            record(),
            Some(Duration::from_millis(300)),
            || Ok(()),
            || {
                restored.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            &tx,
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(restored.load(Ordering::SeqCst), 1);
        assert_eq!(kinds(&rx), vec!["record", "clear"]);
    }

    #[test]
    fn should_leave_an_untimed_disruption_recorded_until_it_is_stopped() {
        let (tx, rx) = sync_channel(8);
        disrupt(
            record(),
            None,
            || Ok(()),
            || panic!("an untimed disruption is not restored by itself"),
            &tx,
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(kinds(&rx), vec!["record"]);
    }

    #[test]
    fn should_restore_at_once_when_the_task_is_cancelled() {
        let (tx, rx) = sync_channel(8);
        let token = CancellationToken::new();
        token.cancel();
        let started = Instant::now();
        let result = disrupt(
            record(),
            Some(Duration::from_secs(60)),
            || Ok(()),
            || Ok(()),
            &tx,
            &token,
        );
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(kinds(&rx), vec!["record", "clear"]);
    }

    #[test]
    fn should_not_record_a_disruption_that_failed_to_apply() {
        let (tx, rx) = sync_channel(8);
        let result = disrupt(
            record(),
            None,
            || Err(MoxidizeError::Other("iptables missing".into())),
            || Ok(()),
            &tx,
            &CancellationToken::new(),
        );
        assert!(result.is_err());
        assert!(kinds(&rx).is_empty());
    }

    #[test]
    fn should_keep_a_disruption_recorded_when_the_restore_fails() {
        let (tx, rx) = sync_channel(8);
        let result = disrupt(
            record(),
            Some(Duration::from_millis(10)),
            || Ok(()),
            || Err(MoxidizeError::Other("iptables missing".into())),
            &tx,
            &CancellationToken::new(),
        );
        assert!(result.is_err());
        assert_eq!(kinds(&rx), vec!["record"]);
    }

    #[test]
    fn should_return_only_the_disruptions_that_could_not_be_restored_at_startup() {
        let other = ActiveDisruption {
            interface: None,
            mode: NetworkMode::Disable,
        };
        let left = restore_with(vec![record(), other.clone()], |r| {
            if r == &other {
                Err(MoxidizeError::Other("no".into()))
            } else {
                Ok(())
            }
        });
        assert_eq!(left, vec![other]);
    }
}
