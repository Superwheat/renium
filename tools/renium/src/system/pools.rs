//! Which threads do the work of a command. One that waits for a piece of its
//! work takes on any other work of its pool meanwhile, so commands that share
//! a pool wait for whole steps of each other.
use std::sync::{Arc, Mutex};

use rayon_core::Chosen;

use crate::app::context::command_of_thread;
use crate::system::LockRecover;

struct Pool {
    /// None for the shared one. It works for a command while others hold it.
    threads: Chosen,
    command: u64,
    /// Since the last look for pools that nobody needs.
    used: bool,
}

impl Pool {
    fn is_free(&self) -> bool {
        Arc::strong_count(&self.threads) == 1
    }
}

/// The shared pool, and after it one for each command that found all taken.
static POOLS: Mutex<Vec<Pool>> = Mutex::new(Vec::new());

/// The pool for work that this thread hands in: the one that does other work of
/// its command already, or else the first free one.
pub(crate) fn choose() -> Chosen {
    let Some(command) = command_of_thread() else {
        return Chosen::default();
    };
    choose_of(&mut POOLS.lock_recover(), command)
}

fn choose_of(pools: &mut Vec<Pool>, command: u64) -> Chosen {
    let own = |pool: &Pool| pool.command == command && !pool.is_free();
    let at = (pools.iter().position(own)).or_else(|| pools.iter().position(Pool::is_free));
    let at = at.unwrap_or_else(|| {
        let threads = (!pools.is_empty()).then(|| another(pools.len())).flatten();
        pools.push(Pool {
            threads: Arc::new(threads),
            command,
            used: true,
        });
        pools.len() - 1
    });
    (pools[at].command, pools[at].used) = (command, true);
    Arc::clone(&pools[at].threads)
}

/// With as many threads as a command has of the shared ones when so many work
/// `beside` it: every thread keeps memory of its own.
fn another(beside: usize) -> Option<rayon::ThreadPool> {
    let shared = rayon::current_num_threads();
    rayon::ThreadPoolBuilder::new()
        .num_threads((shared / (beside + 1)).max(shared.min(2)))
        .spawn_handler(crate::start_worker)
        .build()
        .ok()
}

/// Ends the threads of the pools that no command used since the last call.
pub(crate) fn let_go() {
    let_go_of(&mut POOLS.lock_recover());
}

fn let_go_of(pools: &mut Vec<Pool>) {
    pools.retain_mut(|pool| {
        std::mem::take(&mut pool.used) || pool.threads.is_none() || !pool.is_free()
    });
}

#[test]
fn commands_beside_each_other_work_on_threads_of_their_own() {
    let mut pools = Vec::new();
    let [shared, again, own] = [1, 1, 2].map(|command| choose_of(&mut pools, command));
    assert!(shared.is_none() && Arc::ptr_eq(&shared, &again));
    let threads = (own.as_ref().as_ref()).map(rayon::ThreadPool::current_num_threads);
    assert!(threads.is_some_and(|threads| threads <= rayon::current_num_threads()));
    drop((shared, again, own));
    assert!(choose_of(&mut pools, 3).is_none());
    let_go_of(&mut pools);
    assert_eq!(pools.len(), 2);
    let_go_of(&mut pools);
    assert_eq!(pools.len(), 1);
}
