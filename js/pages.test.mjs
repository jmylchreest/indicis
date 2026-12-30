import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {gzipSync} from 'node:zlib';
import {createReader} from './search.js';
import {createReader as modular} from './dist/reader.js';

test('paged readers follow both sides of a hot key and fetch only selected cards', async () => {
  const objects = new Map();
  function put(value, directory='index') {
    const bytes = directory === 'index' ? gzipSync(JSON.stringify(value)) : Buffer.from(JSON.stringify(value));
    const hash = createHash('sha256').update(bytes).digest('hex');
    const file = directory+'/'+hash+'.json'+(directory === 'index' ? '.gz' : '');
    objects.set(file,bytes);
    return file;
  }
  const fragment = put({title:'Winner',url:'/b',excerpt:'winner'},'fragment');
  const left = put([['hello','a',1,2]]);
  const right = put([['hello','b',2,2]]);
  const pages = {
    documents:{height:0,file:put([['a','fragment/'+'0'.repeat(64)+'.json',0,0],['b',fragment,0,0]])},
    terms:{height:1,file:put([['hello','hello',left],['hello','hello',right]])},
    grams:{height:0,file:put([['$he','hello',0,0]])},
  };
  const root = {v:4,analyzer:'simple-1',bm25:{k1:1.2,b:0.75},docCount:2,avgdl:2,pages};
  objects.set('manifest.json',JSON.stringify(root));
  const reads = [];
  const opts = {base:'site/',fetch:async url=>{
    const key = url.slice(5);
    reads.push(key);
    assert.ok(objects.has(key),key);
    return new Response(objects.get(key));
  }};
  for (const open of [createReader,modular]) {
    reads.length = 0;
    const reader = open(opts);
    for (const query of ['hell','hellp']) {
      const [hit] = await reader.query(query,1);
      assert.equal(hit.id,'b');
      assert.equal(hit.title,'Winner');
    }
    assert.equal(reads.filter(key=>key==='manifest.json').length,1);
    assert.equal(reads.filter(key=>key.startsWith('fragment/')).length,1);
  }
  const collection = {v:5,analyzer:'simple',docCount:2,documents:pages.documents,
    projections:[{avgdl:2,terms:pages.terms,grams:pages.grams}],
    engines:{
      plain:{type:'bm25',ranking:'bm25',bm25:root.bm25,index:0},
      boosted:{type:'fields',ranking:'bm25f',bm25:root.bm25,
        fields:[{name:'title',weight:2,index:0}]},
    },
    plans:{default:{engines:['plain','boosted'],fusion:'sum',weights:[1,1]}}};
  objects.set('manifest.json',JSON.stringify(collection));
  for (const open of [createReader,modular]) {
    reads.length = 0;
    const reader = open(opts);
    for (const query of ['hell','hellp']) {
      const [hit] = await reader.query(query,1);
      assert.equal(hit.id,'b');
      const expected = Math.log(1.2)*(2*2.2/3.2 + 4*2.2/5.2);
      assert.ok(Math.abs(hit.score-expected)<1e-12);
    }
    assert.equal(reads.filter(key=>key===left).length,1);
    assert.equal(reads.filter(key=>key.startsWith('fragment/')).length,1);
  }
  for (const invalid of [{documents:null},{equality:{}},{docCount:0},{projections:[]}]) {
    objects.set('manifest.json',JSON.stringify({...collection,...invalid}));
    await assert.rejects(createReader(opts).query('hell'));
  }
  objects.set('manifest.json',JSON.stringify(root));
  objects.set(left,objects.get(right));
  await assert.rejects(createReader(opts).query('hell'),/Invalid paged index/);
});
