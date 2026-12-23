// Feed identical ranked lists to public APIs. Index construction, retrieval,
// worker startup and benchmark I/O are outside the timed region.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdirSync,mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {compose,createReader,createMultiReader} from '../js/dist/reader.js';
import {tmpdir} from 'node:os';
import {evaluate,guides,queries} from '../examples/static/relevance.ts';
import {buildPublishers,readNative} from '../examples/static/publication.ts';

process.chdir(resolve(import.meta.dir,'..'));
const full = Bun.argv.includes('--full');
const samples = full ? 101 : 25;
const warmup = 5;
const out = 'target/matrix';
mkdirSync(out,{recursive:true});
execFileSync('cargo',['build','--locked','--release','-p','indicis','--example','bench_fusion'],
  {stdio:'inherit'});
execFileSync('go',['build','-o',resolve('target/release/go_fusion'),'./bench/fusion'],
  {cwd:'go',env:{...process.env,CGO_ENABLED:'0'},stdio:'inherit'});

// The three permutations overlap partially. Sources reuse IDs on purpose.
function collection(source,fusion,depth) {
  const inputs = ['title','body','tags'].map((engine,i)=>({
    engine, weight:fusion==='rrf-v1' ? 1 : [3,1,2][i],
    ranked:Array.from({length:depth},(_,rank)=>({
      id:'doc-'+((rank*[1,7,13][i]+i*depth/2)%(depth*2)),
      score:depth-rank,
    })),
  }));
  return {source,fusion,inputs};
}

// Direct per-ID reference, independent of all three implementations.
function reference({collections,limit}) {
  const rows=[];
  collections.forEach(({source,fusion,inputs},sourceIndex)=>{
    const indexes=inputs.map(({engine,ranked,weight})=>new Map(ranked.map(({id,score},i)=>{
      const rank=i+1;
      const value=fusion.endsWith('rrf-v1') ? weight/(60+rank) : weight*score;
      return [id,{engine,rank,value}];
    })));
    const ids=new Set(inputs.flatMap(input=>input.ranked.map(hit=>hit.id)));
    const hits=Array.from(ids,id=>{
      const contributions=indexes.map(index=>index.get(id)).filter(Boolean);
      const values=contributions.map(c=>c.value);
      const score=fusion==='max-v1' ? Math.max(...values) : values.reduce((a,b)=>a+b);
      return {source,id,score,contributions};
    });
    hits.sort((a,b)=>b.score-a.score || (a.id<b.id ? -1 : 1));
    hits.forEach((hit,rank)=>rows.push({ordinal:rank*collections.length+sourceIndex,hit}));
  });
  return rows.sort((a,b)=>a.ordinal-b.ordinal).slice(0,limit || undefined).map(row=>row.hit);
}

async function javascript(c) {
  const run=()=>compose(c.collections,c.limit);
  for(let i=0;i<warmup;i++) await run();
  const ns=[];
  for(let i=0;i<samples;i++) {
    const start=Bun.nanoseconds();
    await run();
    ns.push(Bun.nanoseconds()-start);
  }
  return {hits:await run(),ns};
}

function checkHits(label,expected,hits) {
  assert.equal(hits.length,expected.length,label);
  for(const [i,want] of expected.entries()) {
    const got=hits[i];
    const where=label+' hit '+i;
    assert.equal(got.source,want.source,where);
    assert.equal(got.id,want.id,where);
    assert.ok(Math.abs(got.score-want.score)<1e-9,where+' score');
    assert.equal(got.contributions.length,want.contributions.length,where);
    want.contributions.forEach(({engine,rank,value},j)=>{
      const actual=got.contributions[j];
      assert.equal(actual.engine,engine,where);
      assert.equal(actual.rank,rank,where);
      assert.ok(Math.abs(actual.value-value)<1e-9,where+' contribution');
    });
  }
}

