// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
// search.js — the browser reader for a colophon static search index. Dependency-free ES module.
//
// It mirrors the Go engine (the static search specification): it loads the manifest once, fetches only
// the shards a query's terms touch (decompressing them in-browser), scores BM25, and fetches
// fragments only for the results it shows. The analyse() function MUST stay byte-for-byte
// equivalent to Go's search.Analyse — the shared testdata/analyzer.json golden vectors guard that.

// Go lowercases each code point independently. Map uppercase sigma and dotted I
// before JS can choose a final sigma or insert a combining dot.
function simpleLower(text) {
  return text.replaceAll('Σ', 'σ').replaceAll('İ', 'i').toLowerCase();
}

// analyse tokenises text with the v1 "simple-1" rules: lowercase, then split on any run of
// non-(letter|number). Mirrors Go's strings.ToLower + FieldsFunc(unicode.IsLetter|IsNumber).
export function analyse(text) {
  return simpleLower(text).split(/[^\p{L}\p{N}]+/u).filter(Boolean);
}

// --- presentation helpers: query-aware highlighting + snippets over a result's text ---
// They return arrays of { text, mark } segments (not HTML), so a caller builds DOM with
// textContent and never injects markup. A token matches by the same prefix rule as search.

function queryTerms(q) {
  return [...new Set(analyse(q))];
}

// tokenSpans returns the analyser's tokens with their offsets: [{ term, start, end }] (term
// lowercased for matching; start/end index the original text for slicing).
function tokenSpans(text) {
  const spans = [];
  for (const m of text.matchAll(/[\p{L}\p{N}]+/gu)) {
    spans.push({ term: simpleLower(m[0]), start: m.index, end: m.index + m[0].length });
  }
  return spans;
}

function isMatch(token, terms) {
  for (const t of terms) if (token.startsWith(t)) return true; // prefix rule, as in search
  return false;
}

function segmentise(text, terms, from, to) {
  const parts = [];
  let cursor = from;
  for (const s of tokenSpans(text)) {
    if (s.end <= from || s.start >= to || !isMatch(s.term, terms)) continue;
    const st = Math.max(s.start, from);
    const en = Math.min(s.end, to);
    if (st > cursor) parts.push({ text: text.slice(cursor, st), mark: false });
    parts.push({ text: text.slice(st, en), mark: true });
    cursor = en;
  }
  if (cursor < to) parts.push({ text: text.slice(cursor, to), mark: false });
  return parts;
}

// highlight segments the whole text, marking tokens that match the query (use for titles).
export function highlight(text, query) {
  return segmentise(text, queryTerms(query), 0, text.length);
}

let graphemeSegmenter;

function snippetStrategy(value = 'first') {
  if (value === 'first' || value === 'coverage' || value === 'density') return value;
  throw new TypeError('snippetStrategy must be first, coverage or density');
}

function coverage(words, terms) {
  let count = 0;
  for (const term of terms) if (words.some(word => word.startsWith(term))) count++;
  return count;
}

// At each matching token the latest occurrence of each prefix gives the
// shortest span ending here that covers all the prefixes still in range.
function denseSpan(spans, terms, width, first) {
  const latest = new Map();
  let best = first, bestCount = 1, bestWidth = Infinity;
  for (const span of spans) {
    let matched = false;
    for (const term of terms) {
      if (span.term.startsWith(term)) {
        latest.set(term, span.start);
        matched = true;
      }
    }
    if (!matched) continue;
    let start = span.start, count = 0;
    for (const offset of latest.values()) {
      if (span.end - offset > width) continue;
      start = Math.min(start, offset);
      count++;
    }
    const size = span.end - start;
    if (count > bestCount || (count > 1 && count === bestCount && size < bestWidth)) {
      best = {start, end: span.end};
      bestCount = count;
      bestWidth = size;
    }
  }
  return best;
}

