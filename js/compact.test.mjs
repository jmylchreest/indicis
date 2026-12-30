import test from 'node:test';
import assert from 'node:assert/strict';
import {gzipSync} from 'node:zlib';
import {compact} from './src/compact.js';
import * as modular from './src/reader.js';
import * as standalone from './src/standalone.js';

test('v3 validates each external column once per decoded array and generation', async () => {
  const data = {v:3,analyzer:'simple',documents:['a'],fragments:'metadata/cards.json.gz',
    projections:[{avgdl:1,lengths:'metadata/lengths.json.gz',trigrams:[],shards:[]}],
    engines:{plain:{type:'bm25',ranking:'bm25',index:0}},plans:{default:{engines:['plain']}}};
  function open() {
    const layouts = new WeakMap();
    const compiled = compact(data,layouts,()=>{});
    return layouts.get(compiled.engines.plain.index);
  }
  for (const [key,value] of [['lengths',1],['fragments','fragment/a.json']]) {
    let checks = 0;
    const rows = [value];
    Object.defineProperty(rows,0,{get(){checks++;return value;}});
    const column = open()[key];
    await Promise.all([column(()=>rows),column(()=>rows)]);
    await column(()=>rows);
    assert.equal(checks,1);
    const invalid = [null];
    for (let i=0;i<2;i++) await assert.rejects(column(()=>invalid),/Invalid compact/);
    await open()[key](()=>rows);
    assert.equal(checks,2);
  }
});

for (const [name,api] of Object.entries({modular,standalone})) {
  test(name+' compact BM25F scores the distinct document union and saturates once per term', async () => {
    const documents = ['a','b','c','d'];
    const terms = {
      '/title':{red:[['a',1],['b',1]],moon:[['c',1]]},
      '/body':{red:[['b',1],['c',1]],reed:[['b',1]],moon:[['a',1]]},
      '/grams':Object.fromEntries(standalone.trigrams('moon').map(g=>[g,['moon']])),
    };
    const fields = ['title','body'].map((name,index)=>({name,index,weight:1}));
    const projection = ({name,index}) => ({lengths:[1,1+index,1,0],avgdl:(3+index)/4,
      shards:[{lo:'m',hi:'r',file:name}],trigrams:[{lo:'\u0000',hi:'z',file:'grams'}]});
    const engine = {type:'fields',fields,bm25:{k1:1,b:0}};
    const manifest = {v:3,analyzer:'simple',documents,fragments:documents.map(id=>'fragment/'+id+'.json'),
      projections:fields.map(projection),equality:{tag:{c:'only'}},
      engines:{parts:{...engine,ranking:'bm25f'},previous:{...engine,ranking:'best-field'}},
      plans:{default:{engines:['parts']},previous:{engines:['previous']}}};
    const reader = api.createReader({base:'/',fetch:async path=>path==='/manifest.json'
      ? Response.json(manifest) : new Response(gzipSync(JSON.stringify(terms[path])))});
    const red = Math.log(5/3.5), both = red + Math.log(5/2.5);
    for (const q of ['red moon','red red moon','red moo','red monn']) {
      assert.deepEqual(await reader.rank(q),[{id:'a',score:both},{id:'c',score:both},{id:'b',score:red*4/3}],q);
    }
    const prefix = red*3*2/4;
    assert.deepEqual(await reader.rank('re re',1),[{id:'b',score:prefix}]);
    assert.deepEqual(await reader.rank('re red',1),[{id:'b',score:prefix+red*4/3}]);
    assert.deepEqual(await reader.rank('red moon',1,{equality:{tag:'only'}}),[{id:'c',score:both}]);
    assert.equal((await reader.rank('red moon',1,{plan:'previous'}))[0].score,Math.log(5/1.5));
  });
}
