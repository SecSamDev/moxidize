use common::set_home;

pub(crate) mod actions;
pub(crate) mod api;
pub(crate) mod auth;
pub(crate) mod common;
pub(crate) mod db;
pub(crate) mod err;
pub(crate) mod hypervisor;
pub(crate) mod logging;
mod services;
pub(crate) mod state;
pub(crate) mod stopper;
pub(crate) mod sys_info;
pub(crate) mod vm_worker;
pub(crate) mod watchdog;

fn main() {
    set_home();
    services::run();
}
