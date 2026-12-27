//! A continuation identifies both the request and its position in the batch.
use super::{
    Deserialize, Digest, Error, PartitionPage, PartitionRequest, Request, Serialize, Sha256,
    Storage, generation,
};

/// Repeat the ordered queries and scope unchanged on every call.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RankedBatch {
    /// Retained generation.
    pub generation: u64,
    /// Collection identity and access revision.
    pub scope: String,
    /// Total requested hits per query can exceed a single response.
    pub queries: Vec<Request>,
    /// Maximum hits per response, from one to 10,000.
    pub page_size: usize,
    /// Maximum concurrent workers.
    pub workers: usize,
    /// Per-page decoded primary byte allowance.
    pub decoded_bytes: usize,
    /// Per-page estimated ranking allowance.
    pub workspace: usize,
    /// Resume from the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// A single fragment of one batch result. Counts cover the entire query.
#[derive(Serialize)]
pub struct RankedBatchPage {
    /// Zero-based query ordinal.
    pub index: usize,
    /// Use the page continuation with the original batch.
    #[serde(flatten)]
    pub page: PartitionPage,
}

fn token(binding: &Sha256, index: usize, seen: usize) -> String {
    let mut hash = binding.clone();
    hash.update((index as u64).to_le_bytes());
    hash.update((seen as u64).to_le_bytes());
    crate::digest_path(&format!("b1-{index}-{seen}-"), &hash.finalize(), "")
}

impl RankedBatch {
    fn position(&self, root: &[u8]) -> Result<(Sha256, usize, usize), Error> {
        let mut hash = Sha256::new();
        hash.update(Sha256::digest(root));
        hash.update(Sha256::digest(self.scope.as_bytes()));
        for q in &self.queries {
            hash.update(Sha256::digest(
                zeroize::Zeroizing::new(serde_json::to_vec(q).map_err(|_| Error::Invalid)?)
                    .as_slice(),
            ));
        }
        let Some(cursor) = &self.cursor else {
            return Ok((hash, 0, 0));
        };
        let mut parts = cursor.split('-').skip(1);
        let mut number = || {
            parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Expired)
        };
        let index = number()?;
        let seen = number()?;
        if index >= self.queries.len() || token(&hash, index, seen) != *cursor {
            return Err(Error::Expired);
        }
        Ok((hash, index, seen))
    }
}

/// Return one atomic result page. Keep the snapshot and access policy fixed.
/// A later query can fail independently of previously returned pages.
///
/// # Errors
/// Rejects stale continuations, unsupported queries, cancellation and exhausted budgets.
pub fn search_ranked_batch(
    store: &(impl Storage + Sync),
    mut batch: RankedBatch,
    allow: impl Fn(&str, &str) -> bool + Sync,
    cancel: impl Fn() -> bool,
) -> Result<RankedBatchPage, Error> {
    if cancel() {
        return Err(Error::Cancelled);
    }
    if batch.queries.is_empty() || batch.generation == 0 || !(1..=10000).contains(&batch.page_size)
    {
        return Err(Error::Invalid);
    }
    let root = store.get(&generation(batch.generation))?;
    let (binding, index, seen) = batch.position(&root)?;
    let count = batch.queries.len();
    let mut query = batch.queries.swap_remove(index);
    let limit = query.limit;
    query.limit = limit
        .checked_sub(seen)
        .ok_or(Error::Expired)?
        .min(batch.page_size)
        .min(if query.explain { 128 } else { 10000 });
    query.offset = query.offset.checked_add(seen).ok_or(Error::Limit)?;
    let request = PartitionRequest {
        generation: batch.generation,
        scope: batch.scope,
        query,
        workers: batch.workers,
        decoded_bytes: batch.decoded_bytes,
        workspace: batch.workspace,
        cursor: None,
    };
    super::validate(&request)?;
    let mut page = super::routed(store, &root, |_| Ok(store), &request, allow, cancel)?;
    let end = seen
        .checked_add(page.result.hits.len())
        .ok_or(Error::Limit)?;
    page.next = if page.next.is_some() && end < limit {
        Some(token(&binding, index, end))
    } else if index + 1 < count {
        Some(token(&binding, index + 1, 0))
    } else {
        None
    };
    Ok(RankedBatchPage { index, page })
}
