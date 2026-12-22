// Source-local policy operates on ranked candidates before any cards are read.
export function selectRows(rows, {filter, rerank}, context) {
  const selected = [];
  for (const [id, score] of rows) {
    const hit = Object.freeze({id, score});
    if (filter) {
      const keep = filter(hit, context);
      if (typeof keep !== 'boolean') throw new TypeError('filter must return a boolean');
      if (!keep) continue;
    }
    const value = rerank ? rerank(hit, context) : score;
    if (!Number.isFinite(value)) throw new TypeError('rerank must return a finite score');
    selected.push([id, value]);
  }
  // Stable sort preserves engine order on ties.
  return rerank ? selected.sort((a,b) => b[1]-a[1]) : selected;
}

export function transformCards(cards, transform, context) {
  return cards.map(card => {
    const extra = transform(structuredClone(card), context);
    if (!extra || typeof extra !== 'object' || Array.isArray(extra) || typeof extra.then === 'function') {
      throw new TypeError('transform must return an object');
    }
    // Never let enrichment override a validated URL, identity or match evidence.
    return {...extra, ...card};
  });
}
