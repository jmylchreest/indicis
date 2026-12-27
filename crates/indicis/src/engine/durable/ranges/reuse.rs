//! Reuse only a verified block that the current packing policy would emit intact.
use super::super::{Block, Record, Rows};
use std::{collections::HashMap, ptr, sync::Arc};

#[derive(Default)]
pub(in super::super) struct Reuse {
    // Hold the original Arcs through packing. Replacements get fresh allocations,
    // so even a same-key edit can never match a discarded record's address.
    originals: HashMap<*const Record, (Block, Rows)>,
}

impl Reuse {
    pub(super) fn remember(&mut self, block: Block, rows: &Rows, level: u32) {
        if block.binary
            && block.codec == Some(level)
            && block.latest == rows.first().map(|r| r.time)
            && let Some(first) = rows.first()
        {
            self.originals
                .insert(Arc::as_ptr(first), (block, rows.clone()));
        }
    }

    pub(in super::super) fn take(&mut self, rows: &[&Record]) -> Option<Block> {
        let (block, original) = self.originals.remove(&ptr::from_ref(*rows.first()?))?;
        (original.len() == rows.len()
            && original
                .iter()
                .zip(rows)
                .all(|(a, b)| ptr::eq(a.as_ref(), *b)))
        .then_some(block)
    }
}
