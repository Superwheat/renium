//! rayon-core, but for work that comes from a thread outside of every pool:
//! the pool that `choose_pools` gives for that thread does it, where the
//! original has one global pool for all of them. A thread that works `alone`
//! does it itself.
use std::cell::Cell;
use std::sync::{Arc, OnceLock};

pub use real::*;

/// The global pool where it holds none. Kept until the work is done.
pub type Chosen = Arc<Option<ThreadPool>>;

static CHOOSE: OnceLock<fn() -> Chosen> = OnceLock::new();

pub fn choose_pools(choose: fn() -> Chosen) {
    let _ = CHOOSE.set(choose);
}

thread_local! {
    static ALONE: Cell<bool> = const { Cell::new(false) };
}

/// Has this thread do all of `work` itself, for work so small that to wake
/// another thread and wait for it would take longer.
pub fn alone<R>(work: impl FnOnce() -> R) -> R {
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            ALONE.set(self.0);
        }
    }
    let _before = Before(ALONE.replace(true));
    work()
}

pub fn current_num_threads() -> usize {
    match ALONE.get() {
        true => 1,
        false => real::current_num_threads(),
    }
}

/// Whether a piece of work went to another thread.
pub struct FnContext {
    migrated: bool,
}

impl FnContext {
    pub fn migrated(&self) -> bool {
        self.migrated
    }

    fn of(context: &real::FnContext) -> Self {
        let migrated = context.migrated();
        Self { migrated }
    }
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
    if ALONE.get() {
        return (oper_a(), oper_b());
    }
    in_chosen(|| real::join(oper_a, oper_b))
}

pub fn join_context<A, B, RA, RB>(oper_a: A, oper_b: B) -> (RA, RB)
where
    A: FnOnce(FnContext) -> RA + Send,
    B: FnOnce(FnContext) -> RB + Send,
    RA: Send,
    RB: Send,
{
    if ALONE.get() {
        let here = || FnContext { migrated: false };
        return (oper_a(here()), oper_b(here()));
    }
    let oper_a = |context: real::FnContext| oper_a(FnContext::of(&context));
    let oper_b = |context: real::FnContext| oper_b(FnContext::of(&context));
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
