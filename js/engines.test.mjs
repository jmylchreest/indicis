import test from 'node:test';
import assert from 'node:assert/strict';
import {createReader} from './dist/reader.js';

test('untrusted engine declarations never select executable URLs', async () => {
  for (const extra of [{engine:'https://bad.example/'},{required:['new']},{module:'./evil.js'},{v:7}]) {
    let calls=0;
    const reader=createReader({base:'/',fetch:async()=>{
      calls++;
      return Response.json({v:1,analyzer:'simple-1',docCount:0,avgdl:0,docs:{},bm25:{k1:1.2,b:0.75},shards:[],...extra});
    }});
    await assert.rejects(reader.query('hi'), /Unsupported|Invalid/);
    assert.equal(calls,1);
  }
});

import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {engines,createMultiReader} from './dist/reader.js';
import * as legacy from './search.js';

const root = fileURLToPath(new URL('../crates/indicis/tests/colophon/',import.meta.url));
function fixture(name='fixture') {
  const base=root+name+'/';
  return {base,fetch:async path => new Response(readFileSync(path))};
}
function sample() {
  const index=JSON.parse(readFileSync(fixture().base+'manifest.json'));
  return {v:2,analyzer:index.analyzer,optional:['future'],engines:{
    title:{type:'fields-v1',ranking:'best-field-v1',fields:[{name:'title',weight:2,index}]},
  }, plans:{default:{engines:['title']}}};
}
function site(data, calls=[]) {
  const {base,fetch}=fixture();
  return {base,fetch:async path=>{
    calls.push(path);
    return path.endsWith('manifest.json') ? Response.json(data) : fetch(path);
  }};
}

test('modular v1 matches standalone cards and scores on historical fixtures', async () => {
  for(const name of ['fixture','unicode','casing']) {
    const opts=fixture(name);
    const a=createReader(opts), b=legacy.createReader(opts);
    const queries=JSON.parse(readFileSync(opts.base+'expected.json'));
    for(const q of Object.keys(queries)) {
      assert.deepEqual(await a.query(q,0),await b.query(q,0));
    }
  }
});

test('invalid plans and malformed engine parameters fail before shards', async () => {
  for(const mutate of [
    m=>m.engines.title.type='constructor', m=>m.engines.title.type='https://example.org/x.js',
    m=>m.engines.title.ranking='best-field-v2', m=>m.required=['code'],
    m=>m.engines.title.fields[0].weight=0, m=>m.engines.title.fields[0].weight=101,
    m=>m.engines.title.fields[0].index.bm25.b=-1, m=>m.engines.title.module='evil',
    m=>m.plans.default.engines=['absent'],m=>m.plans.default.fusion='unknown',
    m=>m.engines.title.fields[0].index.analyzer='simple-2',
  ]) {
    const data=sample(), calls=[];
    mutate(data);
    await assert.rejects(createReader(site(data,calls)).query('go'), /Unsupported|Invalid/);
    assert.equal(calls.length,1);
  }
  await assert.rejects(createReader(site(sample())).query('go',1,{plan:'missing'}),/plan/);
});

test('loaders share pending code, recover from failure and isolate cancellation', async () => {
  let attempts=0,release,started;
  const loading=new Promise(resolve=>started=resolve);
  const wait=new Promise(resolve=>release=resolve);
  const load=Object.assign(async ()=>{
    if(++attempts===1) throw Error('offline');
    started();
    await wait;
    return engines['fields-v1']();
  },engines['fields-v1']);
  const opts={...site(sample()),engines:{'fields-v1':load}};
  const a=createReader(opts), b=createReader(opts);
  await assert.rejects(a.rank('go'),/offline/);
  const ac=new AbortController();
  const first=a.rank('go',1,{signal:ac.signal});
  const second=b.rank('go',1);
  await loading;
  ac.abort();
  await assert.rejects(first,{name:'AbortError'});
  release();
  const hits=await second;
  assert.equal(attempts,2);
  assert.equal(hits.length,1);
  await assert.rejects(a.hydrate(hits),/Foreign/);
  await assert.rejects(b.hydrate([{...hits[0]}]),/Foreign/);
  assert.equal((await b.hydrate(hits))[0].id,hits[0].id);
});

test('federation retains source-local hits across engines and isolates missing modules', async () => {
  const multi=createMultiReader([
    {name:'a',reader:createReader(fixture())},
    {name:'b',reader:createReader(site(sample()))},
    {name:'bad',reader:createReader({...site(sample()),engines:{}})},
  ]);
  const {results,unavailable}=await multi.queryWithStatus('go',2);
  assert.deepEqual(unavailable,['bad']);
  assert.deepEqual(results.map(h=>h.source),['a','b']);
  assert.equal(results[0].id,results[1].id);
  assert.equal(results[1].score,results[0].score*2);
});

test('a restricted registry runs a single engine without the other implementation', async () => {
  const only = {'fields-v1':engines['fields-v1']};
  const fields = createReader({...site(sample()),engines:only});
  assert.equal((await fields.query('go',1)).length,1);
  const missing = createReader({...fixture(),engines:only});
  await assert.rejects(missing.loadManifest(),/Unsupported/);
});

test('a failed remote source invalidates opaque hits from its old generation', async () => {
  const url='https://index.example/';
  let fail=false;
  const reader=createReader({url:url+'index.json',fetch:async path=>{
    if (path===url+'index.json') return Response.json(sample());
    if (fail) return new Response('',{status:503});
    return new Response(readFileSync(fixture().base+path.slice(url.length)));
  }});
  const hits=await reader.rank('go',1);
  fail=true;
  await assert.rejects(reader.hydrate(hits),/failed/);
  fail=false;
  await reader.loadManifest();
  await assert.rejects(reader.hydrate(hits),/stale/);
  assert.equal((await reader.query('go',1)).length,1);
});
