// Adapted from Colophon search (Apache-2.0). Modified for Indicis.
function profile(id) {
  if (id === 'simple-1' || id === 'simple-2' || id === 'simple-2-full') return id;
  throw new Error('Unsupported search index format');
}

function snippetStrategy(value = 'first') {
  if (value === 'first' || value === 'coverage' || value === 'density') return value;
  throw new TypeError('snippetStrategy must be first, coverage or density');
}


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

// A manifest can live in an object store while its links belong to a separate public site.
function httpURL(value, base) {
  // oxlint-disable-next-line no-control-regex -- Reject control bytes before URL normalization.
  if (typeof value !== 'string' || !value || value.trim() !== value || /[\u0000-\u001f\u007f\\]/u.test(value)) {
    throw new TypeError('Invalid search URL');
  }
  const url = new URL(value, base);
  if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password) {
    throw new TypeError('Search URLs require HTTP(S) without credentials');
  }
  return url;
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

export {profile, snippetStrategy, compareCodePoints, withDeadline, readRemoteJSON, requestRemote, httpURL};

// A weighted best field retains its winning match evidence. For RRF retain
// evidence from the first contributing list in the declared plan order.
export function combine(lists, weights) {
  const scores = new Map(), byID = new Map();
  lists.forEach(({ranked,plan}, i) => {
    ranked.forEach(([id,score], rank) => {
      const old = scores.get(id);
      const value = weights ? weights[i]*score : (old ?? 0)+1/(61+rank);
      if (weights && old >= value) return;
      scores.set(id,value);
      if (weights || old === undefined) byID.set(id,plan.byID?.get(id) ?? plan);
    });
  });
  const ranked = [...scores].sort((a,b) => b[1]-a[1] || compareCodePoints(a[0],b[0]));
  return {manifest:lists[0].manifest,ranked,plan:{byID}};
}