// Return highlighted segments, expanding the window to whole graphemes.
export function snippet(text, query, opts = {}) {
  const radius = opts.radius ?? 90;
  const max = opts.max ?? 200;
  const terms = queryTerms(query);
  const strategy = snippetStrategy(opts.snippetStrategy);
  const spans = tokenSpans(text);
  const first = spans.find(s => isMatch(s.term, terms));
  const width = Math.min(max, radius * 2);
  const anchor = first && strategy === 'density' && terms.length > 1 && terms.length <= 32
    ? denseSpan(spans, terms, width, first) : first;

  let from = 0;
  let to = Math.min(text.length, max);
  if (anchor) {
    const padding = anchor === first ? radius : Math.floor((width - (anchor.end - anchor.start)) / 2);
    from = Math.max(0, anchor.start - padding);
    to = Math.min(text.length, anchor.end + padding);
    if (from > 0) {
      const sp = text.indexOf(' ', from);
      if (sp >= 0 && sp < anchor.start) from = sp + 1; // don't start mid-word
    }
  }
  if (to < text.length) {
    const sp = text.lastIndexOf(' ', to);
    // The last space can precede the match when a long URL or code follows it.
    if (sp > from && (!anchor || sp >= anchor.end)) to = sp;
  }

  // Window sizes are UTF-16 offsets. Expand a cut through a grapheme so a
  // combining mark or part of an emoji cannot be stranded at either edge.
  if (from > 0 || to < text.length) {
    if (typeof Intl.Segmenter === 'function') {
      graphemeSegmenter ??= new Intl.Segmenter();
      const segments = graphemeSegmenter.segment(text);
      if (from > 0 && from < text.length) from = segments.containing(from).index;
      if (to > 0 && to < text.length) {
        const last = segments.containing(to - 1);
        to = last.index + last.segment.length;
      }
    } else {
      // Older readers can still keep surrogate pairs intact.
      if (text.codePointAt(from - 1) > 0xffff) from--;
      if (text.codePointAt(to - 1) > 0xffff) to++;
    }
  }
  const parts = segmentise(text, terms, from, to);
  if (from > 0) parts.unshift({ text: '… ', mark: false });
  if (to < text.length) parts.push({ text: ' …', mark: false });
  return parts;
}

// countMatches counts the tokens in text that match the query (occurrence count for a result).
export function countMatches(text, query) {
  const terms = queryTerms(query);
  let n = 0;
  for (const s of tokenSpans(text)) if (isMatch(s.term, terms)) n++;
  return n;
}

// --- fuzzy helpers: mirror Go's trigram.go exactly (SPEC §10), shared by query + tests ---

// Go sorts UTF-8 strings in code point order. UTF-16 sorts supplementary
// characters before U+E000 through U+FFFF, which can change tied rankings.
function compareCodePoints(a, b) {
  for (let i = 0; i < a.length && i < b.length;) {
    const cp = a.codePointAt(i);
    const diff = cp - b.codePointAt(i);
    if (diff) return diff;
    i += cp > 0xffff ? 2 : 1;
  }
  return a.length - b.length;
}

const TRIGRAM_PAD = '$';

// trigrams returns a term's de-duplicated, sorted character trigrams over the padded term ($t$),
// by code point. Mirrors Go trigrams().
export function trigrams(term) {
  const r = [TRIGRAM_PAD, ...term, TRIGRAM_PAD];
  const seen = new Set();
  const out = [];
  for (let i = 0; i + 3 <= r.length; i++) {
    const g = r.slice(i, i + 3).join('');
    if (!seen.has(g)) {
      seen.add(g);
      out.push(g);
    }
  }
  out.sort(compareCodePoints);
  return out;
}

// levenshtein is the rune-wise edit distance. Mirrors Go levenshtein().
export function levenshtein(a, b) {
  const ra = [...a];
  const rb = [...b];
  let prev = Array.from({ length: rb.length + 1 }, (_, j) => j);
  let cur = new Array(rb.length + 1);
  for (let i = 1; i <= ra.length; i++) {
    cur[0] = i;
    for (let j = 1; j <= rb.length; j++) {
      const cost = ra[i - 1] === rb[j - 1] ? 0 : 1;
      cur[j] = Math.min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + cost);
    }
    [prev, cur] = [cur, prev];
  }
  return prev[rb.length];
}

