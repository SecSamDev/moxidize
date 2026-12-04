//! Debounced background persistence of the database.
//!
//! `Database::save()` is called from actor threads that hold the database lock, so it
//! must stay cheap: with a saver attached it only raises a flag. The saver thread waits
//! out a short window so a burst of changes becomes one write, serializes the database
//! under a brief lock and does all file I/O after releasing it.

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::JoinHandle,
    time::Duration,
};

use super::memory::Database;

/// How long a change waits for others before it is written.
pub const SAVE_WINDOW: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Pending {
    dirty: bool,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    wake: Condvar,
    writes: AtomicUsize,
}

impl Shared {
    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// The handle the database keeps to ask for a save.
#[derive(Clone, Default)]
pub struct SaveSignal(Arc<Shared>);

impl std::fmt::Debug for SaveSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SaveSignal")
    }
}

impl SaveSignal {
    pub(super) fn request(&self) {
        self.0.pending().dirty = true;
        self.0.wake.notify_all();
    }
}

pub struct Saver {
    signal: SaveSignal,
    thread: JoinHandle<()>,
}

impl Saver {
    /// Starts the saver thread: it writes the database into `dir` at most once per `window`.
    pub fn spawn(db: &Arc<Mutex<Database>>, dir: PathBuf, window: Duration) -> Saver {
        let signal = SaveSignal::default();
        let shared = signal.0.clone();
        let db = db.clone();
        let thread = std::thread::Builder::new()
            .name("database-saver".into())
            .spawn(move || run(&shared, &db, &dir, window))
            .expect("could not start the database saver thread");
        Saver { signal, thread }
    }

    pub fn signal(&self) -> SaveSignal {
        self.signal.clone()
    }

    /// Writes whatever is pending right away, stops the thread and returns how many
    /// writes it made in total.
    pub fn shutdown(self) -> usize {
        self.signal.0.pending().stop = true;
        self.signal.0.wake.notify_all();
        if self.thread.join().is_err() {
            log::error!("The database saver thread panicked");
        }
        self.signal.0.writes.load(Ordering::Relaxed)
    }
}

fn run(shared: &Shared, db: &Mutex<Database>, dir: &Path, window: Duration) {
    loop {
        let mut pending = shared.pending();
        while !pending.dirty && !pending.stop {
            pending = shared.wake.wait(pending).unwrap_or_else(|p| p.into_inner());
        }
        if !pending.stop {
            // Trailing edge: the first change opens the window and later ones join it.
            pending = shared
                .wake
                .wait_timeout_while(pending, window, |p| !p.stop)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        let stopping = pending.stop;
        let dirty = std::mem::take(&mut pending.dirty);
        drop(pending);

        if dirty {
            let set = db.lock().unwrap_or_else(|p| p.into_inner()).capture();
            set.write(dir);
            shared.writes.fetch_add(1, Ordering::Relaxed);
        }
        if stopping {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::memory::Database;
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    const WINDOW: Duration = Duration::from_millis(100);

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mox-saver-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn shared_database(saver_dir: &PathBuf) -> (Arc<Mutex<Database>>, Saver) {
        let db = Arc::new(Mutex::new(Database::default()));
        let saver = Saver::spawn(&db, saver_dir.clone(), WINDOW);
        db.lock().unwrap().attach_saver(saver.signal());
        (db, saver)
    }

    #[test]
    fn should_not_touch_the_disk_while_the_caller_holds_the_database_lock() {
        let dir = temp_dir("no-sync-write");
        let (db, saver) = shared_database(&dir);
        let guard = db.lock().unwrap();
        guard.save();
        assert!(!dir.exists(), "save() wrote synchronously under the lock");
        drop(guard);
        saver.shutdown();
    }

    #[test]
    fn should_write_once_the_window_has_passed() {
        let dir = temp_dir("window");
        let (db, saver) = shared_database(&dir);
        db.lock().unwrap().save();
        let started = Instant::now();
        while !dir.join("snapshot.json").exists() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "snapshot never written"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(started.elapsed() >= WINDOW / 2);
        saver.shutdown();
    }

    #[test]
    fn should_coalesce_saves_made_inside_one_window() {
        let dir = temp_dir("coalesce");
        let (db, saver) = shared_database(&dir);
        for n in 0..50 {
            let mut guard = db.lock().unwrap();
            guard.last_version_report.insert(format!("k{n}"), n);
            guard.save();
        }
        let writes = saver.shutdown();
        assert_eq!(writes, 1, "expected one write for 50 saves");
        assert!(dir.join("snapshot.json").exists());
    }

    #[test]
    fn should_flush_pending_changes_on_shutdown_without_waiting_for_the_window() {
        let dir = temp_dir("flush");
        let db = Arc::new(Mutex::new(Database::default()));
        let saver = Saver::spawn(&db, dir.clone(), Duration::from_secs(3600));
        {
            let mut guard = db.lock().unwrap();
            guard.attach_saver(saver.signal());
            guard.last_version_report.insert("late".into(), 1);
            guard.save();
        }
        let started = Instant::now();
        saver.shutdown();
        assert!(started.elapsed() < Duration::from_secs(5));
        let written = std::fs::read_to_string(dir.join("snapshot.json")).unwrap();
        assert!(written.contains("late"));
    }

    #[test]
    fn should_write_nothing_on_shutdown_when_nothing_changed() {
        let dir = temp_dir("clean");
        let (_db, saver) = shared_database(&dir);
        saver.shutdown();
        assert!(!dir.exists());
    }
}
