// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
// Query-only application readers already return complete cards.
async function candidates(prepare, reader, q, limit, options) {
  if (reader[prepare]) return reader[prepare](q, limit, options);
  const rows = await reader.query(q, limit, options);
  if (!Array.isArray(rows)) throw new TypeError('Invalid search results');
  return {length: rows.length, hit: i => rows[i], read: async indices => indices.map(i => rows[i])};
}

// Fuse ranked candidates from two readers of the same corpus using reciprocal rank fusion.
export async function hybrid(prepare, readers, text, limit = 10, options) {
  // Retrieve a wider window so an agreement just below the cutoff can surface.
  const window = limit > 0 ? Math.max(50, limit) : limit;
  const lists = await Promise.all(readers.map(reader => candidates(prepare, reader, text, window, options)));
  const hits = new Map();
  for (const list of lists) {
    const seen = new Set();
    const count = window > 0 ? Math.min(window, list.length) : list.length;
    for (let rank = 0; rank < count; rank++) {
      const hit = list.hit(rank);
      const key = hit.id ?? hit.url;
      if (typeof key !== 'string' || !key || seen.has(key)) continue;
      seen.add(key);
      if (!hits.has(key)) hits.set(key, {key, list, rank, score: 0});
      hits.get(key).score += 1 / (60 + rank + 1);
    }
  }
  const ranked = [...hits.values()].sort((a, b) => b.score - a.score);
  const results = [];
  for (let i = 0; i < ranked.length && (!(limit > 0) || results.length < limit);) {
    const selected = ranked.slice(i, limit > 0 ? i + Math.ceil(limit) - results.length : undefined);
    i += selected.length;
    const cards = new Map();
    await Promise.all(lists.map(async list => {
      const indices = selected.filter(hit => hit.list === list).map(hit => hit.rank);
      if (!indices.length) return;
      for (const card of await list.read(indices)) cards.set(card.id ?? card.url, card);
    }));
    options?.signal?.throwIfAborted();
    for (const {key, score} of selected) {
      if (cards.has(key)) results.push({...cards.get(key), score});
    }
  }
  return results;
}
export async function federate(prepare, sites, q, limit = 10, options) {
  const batches = await Promise.allSettled(sites.map(({reader}) => candidates(prepare, reader, q, limit, options)));
  options?.signal?.throwIfAborted();
  const sources = batches.map((batch, i) => ({
    name: sites[i].name, plan: batch.value, failed: batch.status === 'rejected', next: 0, rows: [],
  }));
  // Allocate by ordinal rank. A rejected URL costs only its own slot. If a
  // source fails, redistribute its entire allocation among surviving sources.
  for (;;) {
    const results = [];
    const requests = new Map();
    let slots = limit > 0 ? Math.ceil(limit) : Infinity;
    for (let rank = 0; slots > 0; rank++) {
      let selected = false;
      for (const source of sources) {
        if (source.failed) continue;
        const {name, plan, rows} = source;
        if (rank < rows.length) results.push({...rows[rank], source: name});
        else if (source.next < plan.length) {
          if (!requests.has(source)) requests.set(source, []);
          requests.get(source).push(source.next++);
        } else continue;
        selected = true;
        if (--slots === 0) break;
      }
      if (!selected) break;
    }
    if (!requests.size) return {results, unavailable: sources.filter(s => s.failed).map(s => s.name)};
    await Promise.all([...requests].map(async ([source, indices]) => {
      try {
        const cards = await source.plan.read(indices);
        for (const card of cards) source.rows.push(card);
      } catch {
        source.failed = true;
      }
    }));
    options?.signal?.throwIfAborted();
  }
}
