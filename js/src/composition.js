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

export {compareCodePoints};

const strategies = {
  'rrf-v1': (_, rank) => 1/(60+rank),
  'weighted-rrf-v1': (_, rank, weight) => weight/(60+rank),
  'sum-v1': (score, _, weight) => weight*score,
  'max-v1': (score, _, weight) => weight*score,
};

function requireValid(ok) {
  if (!ok) throw new TypeError('Invalid ranking input');
}

function checkName(name, seen) {
  requireValid(typeof name === 'string' && name.trim() && new TextEncoder().encode(name).length <= 128 &&
    !seen.has(name));
  seen.add(name);
}

// Use the same scoring path for supplied candidates and lazy publication plans.
// Only the public candidate API allocates per-engine explanations.
function fuse(inputs, fusion, explain) {
  if (['rrf','weighted-rrf','sum','max'].includes(fusion)) fusion += '-v1';
  requireValid(Array.isArray(inputs) && inputs.length && inputs.length <= 16 &&
    typeof fusion === 'string' && Object.hasOwn(strategies,fusion));
  const names = new Set(), hits = new Map();
  const maximum = fusion === 'max-v1';
  for (const {engine,weight,ranked,plan} of inputs) {
    checkName(engine,names);
    requireValid(Array.isArray(ranked) && Number.isFinite(weight) && weight>0 && weight<=100 &&
      (fusion !== 'rrf-v1' || weight===1));
    const seen = new Set();
    ranked.forEach((row,i) => {
      const [id,score] = explain ? [row.id,row.score] : row;
      requireValid(typeof id === 'string' && id && !seen.has(id) && Number.isFinite(score));
      seen.add(id);
      const value = strategies[fusion](score,i+1,weight);
      const hit = hits.get(id);
      if (!hit) {
        hits.set(id,{id,score:value,plan:plan?.byID?.get(id) ?? plan,contributions:explain ? [] : null});
      } else if (!maximum) {
        hit.score += value;
      } else if (hit.score < value) {
        hit.score = value;
        hit.plan = plan?.byID?.get(id) ?? plan;
      }
      const current = hits.get(id);
      requireValid(Number.isFinite(value) && Number.isFinite(current.score));
      if (explain) current.contributions.push({engine,rank:i+1,value});
    });
  }
  return [...hits.values()].sort((a,b) => b.score-a.score || compareCodePoints(a.id,b.id));
}

export function combine(lists, {engines,fusion,weights}) {
  const hits = fuse(lists.map((list,i) => ({
    ...list,engine:engines[i],weight:weights?.[i] ?? 1,
  })),fusion,false);
  const ranked = hits.map(({id,score})=>[id,score]);
  const byID = new Map(hits.map(({id,plan})=>[id,plan]));
  return {manifest:lists[0].manifest,ranked,plan:{byID}};
}

export function compose(collections,limit=0) {
  requireValid(Array.isArray(collections) && Number.isSafeInteger(limit) && limit>=0);
  const names = new Set(), results = [];
  let active = collections.map(({source,inputs,fusion})=>{
    checkName(source,names);
    return {source,hits:fuse(inputs,fusion,true)};
  });
  for(let rank=0;active.length;rank++) {
    const next=[];
    for(const list of active) {
      if(rank>=list.hits.length) continue;
      const {id,score,contributions} = list.hits[rank];
      results.push({source:list.source,id,score,contributions});
      if(results.length===limit) return results;
      next.push(list);
    }
    active=next;
  }
  return results;
}
