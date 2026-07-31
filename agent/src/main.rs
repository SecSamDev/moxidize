use common::set_home;

mod services;
pub(crate) mod common;
pub(crate) mod stopper;
pub(crate) mod actions;
pub(crate) mod err;
pub(crate) mod state;
pub(crate) mod logging;
pub(crate) mod sys_info;
pub(crate) mod db;
pub(crate) mod api;
pub(crate) mod auth;
pub(crate) mod hypervisor;
pub(crate) mod watchdog;

fn main() {
    set_home();
    services::run();
}