// prefixLevenshtein is the minimum edit distance from a to any prefix of b (the min of the final
// DP row), so a short typo reaches a longer term via its start. Mirrors Go prefixLevenshtein().
export function prefixLevenshtein(a, b) {
  const ra = [...a];
  const rb = [...b];
  let prev = Array.from({ length: rb.length + 1 }, (_, j) => j);
  let cur = new Array(rb.length + 1);
  for (let i = 1; i <= ra.length; i++) {
    cur[0] = i;
    for (let j = 1; j <= rb.length; j++) {
      const cost = ra[i - 1] === rb[j - 1] ? 0 : 1;
      cur[j] = Math.min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + cost);
    }
    [prev, cur] = [cur, prev];
  }
  return Math.min(...prev);
}

// maxEditDist scales the fuzzy budget to token length. Mirrors Go maxEditDist().
export function maxEditDist(term) {
  return [...term].length <= 4 ? 1 : 2;
}

// A manifest can live in an object store while its links belong to a separate public site.
function httpURL(value, base) {
  if (typeof value !== 'string' || !value || value.trim() !== value || /[\u0000-\u001f\u007f\\]/u.test(value)) {
    throw new TypeError('Invalid search URL');
  }
  const url = new URL(value, base);
  if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password) {
    throw new TypeError('Search URLs require HTTP(S) without credentials');
  }
  return url;
}

function resourceURL(directory, file) {
  if (typeof file !== 'string' || !file || /[?#:\\]/u.test(file)) {
    throw new TypeError('Invalid search index resource path');
  }
  // A CDN may decode segments before normalising its path. Reject encoded separators,
  // traversal, and double encoding in addition to checking the resolved origin and path.
  for (const part of file.split('/')) {
    if (part === '.') continue;
    const decoded = decodeURIComponent(part);
    if (!decoded || decoded === '.' || decoded === '..' || /[%/\\\u0000-\u001f\u007f]/u.test(decoded)) {
      throw new TypeError('Invalid search index resource segment');
    }
  }
  const url = new URL(file, directory);
  if (url.origin !== directory.origin || !url.pathname.startsWith(directory.pathname)) {
    throw new TypeError('Search index resource is outside the manifest directory');
  }
  return url.href;
}

function resultURL(value, site) {
  try {
    const url = httpURL(value, site);
    if (url.origin === site.origin) return url.href;
  } catch { /* Discard this fragment and keep other results searchable. */ }
  return null;
}

// The deadline includes the manifest, all shards and all result fragments for one query.
function withDeadline(run, ms) {
  const controller = new AbortController();
  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => {
      const error = new Error('Search index request timed out');
      controller.abort(error);
      reject(error);
    }, ms);
  });
  return Promise.race([deadline, run(controller.signal)]).finally(() => clearTimeout(timer));
}

// Remote shards are compressed on disk. Limit the expanded JSON bytes before parsing, so
// manifest and fragment responses and decompressed shards have the same memory bound.
async function readRemoteJSON(body, ceiling = 32 * 1024 * 1024) {
  let bytes = 0;
  const bounded = body.pipeThrough(new TransformStream({
    transform(chunk, controller) {
      bytes += chunk.byteLength;
      if (bytes > ceiling) throw new RangeError('Search index resource exceeds byte limit');
      controller.enqueue(chunk);
    },
  }));
  return new Response(bounded).json();
}

async function requestRemote(fetch, url, signal) {
  const response = await fetch(url, {
    credentials: 'omit', redirect: 'error', referrerPolicy: 'no-referrer', signal,
  });
  if (!response.ok || response.redirected) throw new Error('Search index request failed');
  return response;
}

const prepare = Symbol("prepare");

