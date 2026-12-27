//! Host-selected file replicas for one authenticated plaintext snapshot.
use super::{
    Digest, Error, FileStore, Map, PartitionPage, PartitionRequest, Sha256, Storage, Zeroizing,
    partition,
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

/// Trusted host input. Never accept paths or the root digest from a search client.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// Authenticated digest of the retained logical commit.
    pub digest: String,
    /// Ordered root replicas.
    pub roots: Vec<PathBuf>,
    /// Ordered replicas for each populated leaf.
    pub partitions: Map<u64, Vec<PathBuf>>,
}

#[derive(Default)]
struct Reads {
    attempts: AtomicU64,
    bytes: AtomicU64,
    failures: AtomicU64,
}

struct Replicas<'a> {
    paths: &'a [PathBuf],
    reads: &'a Reads,
}

impl Storage for Replicas<'_> {
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let (prefix, _) = name.split_once('-').ok_or(Error::Invalid)?;
        let prefix = format!("{prefix}-");
        let mut error = Error::Unavailable;
        for path in self.paths {
            self.reads.attempts.fetch_add(1, Relaxed);
            // Dedicated replica directories never contain an overlay.
            match FileStore::plain(path.clone()).get(name) {
                Ok(data) => {
                    self.reads.bytes.fetch_add(data.len() as u64, Relaxed);
                    if crate::digest_path(&prefix, &Sha256::digest(&data), "") == name {
                        return Ok(data);
                    }
                    error = Error::Invalid;
                }
                Err(e) => error = e,
            }
            self.reads.failures.fetch_add(1, Relaxed);
        }
        Err(error)
    }
    fn list(&self) -> Result<Vec<String>, Error> {
        Err(Error::Unavailable)
    }
    fn create(&mut self, _: &str, _: &[u8]) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn remove(&mut self, _: &str) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
}

/// Exact page and host-only physical read counters.
#[derive(Serialize)]
pub struct PlacedPage {
    /// Logical result and pruning statistics.
    #[serde(flatten)]
    pub page: PartitionPage,
    /// Object requests including retries.
    pub attempts: u64,
    /// Stored bytes returned, including corrupt copies.
    pub bytes: u64,
    /// Failed object requests recovered by another replica.
    pub failures: u64,
}

/// Search with a pinned host placement. Keep every selected replica alive
/// throughout the call. Replica order may change between pages.
///
/// # Errors
/// Fails if any required object has no verified copy or the search fails.
pub fn search_placed(
    placement: &Placement,
    request: &PartitionRequest,
    allow: impl Fn(&str, &str) -> bool + Sync,
    cancel: impl Fn() -> bool,
) -> Result<PlacedPage, Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    partition::validate(request)?;
    if placement.digest.len() != 64 || !placement.digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    let reads = Reads::default();
    let roots = Replicas {
        paths: &placement.roots,
        reads: &reads,
    };
    let bytes = roots.get(&format!("replica-{}", placement.digest))?;
    let stores: Map<_, _> = placement
        .partitions
        .iter()
        .map(|(&id, paths)| {
            (
                id,
                Replicas {
                    paths,
                    reads: &reads,
                },
            )
        })
        .collect();
    let page = partition::routed(
        &roots,
        &bytes,
        |id| stores.get(&id).ok_or(Error::Unavailable),
        request,
        allow,
        cancel,
    )?;
    Ok(PlacedPage {
        page,
        attempts: reads.attempts.load(Relaxed),
        bytes: reads.bytes.load(Relaxed),
        failures: reads.failures.load(Relaxed),
    })
}

impl Placement {
    /// Stage a verified replica and make it the first choice for the specified
    /// leaves. Old locations remain available to readers during cutover.
    /// Persist the updated placement in the host catalogue before retirement.
    /// # Errors
    /// Invalid pins and failed transfers leave this placement unchanged.
    pub fn promote_replica(
        &mut self,
        source: &std::path::Path,
        destination: &std::path::Path,
        plan: &super::ReplicaTransfer,
        cancel: impl Fn() -> bool,
    ) -> Result<super::SnapshotReport, Error> {
        if plan.digest != self.digest
            || plan
                .partitions
                .iter()
                .any(|id| !self.partitions.contains_key(id))
        {
            return Err(Error::Invalid);
        }
        let report = super::stage_replica(source, destination, plan, &cancel)?;
        if cancel() {
            return Err(Error::Cancelled);
        }
        let promote = |paths: &mut Vec<PathBuf>| {
            paths.retain(|p| p != destination);
            paths.insert(0, destination.to_path_buf());
        };
        promote(&mut self.roots);
        for id in &plan.partitions {
            if let Some(paths) = self.partitions.get_mut(id) {
                promote(paths);
            }
        }
        Ok(report)
    }
}

/// Pin a plaintext snapshot to its authenticated commit digest and retry
/// missing or damaged objects across immutable stores.
///
/// Open the result with
/// [`crate::CollectionReader::open_snapshot`]. Sources can include independent
/// range readers over the same pack. Transport timeouts belong to the host.
///
/// # Errors
/// Rejects empty replica lists, invalid pins and unavailable root objects.
pub fn snapshot_replicas<S: Storage>(
    sources: Vec<S>,
    generation: u64,
    digest: &str,
) -> Result<impl Storage + use<S>, Error> {
    if generation == 0
        || sources.is_empty()
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err(Error::Invalid);
    }
    let replicas = Pinned {
        sources,
        commit: super::generation(generation),
        digest: digest.to_owned(),
        preferred: std::sync::atomic::AtomicUsize::new(0),
    };
    super::decode_root(&replicas.get(&replicas.commit)?, generation)?;
    Ok(replicas)
}

struct Pinned<S> {
    sources: Vec<S>,
    commit: String,
    digest: String,
    preferred: std::sync::atomic::AtomicUsize,
}

impl<S: Storage> Storage for Pinned<S> {
    fn list(&self) -> Result<Vec<String>, Error> {
        Err(Error::Unavailable)
    }
    fn create(&mut self, _: &str, _: &[u8]) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn remove(&mut self, _: &str) -> Result<(), Error> {
        Err(Error::Unavailable)
    }
    fn clear_cache(&self) {
        for source in &self.sources {
            source.clear_cache();
        }
    }
    fn get(&self, name: &str) -> Result<Zeroizing<Vec<u8>>, Error> {
        let expected = if name == self.commit {
            &self.digest
        } else {
            let (prefix, hash) = name.split_once('-').ok_or(Error::Invalid)?;
            if prefix == "commit" || hash.len() != 64 {
                return Err(Error::Invalid);
            }
            hash
        };
        let first = self.preferred.load(Relaxed);
        let mut failure = Error::Unavailable;
        for offset in 0..self.sources.len() {
            let i = (first + offset) % self.sources.len();
            match self.sources[i].get(name) {
                Ok(data)
                    if crate::digest_path("", &Sha256::digest(data.as_slice()), "") == expected =>
                {
                    if offset != 0 {
                        self.preferred.store(i, Relaxed);
                    }
                    return Ok(data);
                }
                Ok(_) | Err(Error::Invalid) => failure = Error::Invalid,
                Err(Error::Unavailable) => (),
                Err(other) => return Err(other),
            }
        }
        Err(failure)
    }
}
