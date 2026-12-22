import {test,expect} from 'bun:test';
import {evaluate} from './relevance';

test('relevance averages over all queries and counts each target separately',()=>{
  const scores=evaluate({partial:['x','b'],empty:[],perfect:['c']},
    {partial:['a','b'],empty:['z'],perfect:['c']});
  expect(scores.top1).toBe(1);
  expect(scores.hits5).toBe(2);
  expect(scores.mrr10).toBeCloseTo((0.5+0+1)/3);
  expect(scores.recall5).toBeCloseTo((0.5+0+1)/3);
  const second=1/Math.log2(3);
  expect(scores.ndcg10).toBeCloseTo((second/(1+second)+0+1)/3);
});

test('rank five is included, rank ten earns reciprocal credit and rank eleven earns none',()=>{
  const ids=Array.from({length:11},(_,i)=>String(i+1));
  const scores=evaluate({a:ids,b:ids,c:ids},{a:['5'],b:['10'],c:['11']});
  expect(scores.hits5).toBe(1);
  expect(scores.recall5).toBeCloseTo(1/3);
  expect(scores.mrr10).toBeCloseTo((1/5+1/10)/3);
  expect(scores.ndcg10).toBeCloseTo((1/Math.log2(6)+1/Math.log2(11))/3);
});

test('broken fixtures cannot silently inflate relevance',()=>{
  expect(()=>evaluate({},{})).toThrow();
  expect(()=>evaluate({},{q:['a']})).toThrow();
  expect(()=>evaluate({q:['a','a']},{q:['a']})).toThrow();
  expect(()=>evaluate({q:['a']},{q:['a','a']})).toThrow();
});