// A discovered site supplies data only. The application owns all executable readers.
export function createReader(opts) {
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
  let index = discovery ? null : openIndex(opts, remote, fetch, strategy);
  async function resolve(signal) {
    if (index) return index;
    const response = await requestRemote(fetch, new URL('search-index.json', discovery).href, signal);
    const descriptor = await readRemoteJSON(response.body);
    const site = httpURL(opts.siteURL ?? (descriptor.site_url || discovery.href));
    if (!opts.siteURL && site.origin !== discovery.origin) {
      throw new TypeError('Discovered result site must share the configured origin');
    }
    const manifest = httpURL(descriptor.url, discovery);
    index ??= openIndex({siteURL: site.href, timeoutMs: timeout}, manifest, fetch, strategy);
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
        if (current === index) index = discovery ? null : openIndex(opts, remote, fetch, strategy);
        throw error;
      }
    }, budget);
  }
  // Expose only IDs and scores. The reader owns the corresponding manifest.
  const revisions = new WeakMap();
  return {
    rank: (q, limit = 10, {signal} = {}) => run(async (current, token) => {
      const {manifest, ranked, terms} = await current.rank(q, token);
      const revision = {manifest, terms};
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
      return run((current, token) => current.cards(revision.manifest, rows, 0, token, revision.terms), signal);
    },
    // Charge this source for ranking and refills, excluding time waiting for other sites.
    async [prepare](q, limit, {signal} = {}) {
      const start = performance.now();
      const {manifest, ranked, terms} = await run((current, token) => current.rank(q, token), signal);
      let budget = timeout - (performance.now() - start);
      return {
        length: ranked.length,
        hit: i => ({id: ranked[i][0]}),
        async read(indices) {
          const start = performance.now();
          const cards = await run((current, token) =>
            current.cards(manifest, indices.map(i => ranked[i]), 0, token, terms), signal, budget);
          budget -= performance.now() - start;
          return cards;
        },
      };
    },
    query: (q, limit = 10, {signal} = {}) => run((current, token) => current.query(q, limit, token), signal),
    loadManifest: () => run((current, signal) => current.loadManifest(signal)),
    snippet: (text, query, options) => snippet(text, query, {...options, snippetStrategy: strategy}),
    analyse,
  };
}

