//! Keep INDS frames independently readable. Each three-byte text window
//! contributes at most eleven bytes of posting metadata and a four-byte
//! ordinal delta. Leave room for the deflate worst case and frame headers.
use super::{Arc, Error, Key, Layer, MAX_ROWS, Record, Segment, Segments};

impl Segment {
    /// Build successive layers in publication order with bounded INDS frames.
    /// Append the entire sequence in order. Deletes follow all upserts.
    /// # Errors
    /// Rejects malformed keys, invalid records and unrepresentable operations.
    pub fn rotate(
        records: impl IntoIterator<Item = Record>,
        delete: impl IntoIterator<Item = Key>,
    ) -> Result<Vec<Self>, Error> {
        let mut out = Vec::new();
        let mut rows = Vec::new();
        let mut keys = Vec::new();
        let mut bytes = 0;
        for item in records
            .into_iter()
            .map(Ok)
            .chain(delete.into_iter().map(Err))
        {
            let cost = match &item {
                Ok(r) => {
                    r.validate()?;
                    let data =
                        zeroize::Zeroizing::new(serde_json::to_vec(r).map_err(|_| Error::Invalid)?);
                    data.len() + r.text.len() * 15 + 64
                }
                Err(k) => k.namespace.len() + k.id.len() + 64,
            };
            if cost > 112 << 20 {
                return Err(Error::Limit);
            }
            if rows.len() + keys.len() == MAX_ROWS || bytes + cost > 112 << 20 {
                out.push(Self::build(
                    std::mem::take(&mut rows),
                    std::mem::take(&mut keys),
                )?);
                bytes = 0;
            }
            bytes += cost;
            match item {
                Ok(r) => rows.push(r),
                Err(k) => keys.push(k),
            }
        }
        out.push(Self::build(rows, keys)?);
        Ok(out)
    }
}

impl Segments {
    /// Repack the visible history into independently serialisable layers.
    /// Preserve the latest tombstones when an older base still exists.
    /// # Errors
    /// Rejects stale snapshots and invalid output.
    pub fn rotated(&self, retain_deletes: bool) -> Result<Vec<Segment>, Error> {
        if !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        let deletes = self.deletions().filter(|_| retain_deletes);
        let parts = Segment::rotate(self.layers.iter().flat_map(Layer::records), deletes)?;
        if !self.current(self.generation) {
            return Err(Error::Cancelled);
        }
        Ok(parts)
    }
    pub(super) fn repack(&self) -> Result<Vec<Layer>, Error> {
        Ok(self
            .rotated(true)?
            .into_iter()
            .map(|s| Layer::new(Arc::new(s)))
            .collect())
    }
}
