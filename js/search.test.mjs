// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
// Browser parity tests run under Bun and Node.
import { test } from 'node:test';
import { execFileSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { readFileSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';
import { gzipSync } from "node:zlib";
import { analyse, createReader, createMultiReader, highlight, snippet, countMatches, trigrams, levenshtein, prefixLevenshtein, maxEditDist } from './search.js';

// Keep a cold Go toolchain and dependency downloads outside Bun's per-test timeout.
const goPublisher = fileURLToPath(new URL('../target/test-publisher'+(process.platform==='win32'?'.exe':''),import.meta.url));
if (process.env.INDICIS_BIN) {
  execFileSync('go', ['build','-o',goPublisher,'./search/testdata/publish'], {
    cwd:fileURLToPath(new URL('../go/',import.meta.url)), env:{...process.env,CGO_ENABLED:'0'},
  });
}

const here = join(dirname(fileURLToPath(import.meta.url)), '../crates/indicis/tests/colophon');

test('trigrams + levenshtein mirror Go', () => {
  assert.deepEqual(trigrams('go'), ['$go', 'go$']);
  assert.deepEqual(trigrams('aaa'), ['$aa', 'aa$', 'aaa']);
  assert.equal(levenshtein('tigirs', 'tigris'), 2);
  assert.equal(levenshtein('wikilnk', 'wikilink'), 1);
  assert.equal(maxEditDist('cat'), 1);
  assert.equal(maxEditDist('storage'), 2);
});

test('fuzzy helpers count and order Unicode code points', () => {
  assert.deepEqual(trigrams('𐐨２𐐨２'), ['$𐐨２', '２𐐨２', '𐐨２$', '𐐨２𐐨']);
  assert.equal(levenshtein('𐐨a', 'a'), 1);
  assert.equal(prefixLevenshtein('𐐨b', 'abacus'), 1);
  assert.equal(maxEditDist('𐐨abc'), 1);
  assert.equal(maxEditDist('𐐨abcd'), 2);
});

test('highlight marks prefix matches, losslessly', () => {
  const seg = highlight('Go and wikilinks', 'wiki');
  assert.deepEqual(seg.filter((s) => s.mark).map((s) => s.text), ['wikilinks']);
  assert.equal(seg.map((s) => s.text).join(''), 'Go and wikilinks'); // segments reconstruct the input
});

test('highlight keeps original offsets and distinguishes lowercase final sigma', () => {
  const text = '🌍 İstanbul ice ΟΣ ος';
  const expected = [
    { text: '🌍 ', mark: false },
    { text: 'İstanbul', mark: true },
    { text: ' ice ', mark: false },
    { text: 'ΟΣ', mark: true },
    { text: ' ος', mark: false },
  ];
  assert.deepEqual(highlight(text, 'istanbul οσ'), expected);
  assert.deepEqual(highlight(text, 'İstanbul ΟΣ'), expected);
});

test('countMatches counts prefix-matching tokens', () => {
  assert.equal(countMatches('wiki wikilink wikilinks foo', 'wiki'), 3);
  assert.equal(countMatches('nothing here', 'wiki'), 0);
});

test('snippet keeps whole characters at both window edges', () => {
  const plain = parts => parts.map(s => s.text).join('');
  assert.equal(plain(snippet('🍎abc🍎', 'abc', { radius: 1 })), '🍎abc🍎');
  if (typeof Intl.Segmenter === 'function') {
    assert.equal(plain(snippet('e\u0301abc👩‍💻', 'abc', { radius: 1 })), 'e\u0301abc👩‍💻');
  }
  assert.equal(plain(snippet('𐐨abc', 'missing', { max: 1 })), '𐐨 …');
});

test('snippet preserves surrogate pairs without Intl.Segmenter', () => {
  const original = Intl.Segmenter;
  try {
    Intl.Segmenter = undefined;
    const parts = snippet('🍎abc🍎', 'abc', { radius: 1 });
    assert.equal(parts.map(s => s.text).join(''), '🍎abc🍎');
  } finally {
    Intl.Segmenter = original;
  }
});

test('snapping the window to whitespace keeps the match before a long unbroken suffix', () => {
  for (const text of ['prefix needle' + '!'.repeat(120), 'prefix needle' + '界'.repeat(120) + '/'.repeat(120)]) {
    const parts = snippet(text, 'needle');
    assert.ok(parts.some(part => part.mark && part.text.startsWith('needle')));
  }
});

test('snippet windows around the first match with ellipses', () => {
  const text = 'aaa '.repeat(40) + 'needle ' + 'bbb '.repeat(40);
  const seg = snippet(text, 'needle', { radius: 20 });
  assert.ok(seg.some((s) => s.mark && s.text === 'needle'), 'the match is marked');
  const joined = seg.map((s) => s.text).join('');
  assert.ok(joined.startsWith('…') && joined.endsWith('…'), 'clipped ends carry an ellipsis');
});

test('analyse matches the Go golden vectors', () => {
  const cases = JSON.parse(readFileSync(join(here, 'analyzer.json')));
  for (const c of cases) {
    assert.deepEqual(analyse(c.in), c.out, `analyse(${JSON.stringify(c.in)})`);
  }
});

test('postings and trigram ranges use code point order across planes', async () => {
  const base = join(here, 'unicode') + '/';
  const reader = createReader({ base, fetch: async url => {
    const bytes = readFileSync(url);
    if (!url.endsWith('manifest.json')) return new Response(bytes);
    const manifest = JSON.parse(bytes);
    // Extend the ranges into the unused gap before the Deseret letter.
    manifest.shards[0].lo = '３';
    manifest.trigrams.find(s => s.hi === '𐐨').lo = '３';
    return Response.json(manifest);
  }});
  assert.equal((await reader.query('𐐨２')).length, 2);
  // Typos at both ends leave only the internal trigram shared with the term.
  assert.equal((await reader.query('x𐐨２𐐨x')).length, 2);
});

test('query ranking matches Go on the emitted fixture', async () => {
  await checkRanking(join(here, 'fixture'));
  await checkRanking(join(here, 'casing'));
  await checkRanking(join(here, 'unicode'));
});

async function checkRanking(dir) {
  if (!existsSync(join(dir, 'manifest.json'))) {
    throw new Error('fixture missing — run `go test ./search/...` to generate testdata/fixture/');
  }
  const expected = JSON.parse(readFileSync(join(dir, 'expected.json')));
  const fetchFromDisk = async (url) => new Response(readFileSync(url));
  const reader = createReader({ base: dir + '/', fetch: fetchFromDisk });

  for (const [q, want] of Object.entries(expected)) {
    const got = await reader.query(q, 0);
    assert.equal(got.length, want.length, `result count for ${JSON.stringify(q)}`);
    for (let i = 0; i < want.length; i++) {
      assert.equal(got[i].id, want[i].id, `rank ${i} for ${JSON.stringify(q)}`);
      assert.ok(
        Math.abs(got[i].score - want[i].score) < 1e-9,
        `score for ${want[i].id} on ${JSON.stringify(q)}: ${got[i].score} vs ${want[i].score}`
      );
    }
  }
}

const fixtureRoot = join(here, 'fixture');

// Serve Go-emitted fixtures at independent origins with per-deployment manifest names.
// Optionally replace an individual response to exercise CORS/network error handling.
function fixtureSite(manifest, override) {
  const directory = new URL('.', manifest).href;
  const calls = [];
  const fetch = async (url, init) => {
    calls.push({url, init});
    assert.ok(url.startsWith(directory), `unexpected fetch outside ${directory}`);
    const path = url === manifest ? 'manifest.json' : url.slice(directory.length);
    const bytes = readFileSync(join(fixtureRoot, path));
    return (override && await override(path, bytes, init)) || new Response(bytes);
  };
  return {fetch, calls};
}

test('multi-reader keeps site identity and interleaves real fixture rankings in source order', async () => {
  const first = 'https://index.example/a/manifest-preview.json';
  const second = 'https://blog.example/site/_search/manifest-live.json';
  const a = fixtureSite(first, (file, bytes) => {
    if (!file.startsWith('fragment/')) return;
    const fragment = JSON.parse(bytes);
    fragment.url = 'guide' + fragment.url; // site-relative URL on a CDN-hosted corpus
    return Response.json(fragment);
  });
  const b = fixtureSite(second, (file, bytes) => {
    if (!file.startsWith('fragment/')) return;
    const fragment = JSON.parse(bytes);
    fragment.url = '/site' + fragment.url; // Go sites under a base_path already include it
    return Response.json(fragment);
  });
  const docs = createReader({url: first, siteURL: 'https://docs.example/app', fetch: a.fetch});
  const blog = createReader({url: second, fetch: b.fetch});
  const both = createMultiReader([{name: 'Manual', reader: docs}, {name: 'Blog', reader: blog}]);
  const {results, unavailable} = await both.queryWithStatus('go', 4);
  assert.deepEqual(unavailable, []);
  assert.deepEqual(results.map(r => [r.source, r.id, r.url]), [
    ['Manual', '/go/', 'https://docs.example/app/guide/go/'],
    ['Blog', '/go/', 'https://blog.example/site/go/'],
    ['Manual', '/tigris/', 'https://docs.example/app/guide/tigris/'],
    ['Blog', '/tigris/', 'https://blog.example/site/tigris/'],
  ]);
  const requests = a.calls.length + b.calls.length;
  assert.deepEqual(await both.query('go', 4), results);
  assert.equal(a.calls.length + b.calls.length, requests, 'cached second query');
  assert.equal((await both.query('go', 0)).length, 6, 'unbounded local API remains available');
  for (const {init} of [...a.calls, ...b.calls]) {
    assert.equal(init.credentials, 'omit');
    assert.equal(init.redirect, 'error');
    assert.equal(init.referrerPolicy, 'no-referrer');
    assert.ok(init.signal instanceof AbortSignal);
  }
});

test('unsupported manifest, transient error and timeout each isolate their site and recover', async () => {
  const manifest = 'https://example.org/shared/manifest.json';
  const healthy = fixtureSite(manifest);
  for (const failure of ['http', 'timeout', 'version', 'analyser', 'redirect']) {
    let first = true;
    const site = fixtureSite(manifest, (file, bytes) => {
      if (file !== 'manifest.json' || !first) return;
      first = false;
      if (failure === 'http') return new Response('temporarily offline', {status: 503});
      if (failure === 'timeout') return new Promise(() => {});
      if (failure === 'redirect') return {ok: true, redirected: true};
      const value = JSON.parse(bytes);
      if (failure === 'version') value.v++;
      else value.analyzer = 'other';
      return Response.json(value);
    });
    const multi = createMultiReader([
      {name: 'Healthy', reader: createReader({url: manifest, fetch: healthy.fetch})},
      {name: 'Retry', reader: createReader({url: manifest, fetch: site.fetch, timeoutMs: failure === 'timeout' ? 200 : 5000})},
    ]);
    const partial = await multi.queryWithStatus('bread', 2);
    assert.deepEqual(partial.unavailable, ['Retry'], failure);
    assert.deepEqual(partial.results.map(r => r.source), ['Healthy']);
    const recovered = await multi.queryWithStatus('bread', 2);
    assert.deepEqual(recovered.unavailable, [], failure);
    assert.deepEqual(recovered.results.map(r => r.source), ['Healthy', 'Retry']);
  }
});

test('URL readers constrain data requests to the manifest directory', async () => {
  const url = 'https://indexes.example/tenant/corpus.json';
  for (const file of ['../shard', '/other', '//other.example/x', 'https://other.example/f',
    'index/%2e%2e/q', 'index/a%2fb', 'fragment/%252e%252e/private', 'index\\outside']) {
    for (const badFragment of [true, false]) {
      const site = fixtureSite(url, (path, bytes) => {
        if (path !== 'manifest.json') return;
        const m = JSON.parse(bytes);
        if (badFragment) m.docs['/bread/'].frag = file;
        else m.shards.find(s => s.lo === 'b').file = file;
        return Response.json(m);
      });
      await assert.rejects(createReader({url, fetch: site.fetch}).query('bread'), /resource/);
      assert.equal(site.calls.length, badFragment ? 2 : 1, `invalid path reached transport: ${file}`);
    }
  }
});

test('URL readers backfill unsafe result links and reject invalid configurations', async () => {
  const url = 'https://index.example/manifest.json';
  const siteURL = 'https://manual.example';
  for (const unsafe of ['data:text/plain,hello', 'javascript:void(0)', '//other.example/page',
    'https://other.example/path', 'https://user:pass@manual.example/page', null]) {
    const site = fixtureSite(url, (path, bytes) => {
      if (!path.startsWith('fragment/')) return;
      const f = JSON.parse(bytes);
      if (f.url === '/go/') f.url = unsafe;
      return Response.json(f);
    });
    const [result] = await createReader({url, siteURL, fetch: site.fetch}).query('go', 1);
    assert.equal(result.url, siteURL + '/tigris/');
  }
  for (const value of ['ftp://host/manifest.json', '/manifest.json', 'https://user:pass@host/manifest.json']) {
    assert.throws(() => createReader({url: value}));
    assert.throws(() => createReader({url, siteURL: value}));
  }
  const reader = createReader({url});
  assert.throws(() => createMultiReader([{name: 'a', reader}, {name: 'a', reader}]));
});

test('discovery follows a subpath descriptor to a CDN, retries failures and caches success', async () => {
  const cdn = fixtureSite('https://cdn.example/i/manifest.json');
  let requests = 0;
  const reader = createReader({discover: 'https://docs.example/manual', fetch: async (url, init) => {
    if (url !== 'https://docs.example/manual/search-index.json') return cdn.fetch(url, init);
    assert.equal(init.credentials, 'omit');
    assert.equal(init.redirect, 'error');
    requests++;
    if (requests === 1) return new Response(null, {status: 503});
    return Response.json({url: 'https://cdn.example/i/manifest.json', site_url: 'https://docs.example/manual/'});
  }});
  await assert.rejects(reader.query('go'));
  assert.equal((await reader.query('go', 1))[0].url, 'https://docs.example/go/');
  await reader.query('bread', 1);
  assert.equal(requests, 2);
});

test('discovery resolves relative manifests and rejects unsafe descriptors', async () => {
  const root = 'https://docs.example/manual/';
  const site = fixtureSite(root + '_search/manifest.json');
  for (const url of ['_search/manifest.json', 'file:///index', 'https://user:pw@example.org/']) {
    const reader = createReader({discover: root, fetch: (path, init) =>
      path === root + 'search-index.json' ? Response.json({url}) : site.fetch(path, init)});
    if (url.startsWith('_')) assert.equal((await reader.query('bread'))[0].url, 'https://docs.example/bread/');
    else await assert.rejects(reader.query('bread'));
  }
});

test('hybrid fuses source-local ranks once per ID and preserves section hits and limits', async () => {
  const {createHybridReader} = await import('./search.js');
  const ranked = ids => ({query: async () => ids.map(id => ({id, url: id, title: id}))});
  const hybrid = createHybridReader({
    lexical: ranked(['/flag', '/publish#a', '/flag']),
    semantic: ranked(['/publish#b', '/publish#a']),
  });
  assert.deepEqual((await hybrid.query('publish', 0)).map(r => r.id), ['/publish#a', '/flag', '/publish#b']);
  assert.equal((await hybrid.query('publish', 1))[0].id, '/publish#a');
});

test('a discovered descriptor cannot change the trusted result origin', async () => {
  const reader = createReader({discover: 'https://docs.example/', fetch: () =>
    Response.json({url: 'https://cdn.example/manifest', site_url: 'https://other.example/'})});
  await assert.rejects(reader.loadManifest(), /origin/);
});

test('concurrent local queries coalesce requests and preserve rank order', async () => {
  const counts = new Map();
  const reader = createReader({base: fixtureRoot, fetch: async url => {
    counts.set(url, (counts.get(url) || 0) + 1);
    await new Promise(resolve => setImmediate(resolve));
    return new Response(readFileSync(url));
  }});
  const results = await Promise.all([reader.query('go'), reader.query('go')]);
  assert.deepEqual(results[0].map(r => r.id), ['/go/', '/tigris/', '/search/']);
  assert.deepEqual(results[0], results[1]);
  assert.ok([...counts.values()].every(n => n === 1));
});

test('query reuses required files and only loads trigrams for missed terms', async () => {
  const calls = [];
  const reader = createReader({base: fixtureRoot, fetch: async url => {
    const path = url.slice(fixtureRoot.length + 1);
    calls.push(path);
    return new Response(readFileSync(url));
  }});
  const query = 'go great bread rust wiki tigris search';
  const hits = await reader.query(query, 5);
  assert.equal(hits.length, 5);
  assert.ok(!calls.some(p => p.startsWith('trigram/')));
  assert.equal(calls.filter(p => p.startsWith('index/')).length, 6);
  assert.equal(calls.filter(p => p.startsWith('fragment/')).length, 5);
  assert.equal(new Set(calls).size, calls.length);
  const before = calls.length;
  assert.deepEqual(await reader.query(query, 5), hits);
  assert.equal(calls.length, before);

  assert.equal((await reader.query('tigirs', 1))[0].id, '/tigris/');
  assert.ok(calls.slice(before).some(p => p.startsWith('trigram/')));
  assert.equal(new Set(calls).size, calls.length);
});

test('a failed shard read can be retried before fetching result cards', async () => {
  let fail = true;
  let cards = 0;
  const reader = createReader({base: fixtureRoot, fetch: async url => {
    if (url.includes('/fragment/')) cards++;
    if (fail && url.includes('/index/')) {
      fail = false;
      throw new Error('offline');
    }
    return new Response(readFileSync(url));
  }});
  await assert.rejects(reader.query('go bread', 2), /offline/);
  assert.equal(cards, 0);
  assert.equal((await reader.query('go bread', 2)).length, 2);
  assert.equal(cards, 2);
});

test('cancelled query can be retried and does not cancel independent lookups', async () => {
  const controller = new AbortController();
  const reader = createReader({base: fixtureRoot, fetch: async (url, opts) => {
    if (opts?.signal) {
      controller.abort();
      opts.signal.throwIfAborted();
    }
    return new Response(readFileSync(url));
  }});
  await assert.rejects(reader.query('go', 8, {signal: controller.signal}), {name:'AbortError'});
  assert.equal((await reader.query('go', 1))[0].id, '/go/');
});

test('a rejected local request is evicted before retry', async () => {
  let attempts = 0;
  const reader = createReader({base: fixtureRoot, fetch: async url => {
    if (!attempts++) throw new Error('offline');
    return new Response(readFileSync(url));
  }});
  await assert.rejects(reader.query('go'), /offline/);
  assert.equal((await reader.query('go', 1))[0].id, '/go/');
});

test('Rust named publication serves full snippets and optional typo lookup', {skip: !process.env.INDICIS_BIN}, async t => {
  const {mkdtempSync, rmSync} = await import('node:fs');
  const {tmpdir} = await import('node:os');
  const root = mkdtempSync(join(tmpdir(), 'indicis-web-'));
  t.after(() => rmSync(root, {recursive:true, force:true}));
  const body = 'Hello\n world\t' + '東'.repeat(300) + ' needle ' + '界'.repeat(1700);
  for (const fuzzy of [true, false]) {
    const dir = join(root, String(fuzzy));
    const args = ['publish', dir, '--manifest', 'preview.json'];
    if (!fuzzy) args.push('--no-fuzzy');
    execFileSync(process.env.INDICIS_BIN, args, {input: JSON.stringify([{id:'x', url:'/x', title:'wikilinks', body}])});
    const reader = createReader({base:dir, manifest:'preview.json', fetch:async url=>new Response(readFileSync(url))});
    const [hit] = await reader.query('needle');
    assert.equal(hit.excerpt, 'Hello world…');
    assert.equal([...hit.text].length, 1500);
    assert.ok(snippet(hit.text, 'needle').some(s => s.mark && s.text === 'needle'));
    assert.equal((await reader.query('wiik')).length, Number(fuzzy));
  }
});

test('missing or null preview text falls back to the excerpt', async () => {
  const url = 'https://docs.example/manifest.json';
  for (const text of [undefined, null, '']) {
    const site = fixtureSite(url, (path, bytes) => {
      if (path.startsWith('fragment/')) return Response.json({...JSON.parse(bytes), text});
    });
    const [hit] = await createReader({url, fetch:site.fetch}).query('bread', 1);
    assert.equal(hit.text, text ?? null);
    assert.equal(hit.text || hit.excerpt, 'a recipe for fresh sourdough bread at home');
  }
});

function eightCards(name, override, timeoutMs) {
  const ids = Array.from({length: 8}, (_, i) => String(i));
  const calls = [];
  const reader = createReader({
    url: 'https://' + name + '.example/manifest.json', timeoutMs,
    fetch: async (url, init) => {
      const file = new URL(url).pathname.slice(1);
      if (file === 'manifest.json') return Response.json({
        v: 1, analyzer: 'simple-1', docCount: 8, avgdl: 1, bm25: {k1: 1.2, b: 0.75},
        shards: [{lo: 'a', hi: 'z', file: 'words'}],
        docs: Object.fromEntries(ids.map(id => [id, {len: 1, frag: id}])),
      });
      if (file === 'words') return new Response(gzipSync(JSON.stringify({go: ids.map(id => [id, 1])})));
      calls.push(file);
      return override?.(file, init) ?? Response.json({url: '/' + file, title: file, excerpt: 'go'});
    },
  });
  return {reader, calls, name};
}

test('rank reads no cards, hydrate preserves selection and rejects foreign and stale hits', async () => {
  let offline = false;
  const site = eightCards('docs', () => offline ? new Response('', {status: 503}) : undefined);
  const {reader, calls} = site;
  const hits = await reader.rank('go', 0);
  assert.equal(hits.length, 8);
  assert.deepEqual(Object.keys(hits[0]), ['id', 'score']);
  assert.deepEqual(calls, []);
  await assert.rejects(eightCards('other').reader.hydrate(hits), /Foreign/);
  await assert.rejects(reader.hydrate([{...hits[0]}]), /Foreign/);
  const cards = await reader.hydrate([hits[2], hits[0]]);
  assert.deepEqual(calls, ['2', '0']);
  assert.equal(cards[0].text, null);
  assert.deepEqual(await reader.hydrate(hits.slice(0, 3)), await reader.query('go', 3));
  assert.deepEqual(calls, ['2', '0', '1']);
  offline = true;
  await assert.rejects(reader.hydrate([hits[4]]));
  offline = false;
  await reader.rank('go');
  await assert.rejects(reader.hydrate(hits), /stale/);
});

test('federated and hybrid selection load only displayed cards and reuse them', async () => {
  const a = eightCards('a'), b = eightCards('b');
  const both = createMultiReader([a, b]);
  const results = await both.query('go', 8);
  assert.deepEqual(results.map(r => r.source + r.id), ['a0','b0','a1','b1','a2','b2','a3','b3']);
  assert.deepEqual(await both.query('go', 8), results);
  assert.deepEqual(a.calls, ['0','1','2','3']);
  assert.deepEqual(b.calls, a.calls);
  const {createHybridReader} = await import('./search.js');
  const lexical = eightCards('lex');
  const hybrid = createHybridReader({lexical: lexical.reader, semantic: {query: async () => [{id: '7'}]}});
  assert.deepEqual((await hybrid.query('go', 2)).map(row => row.id), ['7','0']);
  assert.deepEqual(lexical.calls, ['7','0']);
});

test('invalid destinations refill by source and fragment failures redistribute slots', async () => {
  const bad = eightCards('bad', id => id === '0' ?
    Response.json({url: 'https://elsewhere.example/', title: id, excerpt: 'go'}) : undefined);
  const good = eightCards('good');
  const results = await createMultiReader([bad,good]).query('go',4);
  assert.deepEqual(results.map(r => r.source + r.id), ['bad1','good0','bad2','good1']);
  assert.equal(bad.calls.length, 3);
  for (const failure of [() => new Response('', {status: 503}), () => new Promise(() => {})]) {
    const broken = eightCards('broken', failure, 300);
    const partial = await createMultiReader([good,broken]).queryWithStatus('go',8);
    assert.deepEqual(partial.unavailable, ['broken']);
    assert.equal(partial.results.length,8);
    assert.ok(partial.results.every(r => r.source === 'good'));
  }
});

test('cancelling card retrieval rejects the whole federated query', async () => {
  const controller = new AbortController();
  const site = eightCards('cancel', (_, {signal}) => {
    controller.abort();
    signal.throwIfAborted();
  });
  await assert.rejects(createMultiReader([site]).query('go', 1, {signal: controller.signal}), {name: 'AbortError'});
});

test('Go and Rust serve the same late passage only when the preview misses',
  {skip: !process.env.INDICIS_BIN}, async t => {
  const {mkdtempSync, rmSync} = await import('node:fs');
  const {tmpdir} = await import('node:os');
  const root = mkdtempSync(join(tmpdir(), 'indicis-passages-'));
  t.after(() => rmSync(root, {recursive:true, force:true}));
  const body = 'start image ' + '東京\n'.repeat(600) + 'fisherman ' + 'water '.repeat(300) + 'image fisherman downgrade';
  const input = JSON.stringify([{id:'a', title:'Guide', url:'/a', body}, {id:'b', title:'Guide', url:'/b', body}]);
  const go = join(root,'go'), rust = join(root,'rust'), plain = join(root,'plain');
  execFileSync(process.env.INDICIS_BIN, ['publish', rust, '--passages','--no-fuzzy'], {input});
  execFileSync(process.env.INDICIS_BIN, ['publish', plain, '--no-fuzzy'], {input});
  execFileSync(goPublisher, [go], {input});
  const query = 'fisherman down';
  const disk = async url => new Response(readFileSync(url));
  const legacy = await createReader({base:plain,fetch:disk}).query(query,1);
  assert.equal(countMatches(legacy[0].text,query),0);
  const previews = [];
  for (const base of [go,rust]) {
    const files = [];
    const reader = createReader({base,fetch:async url => { files.push(url); return disk(url); }});
    const manifest = await reader.loadManifest();
    assert.ok(!JSON.stringify(manifest).includes('fisherman'));
    await reader.query('start',1);
    const partial = 'image fisherman';
    const [intro] = await reader.query(partial, 1);
    assert.equal(countMatches(intro.text, partial), 1);
    for (const snippetStrategy of ['coverage', 'density']) {
      const requests = [];
      const enhanced = createReader({base, snippetStrategy, fetch: async url => {
        if (url.includes('/passage/')) requests.push(url);
        return disk(url);
      }});
      const ranked = await enhanced.rank(partial, 2);
      assert.equal(requests.length, 0);
      const [hit] = await enhanced.hydrate(ranked.slice(0, 1));
      assert.equal(hit.id, intro.id);
      assert.equal(hit.score, intro.score);
      assert.equal(countMatches(hit.text, partial), 2);
      assert.equal(requests.length, 2);
      assert.deepEqual(await enhanced.query(partial, 1), [hit]);
      assert.equal(requests.length, 2);
    }
    const ranks = await reader.rank(query,0);
    assert.equal(ranks.length,2);
    assert.equal(files.filter(f => f.includes('/passage/')).length,0);
    const [card] = await reader.hydrate(ranks.slice(0,1));
    assert.equal(card.id,legacy[0].id);
    assert.ok(Math.abs(card.score-legacy[0].score)<1e-9);
    assert.equal(countMatches(card.text,query),2);
    previews.push(snippet(card.text,query));
    assert.deepEqual(await reader.query(query,1),[card]);
    assert.equal(files.filter(f => f.includes('/passage/')).length,2);
    assert.equal(files.filter(f => f.includes('/fragment/')).length,1);
    const missing = createReader({base,fetch:async url => url.includes('/passage/') ?
      new Response('',{status:404}) : disk(url)});
    assert.deepEqual(await missing.query(query,1),legacy);
    const controller = new AbortController();
    const cancelled = createReader({base,fetch:async url => {
      if (url.includes('/passage/')) controller.abort();
      return disk(url);
    }});
    await assert.rejects(cancelled.query(query,1,{signal:controller.signal}),{name:'AbortError'});
  }
  assert.deepEqual(previews[0],previews[1]);
});

test('density centres the tightest group of distinct prefixes while first keeps the introduction', () => {
  const text = 'image image image ' + 'x '.repeat(130) + 'image of a distant fisherman ' +
    '水 '.repeat(120) + '東京 image fisherman 👩‍💻';
  const query = 'IMAGE fish fish';
  const marks = parts => parts.filter(s => s.mark).map(s => s.text);
  const reader = createReader({base: fixtureRoot, snippetStrategy: 'density'});
  assert.deepEqual(marks(snippet(text, query)), ['image', 'image', 'image']);
  const best = reader.snippet(text, query, {radius: 24});
  assert.deepEqual(marks(best), ['image', 'fisherman']);
  assert.ok(best.map(s => s.text).join('').includes('東京 image fisherman'));
  assert.deepEqual(best, snippet(text, query, {radius:24, snippetStrategy:'density'}));
  assert.deepEqual(reader.snippet(text, 'image'), snippet(text, 'image'));
  assert.throws(() => createReader({base:fixtureRoot, snippetStrategy:'unknown'}), /snippetStrategy/);
});

test('partial previews retain ties, failures and misleading passages within one bounded lookup', async () => {
  const url = 'https://docs.example/manifest.json';
  const directory = 'passage/' + 'a'.repeat(16) + '.json';
  const file = 'passage/' + 'b'.repeat(16) + '.json';
  for (const mode of ['first', 'full', 'tie', 'missing', 'misleading', 'timeout', 'cancel', 'better']) {
    const calls = [];
    const controller = new AbortController();
    const original = mode === 'full' ? 'go search' : 'go go go';
    const site = fixtureSite(url, (path, bytes) => {
      if (path.startsWith('fragment/')) {
        return Response.json({...JSON.parse(bytes), text: original, passages: directory});
      }
    });
    const reader = createReader({url, snippetStrategy: mode === 'first' ? 'first' : 'coverage',
      timeoutMs: mode === 'timeout' ? 500 : 5000,
      fetch: async (path, init) => {
        if (!path.includes('/passage/')) return site.fetch(path, init);
        const name = new URL(path).pathname.slice(1);
        calls.push(name);
        if (name === directory) {
          const terms = mode === 'tie' ? ['search'] : ['go', 'search'];
          return Response.json([{terms, file}]);
        }
        if (mode === 'missing') return new Response('', {status:404});
        if (mode === 'misleading') return Response.json('search');
        if (mode === 'timeout') return new Promise(() => {});
        if (mode === 'cancel') controller.abort();
        return Response.json('go search guide');
      }});
    const result = reader.query('go sear sear', 1, {signal:controller.signal});
    if (mode === 'cancel') await assert.rejects(result, {name:'AbortError'});
    else assert.equal((await result)[0].text, mode === 'better' ? 'go search guide' : original, mode);
    assert.deepEqual(calls, ['first','full'].includes(mode) ? [] :
      mode === 'tie' ? [directory] : [directory,file], mode);
  }
});

test('Unicode 17 token vectors', () => {
  const rows = JSON.parse(readFileSync(new URL('../crates/indicis/tests/unicode17.json', import.meta.url)));
  for (const [text, simple, full] of rows) {
    assert.deepEqual(analyse(text, 'simple-2'), simple);
    assert.deepEqual(analyse(text, 'simple-2-full'), full);
  }
});

for (const id of ['simple-1','simple-2','simple-2-full']) {
test(id + ' matches and highlights across publishers',
  {skip: !process.env.INDICIS_BIN}, async t => {
  const {mkdtempSync, rmSync} = await import('node:fs');
  const {tmpdir} = await import('node:os');
  const root = mkdtempSync(join(tmpdir(), 'indicis-scripts-'));
  t.after(() => rmSync(root, {recursive:true, force:true}));
  const docs = {greek:'ΜΈΣΟΣ', russian:'ПРИВЕТ Ёлка', ukrainian:'КИЇВ', latin:'café', mixed:'сat', german:'🎈 Straße',
    late:'image ' + 'water '.repeat(350) + 'image ΣΊΓΜΑΣ'};
  const input = JSON.stringify(Object.entries(docs).map(([id, body]) => ({id, url:'/'+id, title:'', body})));
  const go = join(root,'go'), rust = join(root,'rust');
  execFileSync(process.env.INDICIS_BIN, ['publish',rust,'--no-fuzzy','--analyser',id,'--passages'], {input});
  execFileSync(goPublisher, [go,id], {input});
  for (const base of [go,rust]) {
    const reader = createReader({base,fetch: async url => new Response(readFileSync(url))});
    const modern = id !== 'simple-1';
    if (modern) {
      const [hit] = await reader.query('σίγμας');
      assert.ok(hit.text.includes('ΣΊΓΜΑΣ'));
      assert.deepEqual(reader.analyse('ς'), ['σ']);
      assert.equal(reader.countMatches('ς Σ','σ'), 2);
      assert.deepEqual(reader.highlight('🎈 cafe\u0301', 'café').filter(p => p.mark),
        [{text:'cafe\u0301',mark:true}]);
      const input = JSON.stringify({text:'μέσος',limit:10,fuzzy:false});
      const hits = JSON.parse(execFileSync(process.env.INDICIS_BIN, ['colophon',base], {input}));
      assert.deepEqual(hits.map(h => h.id), ['greek']);
    }
    for (const [query, expected] of [
      ['μέσοσ','greek'], ['μέσος',modern ? 'greek' : null], ['прив','russian'], ['ёлка','russian'],
      ['елка',null], ['київ','ukrainian'], ['киив',null], ['café','latin'],
      ['cafe\u0301',modern ? 'latin' : null], ['strasse',id === 'simple-2-full' ? 'german' : null], ['cat',null], ['сat','mixed'],
    ]) {
      const hits = await reader.query(query);
      assert.deepEqual(hits.map(h => h.id), expected ? [expected] : [], query);
      if (expected) assert.ok(reader.snippet(hits[0].text, query).some(s => s.mark), query);
    }
  }
});
}

test('prefetch warms only initial postings and honours cancellation', async () => {
  const base = join(here, 'fixture');
  const calls = [];
  const reader = createReader({base, fetch: async url => {
    calls.push(url.slice(base.length + 1));
    return new Response(readFileSync(url));
  }});
  await assert.rejects(reader.prefetch('rust', {signal:AbortSignal.abort()}), {name:'AbortError'});
  assert.deepEqual(calls, []);
  await reader.prefetch('rust ru');
  assert.deepEqual(calls, ['manifest.json','index/245f6da509ad980a.json.gz']);
  await reader.query('rust', 1);
  assert.equal(calls.length, 3);
  assert.match(calls[2], /^fragment\//);
});

test('fields-only Go publications share original cards and late passages in both readers',
  {skip: !process.env.INDICIS_BIN}, async t => {
  const {mkdtempSync, rmSync} = await import('node:fs');
  const {tmpdir} = await import('node:os');
  const base = mkdtempSync(join(tmpdir(), 'indicis-fields-'));
  t.after(() => rmSync(base, {recursive:true, force:true}));
  const input = JSON.stringify([{id:'guide',title:'Original',url:'/guide',body:'intro '.repeat(300)+'lateword'}]);
  execFileSync(goPublisher, [base,'simple-1','fields'], {input});
  for (const open of [createReader,(await import('./dist/reader.js')).createReader]) {
    const reader = open({base,fetch:async url => new Response(readFileSync(url))});
    const [hit] = await reader.query('lateword');
    assert.equal(hit.title,'Original');
    assert.ok(hit.text.includes('lateword'));
  }
});

test('oversized Go bodies still rank without disabling other pages’ passages',
  {skip: !process.env.INDICIS_BIN}, async t => {
  const {mkdtempSync, rmSync} = await import('node:fs');
  const {tmpdir} = await import('node:os');
  const base = mkdtempSync(join(tmpdir(), 'indicis-oversize-'));
  t.after(() => rmSync(base, {recursive:true, force:true}));
  const body = 'intro '.repeat(300);
  const input = JSON.stringify([
    {id:'large', url:'/large', body:body + ' '.repeat(1 << 20) + 'lateword'},
    {id:'normal', url:'/normal', body:body + 'lateword'},
  ]);
  execFileSync(goPublisher, [base], {input});
  const reader = createReader({base,fetch:async url => new Response(readFileSync(url))});
  const hits = await reader.query('lateword');
  assert.deepEqual(hits.map(h => h.id), ['large','normal']);
  assert.ok(hits[0].text.startsWith('intro') && !hits[0].text.includes('lateword'));
  assert.ok(hits[1].text.includes('lateword'));
  const rust = JSON.parse(execFileSync(process.env.INDICIS_BIN, ['colophon',base],
    {input:JSON.stringify({text:'lateword',limit:10,fuzzy:false})}));
  assert.deepEqual(rust.map(h => h.id), hits.map(h => h.id));
  rust.forEach((hit, i) => assert.ok(Math.abs(hit.score - hits[i].score) < 1e-9));
});

test('fuzzy presentation uses the source and hit selected by ranking', async () => {
  function site(spelling, reverse = false) {
    const ids = [...'0123456789', '\ue000', '𐐨'];
    const docs = Object.fromEntries(ids.map(id => [id, {len:1, frag:id}]));
    const rows = ids.map(id => [id,1]);
    if (reverse) rows.reverse();
    const range = file => [{lo:'$',hi:'z',file}];
    return createReader({base:'site',fetch:async path => {
      const file = path.slice(5);
      if (file === 'manifest.json') return Response.json({
        v:1,analyzer:'simple-2',docCount:ids.length,avgdl:1,bm25:{k1:1.2,b:0.75},
        shards:range('words'),trigrams:range('grams'),docs,
      });
      const other = 'grayscole';
      if (file === 'words') return new Response(gzipSync(JSON.stringify({
        [spelling]:rows.filter(([id]) => id !== '1'), [other]:[['1',1]],
      })));
      if (file === 'grams') return new Response(gzipSync(JSON.stringify({ysc:[spelling,other]})));
      const title = file === '1' ? other : spelling;
      return Response.json({url:'/'+file,title,text:title,excerpt:title});
    }});
  }
  const a = site('greyscale'), b = site('grayscile', true);
  const q = 'grayscale';
  const hits = await a.query(q, 0);
  assert.equal(hits.length,12);
  const ranked = await a.rank(q,0);
  await a.query('grey');
  assert.deepEqual(await a.hydrate(ranked),hits);
  for (const hit of hits) {
    assert.equal(a.countMatches('greyscale grayscole',hit.match),1);
    assert.equal(highlight(hit.title,hit.match)[0].mark,true);
  }
  const multi = createMultiReader([{name:'a',reader:a},{name:'b',reader:b}]);
  const results = await multi.query(q,0);
  assert.equal(results.length,24);
  for (const hit of results) {
    assert.equal(countMatches('greyscale grayscole grayscile',hit.match),1);
    assert.equal(countMatches(hit.title,hit.match),1);
    if (hit.source === 'b') assert.equal(countMatches('greyscale',hit.match),0);
  }
});

test('fuzzy alternatives count once in passage coverage and density',
  {skip: !process.env.INDICIS_BIN}, async t => {
  const {mkdtempSync, rmSync} = await import('node:fs');
  const {tmpdir} = await import('node:os');
  const root = mkdtempSync(join(tmpdir(),'indicis-fuzzy-'));
  t.after(() => rmSync(root,{recursive:true,force:true}));
  const base = join(root,'site');
  const gap = 'intro '.repeat(340);
  const input = JSON.stringify([
    {id:'late',url:'/late',title:'Greyscale',body:gap+'Greyscale masks'},
    {id:'mixed',url:'/mixed',title:'Masks',body:'Greyscale grayscole '+gap+'Greyscale masks'},
    {id:'early',url:'/early',title:'Masks',body:'Greyscale masks '+gap},
  ]);
  execFileSync(process.env.INDICIS_BIN,['publish',base,'--passages'],{input});
  const calls = [];
  const reader = createReader({base,snippetStrategy:'density',fetch:async url => {
    calls.push(url);
    return new Response(readFileSync(url));
  }});
  const ranked = await reader.rank('grayscale',0);
  assert.ok(!calls.some(url => /\/(fragment|passage)\//.test(url)));
  const rows = await reader.hydrate(ranked);
  assert.deepEqual(rows,await reader.query('grayscale',0));
  assert.deepEqual(rows.map(h=>[h.id,h.score]),ranked.map(h=>[h.id,h.score]));
  for (const hit of rows) {
    assert.ok(hit.text.includes('Greyscale'));
    assert.equal(reader.snippet(hit.text,hit.match).find(s=>s.mark).text,'Greyscale');
  }
  const late = rows.find(h=>h.id==='late');
  assert.equal(reader.highlight(late.title,late.match)[0].mark,true);
  assert.equal(reader.countMatches('greyscale greyscales grayscole',late.match),1);
  const mixed = (await reader.query('grayscale masks',0)).find(h=>h.id==='mixed');
  assert.ok(mixed.text.includes('Greyscale masks'));
  const text = 'Greyscale grayscole '+gap+'Greyscale masks';
  const marks = snippet(text,mixed.match,{radius:25,snippetStrategy:'density'}).filter(s=>s.mark);
  assert.deepEqual(marks.map(s=>s.text),['Greyscale','masks']);
  const [exact] = await reader.query('grey');
  assert.equal(reader.countMatches('grayscole',exact.match),0);
});

test('large fuzzy groups preserve whole words and count each occurrence once', () => {
  const words = Array.from({length: 20}, (_, i) => 'greyscale' + i);
  const match = {analyser:'simple-2',terms:[Object.freeze(words),'grey']};
  assert.equal(countMatches('Greyscale0 greyscale19',match),2);
  const fuzzy = {analyser:'simple-2',terms:[match.terms[0]]};
  assert.equal(countMatches('Greyscale0 greyscale19 greyscale190',fuzzy),2);
  assert.deepEqual(highlight('Greyscale19',fuzzy),[{text:'Greyscale19',mark:true}]);
});

test('query budgets apply before deduplication and leave previews independent',async () => {
  const reader = createReader({base:join(here,'fixture')+'/',fetch:async url=>new Response(readFileSync(url))});
  for (const q of [' '.repeat(4095)+'λ','rust '.repeat(65),'a'.repeat(129)]) {
    await assert.rejects(reader.query(q), RangeError);
    await assert.rejects(reader.prefetch(q), RangeError);
  }
  assert.equal(countMatches('rust '.repeat(5000),'rust'),5000);
  assert.deepEqual(await reader.query(' '.repeat(4096)),[]);
});

test('fuzzy expansion counts unique candidates across pages',async () => {
  const {newCandidate} = await import('./src/pages.js');
  const seen = new Set();
  for(let i=0;i<10000;i++) assert.equal(newCandidate(seen,String(i)),true);
  assert.equal(newCandidate(seen,'0'),false);
  assert.throws(()=>newCandidate(seen,'extra'),RangeError);
});