function verify(label,expected,{hits,ns}) {
  checkHits(label,expected,hits);
  assert.equal(ns.length,samples,label);
  assert.ok(ns.every(n=>Number.isFinite(n) && n>0),label+' invalid timing');
  const times=[...ns].sort((a,b)=>a-b);
  const us=p=>times[Math.ceil(times.length*p)-1]/1000;
  return {p50_us:us(.5),p95_us:us(.95),ns};
}

const workers = {
  Rust:'target/release/examples/bench_fusion',
  Go:'target/release/go_fusion',
  JavaScript:null,
};
const results=[];
const lines=[
  '## Fusion and federation',
  '',
  'p50 / p95 in µs per call, '+samples+' samples after '+warmup+' warmups. Top 10 from three rankings per collection.',
  'Go includes purego transport. JavaScript uses the modular reader in Bun. All results checked against a reference.',
  '',
  '| Strategy | Collections | Candidates per ranking | Rust | Go | JavaScript |',
  '|---|---:|---:|---:|---:|---:|',
];
for(const depth of (full ? [100,1000,5000] : [100,1000])) {
  for(const fusion of ['rrf-v1','weighted-rrf-v1','sum-v1','max-v1','federated']) {
    const collections=fusion==='federated'
      ? [collection('docs','weighted-rrf-v1',depth),collection('blog','rrf-v1',depth)]
      : [collection('docs',fusion,depth)];
    const c={collections,limit:10,warmup,samples};
    const expected=reference(c);
    const row=[fusion,collections.length,depth];
    const timings={};
    for(const [language,binary] of Object.entries(workers)) {
      const response=binary
        ? JSON.parse(execFileSync(binary,[],{input:JSON.stringify(c),encoding:'utf8'}))
        : await javascript(c);
      const t=verify([fusion,depth,language].join(' '),expected,response);
      timings[language]=t;
      row.push(t.p50_us.toFixed(1)+' / '+t.p95_us.toFixed(1));
    }
    lines.push('| '+row.join(' | ')+' |');
    results.push({fusion,depth,collections:collections.length,limit:c.limit,timings});
  }
}

// Relevance is measured independently of timing. Use the demo's actual
// publications and labels, never scores or ranks from the synthetic workload.
function guideCollection(source,rows,fusion) {
  const inputs=['default','fields'].map(engine=>({
    engine,weight:fusion!=='rrf-v1' && engine==='fields' ? 2 : 1,
    ranked:rows[engine].map(([id,score])=>({id,score})),
  }));
  return {source,fusion,inputs};
}

const strategies=['BM25','Best field','rrf-v1','weighted-rrf-v1','sum-v1','max-v1','federated'];

async function judgedHits(language,query,collections,limit=10) {
  const c={collections,limit,warmup:0,samples:0};
  const binary=workers[language];
  const hits=binary
    ? JSON.parse(execFileSync(binary,[],{input:JSON.stringify(c),encoding:'utf8'})).hits
    : await compose(collections,limit);
  checkHits(language+' '+query+' '+collections[0].fusion,reference(c),hits);
  return hits;
}

function checkRows(label,expected,rows) {
  assert.equal(rows.length,expected.length,label);
  rows.forEach(([id,score],i)=>{
    assert.equal(id,expected[i][0],label);
    assert.ok(Math.abs(score-expected[i][1])<1e-9,label+' score '+id);
  });
}

async function readSite(site,documents) {
  const plans=readNative(site,{analyzer:'simple-1',documents,queries,repeat:1});
  const options={base:site,fetch:async path=>new Response(readFileSync(path))};
  const reader=createReader(options);
  plans.JavaScript={};
  for(const q of queries) {
    const rows=plans.JavaScript[q]={};
    for(const plan of Object.keys(plans.Rust[q])) {
      rows[plan]=(await reader.query(q,0,{plan})).map(h=>[h.id,h.score]);
      checkRows('JavaScript '+plan+' '+q,plans.Rust[q][plan],rows[plan]);
    }
  }
  return {plans,options};
}

