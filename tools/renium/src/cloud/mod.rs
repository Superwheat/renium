pub(crate) mod assets;
pub(crate) mod command;
mod discovery;
pub(crate) mod docs;
pub(crate) mod keys;
mod paging;
mod parameters;
pub(crate) mod place_file;
pub(crate) mod products;
mod routes;
mod servers;
mod studio;
#[cfg(test)]
mod tests;
pub(crate) mod transport;

pub(crate) use discovery::{
    FetchRequest, LIVE_WAIT_DEFAULT_SECONDS, fetch_command, games_under_login, place_history_page,
    place_versions, report_live, team_create_members,
};
pub(crate) use routes::user_id;
pub(crate) use transport::{
    API_ROOT, CloudAuth, CloudIdentity, DEFAULT_KEY_ENV, agent, execute_one, execute_with_identity,
    introspect_key, read_response,
};

/// Reads `items`, so many at once, and gives their answers in their order.
pub(crate) fn read_many<T: Sync, R: Send>(
    at_once: usize,
    items: &[T],
    read: impl Fn(&T) -> anyhow::Result<R> + Sync,
) -> impl Iterator<Item = (&T, anyhow::Result<R>)> {
    #[cfg(test)]
    let roblox = transport::TEST_ROBLOX.get();
    items.chunks(at_once).flat_map(move |chunk| {
        std::thread::scope(|scope| {
            let workers = chunk
                .iter()
                .map(|item| {
                    scope.spawn(|| {
                        #[cfg(test)]
                        transport::TEST_ROBLOX.set(roblox);
                        read(item)
                    })
                })
                .collect::<Vec<_>>();
            chunk
                .iter()
                .zip(workers)
                .map(|(item, worker)| {
                    (
                        item,
                        worker
                            .join()
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("Open Cloud reader stopped"))),
                    )
                })
                .collect::<Vec<_>>()
        })
    })
}
