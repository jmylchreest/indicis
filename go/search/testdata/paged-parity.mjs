// Compare Go results with the exact standalone asset served by embed/go.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {webcrypto} from 'node:crypto';

globalThis.crypto ??= webcrypto;
const asset = readFileSync(new URL('../../../embed/go/search.js',import.meta.url));
const {createReader} = await import('data:text/javascript;base64,' + asset.toString('base64'));
const [, ,dir,manifest] = process.argv;
const fetch = async path => new Response(readFileSync(join(dir,path)));
for (const [plan,queries] of Object.entries(JSON.parse(readFileSync(0,'utf8')))) {
  const reader = createReader({base:'./',manifest,plan,fetch});
  for (const [q,expected] of Object.entries(queries)) {
    const hits = await reader.query(q,10);
    assert.deepEqual(hits.map(h=>h.id),expected.map(h=>h.ID),plan+' '+q);
    for (const [i,hit] of hits.entries()) {
      assert.ok(Math.abs(hit.score - expected[i].Score) < 1e-12,plan+' '+q);
      assert.equal(hit.title,expected[i].Title);
      if (q === 'lateword') assert.ok(hit.text.includes(q));
      if (q === 'oversized') assert.ok(!hit.text.includes(q));
    }
  }
}
