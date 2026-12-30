import {walk,matchPages,checkedBody,newCandidate} from './pages.js';
export {compact} from './compact.js';
// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
import {profile, snippetStrategy, httpURL, withDeadline, readRemoteJSON} from './common.js';
import {compareCodePoints} from './composition.js';
export {hybrid,federate} from './sources.js';
export {selectRows,transformCards} from './extensions.js';
export {compose,combine,compareCodePoints} from './composition.js';
function resourceURL(directory, file) {
  if (typeof file !== 'string' || !file || /[?#:\\]/u.test(file)) {
    throw new TypeError('Invalid search index resource path');
  }
  // A CDN may decode segments before normalising its path. Reject encoded separators,
  // traversal, and double encoding in addition to checking the resolved origin and path.
  for (const part of file.split('/')) {
    if (part === '.') continue;
    const decoded = decodeURIComponent(part);
    // oxlint-disable-next-line no-control-regex -- Reject encoded control bytes in paths.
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

let scan;
export function installUnicode(fn) { scan = fn; }
function scan17(text,id,spans) {
  if (!scan) throw new Error('Load text tools with a Unicode analyser first');
  return scan(text,profile(id),spans);
}
// Go lowercases each code point independently. Map uppercase sigma and dotted I
// before JS can choose a final sigma or insert a combining dot.
function simpleLower(text) {
  return text.replaceAll('Σ', 'σ').replaceAll('İ', 'i').toLowerCase();
}

// The default preserves the original Go lowercase and letter/number rules.
function legacyProfile(id) {
  if (id === 'identifier') return 'identifier-1';
  return id === 'simple' ? 'simple-1' : id === 'unicode' ? 'simple-2' :
    id === 'unicode-full' ? 'simple-2-full' : id;
}

export function analyse(text, id = 'simple-1') {
  id = legacyProfile(id);
  if (id === 'identifier-1') return tokenSpans(text, id).map(s => s.term);
  if (id !== 'simple-1') return scan17(text, id, false);
  return simpleLower(text).split(/[^\p{L}\p{N}]+/u).filter(Boolean);
}

// --- presentation helpers: query-aware highlighting + snippets over a result's text ---
// They return arrays of { text, mark } segments (not HTML), so a caller builds DOM with
// textContent and never injects markup. A token matches by the same prefix rule as search.

function queryTerms(q, id) {
  return [...new Set(analyse(q, id))];
}

// A card's match context keeps one group per distinct query term. Strings
// are prefixes. Arrays contain the exact indexed spellings accepted by ranking.
const spellings = new WeakMap();
function matchesTerm(word, term) {
  if (typeof term === 'string') return word.startsWith(term);
  // Avoid scanning a large group for every word in a passage directory.
  // Only cache immutable groups created by the reader.
  if (term.length <= 8 || !Object.isFrozen(term)) return term.includes(word);
  if (!spellings.has(term)) spellings.set(term, new Set(term));
  return spellings.get(term).has(word);
}

// tokenSpans returns the analyser's tokens with their offsets: [{ term, start, end }] (term
// lowercased for matching; start/end index the original text for slicing).
function tokenSpans(text, id = 'simple-1') {
  id = legacyProfile(id);
  if (id === 'identifier-1') {
    // Split before folding so acronym boundaries and original UTF-16 spans survive.
    const spans = [];
    for (const word of text.matchAll(/[\p{L}\p{N}]+/gu)) {
      let start = word.index;
      for (const part of word[0].split(/(?<=[\p{Lowercase}\p{N}])(?=\p{Uppercase})|(?<=\p{Uppercase})(?=\p{Uppercase}\p{Lowercase})/u)) {
        spans.push({term:simpleLower(part), start, end:start+part.length});
        start += part.length;
      }
    }
    return spans;
  }
  if (id !== 'simple-1') return scan17(text, id, true);
  const spans = [];
  for (const m of text.matchAll(/[\p{L}\p{N}]+/gu)) {
    spans.push({ term: simpleLower(m[0]), start: m.index, end: m.index + m[0].length });
  }
  return spans;
}

function isMatch(token, terms) {
  for (const t of terms) if (matchesTerm(token, t)) return true;
  return false;
}

function segmentise(text, terms, from, to, spans) {
  const parts = [];
  let cursor = from;
  for (const s of spans) {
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

// Offsets refer to the original UTF-16 string, even when folding changes length.
export function matchRanges(text, query, id) {
  const terms = query.terms ?? queryTerms(query, id);
  return tokenSpans(text, query.analyser ?? id).filter(span => isMatch(span.term, terms));
}

export function matchedTerms(text, query, id) {
  return [...new Set(matchRanges(text, query, id).map(span => span.term))];
}

export function textTools({analyser = 'simple-1'} = {}) {
  analyser = legacyProfile(analyser);
  profile(analyser);
  const bind = fn => (text, query, id = analyser) => fn(text, query, id);
  return {
    analyse: (text, id = analyser) => analyse(text, id),
    highlight: bind(highlight), countMatches: bind(countMatches),
    matchRanges: bind(matchRanges), matchedTerms: bind(matchedTerms),
    snippet: (text, query, options) => snippet(text, query, {analyser, ...options}),
  };
}

// highlight segments the whole text, marking tokens that match the query (use for titles).
export function highlight(text, query, id) {
  const terms = query.terms ?? queryTerms(query, id);
  return segmentise(text, terms, 0, text.length, tokenSpans(text, query.analyser ?? id));
}

let graphemeSegmenter;

function coverage(words, terms) {
  let count = 0;
  for (const term of terms) if (words.some(word => matchesTerm(word, term))) count++;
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
      if (matchesTerm(span.term, term)) {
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
  const terms = query.terms ?? queryTerms(query, opts.analyser);
  const strategy = snippetStrategy(opts.snippetStrategy);
  const spans = tokenSpans(text, query.analyser ?? opts.analyser);
  const first = spans.find(s => isMatch(s.term, terms));
  const width = Math.min(max, radius * 2);
  let anchor = first && strategy === 'density' && terms.length > 1 && terms.length <= 32
    ? denseSpan(spans, terms, width, first) : first;

  if (first && typeof strategy === 'function') {
    const matches = spans.filter(span => isMatch(span.term, terms));
    const choice = strategy(matches.map(span => ({...span})), text);
    if (!Number.isInteger(choice) || !matches[choice]) throw new RangeError('Invalid snippet match index');
    anchor = matches[choice];
  }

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
  const parts = segmentise(text, terms, from, to, spans);
  if (from > 0) parts.unshift({ text: '… ', mark: false });
  if (to < text.length) parts.push({ text: ' …', mark: false });
  return parts;
}

// countMatches counts the tokens in text that match the query (occurrence count for a result).
export function countMatches(text, query, id) {
  const terms = query.terms ?? queryTerms(query, id);
  let n = 0;
  for (const s of tokenSpans(text, query.analyser ?? id)) if (isMatch(s.term, terms)) n++;
  return n;
}

// --- fuzzy helpers: mirror Go's trigram.go exactly (SPEC §10), shared by query + tests ---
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
  // oxlint-disable-next-line unicorn/no-new-array -- Allocate a scratch row without initializing cells.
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
  // oxlint-disable-next-line unicorn/no-new-array -- Allocate a scratch row without initializing cells.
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


export function open(manifest, context) {
  const {opts, base, remote, site, request, strategy, once, shardCache, fragCache, vocabularies} = context;
  const getManifest = () => manifest;
  const info = context.layouts.get(manifest);
  const pages = info?.pages;
  const layout = pages ? null : info;
  // A shard may serve several projections with different document lengths.
  // Only reuse validation within this projection and reader generation.
  const checked = new WeakSet();
  function validatePostings(postings, lengths) {
    if (checked.has(postings)) return;
    if (!Array.isArray(postings) || postings.length > manifest.docCount || manifest.avgdl <= 0) {
      throw new Error('Invalid compact posting list');
    }
    const seen = new Set();
    for (const row of postings) {
      if (!Array.isArray(row) || row.length !== 2) throw new Error('Invalid compact posting');
      const [id, tf] = row;
      const length = lengths[layout.ordinals.get(id)];
      if (!Number.isInteger(tf) || tf <= 0 || !(tf <= length) || seen.has(id)) {
        throw new Error('Invalid compact posting');
      }
      seen.add(id);
    }
    checked.add(postings);
  }

  function termsFor(q, analysis) {
    const id = manifest.analyzer;
    if (!analysis.has(id)) {
      if (q.length > 4096 || new TextEncoder().encode(q).length > 4096) throw new RangeError('Query byte limit exceeded');
      const tokens = analyse(q,id);
      if (tokens.length > 64 || tokens.some(t=>Array.from(t).length > 128)) throw new RangeError('Query token limit exceeded');
      analysis.set(id,[...new Set(tokens)]);
    }
    return analysis.get(id);
  }
  function shardFor(shards, term) {
    const first = term.codePointAt(0);
    let lo = 0, hi = shards.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (shards[mid].hi.codePointAt(0) < first) lo = mid + 1;
      else hi = mid;
    }
    return lo < shards.length && first >= shards[lo].lo.codePointAt(0) ? shards[lo] : undefined;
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
    const budget = maxEditDist(qt);
    const out = [];
    for (const [file, grams] of groups) {
      const data = await loadShard(file, signal);
      for (const g of grams) {
        for (const t of data[g] || []) {
          if (newCandidate(cand,t) && prefixLevenshtein(qt,t) <= budget) out.push(t);
        }
      }
    }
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
    await Promise.all(Array.from(files, file => loadShard(file, signal)));
  }

  function loadShard(file, signal) {
    signal?.throwIfAborted();
    if (shardCache.has(file)) {
      context.notify('onCacheHit', {kind:'shard'});
      return shardCache.get(file);
    }
    return once('shard:' + file, signal, () => readShard(file, signal));
  }

  async function readShard(file, signal) {
    const res = await request(remote ? resourceURL(base, file) : base + file, signal);
    // Shards are gzipped at rest; decompress in-browser so no server Content-Encoding is needed.
    const body = pages ? await checkedBody(res,file) : res.body;
    const stream = body.pipeThrough(new DecompressionStream('gzip'));
    const data = pages ? await readRemoteJSON(stream,16*1024*1024)
      : remote ? await readRemoteJSON(stream) : await new Response(stream).json();
    if (pages && shardCache.size >= 16) shardCache.delete(shardCache.keys().next().value);
    shardCache.set(file, data);
    context.notify('onLoad', {kind:'shard'});
    return data;
  }

  function loadFragment(file, signal) {
    signal?.throwIfAborted();
    if (fragCache.has(file)) {
      context.notify('onCacheHit', {kind:'fragment'});
      return fragCache.get(file);
    }
    return once('frag:' + file, signal, () => readFragment(file, signal));
  }

  async function readFragment(file, signal) {
    const res = await request(remote ? resourceURL(base, file) : base + file, signal);
    const data = remote ? await readRemoteJSON(res.body) : await res.json();
    if (remote && (typeof data.title !== 'string' || typeof data.excerpt !== 'string' ||
        (data.text != null && typeof data.text !== 'string'))) throw new Error('Invalid search fragment');
    fragCache.set(file, data);
    context.notify('onLoad', {kind:'fragment'});
    return data;
  }

  async function prefetch(q, signal, analysis = new Map()) {
    const m = await getManifest(signal);
    if (pages) return walk(pages.terms,new Set(termsFor(q,analysis)),true,file=>loadShard(file,signal),()=>{});
    await loadPostings(m, termsFor(q, analysis), signal);
  }

  // V1 writers sort IDs by scalar value. Verify once per fuzzy posting list
  // because readers must also accept out-of-order postings from other writers.
  const postingOrder = new WeakMap();
  function containsDoc(rows, id) {
    if (rows.length <= 8) return rows.some(row => row[0] === id);
    if (!postingOrder.has(rows)) {
      const sorted = rows.every(([key], i) => !i || compareCodePoints(rows[i - 1][0], key) <= 0);
      postingOrder.set(rows, sorted ? null : new Set(rows.map(row => row[0])));
    }
    const unordered = postingOrder.get(rows);
    if (unordered) return unordered.has(id);
    let lo = 0, hi = rows.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (compareCodePoints(rows[mid][0], id) < 0) lo = mid + 1;
      else hi = mid;
    }
    return rows[lo]?.[0] === id;
  }

  function resolveMatches(plan, id) {
    if (!plan.fuzzy) return plan;
    const terms = plan.terms.map(term => {
      const alternatives = plan.fuzzy.get(term);
      if (!alternatives) return term;
      // A spelling can match more than one field of the same document.
      const words = new Set();
      for (const [word, rows] of alternatives) {
        if (containsDoc(rows, id)) words.add(word);
      }
      return Object.freeze([...words]);
    });
    return Object.freeze({analyser: plan.analyser, terms: Object.freeze(terms)});
  }

  async function evidence(q, signal, analysis = new Map()) {
    const m = await getManifest(signal);
    const terms = termsFor(q, analysis);

    // Prefix matching: each query term matches every index term that begins with it (so "wiki"
    // finds "wikilinks"). All prefixes of a query term share its first character, hence its shard,
    // so one shard fetch per query term covers the expansion. Score the union of matched terms once
    // each, in sorted order — identical to the Go engine.
    let fuzzy;
    const matched = new Map(); // index term → postings
    let pagedLengths;
    if (pages) {
      ({lengths:pagedLengths,fuzzy} = await matchPages(m.pages ? m : {...m,pages},terms,matched,file=>loadShard(file,signal),trigrams,
        (q,t)=>prefixLevenshtein(q,t)<=maxEditDist(q)));
    } else await loadPostings(m, terms, signal);
    for (const term of pages ? [] : terms) {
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
        const alternatives = new Map();
        for (const cand of candidates) {
          const cs = shardFor(m.shards, cand);
          if (!cs) continue;
          const cshard = shardCache.get(cs.file);
          if (cshard[cand]) {
            matched.set(cand, cshard[cand]);
            alternatives.set(cand, cshard[cand]);
          }
        }
        if (alternatives.size) {
          fuzzy ??= new Map();
          fuzzy.set(term, alternatives);
        }
      }
    }

    const lengths = layout && matched.size ? await layout.lengths(file => loadShard(file,signal)) : null;
    if (layout) for (const postings of matched.values()) validatePostings(postings, lengths);
    const length = id => pages ? pagedLengths.get(id) : lengths ? lengths[layout.ordinals.get(id)] : m.docs[id].len;
    const plan = {analyser: m.analyzer, terms: Object.freeze(terms)};
    if (fuzzy) plan.fuzzy = fuzzy;
    return {manifest:m,matched,length,plan:Object.freeze(plan)};
  }

  async function rank(q, signal, analysis, accepts) {
    const {manifest:m,matched,length,plan} = await evidence(q, signal, analysis);
    const N = m.docCount;
    const { k1, b } = m.bm25;
    const avgdl = m.avgdl;
    const scores = new Map();
    for (const term of [...matched.keys()].sort(compareCodePoints)) {
      const postings = matched.get(term);
      const df = postings.length;
      const idf = Math.log((N + 1) / (df + 0.5));
      for (const [docId, tf] of postings) {
        if (accepts && !accepts(docId)) continue;
        const dl = length(docId);
        const denom = tf + k1 * (1 - b + (b * dl) / avgdl);
        // Match Rust's multiplication order. Multiplying tf by k1 first can overflow.
        const score = (scores.get(docId) ?? 0) + idf * tf * (k1 + 1) / denom;
        if (!Number.isFinite(score)) throw new Error('Invalid BM25 score');
        scores.set(docId, score);
      }
    }

    const ranked = [...scores.entries()].sort(
      (a, b) => b[1] - a[1] || compareCodePoints(a[0], b[0])
    );

    return {manifest: m, ranked, plan};
  }

  // Optional passage files never participate in scoring. Read one directory
  // and at most one matching text, only after validating the card URL.
  const passageCache = new Map();
  async function passageFile(file, signal, ceiling) {
    if (typeof file !== 'string' || !/^passage\/[a-f0-9]{16,64}\.json$/u.test(file)) {
      throw new Error('Invalid passage path');
    }
    if (passageCache.has(file)) {
      context.notify('onCacheHit', {kind:'passage'});
      return passageCache.get(file);
    }
    const res = await request(remote ? resourceURL(base, file) : base + file, signal);
    const data = await readRemoteJSON(res.body, ceiling);
    signal.throwIfAborted();
    if (passageCache.size >= 16) passageCache.delete(passageCache.keys().next().value);
    passageCache.set(file, data);
    context.notify('onLoad', {kind:'passage'});
    return data;
  }

  async function preview(frag, terms, signal, id) {
    const fallback = frag.text ?? null;
    if (!frag.passages || !terms.length || terms.length > 32) return fallback;
    const words = analyse(fallback || frag.excerpt || '', id);
    if (strategy === 'first' && words.some(word => isMatch(word, terms))) return fallback;
    const baseline = strategy === 'first' ? 0 : coverage(words, terms);
    // A fuzzy group with no postings for this document cannot improve coverage.
    const possible = terms.reduce((n, term) => n + (term.length > 0), 0);
    if (baseline === possible) return fallback;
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
            if (score === possible) break;
          }
        }
        if (!best) return fallback;
        const text = await passageFile(best.file, token, 16384);
        return typeof text === 'string' && text.length <= 3000 &&
          coverage(analyse(text, id), terms) > baseline ? text : fallback;
      }, Math.min(750, (opts.timeoutMs ?? 5000) / 2));
    } catch {
      signal?.throwIfAborted();
      return fallback;
    }
  }

  async function cards(m, ranked, limit, signal, plan) {
    if (m !== manifest) throw new Error('Stale search manifest');
    const results = [];
    const fragments = layout && ranked.length ? await layout.fragments(file => loadShard(file,signal)) : null;
    // Preserve rank order and refill the window if a remote URL is rejected.
    for (let i = 0; i < ranked.length;) {
      const remaining = limit > 0 ? Math.ceil(limit) - results.length : ranked.length - i;
      if (remaining <= 0) break;
      const group = ranked.slice(i, i + remaining);
      i += group.length;
      const paths = new Map();
      if (pages) await walk(pages.documents,new Set(group.map(([id])=>id)),false,file=>loadShard(file,signal),(id,path)=>{
        if (paths.has(id) || !/^fragment\/[a-f0-9]{64}\.json$/u.test(path)) throw Error('Invalid fragment');
        paths.set(id,path);
      });
      const selected = await Promise.all(group.map(async ([docId, score]) => {
        if (pages && !paths.has(docId)) throw Error('Missing fragment');
        const frag = await loadFragment(pages ? paths.get(docId) : fragments ? fragments[layout.ordinals.get(docId)] : m.docs[docId].frag, signal);
        const url = remote ? resultURL(frag.url, site) : frag.url;
        if (remote && !url) return null;
        const match = resolveMatches(plan.byID?.get(docId) ?? plan, docId);
        return {
          id: docId,
          url,
          title: frag.title,
          excerpt: frag.excerpt,
          match,
          text: await preview(frag, match.terms, signal, m.analyzer),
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

  return {rank, evidence, cards, prefetch, equality:true};
}

// Compile once per publication. The predicate belongs to one query, including
// all its engines and fields. Card hydration must never be needed for filtering.
export function compileEquality(data, docs) {
  const check = ok => { if (!ok) throw new Error('Invalid equality filter'); };
  const record = value => value && typeof value === 'object' && !Array.isArray(value);
  const columns = new Map();
  const documents = data.v === 3 ? new Set(data.documents) : null;
  check(record(data.equality) && Object.keys(data.equality).length <= 32);
  for (const [key,column] of Object.entries(data.equality)) {
    check(/^[a-z][a-z0-9-]{0,63}$/.test(key) && record(column));
    const entries = Object.entries(column);
    check(entries.every(([id,value]) => typeof value === 'string' &&
      (documents ? documents.has(id) : Object.hasOwn(docs,id))));
    columns.set(key,new Map(entries));
  }
  return equality => {
    check(record(equality));
    const conditions = Object.entries(equality);
    check(conditions.length && conditions.length <= columns.size);
    const tests = conditions.map(([key,value]) => {
      const column = columns.get(key);
      check(column && typeof value === 'string');
      return id => column.get(id) === value;
    });
    return id => tests.every(test => test(id));
  };
}
