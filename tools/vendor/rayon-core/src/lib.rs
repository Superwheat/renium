//! rayon-core, but for work that comes from a thread outside of every pool:
//! the pool that `choose_pools` gives for that thread does it, where the
//! original has one global pool for all of them.
use std::sync::{Arc, OnceLock};

pub use real::*;

/// The global pool where it holds none. Kept until the work is done.
pub type Chosen = Arc<Option<ThreadPool>>;

static CHOOSE: OnceLock<fn() -> Chosen> = OnceLock::new();

pub fn choose_pools(choose: fn() -> Chosen) {
    let _ = CHOOSE.set(choose);
}

fn chosen() -> Option<Chosen> {
    let outside = real::current_thread_index().is_none();
    outside.then(|| CHOOSE.get().map(|choose| choose()))?
}

fn in_chosen<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    match chosen().as_deref() {
        Some(Some(pool)) => pool.install(work),
        _ => work(),
    }
}

pub fn join<A, B, RA, RB>(oper_a: A, oper_b: B) -> (RA, RB)
where
    A: FnOnce() -> RA + Send,
    B: FnOnce() -> RB + Send,
    RA: Send,
    RB: Send,
{
    in_chosen(|| real::join(oper_a, oper_b))
}

pub fn join_context<A, B, RA, RB>(oper_a: A, oper_b: B) -> (RA, RB)
where
    A: FnOnce(FnContext) -> RA + Send,
    B: FnOnce(FnContext) -> RB + Send,
    RA: Send,
    RB: Send,
{
    in_chosen(|| real::join_context(oper_a, oper_b))
}

pub fn scope<'scope, OP, R>(op: OP) -> R
where
    OP: FnOnce(&Scope<'scope>) -> R + Send,
    R: Send,
{
    in_chosen(|| real::scope(op))
}

pub fn broadcast<OP, R>(op: OP) -> Vec<R>
where
    OP: Fn(BroadcastContext<'_>) -> R + Sync,
    R: Send,
{
    in_chosen(|| real::broadcast(&op))
}

pub fn spawn<F>(func: F)
where
    F: FnOnce() + Send + 'static,
{
    let Some(chosen) = chosen() else {
        return real::spawn(func);
    };
    let kept = Arc::clone(&chosen);
    let func = move || {
        func();
        drop(kept);
    };
    match &*chosen {
        Some(pool) => pool.spawn(func),
        None => real::spawn(func),
    }
}
