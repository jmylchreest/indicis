import test from 'node:test';
import assert from 'node:assert/strict';
import {compact} from './src/compact.js';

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
