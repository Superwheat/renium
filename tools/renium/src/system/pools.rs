//! Which threads do the work of a command. One that waits for a piece of its
//! work takes on any other work of its pool meanwhile, so commands that share
//! a pool wait for whole steps of each other.
use std::sync::{Arc, Mutex};

use rayon_core::Chosen;

use crate::app::context::command_of_thread;
use crate::system::LockRecover;

/// As many as keep a command as fast as alone while others work beside it.
const THREADS: usize = 4;

/// Each pool with the command it works for: first the shared one, then those
/// that commands got while it was taken. A free one is held only here.
static POOLS: Mutex<Vec<(u64, Chosen)>> = Mutex::new(Vec::new());

/// The pool for work that this thread hands in: the one that does other work of
/// its command already, or else the first free one.
pub(crate) fn choose() -> Chosen {
    let Some(command) = command_of_thread() else {
        return Chosen::default();
    };
    let mut pools = POOLS.lock_recover();
    let taken = |pool: &Chosen| Arc::strong_count(pool) > 1;
    let own = (pools.iter()).position(|(of, pool)| *of == command && taken(pool));
    let at = own.or_else(|| pools.iter().position(|(_, pool)| !taken(pool)));
    let at = at.unwrap_or_else(|| {
        let more = (!pools.is_empty()).then(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(rayon::current_num_threads().min(THREADS))
                .spawn_handler(crate::start_worker)
                .build()
                .ok()
        });
        pools.push((command, Arc::new(more.flatten())));
        pools.len() - 1
    });
    pools[at].0 = command;
    Arc::clone(&pools[at].1)
}

/// Ends the threads of the pools that no command works on.
pub(crate) fn let_go() {
    (POOLS.lock_recover()).retain(|(_, pool)| pool.is_none() || Arc::strong_count(pool) > 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::context::select_automation_for_thread;

    #[test]
    fn commands_beside_each_other_work_on_threads_of_their_own() {
        let command = || select_automation_for_thread(None, "project".into(), None);
        let first = command();
        let (shared, again) = (choose(), choose());
        assert!(shared.is_none() && Arc::ptr_eq(&shared, &again));
        let beside = std::thread::spawn(move || {
            let _second = command();
            let own = choose();
            let pool = own.as_ref().as_ref().expect("a pool of its own");
            assert!(pool.current_num_threads() <= THREADS);
            pool.install(|| assert!(rayon::current_num_threads() <= THREADS));
        });
        beside.join().unwrap();
        drop((shared, again));
        assert!(choose().is_none());
        let_go();
        assert_eq!(POOLS.lock_recover().len(), 1);
        drop(first);
        assert!(choose().is_none());
    }
}