// A single input with unit weight preserves each publication's final ranking.
function published(source,rows) {
  return {source,fusion:'max-v1',inputs:[{
    engine:'published',weight:1,ranked:rows.map(([id,score])=>({id,score})),
  }]};
}

async function quality(scratch) {
  buildPublishers();
  const documents=await guides();
  const all=await readSite(join(scratch,'all'),documents);
  const referenceIDs=new Set(['static-format','go-platforms','hit-explanations','pages','segments','subsequence']);
  const manuals=await readSite(join(scratch,'manuals'),documents.filter(d=>!referenceIDs.has(d.id)));
  const references=await readSite(join(scratch,'references'),documents.filter(d=>referenceIDs.has(d.id)));
  const reader=createReader(all.options);
  const multi=createMultiReader([
    {name:'manuals',reader:createReader({...manuals.options,plan:'weighted-rrf'})},
    {name:'references',reader:createReader({...references.options,plan:'combined'})},
  ]);
  const rankings={};
  for(const strategy of strategies) {
    rankings[strategy]={};
    const plan=({'BM25':'default','Best field':'fields','rrf-v1':'combined'})[strategy] ?? strategy.replace(/-v1$/, '');
    for(const language of Object.keys(workers)) {
      const ids={};
      for(const q of queries) {
        const own=all.plans[language][q];
        let hits;
        if(strategy==='federated') {
          hits=await judgedHits(language,q,[
            published('manuals',manuals.plans[language][q]['weighted-rrf']),
            published('references',references.plans[language][q].combined),
          ]);
        } else {
          hits=own[plan].slice(0,10).map(([id,score])=>({id,score,source:'all'}));
          if(plan!=='default' && plan!=='fields') {
            const expected=reference({collections:[guideCollection('all',own,strategy)],limit:0});
            checkRows(language+' '+plan+' '+q,expected.map(h=>[h.id,h.score]),own[plan]);
          }
        }
        // The partitions have disjoint guide IDs. Check source and score
        // before reducing them to the original document IDs for judgments.
        const cards=strategy==='federated'
          ? await multi.query(q,10) : await reader.query(q,10,{plan});
        const label=[language,strategy,q].join(' ');
        assert.deepEqual(hits.map(h=>h.source),cards.map(h=>h.source ?? 'all'),label);
        checkRows(label,cards.map(h=>[h.id,h.score]),hits.map(h=>[h.id,h.score]));
        ids[q]=hits.map(h=>h.id);
      }
      rankings[strategy][language]={metrics:evaluate(ids),top10:ids};
    }
  }
  return {documents:documents.length,queries:queries.length,rankings};
}

const scratch=mkdtempSync(join(tmpdir(),'indicis-quality-'));
let relevance;
try {
  relevance=await quality(scratch);
} finally {
  rmSync(scratch,{recursive:true,force:true});
}
lines.push('', '## Ranking quality', '',
  relevance.queries+' labelled queries over '+relevance.documents+' project guides. Top 1 and Hits@5 count queries with a relevant result.',
  'Each reader searches the same files. Fusion combines BM25 and best field. Weighted rules use 1:2.',
  'Go uses Rust through purego. JavaScript also checks v2 dispatch and federation.',
  '',
  '| Strategy | Reader | Top 1 | Hits@5 | MRR@10 | nDCG@10 | Recall@5 |',
  '|---|---|---:|---:|---:|---:|---:|');
for(const [name,readers] of Object.entries(relevance.rankings)) {
  for(const [language,{metrics:m}] of Object.entries(readers)) {
    const row=[name,language,m.top1+'/'+m.queries,m.hits5+'/'+m.queries,...[m.mrr10,m.ndcg10,m.recall5].map(v=>v.toFixed(3))];
    lines.push('| '+row.join(' | ')+' |');
  }
}
const markdown=lines.join('\n')+'\n';
writeFileSync(out+'/fusion.json',JSON.stringify({samples,warmup,results,relevance},null,2)+'\n');
writeFileSync(out+'/fusion.md',markdown);
console.log(markdown);
