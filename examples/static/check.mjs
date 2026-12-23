import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import * as standalone from '../../js/search.js';

const [root, repeat] = process.argv.slice(2);
const expected = JSON.parse(readFileSync(0));
const modular = await import(resolve(root,'reader.js'));
const opts = {base:root,fetch:async url => new Response(readFileSync(url))};
for (const api of [standalone, modular]) {
  const reader = api.createReader(opts);
  // Exercise the actual selected bundle, where simple sites omit unicode.js.
  const {analyser} = await reader.describe();
  const tools = await api.loadTextTools({analyser});
  assert.deepEqual(tools.analyse('Search'), ['search']);
  for (const plan of Object.keys(Object.values(expected)[0])) {
    const queries = Object.keys(expected);
    for (const query of queries) {
      const hits = await reader.query(query,0,{plan});
      const rows = expected[query][plan];
      assert.deepEqual(hits.map(h => h.id),rows.map(r => r[0]),query+' '+plan);
      hits.forEach(({score},i) => assert.ok(Math.abs(score-rows[i][1]) < 1e-9));
    }
    const start=performance.now();
    for(let i=0;i<repeat;i++) for(const q of queries) await reader.query(q,0,{plan});
    const us=(performance.now()-start)*1000/(queries.length*repeat);
    console.log(api===standalone?'Standalone':'Modular',plan,us.toFixed(1),'us/query (warm)');
  }
}
