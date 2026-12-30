// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
import {profile, snippetStrategy, httpURL, requestRemote, readRemoteJSON, withDeadline} from './common.js';
// Observers see counts and categories only. A failed observer cannot fail a search.
function observer(hooks) {
  return (name, event) => {
    try { hooks?.[name]?.(event)?.catch?.(() => {}); }
    catch { /* Ignore synchronous observer errors too. */ }
  };
}

async function observed(notify, signal, operation) {
  const start = performance.now();
  notify('onQueryStart', {});
  let count = 0, status = 'error';
  try {
    const value = await operation();
    count = (value.results ?? value).length;
    status = 'success';
    return value;
  } catch (error) {
    if (signal?.aborted || error?.name === 'AbortError') status = 'aborted';
    throw error;
  } finally {
    notify('onQueryEnd', {status, count, durationMs:performance.now()-start});
  }
}

// Fuse ranked candidates from two readers of the same corpus using reciprocal rank fusion.
export function hybridReader(scorer, {lexical, semantic, hooks}) {
  const notify = observer(hooks);
  const readers = [lexical, semantic];
  if (readers.some(reader => typeof reader?.query !== 'function')) {
    throw new TypeError('Invalid hybrid readers');
  }
  async function query(q, limit, options) {
    return observed(notify, options?.signal, async () => (await scorer()).hybrid(prepare, readers, q, limit, options));
  }
  return {query};
}

