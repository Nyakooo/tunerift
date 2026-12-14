use super::*;
use std::sync::Arc;
use tokio::sync::watch;

pub(super) type Worker = watch::Sender<Option<Arc<Request>>>;

pub(super) struct Request {
    pub config: Config,
    pub query: String,
    pub key: Option<cache::CacheKey>,
    pub generation: u64,
    pub epoch: u64,
}

pub(super) fn start(
    cache: DirectoryCache,
    results: mpsc::Sender<DirectoryEvent>,
) -> std::io::Result<Worker> {
    let (tx, mut rx) = watch::channel::<Option<Arc<Request>>>(None);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    thread::Builder::new()
        .name("directory".into())
        .spawn(move || {
            runtime.block_on(async move {
                loop {
                    let request = rx.borrow_and_update().clone();
                    let Some(job) = request else {
                        if rx.changed().await.is_err() {
                            break;
                        }
                        continue;
                    };
                    let result = tokio::select! {
                        biased;
                        changed = rx.changed() => {
                            if changed.is_err() {break}
                            continue;
                        }
                        result = directory::fetch_async(&job.config, &job.query) => result,
                    };
                    match rx.has_changed() {
                        Err(_) => break,
                        Ok(true) => continue,
                        Ok(false) => {}
                    }
                    let result = result.map_err(|e| directory::error_message(e, &job.config));
                    let cache_written = match (&job.key, &result) {
                        (Some(key), Ok(stations)) => {
                            cache.write(key, stations, job.epoch).unwrap_or(false)
                        }
                        _ => true,
                    };
                    let _ = results.send(DirectoryEvent {
                        generation: job.generation,
                        result,
                        saved_at: cache::now(),
                        cache_written,
                    });
                    drop(job);
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            });
        })?;
    Ok(tx)
}
