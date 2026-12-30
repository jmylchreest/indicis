import {paged} from './pages.js';

// Keep the wire manifest intact for loadManifest(). Only compiled indexes carry
// these references, so legacy input cannot opt itself into lazy metadata reads.
function check(ok) {
  if (!ok) throw new Error('Invalid compact search collection');
}

function safe(path) {
  return typeof path === 'string' && path.length <= 512 &&
    path.split('/').every(part => /^[a-zA-Z0-9_-][a-zA-Z0-9_.-]*$/.test(part));
}

function column(value, size, valid) {
  function validate(rows) {
    check(Array.isArray(rows) && rows.length === size && rows.every(valid));
    return rows;
  }
  if (typeof value === 'string') {
    check(safe(value) && value.startsWith('metadata/') && value.endsWith('.json.gz'));
    // The shard cache owns the decoded array. Validate once per identity, even
    // when several fields resume concurrently after the same fetch.
    let validated;
    return async load => {
      const rows = await load(value);
      if (validated === undefined || rows !== validated) validated = validate(rows);
      return validated;
    };
  }
  const rows = validate(value);
  return () => rows;
}

function columns(data, capabilities) {
  const {documents,projections} = data;
  check(Array.isArray(documents));
  const ordinals = new Map();
  const encoder = new TextEncoder();
  let previous;
  for (const id of documents) {
    check(typeof id === 'string' && id.length && !ordinals.has(id));
    // UTF-8 byte ordering matches Rust string order, including supplementary characters.
    const bytes = encoder.encode(id);
    if (previous) {
      let i = 0;
      while (i < previous.length && previous[i] === bytes[i]) i++;
      check(i === previous.length || previous[i] < bytes[i]);
    }
    ordinals.set(id, ordinals.size);
    previous = bytes;
  }
  const fragments = column(data.fragments, documents.length, safe);
  return projections.map(p => {
    capabilities(p);
    check(Array.isArray(p.shards) && Array.isArray(p.trigrams));
    for (const routes of [p.shards,p.trigrams]) check(routes.every(r => safe(r?.file)));
    const lengths = column(p.lengths, documents.length,
      n => Number.isInteger(n) && n >= 0 && n <= 0xffffffff);
    return {lengths, fragments, ordinals};
  });
}

export function compact(data, layouts, capabilities) {
  if (data.v === 4) return paged(data,layouts);
  capabilities(data);
  const analyzer = new Map([['simple','simple-1'],['identifier','identifier-1'],['unicode','simple-2'],['unicode-full','simple-2-full']]).get(data.analyzer);
  check(analyzer && data.engines && typeof data.engines === 'object' && !Array.isArray(data.engines)
    && data.plans && typeof data.plans === 'object' && !Array.isArray(data.plans));
  const {documents, projections} = data;
  check(Array.isArray(projections) &&
    projections.length > 0 && projections.length <= 128);
  const used = new Set();
  const physical = data.v === 5 ? null : columns(data, capabilities);
  if (!physical) check(!('equality' in data) && 'documents' in data);
  function compile(spec) {
    function resolve(slot) {
      check(Number.isInteger(slot) && slot >= 0 && slot < projections.length);
      used.add(slot);
      const projection = projections[slot];
      if (!physical) {
        capabilities(projection);
        check(Object.keys(projection).every(k => ['avgdl','terms','grams'].includes(k)));
        const {avgdl,terms,grams} = projection;
        return paged({analyzer,bm25:spec.bm25,docCount:data.docCount,
          avgdl,pages:{documents,terms,grams}},layouts);
      }
      const {avgdl,shards,trigrams} = projection;
      const index = {v:1,analyzer,docCount:documents.length,
        docs:{},bm25:spec.bm25,avgdl,shards,trigrams};
      layouts.set(index,physical[slot]);
      return index;
    }
    if (spec.type === 'bm25' && spec.ranking === 'bm25')
      return {...spec,type:'bm25-v1',ranking:'bm25-v1',index:resolve(spec.index)};
    check(spec.type === 'fields' && (spec.ranking === 'best-field' || spec.ranking === 'bm25f') &&
      Array.isArray(spec.fields) && spec.fields.length <= 8);
    return {...spec,type:'fields-v1',ranking:spec.ranking+'-v1',
      fields:spec.fields.map(f => ({...f,index:resolve(f.index)}))};
  }
  const engines = Object.entries(data.engines);
  const plans = Object.entries(data.plans);
  check(engines.length <= 16 && plans.length <= 32);
  const compiled = Object.fromEntries(engines.map(([name,spec]) => [name,compile(spec)]));
  check(used.size === projections.length);
  return {...data,v:2,analyzer,engines:compiled,plans:Object.fromEntries(plans.map(([name,plan]) => {
    if (!Object.hasOwn(plan,'fusion')) return [name,plan];
    check(['rrf','weighted-rrf','sum','max'].includes(plan.fusion));
    return [name,{...plan,fusion:plan.fusion+'-v1'}];
  }))};
}
