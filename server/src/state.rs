use std::{sync::{Arc, RwLock}, rc::Rc};

use actix::Addr;
use moxidize_core::scenario::TestScenario;

use crate::{actors::logs::LogServer, services::{ServerServices, auth::TokenStore, credentials::CredentialStore}};

#[derive(Clone)]
pub struct ServerState {
    pub log_server: Addr<LogServer>,
    pub services : Rc<dyn ServerServices>,
    pub scenarios : Arc<Vec<TestScenario>>,    
    pub token_store: Arc<dyn TokenStore>,
    pub credentials: Arc<RwLock<CredentialStore>>,
}