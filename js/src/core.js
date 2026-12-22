// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
import {profile, snippetStrategy, httpURL, requestRemote, readRemoteJSON, withDeadline} from './common.js';
// Query-only application readers already return complete cards.
async function candidates(reader, q, limit, options) {
  if (reader[prepare]) return reader[prepare](q, limit, options);
  const rows = await reader.query(q, limit, options);
  if (!Array.isArray(rows)) throw new TypeError('Invalid search results');
  return {length: rows.length, hit: i => rows[i], read: async indices => indices.map(i => rows[i])};
}

// Fuse ranked candidates from two readers of the same corpus using reciprocal rank fusion.
export function createHybridReader({lexical, semantic}) {
  const readers = [lexical, semantic];
  if (readers.some(reader => typeof reader?.query !== 'function')) {
    throw new TypeError('Hybrid search requires lexical and semantic readers');
  }
  async function query(text, limit = 10, options) {
    // Retrieve a wider window so an agreement just below the cutoff can surface.
    const window = limit > 0 ? Math.max(50, limit) : limit;
    const lists = await Promise.all(readers.map(reader => candidates(reader, text, window, options)));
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
  return {query};
}

// BM25 scores reflect a single corpus. Merge by ordinal rank within each source, with
// configured source order breaking ties, and preserve source-local document identities.
export function createMultiReader(sources) {
  const names = new Set();
  const sites = sources.map(({name, reader}) => {
    if (typeof name !== 'string' || !name.trim() || names.has(name) || typeof reader?.query !== 'function') {
      throw new TypeError('Search sources require unique names and a reader');
    }
    names.add(name);
    return {name, reader};
  });

  async function queryWithStatus(q, limit = 10, options) {
    const batches = await Promise.allSettled(sites.map(({reader}) => candidates(reader, q, limit, options)));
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

  async function query(q, limit = 10, options) {
    return (await queryWithStatus(q, limit, options)).results;
  }
  return {query, queryWithStatus};
}

function validateIndex(data) {
  capabilities(data);
  check((!("engine" in data) || data.engine === "bm25-v1") && (!("ranking" in data) || data.ranking === "bm25-v1"));
  if (data.v !== 1) throw new Error('Unsupported search index format');
  profile(data.analyzer);
  const {k1,b} = data.bm25 ?? {};
  check(Number.isFinite(k1) && k1 >= 0 && Number.isFinite(b) && b >= 0 && b <= 1);
  // Older Go writers serialised an empty shard slice as null.
  if (data.shards === null) data.shards = [];
  check(Array.isArray(data.shards) && record(data.docs) &&
    Number.isSafeInteger(data.docCount) && data.docCount >= 0 &&
    Number.isFinite(data.avgdl) && data.avgdl >= 0 &&
    Object.values(data.docs).every(d => typeof d?.frag === 'string' &&
      Number.isSafeInteger(d.len) && d.len >= 0));
  for (const routes of [data.shards, data.trigrams ?? []]) {
    if (!Array.isArray(routes)) throw new Error('Invalid search index routes');
    let previous = -1;
    for (const {lo, hi, file} of routes) {
      if (typeof lo !== 'string' || typeof hi !== 'string' || typeof file !== 'string' ||
          !/^.$/u.test(lo) || !/^.$/u.test(hi) ||
          lo.codePointAt(0) <= previous || lo.codePointAt(0) > hi.codePointAt(0)) {
        throw new Error('Invalid search index routes');
      }
      previous = hi.codePointAt(0);
    }
  }
}
const prepare = Symbol("prepare");

// A discovered site supplies data only. The application owns all executable readers.
export function reader(opts, registry, helpers, unicode, scorer) {
  const strategy = snippetStrategy(opts.snippetStrategy);
  const fetch = opts.fetch || ((url, init) => globalThis.fetch(url, init));
  const discovery = opts.discover === undefined ? null : httpURL(opts.discover);
  if (discovery && (opts.url !== undefined || opts.base !== undefined || /[?#]/u.test(discovery.href))) {
    throw new TypeError('discover requires a site directory and excludes url and base');
  }
  if (discovery && !discovery.pathname.endsWith('/')) discovery.pathname += '/';
  const remote = opts.url === undefined ? null : httpURL(opts.url);
  const timeout = opts.timeoutMs ?? 5000;
  if ((remote || discovery) && (!Number.isInteger(timeout) || timeout <= 0 || timeout > 2147483647)) {
    throw new RangeError('timeoutMs must be a positive timer duration');
  }
  let index = discovery ? null : openIndex(opts, remote, fetch, strategy, registry, unicode, scorer);
  async function resolve(signal) {
    if (index) return index;
    const response = await requestRemote(fetch, new URL('search-index.json', discovery).href, signal);
    const descriptor = await readRemoteJSON(response.body);
    const site = httpURL(opts.siteURL ?? (descriptor.site_url || discovery.href));
    if (!opts.siteURL && site.origin !== discovery.origin) {
      throw new TypeError('Discovered result site must share the configured origin');
    }
    const manifest = httpURL(descriptor.url, discovery);
    index ??= openIndex({siteURL: site.href, timeoutMs: timeout}, manifest, fetch, strategy, registry, unicode, scorer);
    return index;
  }
  async function run(operation, external, budget = timeout) {
    external?.throwIfAborted();
    if (!remote && !discovery) return operation(index, external);
    if (budget <= 0) throw new Error("Search index request timed out");
    return withDeadline(async deadline => {
      const signal = external ? AbortSignal.any([deadline, external]) : deadline;
      const current = await resolve(signal);
      try {
        const result = await operation(current, signal);
        signal.throwIfAborted();
        return result;
      } catch (error) {
        if (external?.aborted) throw error;
        // Allow moved deployments and transient failures to recover on the next query.
        if (current === index) index = discovery ? null : openIndex(opts, remote, fetch, strategy, registry, unicode, scorer);
        throw error;
      }
    }, budget);
  }
  // Expose only IDs and scores. The reader owns the corresponding manifest.
  const revisions = new WeakMap();
  return {
    rank: (q, limit = 10, {signal, plan: name = opts.plan} = {}) => run(async (current, token) => {
      const {manifest, ranked, plan} = await current.rank(q, token, name);
      const revision = {manifest, plan};
      return ranked.slice(0, limit > 0 ? limit : undefined).map(([id, score]) => {
        const hit = Object.freeze({id, score});
        revisions.set(hit, revision);
        return hit;
      });
    }, signal),
    async hydrate(hits, {signal} = {}) {
      signal?.throwIfAborted();
      if (!hits.length) return [];
      const revision = revisions.get(hits[0]);
      if (!revision || hits.some(hit => revisions.get(hit) !== revision) || !index?.current(revision.manifest)) {
        throw new TypeError('Foreign or stale search hit');
      }
      const rows = hits.map(({id, score}) => [id, score]);
      return run((current, token) => current.cards(revision.manifest, rows, 0, token, revision.plan), signal);
    },
    // Charge this source for ranking and refills, excluding time waiting for other sites.
    async [prepare](q, limit, {signal, plan: name = opts.plan} = {}) {
      const start = performance.now();
      const {manifest, ranked, plan} = await run((current, token) => current.rank(q, token, name), signal);
      let budget = timeout - (performance.now() - start);
      return {
        length: ranked.length,
        hit: i => ({id: ranked[i][0]}),
        async read(indices) {
          const start = performance.now();
          const cards = await run((current, token) =>
            current.cards(manifest, indices.map(i => ranked[i]), 0, token, plan), signal, budget);
          budget -= performance.now() - start;
          return cards;
        },
      };
    },
    query: (q, limit = 10, {signal, plan: name = opts.plan} = {}) => run((current, token) => current.query(q, limit, token, name), signal),
    prefetch: (q, {signal, plan: name = opts.plan} = {}) => run((current, token) => current.prefetch(q, token, name), signal),
    loadManifest: () => run((current, signal) => current.loadManifest(signal)),
    ...(helpers && {
      snippet: (text, query, options) => helpers.snippet(text, query, {...options, snippetStrategy: strategy, analyser:index?.analyser}),
      analyse: text => helpers.analyse(text, index?.analyser),
      highlight: (text, query) => helpers.highlight(text, query, index?.analyser),
      countMatches: (text, query) => helpers.countMatches(text, query, index?.analyser),
    }),
  };
}

function openIndex(opts, remote, fetch, strategy, registry, unicode, scorer) {
  const base = remote ? new URL('.', remote) : opts.base.replace(/\/?$/, '/');
  const manifestURL = remote ? remote.href : base + (opts.manifest || 'manifest.json');
  const site = remote ? httpURL(opts.siteURL ?? remote.origin) : null;
  if (site && !site.pathname.endsWith('/')) site.pathname += '/';
  const shardCache = new Map();
  const vocabularies = new WeakMap();
  const pending = new Map();

  // Only share requests with the same lifetime. Separately cancellable queries
  // and remote deadlines can still reuse completed objects.
  function once(key, signal, read) {
    if (signal) return read();
    if (!pending.has(key)) pending.set(key, read().finally(() => pending.delete(key)));
    return pending.get(key);
  }

  const batchSize = 4;
  const fragCache = new Map();
  let manifest = null;

  async function request(url, signal) {
    if (remote) return requestRemote(fetch, url, signal);
    const res = await fetch(url, signal ? {signal} : undefined);
    if (res.ok === false) throw new Error('Search index request failed');
    return res;
  }

  function getManifest(signal) {
    return manifest || once('manifest', signal, () => readManifest(signal));
  }

  async function readManifest(signal) {
    if (!manifest) {
      const res = await request(manifestURL, signal);
      const data = remote ? await readRemoteJSON(res.body) : await res.json();
      const config = negotiate(data, registry);
      if (!manifest) {
        configuration = config;
        manifest = data;
      }
    }
    return manifest;
  }

  let configuration;
  const instances = new Map();
  const context = {opts, base, remote, site, request, strategy, once, shardCache, fragCache, vocabularies, batchSize};
  async function select(name = 'default', signal) {
    await getManifest(signal);
    const ids = configuration.plans.get(name)?.engines;
    if (!ids) throw new Error('Unsupported search plan');
    return Promise.all(ids.map(async id => {
      if (!instances.has(id)) {
        const {spec, load} = configuration.engines.get(id);
        const [module, tables] = await cancellable(signal, Promise.all([shared(load),
          manifest.analyzer === 'simple-1' ? null : shared(unicode)]));
        signal?.throwIfAborted();
        if (tables) module.installUnicode(tables.scan17);
        if (!instances.has(id)) instances.set(id, module.create(spec, context));
      }
      return instances.get(id);
    }));
  }

  async function rank(q, signal, name) {
    const engines = await select(name, signal);
    const lists = await Promise.all(engines.map(e => e.rank(q, signal)));
    signal?.throwIfAborted();
    const result = lists.length === 1 ? lists[0] : (await scorer()).combine(lists, configuration.plans.get(name ?? 'default'));
    return {manifest, ranked:result.ranked, plan:{engine:engines[0], result}};
  }
  function cards(root, rows, limit, signal, {engine, result}) {
    if (root !== manifest) throw new Error('Stale search manifest');
    return engine.cards(result.manifest, rows, limit, signal, result.plan);
  }
  async function query(q, limit, signal, name) {
    const result = await rank(q, signal, name);
    return cards(manifest, result.ranked, limit, signal, result.plan);
  }
  async function prefetch(q, signal, name) {
    const engines = await select(name, signal);
    await Promise.all(engines.map(e => e.prefetch(q, signal)));
  }
  return {query, rank, cards, prefetch, get analyser() { return manifest?.analyzer; },
    current: m => m === manifest, loadManifest:getManifest};
}

// Share code, never index state or the lifetime of the first caller.
const modules = new WeakMap();
async function cancellable(signal, pending) {
  if (!signal) return pending;
  signal.throwIfAborted();
  let abort;
  try {
    return await Promise.race([pending, new Promise((_,reject) => {
      abort = () => reject(signal.reason);
      signal.addEventListener('abort',abort);
    })]);
  } finally {
    signal.removeEventListener('abort',abort);
  }
}

function shared(load) {
  if (!modules.has(load)) modules.set(load, Promise.resolve().then(load).catch(error => {
    modules.delete(load);
    throw error;
  }));
  return modules.get(load);
}

function check(ok) {
  if (!ok) throw new Error('Unsupported or invalid search engine configuration');
}
function record(value) {
  return value && typeof value === 'object' && !Array.isArray(value);
}
function capabilities(data) {
  check(record(data));
  check(!('module' in data || 'script' in data || 'params' in data));
  for (const key of ['required','optional']) {
    if (!(key in data)) continue;
    const list = data[key];
    check(Array.isArray(list) && list.length <= 32 && list.every(identifier));
    if (key === 'required') check(list.length === 0);
  }
}
const identifier = id => typeof id === 'string' && /^[a-z][a-z0-9-]{0,63}$/.test(id);

function negotiate(data, registry) {
  capabilities(data);
  profile(data.analyzer);
  const engines = new Map(), plans = new Map();
  if (data.v === 1) {
    validateIndex(data);
    check(Object.hasOwn(registry,"bm25-v1") && typeof registry['bm25-v1'] === 'function');
    engines.set('main',{spec:{index:data},load:registry['bm25-v1']});
    plans.set('default',{engines:['main']});
  } else {
    check(data.v === 2 && record(data.engines) && record(data.plans));
    const entries = Object.entries(data.engines ?? {});
    check(entries.length && entries.length <= 16);
    let docs;
    for (const [id,spec] of entries) {
      capabilities(spec);
      check(identifier(id) && identifier(spec.type) && Object.hasOwn(registry,spec.type));
      const load = registry[spec.type];
      check(typeof load === 'function' && spec.ranking === load.ranking);
      const indexes = load.indexes(spec);
      for (const index of indexes) {
        validateIndex(index);
        check(index.analyzer === data.analyzer);
        docs ??= index.docs;
        // Every projection must refer to the same card for a given document.
        check(Object.keys(index.docs).length === Object.keys(docs).length &&
          Object.keys(docs).every(key => docs[key].frag === index.docs[key]?.frag));
      }
      engines.set(id,{spec,load});
    }
    const choices = Object.entries(data.plans ?? {});
    check(choices.length <= 32);
    for (const [name,plan] of choices) {
      check(record(plan));
      const ids = plan.engines;
      check(identifier(name) && Array.isArray(ids) && ids.length && ids.length <= engines.size &&
        ids.every(id => engines.has(id)) && new Set(ids).size === ids.length &&
        Object.keys(plan).every(key => ["engines","fusion","weights"].includes(key)));
      const {fusion,weights} = plan;
      if (ids.length===1 || fusion==="rrf-v1") {
        check(weights===undefined && (ids.length>1 || fusion===undefined));
      } else {
        check(["weighted-rrf-v1","max-v1","sum-v1"].includes(fusion) &&
          Array.isArray(weights) && weights.length===ids.length &&
          weights.every(w=>Number.isFinite(w) && w>0 && w<=100));
      }
      plans.set(name,plan);
    }
    check(plans.has('default'));
  }
  return {engines,plans};
}
