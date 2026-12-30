import {compareCodePoints as cmp} from './composition.js';

function check(ok) {
  if (!ok) throw Error('Invalid paged index');
}
function path(file) {
  return typeof file === 'string' && /^index\/[a-f0-9]{64}\.json\.gz$/u.test(file);
}

export function paged(data, layouts) {
  const {pages, docCount, avgdl} = data;
  check(pages && (docCount > 0 || !pages.terms) && docCount <= 4294967295 && !!pages.documents === (docCount > 0) &&
    !!pages.terms === (avgdl > 0) && (!pages.grams || pages.terms) && !('equality' in data));
  for (const tree of [pages.documents,pages.terms,pages.grams]) {
    check(tree === null || (path(tree?.file) && Number.isInteger(tree.height) && tree.height >= 0 && tree.height <= 16));
  }
  const index = {...data, v:1, docs:{}, shards:[], trigrams:[]};
  layouts.set(index,{pages});
  return index;
}

// Inclusive fences can overlap on a hot key. Truncation only broadens the scan.
export async function walk(tree, keys, prefix, load, consume) {
  if (!tree || !keys.size) return;
  const requested = Array.from(keys);
  const fences = Array.from(keys, key => Array.from(key).slice(0,128).join(''));
  async function visit(file, depth) {
    check(path(file));
    const rows = await load(file);
    check(Array.isArray(rows) && rows.length);
    if (!depth) {
      for (const row of rows) {
        check(Array.isArray(row) && row.length === 4 && typeof row[0] === 'string' && typeof row[1] === 'string');
        if (keys.has(row[0]) || (prefix && requested.some(q => row[0].startsWith(q)))) consume(...row);
      }
      return;
    }
    check(rows.length <= 128);
    let previous;
    for (const [lo,hi,child] of rows) {
      check(typeof lo === 'string' && typeof hi === 'string' && cmp(lo,hi)<=0 &&
        (!previous || cmp(previous,lo)<=0) && path(child));
      previous = hi;
      if (fences.some(q => (cmp(lo,q)<=0 && cmp(q,hi)<=0) || (prefix && lo.startsWith(q)))) {
        await visit(child,depth-1);
      }
    }
  }
  await visit(tree.file, tree.height);
}

export function newCandidate(seen,t) {
  if (seen.has(t)) return false;
  if (seen.size >= 10000) throw new RangeError('Fuzzy candidate limit exceeded');
  seen.add(t);
  return true;
}

export async function matchPages(m, terms, matched, load, grams, fuzzy) {
  const lengths = new Map();
  function append(term,id,tf,length) {
    check(id && Number.isInteger(tf) && tf > 0 && Number.isInteger(length) && tf <= length &&
      length <= 4294967295 && (!lengths.has(id) || lengths.get(id) === length));
    lengths.set(id,length);
    if (!matched.has(term)) matched.set(term,[]);
    const list = matched.get(term);
    check(list.length < m.docCount && (!list.length || cmp(list.at(-1)[0],id)<0));
    list.push([id,tf]);
  }
  await walk(m.pages.terms,new Set(terms),true,load,append);
  const alternatives = new Map(), extra = new Set();
  if (m.pages.grams) for (const q of terms) {
    if ([...matched.keys()].some(t => t.startsWith(q))) continue;
    const candidates = new Set();
    await walk(m.pages.grams,new Set(grams(q)),false,load,(_,t)=>{
      if (!newCandidate(candidates,t) || !fuzzy(q,t)) return;
      if (!alternatives.has(q)) alternatives.set(q,new Map());
      alternatives.get(q).set(t,null);
      if (!matched.has(t)) extra.add(t);
    });
  }
  await walk(m.pages.terms,extra,false,load,append);
  for (const values of alternatives.values()) for (const t of values.keys()) {
    check(matched.has(t));
    values.set(t,matched.get(t));
  }
  return {lengths, fuzzy:alternatives.size ? alternatives : undefined};
}

// Check the stored bytes before decoding. Browsers require a secure context
// for Web Crypto. The caller pins the root for this reader generation.
export async function checkedBody(response,file) {
  const chunks = [];
  let size = 0;
  const reader = response.body.getReader();
  for (;;) {
    const {done,value} = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > 16*1024*1024) {
      await reader.cancel();
      throw RangeError('Oversized static page');
    }
    chunks.push(value);
  }
  const blob = new Blob(chunks);
  const hash = new Uint8Array(await crypto.subtle.digest('SHA-256',await blob.arrayBuffer()));
  const hex = Array.from(hash,b=>b.toString(16).padStart(2,'0')).join('');
  check(file === 'index/'+hex+'.json.gz');
  return blob.stream();
}
