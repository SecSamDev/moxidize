pub mod memory;
pub mod saver;

use std::sync::{Arc, Mutex, RwLock};

use moxidize_core::scenario::TestScenario;

use self::memory::Database;

pub trait Repository: Send + Sync {
    fn db(&self) -> &Arc<Mutex<Database>>;
    fn scenarios(&self) -> &Arc<RwLock<Vec<TestScenario>>>;
}
