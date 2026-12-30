import {open,combine,compareCodePoints} from './scorer.js';
export {installUnicode} from './scorer.js';
export function create({fields,ranking}, context) {
  const readers = fields.map(field => open(field.index, context));
  const rule = {fusion:'max-v1',engines:fields.map(f=>f.name),weights:fields.map(f=>f.weight)};
  return {
    equality:true,
    cards: readers[0].cards,
    async rank(q, signal, analysis, accepts) {
      if (ranking === 'bm25f-v1') {
        const inputs = await Promise.all(readers.map(r => r.evidence(q, signal, analysis)));
        return bm25f(inputs, fields, accepts);
      }
      return combine(await Promise.all(readers.map(r => r.rank(q, signal, analysis, accepts))), rule);
    },
    async prefetch(q, signal, analysis) {
      await Promise.all(readers.map(r => r.prefetch(q, signal, analysis)));
    },
  };
}

function spellings(input, token) {
  const fuzzy = input.plan.fuzzy?.get(token);
  if (fuzzy) return [...fuzzy];
  return [...input.matched].filter(([word]) => word.startsWith(token));
}

// Fallback is per field. Keep every accepted spelling (including a prefix
// from another field) for the selected document's highlighting and passage.
function matches(inputs) {
  const {analyser,terms} = inputs[0].plan;
  const fuzzy = new Map();
  for (const input of inputs) {
    if (!input.plan.fuzzy) continue;
    for (const term of input.plan.fuzzy.keys()) fuzzy.set(term,[]);
  }
  if (!fuzzy.size) return inputs[0].plan;
  for (const [term,alternatives] of fuzzy) {
    for (const input of inputs) {
      for (const pair of spellings(input,term)) alternatives.push(pair);
    }
  }
  return Object.freeze({analyser,terms,fuzzy});
}

function bm25f(inputs, fields, accepts) {
  const {manifest} = inputs[0];
  const {k1,b} = manifest.bm25;
  const scores = new Map();
  // Score every distinct query token once, even when its prefix resolves
  // to several spellings in a field.
  for (const term of [...inputs[0].plan.terms].sort(compareCodePoints)) {
    // Keep field order deterministic and compute IDF over the distinct
    // document union before applying any query predicates.
    const frequencies = new Map();
    for (const [i,input] of inputs.entries()) {
      const group = spellings(input,term).sort(([a],[b]) => compareCodePoints(a,b));
      for (const [,rows] of group) {
        for (const [id,tf] of rows) {
          const norm = 1 - b + b * input.length(id) / input.manifest.avgdl;
          frequencies.set(id,(frequencies.get(id) ?? 0) + fields[i].weight * tf / norm);
        }
      }
    }
    if (frequencies.size > manifest.docCount) throw new Error('Invalid BM25F document count');
    const idf = Math.log((manifest.docCount + 1) / (frequencies.size + 0.5));
    for (const [id,tf] of frequencies) {
      if (accepts && !accepts(id)) continue;
      const score = (scores.get(id) ?? 0) + idf * tf * (k1 + 1) / (tf + k1);
      if (!Number.isFinite(score)) throw new Error('Invalid BM25F score');
      scores.set(id,score);
    }
  }
  const ranked = [...scores].sort((a,b) => b[1] - a[1] || compareCodePoints(a[0],b[0]));
  return {manifest,ranked,plan:matches(inputs)};
}
