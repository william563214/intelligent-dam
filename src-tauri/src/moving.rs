//! Who is moving files right now, so the queue, batch organize, undo and restore
//! do not work against each other.
//!
//! Only [`claim`] waits. Call it while holding no other claim and no database lock,
//! then nothing can wait in a circle.

use crate::database::Database;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    /// Moving this one file
    File(i64),
    /// A whole batch organize or its undo
    Organize,
    /// A scan, or anything else that goes by ids it read before. Any number of these may run together
    Scan,
    /// Watching takes one file in, which ends soon. Any number of these may run together
    TakeIn,
    /// Swapping the library file: nothing else may run
    Restore,
}

impl Work {
    fn excludes(self, other: Work) -> bool {
        self == Work::Restore
            || other == Work::Restore
            || (self == other && !matches!(self, Work::Scan | Work::TakeIn))
    }
}

/// Works on different libraries (tests) do not concern each other
#[allow(non_upper_case_globals)]
static active: Mutex<Vec<(usize, Work)>> = Mutex::new(Vec::new());
#[allow(non_upper_case_globals)]
static released: Condvar = Condvar::new();

fn lock_active() -> MutexGuard<'static, Vec<(usize, Work)>> {
    active.lock().unwrap_or_else(|e| e.into_inner())
}

/// Released on drop
pub struct Claim {
    /// Kept so that its address stays unique
    db: Arc<Mutex<Database>>,
    work: Work,
}

fn library(db: &Arc<Mutex<Database>>) -> usize {
    Arc::as_ptr(db) as usize
}

fn in_the_way(list: &[(usize, Work)], db: &Arc<Mutex<Database>>, work: Work) -> Option<Work> {
    list.iter()
        .find(|(id, other)| *id == library(db) && work.excludes(*other))
        .map(|(_, other)| *other)
}

fn add(list: &mut Vec<(usize, Work)>, db: &Arc<Mutex<Database>>, work: Work) -> Claim {
    list.push((library(db), work));
    Claim {
        db: Arc::clone(db),
        work,
    }
}

/// Wait for our turn; read the database only afterwards
pub fn claim(db: &Arc<Mutex<Database>>, work: Work) -> Claim {
    let mut list = lock_active();
    while in_the_way(&list, db, work).is_some() {
        list = released.wait(list).unwrap_or_else(|e| e.into_inner());
    }
    add(&mut list, db, work)
}

/// Never waits; the error is the work in the way
pub fn try_claim(db: &Arc<Mutex<Database>>, work: Work) -> Result<Claim, Work> {
    let mut list = lock_active();
    match in_the_way(&list, db, work) {
        Some(other) => Err(other),
        None => Ok(add(&mut list, db, work)),
    }
}

/// What refuses a restore at once. Not single files, moved by running jobs or taken in by
/// watching: they end soon.
pub fn restore_blocker(db: &Arc<Mutex<Database>>) -> Option<Work> {
    let list = lock_active();
    let mut works = list.iter().filter(|(id, _)| *id == library(db)).map(|(_, work)| *work);
    works.find(|work| !matches!(work, Work::File(_) | Work::TakeIn))
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut list = lock_active();
        let mine = (library(&self.db), self.work);
        if let Some(i) = list.iter().position(|entry| *entry == mine) {
            list.remove(i);
        }
        drop(list);
        released.notify_all();
    }
}
