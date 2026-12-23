import {gzipSync} from 'node:zlib';
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import * as standalone from './search.js';
import * as modular from './dist/reader.js';

const fixture = new URL('../crates/indicis/tests/colophon/fixture/', import.meta.url);
function site(reads = []) {
  return {base:'/',fetch:async path => {
    reads.push(path);
    return new Response(readFileSync(new URL(path.slice(1),fixture)));
  }};
}

for (const [name,api] of Object.entries({standalone,modular})) {
  test(name+' text tools preserve prefix, fuzzy and Unicode match evidence', async () => {
    const text=await api.loadTextTools();
    const title='🎈 Go going Go gone';
    assert.deepEqual(text.matchRanges(title,'go').map(({start,end})=>title.slice(start,end)),
      ['Go','going','Go','gone']);
    assert.deepEqual(text.matchedTerms(title,'go'),['go','going','gone']);
    const match={analyser:'simple-1',terms:[['go','gone']]};
    assert.deepEqual(text.matchedTerms(title,match),['go','gone']);
    assert.equal(text.countMatches(title,match),3);
    assert.deepEqual(text.highlight(title,match),standalone.highlight(title,match));
    const preview='Go '+'x '.repeat(40)+'gone';
    const parts=text.snippet(preview,match,{max:12,radius:6,snippetStrategy:matches=>matches.length-1});
    assert.deepEqual(parts.filter(p=>p.mark).map(p=>p.text),['gone']);
    assert.throws(()=>text.snippet(title,match,{snippetStrategy:()=>99}),RangeError);
    for (const analyser of ['identifier','identifier-1']) {
      const code=await api.loadTextTools({analyser});
      assert.deepEqual(code.analyse('HTTPServer2File_cmd_mcpTools'),['http','server2','file','cmd','mcp','tools']);
      assert.deepEqual(code.matchRanges('🎈HTTPServer','server'),[{start:6,end:12,term:'server'}]);
    }
    const full=await api.loadTextTools({analyser:'simple-2-full'});
    assert.deepEqual(full.analyse('Straße'),['strasse']);
    assert.deepEqual(full.matchRanges('Straße','strass'),[{start:0,end:6,term:'strasse'}]);
    await assert.rejects(api.loadTextTools({analyser:'unknown'}));
  });

  test(name+' description and lifecycle are generation scoped', async () => {
    const reads=[];
    const reader=api.createReader(site(reads));
    const info=await reader.describe();
    assert.equal(info.version,1);
    assert.equal(info.engines.main.type,'bm25-v1');
    info.plans.default.engines.length=0;
    assert.deepEqual((await reader.describe()).plans.default.engines,['main']);
    assert.deepEqual(reads,['/manifest.json']);
    const hits=await reader.rank('go',1);
    reader.clearCache();
    await assert.rejects(reader.hydrate(hits),/stale/);
    const next=await reader.rank('go',1);
    await reader.refresh();
    await assert.rejects(reader.hydrate(next),/stale/);
    assert.equal(reads.filter(path=>path==='/manifest.json').length,3);
    reader.dispose();
    reader.dispose();
    await assert.rejects(reader.describe(),/disposed/);
    await assert.rejects(reader.query('go'),/disposed/);
    await assert.rejects(reader.refresh(),/disposed/);
  });

  test(name+' clearing cancels pending requests and prevents stale writes', async () => {
    let begin;
    const started=new Promise(resolve=>{begin=resolve;});
    let first=true;
    const reader=api.createReader({base:'/',fetch(path,{signal}) {
      if (!first) return site().fetch(path);
      first=false;
      return new Promise((_,reject)=>{
        signal.addEventListener('abort',()=>reject(signal.reason));
        begin();
      });
    }});
    const pending=reader.query('go');
    await started;
    reader.clearCache();
    await assert.rejects(pending,{name:'AbortError'});
    assert.ok((await reader.query('go')).length);
  });

  test(name+' policy runs before limits and preserves opaque hits, URLs and evidence',async()=>{
    const raw=await api.createReader(site()).rank('go',0);
    const reads=[];
    const reader=api.createReader({...site(reads),
      filter:({id},ctx)=>ctx.query==='go' && id!==raw[0].id,
      rerank:({score})=>-score,
      transform:hit=>({label:hit.title,id:'fake',url:'bad',match:null}),
    });
    const ranked=await reader.rank('go',1);
    assert.equal(ranked[0].id,raw.at(-1).id);
    assert.ok(!reads.some(path=>path.includes('fragment/')));
    const [hit]=await reader.hydrate(ranked);
    assert.equal(hit.label,hit.title);
    assert.equal(hit.id,ranked[0].id);
    assert.notEqual(hit.url,'bad');
    assert.ok(hit.match);
    assert.deepEqual(await reader.query('go',1),[hit]);
    assert.deepEqual(await api.createMultiReader([{name:'local',reader}]).query('go',1),
      [{...hit,source:'local'}]);
    for(const opts of [{filter:()=>1},{rerank:()=>Infinity},{transform:()=>null}]) {
      await assert.rejects(api.createReader({...site(),...opts}).query('go'),TypeError);
    }
  });

  test(name+' telemetry isolates observer failures and identifies unavailable sources',async()=>{
    const events=[];
    const hooks={
      onQueryStart:()=>{throw Error('observer');},
      onQueryEnd:event=>events.push(event),
      onLoad:async event=>{events.push(event);throw Error('observer');},
      onCacheHit:event=>events.push({cached:event.kind}),
      onSourceError:event=>events.push(event),
    };
    const reader=api.createReader({...site(),hooks});
    await reader.query('go',1);
    await reader.query('go',1);
    assert.ok(events.some(e=>e.cached==='fragment'));
    assert.ok(events.some(e=>e.kind==='engine'));
    assert.equal(events.filter(e=>e.status==='success' && e.count===1).length,2);
    await assert.rejects(reader.query('go',1,{signal:AbortSignal.abort()}));
    assert.equal(events.at(-1).status,'aborted');
    await assert.rejects(reader.query('go',1,{plan:'absent'}));
    assert.equal(events.at(-1).status,'error');
    const multi=api.createMultiReader([{name:'local',reader},{name:'offline',reader:{
      query:async()=>{throw Error('secret');},
    }}],{hooks});
    assert.equal((await multi.query('go',1)).length,1);
    assert.ok(events.some(e=>e.source==='offline'));
    assert.ok(!JSON.stringify(events).includes('secret'));
    assert.ok(events.every(e=>!('query' in e)));
  });
}

