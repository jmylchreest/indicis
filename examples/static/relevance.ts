// Binary judgments. Every query counts once, including queries with no hits.
import assert from 'node:assert/strict';
import {readdirSync} from 'node:fs';
import {join} from 'node:path';
import judgments from './judgments.json';

export const queries = Object.keys(judgments);

export async function guides() {
  const dir=join(import.meta.dir,'../../docs');
  const documents=await Promise.all(readdirSync(dir).filter(f=>f.endsWith('.md')).sort().map(async f=>{
    const text=await Bun.file(join(dir,f)).text();
    const end=text.indexOf('\n');
    return {id:f.slice(0,-3),title:text.slice(0,end).replace(/^# /,''),body:text.slice(end+1),url:'/'+f};
  }));
  const ids=new Set(documents.map(doc=>doc.id));
  for(const id of Object.values(judgments).flat()) assert.ok(ids.has(id),'Missing judged document '+id);
  return documents;
}

export function evaluate(rankings:Record<string,string[]>, labels:Record<string,string[]>=judgments) {
  const count=Object.keys(labels).length;
  assert.ok(count>0,'Missing judgments');
  let top1=0, hits5=0, mrr=0, ndcg=0, recall=0;
  const discount=(i:number)=>1/Math.log2(i+2);
  for(const [query,relevant] of Object.entries(labels)) {
    const ids=rankings[query];
    assert.ok(Array.isArray(ids),'Missing result for '+query);
    assert.equal(new Set(ids).size,ids.length,'Duplicate result for '+query);
    const targets=new Set(relevant);
    assert.ok(targets.size && targets.size===relevant.length,'Invalid judgments for '+query);
    const first=ids.slice(0,10).findIndex(id=>targets.has(id));
    if(first===0) top1++;
    if(first>=0 && first<5) hits5++;
    if(first>=0) mrr+=1/(first+1);
    const dcg=ids.slice(0,10).reduce((sum,id,i)=>sum+(targets.has(id)?discount(i):0),0);
    const ideal=relevant.slice(0,10).reduce((sum,_,i)=>sum+discount(i),0);
    ndcg+=dcg/ideal;
    recall+=ids.slice(0,5).filter(id=>targets.has(id)).length/targets.size;
  }
  return {queries:count,top1,hits5,mrr10:mrr/count,ndcg10:ndcg/count,recall5:recall/count};
}
