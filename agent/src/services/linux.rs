use std::os::raw::c_int;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::Duration;

use nix::sys::signal::{self, SigHandler, Signal};

use crate::{common::StopCommand, stopper::wait_for_service_signal};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sigterm(_: c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

extern "C" fn handle_sigint(_: c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let (shutdown_s, shutdown_r) = sync_channel(32);
    let signal_s = shutdown_s.clone();

    unsafe {
        signal::signal(Signal::SIGTERM, SigHandler::Handler(handle_sigterm))?;
        signal::signal(Signal::SIGINT, SigHandler::Handler(handle_sigint))?;
    }

    thread::spawn(move || {
        loop {
            if STOP_REQUESTED.swap(false, Ordering::SeqCst) {
                let _ = shutdown_s.send(StopCommand::Stop);
                break;
            }
            if SHUTDOWN_REQUESTED.swap(false, Ordering::SeqCst) {
                let _ = shutdown_s.send(StopCommand::Shutdown);
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    });

    wait_for_service_signal(signal_s, shutdown_r);
    Ok(())
}