test('standalone snippet prefers the per-call strategy and keeps the reader default',()=>{
  const reader=standalone.createReader({...site(),snippetStrategy:()=>0});
  const preview='go '+'x '.repeat(40)+'gone';
  const options={max:12,radius:6};
  const marked=opts=>reader.snippet(preview,'go',opts).find(p=>p.mark)?.text;
  assert.equal(marked({...options,snippetStrategy:()=>1}),'gone');
  assert.equal(marked(options),'go');
});

for (const [name,api] of Object.entries({standalone,modular})) {
  test(name+' custom abort reasons survive direct, hybrid and federated queries',async()=>{
    const statuses=[];
    const hooks={onQueryEnd:({status})=>statuses.push(status)};
    const reader=api.createReader({...site(),hooks});
    const multi=api.createMultiReader([{name:'site',reader}],{hooks});
    const hybrid=api.createHybridReader({lexical:reader,semantic:reader,hooks});
    for(const target of [reader,multi,hybrid]) {
      const reason=new Error('superseded');
      await assert.rejects(target.query('go',1,{signal:AbortSignal.abort(reason)}),err=>err===reason);
      assert.equal(statuses.at(-1),'aborted');
    }
  });
  test(name+' loads cards only for the requested results and defaults to ten',async()=>{
    const ids=Array.from({length:13},(_,i)=>'guide'+i);
    const manifest={
      v:1,analyzer:'simple-1',docCount:ids.length,avgdl:1,bm25:{k1:1.2,b:0.75},
      docs:Object.fromEntries(ids.map(id=>[id,{len:1,frag:id+'.json'}])),
      shards:[{lo:'g',hi:'g',file:'terms'}],
    };
    for(const [args,count] of [[[],10],[[3],3],[[0],ids.length]]) {
      const cards=[];
      const reader=api.createReader({base:'/',fetch:async path=>{
        if(path==='/manifest.json') return Response.json(manifest);
        if(path==='/terms') return new Response(gzipSync(JSON.stringify({guide:ids.map(id=>[id,1])})));
        cards.push(path);
        return Response.json({title:path,url:path,excerpt:'preview'});
      }});
      const hits=await reader.query('guide',...args);
      assert.equal(hits.length,count);
      assert.deepEqual(cards.sort(),hits.map(hit=>'/'+hit.id+'.json').sort());
    }
  });
  test(name+' combined queries and prefetch reuse projection shards and respect cancellation',async()=>{
    const letters=[...'abcd'];
    const index=prefix=>({
      v:1,analyzer:'simple-1',docCount:1,avgdl:4,bm25:{k1:1.2,b:0.75},
      docs:{guide:{len:4,frag:'guide.json'}},
      shards:letters.map(ch=>({lo:ch,hi:ch,file:prefix+ch})),
    });
    const manifest={v:2,analyzer:'simple-1',engines:{
      all:{type:'bm25-v1',ranking:'bm25-v1',index:index('all')},
      parts:{type:'fields-v1',ranking:'best-field-v1',fields:['title','body'].map(name=>({
        name,weight:1,index:index(name),
      }))},
    },plans:{default:{engines:['all','parts'],fusion:'rrf-v1'}}};
    for (const action of ['query','prefetch','cancel']) {
      const controller=new AbortController();
      const reason=new Error('replaced');
      let status;
      const shards=[];
      let cards=0;
      const reader=api.createReader({base:'/',hooks:{onQueryEnd:e=>{status=e.status;}},fetch:async path=>{
        if(path==='/manifest.json') return Response.json(manifest);
        if(path==='/guide.json') {
          cards++;
          return Response.json({title:'guide',url:'/guide',excerpt:'preview'});
        }
        shards.push(path);
        if(action==='cancel') controller.abort(reason);
        return new Response(gzipSync(JSON.stringify({[path.at(-1)]:[['guide',1]]})));
      }});
      if(action==='cancel') {
        await assert.rejects(reader.query('a b c d',1,{signal:controller.signal}),err=>err===reason);
        assert.equal(status,'aborted');
        assert.equal(cards,0);
        continue;
      }
      await reader[action]('a b c d');
      const expected=['all','title','body'].flatMap(prefix=>letters.map(ch=>'/'+prefix+ch)).sort();
      assert.deepEqual(shards.sort(),expected);
      assert.equal(cards,action==='prefetch'?0:1);
      const [hit]=await reader.query('a b c d',1);
      assert.equal(hit.text,null);
      assert.equal(hit.score,2/61);
      assert.deepEqual(shards.sort(),expected);
      assert.equal(cards,1);
    }
  });
}