// BM25 scores reflect a single corpus. Merge by ordinal rank within each source, with
// configured source order breaking ties, and preserve source-local document identities.
export function multiReader(scorer, sources, {hooks} = {}) {
  const notify = observer(hooks);
  const names = new Set();
  const sites = sources.map(({name, reader}) => {
    if (typeof name !== 'string' || !name.trim() || names.has(name) || typeof reader?.query !== 'function') {
      throw new TypeError('Invalid or duplicate source name or reader');
    }
    names.add(name);
    return {name, reader};
  });

  function queryWithStatus(q, limit, options) {
    return observed(notify, options?.signal, async () => {
      const value = await (await scorer()).federate(prepare, sites, q, limit, options);
      for (const source of value.unavailable) notify('onSourceError', {source});
      return value;
    });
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
    throw new TypeError('Invalid discovery options');
  }
  if (discovery && !discovery.pathname.endsWith('/')) discovery.pathname += '/';
  const remote = opts.url === undefined ? null : httpURL(opts.url);
  const timeout = opts.timeoutMs ?? 5000;
  if ((remote || discovery) && (!Number.isInteger(timeout) || timeout <= 0 || timeout > 2147483647)) {
    throw new RangeError('Invalid timeoutMs');
  }
  const notify = observer(opts.hooks);
  let lifetime = new AbortController();
  const open = (url, siteURL = opts.siteURL) =>
    openIndex({...opts, siteURL}, url, fetch, strategy, registry, unicode, scorer, notify, lifetime.signal);
  let index = discovery ? null : open(remote);
  function clearCache(dispose = false) {
    if (!lifetime) throw new Error('Reader disposed');
    const old = lifetime;
    lifetime = dispose ? null : new AbortController();
    index = dispose || discovery ? null : open(remote);
    revisions = new WeakMap();
    old.abort();
  }
  async function resolve(signal) {
    if (index) return index;
    const response = await requestRemote(fetch, new URL('search-index.json', discovery).href, signal);
    const descriptor = await readRemoteJSON(response.body);
    const site = httpURL(opts.siteURL ?? (descriptor.site_url || discovery.href));
    if (!opts.siteURL && site.origin !== discovery.origin) {
      throw new TypeError('Cross-origin discovery site');
    }
    const manifest = httpURL(descriptor.url, discovery);
    signal.throwIfAborted();
    index ??= open(manifest, site.href);
    return index;
  }
  async function run(operation, external, budget = timeout) {
    if (!lifetime) throw new Error('Reader disposed');
    const generation = lifetime.signal;
    external = external ? AbortSignal.any([generation,external]) : generation;
    external.throwIfAborted();
    if (!remote && !discovery) {
      const result = await operation(index, external);
      external.throwIfAborted();
      return result;
    }
    if (budget <= 0) throw new Error("Search index request timed out");
    return withDeadline(async deadline => {
      const signal = AbortSignal.any([deadline, external]);
      const current = await resolve(signal);
      try {
        const result = await operation(current, signal);
        signal.throwIfAborted();
        return result;
      } catch (error) {
        if (external.aborted) throw error;
        // Allow moved deployments and transient failures to recover on the next query.
        if (current === index) index = discovery ? null : open(remote);
        throw error;
      }
    }, budget);
  }
  // Expose only IDs and scores. The reader owns the corresponding manifest.
  let revisions = new WeakMap();
  return {
    clearCache: () => clearCache(),
    dispose() { if (lifetime) clearCache(true); },
    async refresh() {
      clearCache();
      return run((current, signal) => current.loadManifest(signal));
    },
    describe: () => run((current, signal) => current.describe(signal)),
    rank: (q, limit = 10, {signal, plan: name = opts.plan, equality} = {}) => run(async (current, token) => {
      const {manifest, ranked, plan} = await current.rank(q, token, name, equality);
      const revision = {manifest, plan};
      return ranked.slice(0, limit > 0 ? limit : undefined).map(([id, score]) => {
        const hit = Object.freeze({id, score});
        revisions.set(hit, revision);
        return hit;
      });
    }, signal),
    async hydrate(hits, {signal} = {}) {
      if (!lifetime) throw new Error('Reader disposed');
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
    async [prepare](q, limit, {signal, plan: name = opts.plan, equality} = {}) {
      const start = performance.now();
      const {manifest, ranked, plan} = await run((current, token) => current.rank(q, token, name, equality), signal);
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
    query: (q, limit = 10, {signal, plan: name = opts.plan, equality} = {}) => observed(notify, signal, () => run((current, token) => current.query(q, limit, token, name, equality), signal)),
    prefetch: (q, {signal, plan: name = opts.plan} = {}) => run((current, token) => current.prefetch(q, token, name), signal),
    loadManifest: () => run((current, signal) => current.loadManifest(signal)),
    ...helpers?.(() => index?.analyser, strategy),
  };
}

function openIndex(opts, remote, fetch, strategy, registry, unicode, scorer, notify, lifetime) {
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
    if (signal && signal !== lifetime) return read();
    if (!pending.has(key)) pending.set(key, read().finally(() => pending.delete(key)));
    return pending.get(key);
  }

  const fragCache = new Map();
  let manifest = null;

  async function request(url, signal) {
    if (remote) return requestRemote(fetch, url, signal);
    const res = await fetch(url, signal ? {signal} : undefined);
    if (res.ok === false) throw new Error('Search index request failed');
    return res;
  }

  function getManifest(signal) {
    if (manifest) {
      notify('onCacheHit', {kind:'manifest'});
      return manifest;
    }
    return once('manifest', signal, () => readManifest(signal));
  }

  async function readManifest(signal) {
    if (!manifest) {
      const res = await request(manifestURL, signal);
      const data = remote ? await readRemoteJSON(res.body) : await res.json();
      const config = negotiate([3,4,5].includes(data.v) ? (await scorer()).compact(data,layouts,capabilities) : data, registry, layouts);
      if (data.v !== 1 && 'equality' in data) config.predicate = (await scorer()).compileEquality(data, config.docs);
      if (!manifest) {
        configuration = config;
        manifest = data;
        notify('onLoad', {kind:'manifest'});
      }
    }
    return manifest;
  }

  let configuration;
  const instances = new Map();
  const layouts = new WeakMap();
  const context = {layouts,notify, opts, base, remote, site, request, strategy, once, shardCache, fragCache, vocabularies};
  async function select(name = 'default', signal) {
    await getManifest(signal);
    const ids = configuration.plans.get(name)?.engines;
    if (!ids) throw new Error('Unsupported search plan');
    return Promise.all(ids.map(async id => {
      if (instances.has(id)) notify('onCacheHit', {kind:'engine',engine:id});
      else {
        const {spec, load} = configuration.engines.get(id);
        const [module, tables] = await cancellable(signal, Promise.all([shared(load),
          ['simple-1','identifier-1'].includes(configuration.analyzer) ? null : shared(unicode)]));
        signal?.throwIfAborted();
        if (tables) module.installUnicode(tables.scan17);
        if (!instances.has(id)) {
          instances.set(id, module.create(spec, context));
          notify('onLoad',{kind:'engine',engine:id});
        }
      }
      return instances.get(id);
    }));
  }

  function dispatch(engines, method, q, signal, accepts) {
    const analysis = new Map();
    return Promise.all(engines.map(engine => engine[method](q, signal, analysis, accepts)));
  }
  async function rank(q, signal, name = 'default', equality) {
    const engines = await select(name, signal);
    if (equality !== undefined) check(configuration.predicate && engines.every(e => e.equality));
    const accepts = equality === undefined ? null : configuration.predicate(equality);
    const lists = await dispatch(engines, 'rank', q, signal, accepts);
    signal?.throwIfAborted();
    const result = lists.length === 1 ? lists[0] : (await scorer()).combine(lists, configuration.plans.get(name ?? 'default'));
    const info = opts.filter || opts.rerank || opts.transform ? Object.freeze({query:q,plan:name}) : null;
    const ranked = opts.filter || opts.rerank
      ? (await scorer()).selectRows(result.ranked, opts, info) : result.ranked;
    return {manifest, ranked, plan:{engine:engines[0], result, info}};
  }
  async function cards(root, rows, limit, signal, {engine, result, info}) {
    if (root !== manifest) throw new Error('Stale search manifest');
    const hits = await engine.cards(result.manifest, rows, limit, signal, result.plan);
    return opts.transform ? (await scorer()).transformCards(hits, opts.transform, info) : hits;
  }
  async function query(q, limit, signal, name, equality) {
    const result = await rank(q, signal, name, equality);
    return cards(manifest, result.ranked, limit, signal, result.plan);
  }
  async function prefetch(q, signal, name) {
    const engines = await select(name, signal);
    await dispatch(engines, 'prefetch', q, signal);
  }
  async function describe(signal) {
    const m = await getManifest(signal);
    return structuredClone({
      equality:Object.keys(m.equality ?? {}),
      version:m.v, analyser:m.analyzer, plan:opts.plan ?? 'default',
      plans:m.plans ?? Object.fromEntries(configuration.plans),
      engines:Object.fromEntries([...configuration.engines].map(([name,{spec}]) => [name,{
        type:m.engines?.[name]?.type ?? 'bm25-v1', ranking:m.engines?.[name]?.ranking ?? 'bm25-v1',
        required:spec.required ?? [], optional:spec.optional ?? [],
      }])),
      required:m.required ?? [], optional:m.optional ?? [],
    });
  }
  return {describe, query, rank, cards, prefetch, get analyser() { return configuration?.analyzer; },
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

function negotiate(data, registry, layouts) {
  let docs;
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
    const entries = Object.entries(data.engines);
    check(entries.length && entries.length <= 16);
    for (const [id,spec] of entries) {
      capabilities(spec);
      check(identifier(id) && identifier(spec.type) && Object.hasOwn(registry,spec.type));
      const load = registry[spec.type];
      check(typeof load === "function");
      const indexes = load.indexes(spec);
      check(spec.ranking === load.ranking ||
        (load.compactRanking && spec.ranking === load.compactRanking && layouts.has(indexes[0])));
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
    const choices = Object.entries(data.plans);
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
  return {engines,plans,docs,analyzer:data.analyzer};
}