function openIndex(opts, remote, fetch, strategy) {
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
      if (data.v !== 1 || data.analyzer !== 'simple-1') throw new Error('Unsupported search index format');
      // The Go writer serialises an empty shard slice as null.
      if (data.shards === null) data.shards = [];
      if (!Array.isArray(data.shards) || !data.docs || !data.bm25) throw new Error('Invalid search index manifest');
      manifest ??= data;
    }
    return manifest;
  }

  function shardFor(shards, term) {
    const first = term.codePointAt(0);
    return shards.find(s => first >= s.lo.codePointAt(0) && first <= s.hi.codePointAt(0));
  }

  // fuzzyCandidates returns index terms within the edit-distance budget of a query token, gathered
  // from the trigram shards — the same set the Go engine derives in-memory, so results match.
  async function fuzzyCandidates(m, qt, signal) {
    const cand = new Set();
    const groups = new Map();
    for (const g of trigrams(qt)) {
      const sh = shardFor(m.trigrams, g);
      if (!sh) continue;
      if (!groups.has(sh.file)) groups.set(sh.file, []);
      groups.get(sh.file).push(g);
    }
    const files = [...groups.keys()];
    for (let i = 0; i < files.length; i += batchSize) {
      const chunk = files.slice(i, i + batchSize);
      const data = await Promise.all(chunk.map(file => loadShard(file, signal)));
      for (const [j, file] of chunk.entries()) {
        for (const g of groups.get(file)) {
          for (const t of data[j][g] || []) cand.add(t);
        }
      }
    }
    const budget = maxEditDist(qt);
    const out = [];
    for (const t of cand) if (prefixLevenshtein(qt, t) <= budget) out.push(t);
    return out;
  }

  // A term's first code point determines its postings file before scoring.
  // Deduplicate within the query even when the caller supplies its own signal.
  async function loadPostings(m, terms, signal) {
    const files = new Set();
    for (const term of terms) {
      const shard = shardFor(m.shards, term);
      if (shard && !shardCache.has(shard.file)) files.add(shard.file);
    }
    const pendingFiles = [...files];
    for (let i = 0; i < pendingFiles.length; i += batchSize) {
      const group = pendingFiles.slice(i, i + batchSize);
      await Promise.all(group.map(file => loadShard(file, signal)));
    }
  }

  function loadShard(file, signal) {
    signal?.throwIfAborted();
    if (shardCache.has(file)) return shardCache.get(file);
    return once('shard:' + file, signal, () => readShard(file, signal));
  }

  async function readShard(file, signal) {
    const res = await request(remote ? resourceURL(base, file) : base + file, signal);
    // Shards are gzipped at rest; decompress in-browser so no server Content-Encoding is needed.
    const stream = res.body.pipeThrough(new DecompressionStream('gzip'));
    const data = remote ? await readRemoteJSON(stream) : await new Response(stream).json();
    shardCache.set(file, data);
    return data;
  }

  function loadFragment(file, signal) {
    signal?.throwIfAborted();
    if (fragCache.has(file)) return fragCache.get(file);
    return once('frag:' + file, signal, () => readFragment(file, signal));
  }

  async function readFragment(file, signal) {
    const res = await request(remote ? resourceURL(base, file) : base + file, signal);
    const data = remote ? await readRemoteJSON(res.body) : await res.json();
    if (remote && (typeof data.title !== 'string' || typeof data.excerpt !== 'string' ||
        (data.text != null && typeof data.text !== 'string'))) throw new Error('Invalid search fragment');
    fragCache.set(file, data);
    return data;
  }

  async function rank(q, signal) {
    const m = await getManifest(signal);
    const terms = [...new Set(analyse(q))];
    const N = m.docCount;
    const { k1, b } = m.bm25;
    const avgdl = m.avgdl;

    // Prefix matching: each query term matches every index term that begins with it (so "wiki"
    // finds "wikilinks"). All prefixes of a query term share its first character, hence its shard,
    // so one shard fetch per query term covers the expansion. Score the union of matched terms once
    // each, in sorted order — identical to the Go engine.
    const matched = new Map(); // index term → postings
    await loadPostings(m, terms, signal);
    for (const term of terms) {
      const s = shardFor(m.shards, term);
      let hit = false;
      if (s) {
        const shard = shardCache.get(s.file);
        // UTF-16 ordering is consistent for lower bound and startsWith.
        // Score accumulation and final tie-breaking still use code point order.
        let list = vocabularies.get(shard);
        if (!list) {
          list = Object.keys(shard).sort();
          vocabularies.set(shard, list);
        }
        let low = 0, high = list.length;
        while (low < high) {
          const mid = (low + high) >>> 1;
          if (list[mid] < term) low = mid + 1;
          else high = mid;
        }
        for (let i = low; i < list.length && list[i].startsWith(term); i++) {
          matched.set(list[i], shard[list[i]]);
          hit = true;
        }
      }
      // Fuzzy fallback: only when the token had no exact/prefix match and the index has trigrams.
      if (!hit && m.trigrams && m.trigrams.length) {
        const candidates = await fuzzyCandidates(m, term, signal);
        await loadPostings(m, candidates, signal);
        for (const cand of candidates) {
          const cs = shardFor(m.shards, cand);
          if (!cs) continue;
          const cshard = shardCache.get(cs.file);
          if (cshard[cand]) matched.set(cand, cshard[cand]);
        }
      }
    }

    const scores = new Map();
    for (const term of [...matched.keys()].sort(compareCodePoints)) {
      const postings = matched.get(term);
      const df = postings.length;
      const idf = Math.log(1 + (N - df + 0.5) / (df + 0.5));
      for (const [docId, tf] of postings) {
        const dl = m.docs[docId].len;
        const denom = tf + k1 * (1 - b + (b * dl) / avgdl);
        scores.set(docId, (scores.get(docId) || 0) + (idf * (tf * (k1 + 1))) / denom);
      }
    }

    const ranked = [...scores.entries()].sort(
      (a, b) => b[1] - a[1] || compareCodePoints(a[0], b[0])
    );

    return {manifest: m, ranked, terms};
  }

  // Optional passage files never participate in scoring. Read one directory
  // and at most one matching text, only after validating the card URL.
  const passageCache = new Map();
  async function passageFile(file, signal, ceiling) {
    if (typeof file !== 'string' || !/^passage\/[a-f0-9]{16,64}\.json$/u.test(file)) {
      throw new Error('Invalid passage path');
    }
    if (passageCache.has(file)) return passageCache.get(file);
    const res = await request(remote ? resourceURL(base, file) : base + file, signal);
    const data = await readRemoteJSON(res.body, ceiling);
    signal.throwIfAborted();
    if (passageCache.size >= 16) passageCache.delete(passageCache.keys().next().value);
    passageCache.set(file, data);
    return data;
  }

  async function preview(frag, terms, signal) {
    const fallback = frag.text ?? null;
    if (!frag.passages || !terms.length || terms.length > 32) return fallback;
    const words = analyse(fallback || frag.excerpt || '');
    if (strategy === 'first' && words.some(word => isMatch(word, terms))) return fallback;
    const baseline = strategy === 'first' ? 0 : coverage(words, terms);
    if (baseline === terms.length) return fallback;
    try {
      return await withDeadline(async deadline => {
        const token = signal ? AbortSignal.any([signal, deadline]) : deadline;
        const directory = await passageFile(frag.passages, token, 8 << 20);
        if (!Array.isArray(directory) || directory.length > 1024) return fallback;
        let best, score = baseline;
        for (const entry of directory) {
          if (!Array.isArray(entry.terms) || entry.terms.length > 1500) return fallback;
          const matches = coverage(entry.terms, terms);
          if (matches > score) {
            best = entry;
            score = matches;
            if (score === terms.length) break;
          }
        }
        if (!best) return fallback;
        const text = await passageFile(best.file, token, 16384);
        return typeof text === 'string' && text.length <= 3000 &&
          coverage(analyse(text), terms) > baseline ? text : fallback;
      }, Math.min(750, (opts.timeoutMs ?? 5000) / 2));
    } catch {
      signal?.throwIfAborted();
      return fallback;
    }
  }

  async function cards(m, ranked, limit, signal, terms) {
    if (m !== manifest) throw new Error('Stale search manifest');
    const results = [];
    // Preserve rank order and refill the window if a remote URL is rejected.
    for (let i = 0; i < ranked.length;) {
      const remaining = limit > 0 ? Math.ceil(limit) - results.length : batchSize;
      if (remaining <= 0) break;
      const group = ranked.slice(i, i + Math.min(batchSize, remaining));
      i += group.length;
      const fragments = await Promise.all(group.map(([id]) => loadFragment(m.docs[id].frag, signal)));
      const selected = await Promise.all(group.map(async ([docId, score], j) => {
        const frag = fragments[j];
        const url = remote ? resultURL(frag.url, site) : frag.url;
        if (remote && !url) return null;
        return {
          id: docId,
          url,
          title: frag.title,
          excerpt: frag.excerpt,
          text: await preview(frag, terms, signal),
          meta: frag.meta || {},
          score,
        };
      }));
      for (const card of selected) if (card) results.push(card);
    }
    signal?.throwIfAborted();
    if (m !== manifest) throw new Error('Stale search manifest');
    return results;
  }

  async function query(q, limit, signal) {
    const {manifest: m, ranked, terms} = await rank(q, signal);
    return cards(m, ranked, limit, signal, terms);
  }
  return {query, rank, cards, current: m => m === manifest, loadManifest: getManifest};
}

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