for (const [name,api] of Object.entries({standalone,modular})) {
  test(name+' v3 uses stable identifiers and hydrates only selected cards', async () => {
    const base = JSON.parse(readFileSync(new URL('manifest.json',fixture),'utf8'));
    const documents = Object.keys(base.docs).sort();
    const {avgdl,shards,bm25} = base;
    const manifest = {v:3,analyzer:'simple',documents,fragments:'metadata/cards.json.gz',
      projections:[{avgdl,shards,trigrams:base.trigrams ?? [],lengths:documents.map(id=>base.docs[id].len)}],
      engines:{plain:{type:'bm25',ranking:'bm25',bm25,index:0}},
      plans:{default:{engines:['plain']}}};
    const reads = [];
    const reader = m => api.createReader({base:'/',fetch:async path=>{
      reads.push(path);
      if (path==='/manifest.json') return Response.json(m);
      if (path==='/metadata/cards.json.gz') return new Response(gzipSync(JSON.stringify(documents.map(id=>base.docs[id].frag))));
      return new Response(readFileSync(new URL(path.slice(1),fixture)));
    }});
    const r = reader(manifest);
    assert.deepEqual(await r.loadManifest(),manifest);
    assert.equal((await r.describe()).engines.plain.type,'bm25');
    const rows = await r.rank('rust',1);
    assert.equal(rows.length,1);
    assert.ok(!reads.some(p=>/metadata|fragment/.test(p)));
    assert.equal((await r.hydrate(rows))[0].id,rows[0].id);
    assert.equal(reads.filter(p=>p.includes('fragment')).length,1);
    for (const patch of [{v:4},{analyzer:'simple-1'},{documents:[...documents].reverse()},
      {fragments:'../private.json.gz'},{engines:{plain:{...manifest.engines.plain,index:1}}},
      {engines:{plain:{...manifest.engines.plain,type:'bm25-v1'}}}]) {
      await assert.rejects(reader({...manifest,...patch}).loadManifest());
    }
  });
}

for (const [name,api] of Object.entries({standalone,modular})) {
  function compactReader(postings, k1=1.2, documents=['a','b']) {
    const manifest = {v:3,analyzer:'simple',documents,fragments:documents.map(id=>'fragment/'+id+'.json'),
      projections:[{avgdl:2,lengths:documents.map(()=>2),trigrams:[],shards:[{lo:'r',hi:'r',file:'index/r.json.gz'}]}],
      engines:{plain:{type:'bm25',ranking:'bm25',bm25:{k1,b:0.75},index:0}},
      plans:{default:{engines:['plain']}}};
    return api.createReader({base:'/',fetch:async path=>path==='/manifest.json'
      ? Response.json(manifest)
      : new Response(gzipSync(JSON.stringify({rust:postings})))});
  }

  test(name+' v3 rejects malformed tuples, duplicate IDs and oversized posting lists', async () => {
    for (const postings of [[['a',1,3]],[['a']],[null],[['a',1],['a',1]],[['a',1],['b',1],['a',1]]]) {
      const reader = compactReader(postings);
      for (let i=0;i<2;i++) await assert.rejects(reader.rank('rust',1),/Invalid compact posting/);
    }
  });

  test(name+' v3 follows Rust BM25 evaluation order for extreme finite k1', async () => {
    const reader = compactReader([['a',2]],1e308,['a']);
    const [hit] = await reader.rank('rust',1);
    assert.ok(Math.abs(hit.score - 0.5753641449035617) < 1e-15);
    // With two documents the larger IDF makes the native numerator overflow too.
    await assert.rejects(compactReader([['a',2]],Number.MAX_VALUE).rank('rust',1),/Invalid BM25 score/);
  });
}

for (const [name,api] of Object.entries({standalone,modular})) {
  for (const v of [2,3]) {
    test(name+' v'+v+' applies metadata equality to each branch before RRF', async () => {
      const ids = ['a','b','c'];
      const bm25 = {k1:1.2,b:0.75};
      const shards = [{lo:'s',hi:'s',file:'terms'}];
      const index = {v:1,analyzer:'identifier-1',docCount:3,avgdl:1,bm25,shards,
        docs:Object.fromEntries(ids.map(id=>[id,{len:1,frag:id+'.json'}]))};
      const projection = v===3 ? 0 : index;
      const suffix = v===3 ? '' : '-v1';
      const manifest = {v,analyzer:v===3?'identifier':'identifier-1',
        equality:{kind:{a:'type',b:'func',c:'func'},file:{a:'a.go',c:''}},
        engines:{
          all:{bm25,type:'bm25'+suffix,ranking:'bm25'+suffix,index:projection},
          parts:{bm25,type:'fields'+suffix,ranking:'best-field'+suffix,
            fields:[{name:'title',index:projection,weight:2}]},
        },plans:{default:{engines:['all','parts'],fusion:'rrf'+suffix}}};
      if (v===3) Object.assign(manifest,{documents:ids,fragments:ids.map(id=>id+'.json'),
        projections:[{lengths:[1,1,1],avgdl:1,shards,trigrams:[]}]});
      const cards=[];
      const reader=api.createReader({base:'/',fetch:async path=>{
        if(path==='/manifest.json') return Response.json(manifest);
        if(path==='/terms') return new Response(gzipSync(JSON.stringify({server:ids.map(id=>[id,1])})));
        cards.push(path);
        return Response.json({title:path,url:path,excerpt:'preview'});
      }});
      assert.deepEqual((await reader.describe()).equality,['kind','file']);
      assert.equal((await reader.rank('HTTPServer',1))[0].id,'a');
      const options={equality:{kind:'func',file:''}};
      assert.deepEqual(await reader.rank('HTTPServer',1,options),[{id:'c',score:2/61}]);
      assert.deepEqual(cards,[]);
      assert.equal((await reader.query('HTTPServer',1,options))[0].id,'c');
      assert.deepEqual(cards,['/c.json']);
      assert.deepEqual(await reader.query('server',1,{equality:{kind:'FUNC'}}),[]);
      for (const equality of [{},{missing:'x'},{kind:1},null]) {
        await assert.rejects(reader.query('server',1,{equality}));
      }
    });
  }
}
