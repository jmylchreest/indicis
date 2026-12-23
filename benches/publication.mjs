// Compare immutable object reuse across independent builds of the same corpus.
import {createReader} from '../js/dist/reader.js';
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {gzipSync, gunzipSync} from 'node:zlib';

const docs = Array.from({length:192}, (_,i)=>({
  id:'page-'+i, title:'Guide '+i, url:'/guide/'+i,
  body:'Search documents and rank results. '.repeat(i===0 ? 75 : 4)+' topic'+(i%24),
}));
const changes = {
  insert:[{id:'a',title:'New guide',body:'Search indexes',url:'/a'},...docs],
  edit:docs.map((d,i)=>i===1 ? {...d,body:d.body+' Update'} : d),
  delete:docs.slice(0,-1),
};
const bm25 = {type:'bm25'};
const fields = {type:'fields',fields:['title','body'].map((source,i)=>({name:source,source,weight:i?1:4}))};
const scratch = mkdtempSync(join(tmpdir(),'indicis-publication-'));
const publisher = join(scratch,'publish');
const sizes = ['| Engines | Layout | Component | Objects | Stored B | Gzip B |','|---|---|---|---:|---:|---:|'];
const reuse = ['| Engines | Layout | Change | Reused objects | Reused bytes | New bytes |','|---|---|---|---:|---:|---:|'];
let serial=0;

function build(documents,engines,compact) {
  const root=join(scratch,String(serial++));
  const plan={engines:Object.keys(engines)};
  if (plan.engines.length>1) plan.fusion='rrf';
  const collection={engines,plans:{default:plan}};
  execFileSync(publisher,[root],{input:JSON.stringify({documents,collection,compact,passages:true})});
  const files=new Map();
  const components=new Map();
  for (const path of readdirSync(root,{recursive:true,withFileTypes:true})) {
    if (!path.isFile()) continue;
    const file=join(path.parentPath,path.name).slice(root.length+1);
    const bytes=readFileSync(join(root,file));
    const kind=file==='manifest.json' ? 'manifest' : file.includes('/') ? file.split('/')[0] : 'assets';
    const stats=components.get(kind) ?? [0,0,0];
    stats[0]++;
    stats[1]+=bytes.length;
    stats[2]+=file.endsWith('.gz') ? bytes.length : gzipSync(bytes).length;
    components.set(kind,stats);
    if (kind!=='assets') files.set(file,bytes);
  }
  // Follow metadata, cards and passage directories. Posting leaves contain no paths.
  const seen=new Set();
  function visit(value) {
    if (value && typeof value==='object') return Object.values(value).forEach(visit);
    if (typeof value!=='string' || seen.has(value) ||
        !/^(manifest\.json$|(index|trigram|metadata|fragment|passage)\/)/.test(value)) return;
    seen.add(value);
    const bytes=files.get(value);
    assert.ok(bytes,'missing '+value);
    if (!/^(index|trigram)\//.test(value)) {
      visit(JSON.parse((value.endsWith('.gz') ? gunzipSync(bytes) : bytes).toString()));
    }
  }
  visit('manifest.json');
  assert.deepEqual([...files.keys()].filter(path=>!seen.has(path)),[],'orphan objects');
  assert.ok(components.has('passage') && components.has('index'));
  const total=[0,0,0];
  for (const [kind,stats] of components) {
    if (kind!=='assets') stats.forEach((n,i)=>total[i]+=n);
  }
  components.set('Index total',total);
  return {root,files,components,total};
}

const workers={Rust:'target/release/examples/reader_modes',Go:join(scratch,'reader-modes')};
const samples=process.argv.includes('--full') ? 51 : 11;
const timings=['| Engines | Layout | SDK | Mode | Open µs | First query µs | Open + first µs | Repeat p50 µs | Repeat p95 µs | Repeat p99 µs |',
  '|---|---|---|---|---:|---:|---:|---:|---:|---:|'];
const observations=[];
const queries=['topic7','topic7','guide','sear','documnts','absent'];
function micros(values,p=0.5) {
  const ordered=values.toSorted((a,b)=>a-b);
  return (ordered[Math.ceil(ordered.length*p)-1]/1000).toFixed(1);
}
function comparePages(actual,expected) {
  assert.equal(actual.length,queries.length);
  assert.ok(actual[0].length>0);
  assert.equal(actual.at(-1).length,0);
  for (const [i,page] of actual.entries()) {
    assert.equal(page.length,expected[i].length);
    for (const [j,[id,score,title,url]] of page.entries()) {
      const [wantID,wantScore,wantTitle,wantURL]=expected[i][j];
      assert.deepEqual([id,title,url],[wantID,wantTitle,wantURL]);
      assert.ok(Math.abs(score-wantScore)<1e-9);
    }
  }
}
const cacheRows=['| Engines | Layout | SDK | Requested | Effective | Budget B | Used B | Decoded B | Hits | Misses | Evictions | Bypasses | Broad p95 µs |',
  '|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|'];
function record(name,layout,sdk,mode,runs,percent) {
  observations.push({name,layout,sdk,mode,percent,runs});
  const repeat=runs.flatMap(r=>r.times.slice(1));
  timings.push('| '+[name,layout,sdk,percent ? mode+' ('+percent+'%)' : mode,micros(runs.map(r=>r.open)),
    micros(runs.map(r=>r.times[0])),micros(runs.map(r=>r.open+r.times[0])),
    micros(repeat),micros(repeat,0.95),repeat.length>=100 ? micros(repeat,0.99) : '—'].join(' | ')+' |');
}

const jsRows=['| Engines | Layout | Requests | Object bytes | Cache hits | Broad p95 µs |',
  '|---|---|---:|---:|---:|---:|'];
async function javascript(root,name,layout,reference) {
  const runs=[];
  for (let sample=0;sample<=samples;sample++) {
    let reads=0,bytes=0,hits=0;
    const start=performance.now();
    const reader=createReader({base:root,hooks:{onCacheHit(){hits++;}},fetch:async path=>{
      const data=readFileSync(path);
      reads++;
      bytes+=data.length;
      return new Response(data);
    }});
    try {
      await reader.describe();
      const open=Math.round((performance.now()-start)*1e6);
      const times=[],pages=[];
      for (const query of queries) {
        const now=performance.now();
        const results=await reader.query(query,10);
        times.push(Math.round((performance.now()-now)*1e6));
        pages.push(results.map(({id,score,title,url})=>[id,score,title,url]));
      }
      comparePages(pages,reference);
      assert.ok(reads>0 && bytes>0);
      assert.ok([open,...times].every(n=>Number.isFinite(n) && n>=0));
      if (sample) runs.push({open,times,reads,bytes,hits});
    } finally {
      reader.dispose();
    }
  }
  const median=key=>runs.map(run=>run[key]).sort((a,b)=>a-b)[Math.floor(runs.length/2)];
  jsRows.push('| '+[name,layout,median('reads'),median('bytes'),median('hits'),
    micros(runs.map(r=>r.times[2]),0.95)].join(' | ')+' |');
  record(name,layout,'JavaScript','default',runs);
}

async function measure(root,name,layout,reference,pressure=false) {
  let full;
  const counters=new Map();
  for (const [sdk,worker] of Object.entries(workers)) {
    const modes=['lazy','eager','budget-16384','budget-262144','auto-16384','auto-262144','auto-8388608'];
    const ratios=new Map();
    for (const mode of modes) {
      const output=execFileSync(worker,[root,mode,String(samples+1)],{
        input:JSON.stringify(queries),encoding:'utf8',maxBuffer:8<<20,
      });
      const rows=output.trim().split('\n').map(line=>JSON.parse(line));
      assert.equal(rows.length,samples+1);
      reference ??= rows[0].pages;
      for (const row of rows) {
        comparePages(row.pages,reference);
        assert.equal(row.times.length,queries.length);
        assert.ok([row.open,...row.times].every(n=>Number.isFinite(n) && n>=0));
      }
      // Exclude native library initialisation and the first filesystem warmup.
      const runs=rows.slice(1).map(({open,times,cache})=>({open,times,cache}));
      if (mode.includes('-')) {
        assert.ok(['budgeted','full'].includes(runs[0].cache.mode));
        const {limit,used,hits,misses,evictions,bypasses}=runs[0].cache;
        assert.equal(limit,Number(mode.split('-')[1]));
        if (mode === 'auto-8388608') {
          assert.equal(runs[0].cache.mode,'full');
          if (pressure) {
            full ??= used;
            assert.equal(used,full,'Rust and Go must agree on the full retained charge');
            for (const percent of [1,5,10,25,50,100]) {
              const key='budget-'+Math.floor(full*percent/100);
              ratios.set(key,percent);
              modes.push(key);
            }
          }
        }
        if (mode === 'auto-16384') assert.equal(runs[0].cache.mode,'budgeted');
        assert.equal(runs[0].cache.pinned,0);
        if (runs[0].cache.mode === 'full') {
          assert.equal(evictions,0);
          assert.equal(bypasses,0);
        }
        for (const run of runs) {
          assert.ok(run.cache.used<=limit && run.cache.misses>0);
          assert.deepEqual(run.cache,runs[0].cache);
        }
        if (sdk==='Rust') counters.set(mode,runs[0].cache);
        else assert.deepEqual(runs[0].cache,counters.get(mode),'native cache parity for '+mode);
        cacheRows.push('| '+[name,layout,sdk,ratios.has(mode) ? ratios.get(mode)+'%' : mode.split('-')[0],runs[0].cache.mode,limit,used,runs[0].cache.decoded,hits,misses,evictions,bypasses,
          micros(runs.map(r=>r.times[2]),0.95)].join(' | ')+' |');
      }
      record(name,layout,sdk,mode,runs,ratios.get(mode));
    }
  }
  await javascript(root,name,layout,reference);
  return reference;
}

try {
  execFileSync('cargo',['build','--release','--locked','-p','static-example','--example','reader_modes'],{stdio:'inherit'});
  execFileSync('go',['build','-o',workers.Go,'./cmd/reader-modes'],{cwd:'examples/static/go',env:{...process.env,CGO_ENABLED:'0'}});
  execFileSync('go',['build','-o',publisher,'.'],{cwd:'examples/static/go',env:{...process.env,CGO_ENABLED:'0'}});
  for (const engines of [{bm25},{fields},{bm25,fields}]) {
    let reference;
    const name=Object.keys(engines).join('+');
    for (const [layout,options] of [['v2',undefined],['v3 inline',{}],['v3 external',{inline_bytes:1}]]) {
      const base=build(docs,engines,options);
      assert.equal(JSON.parse(base.files.get('manifest.json').toString()).v,options ? 3 : 2);
      assert.equal(base.components.has('metadata'),layout==='v3 external');
      reference=await measure(base.root,name,layout,reference);
      for (const [kind,stats] of [...base.components].sort()) {
        sizes.push('| '+[name,layout,kind,...stats].join(' | ')+' |');
      }
      for (const [change,documents] of Object.entries(changes)) {
        const {files,total}=build(documents,engines,options);
        let objects=0, bytes=0;
        for (const [path,data] of files) {
          if (base.files.get(path)?.equals(data)) {
            objects++;
            bytes+=data.length;
          }
        }
        assert.ok(objects>0 && bytes<total[1]);
        reuse.push('| '+[name,layout,change,objects+'/'+files.size,bytes+'/'+total[1],total[1]-bytes].join(' | ')+' |');
      }
    }
  }
  // Force a single common term across more rows than the small cache can retain.
  const broad = Array.from({length:4096},(_,i)=>({...docs[i%docs.length],id:'wide-'+i}));
  const baseline=build(broad,{bm25,fields});
  const reference=await measure(baseline.root,'bm25+fields (4096)','v2');
  const site=build(broad,{bm25,fields},{inline_bytes:1});
  await measure(site.root,'bm25+fields (4096)','v3 external',reference,true);
  const report=['## Static readers — lazy, eager, budgeted and automatic',
    samples+' fresh opens per mode after warmup. Median open and first top-10 query on a warm filesystem. Repeat queries mix selective, broad, prefix, typo and miss cases. All rankings and card titles and URLs checked against Rust lazy v2.',
    'JavaScript uses the modular reader in Bun with local file responses, including manifest description in open. Its default cache has no native byte limit. Repeat p99 requires 100 timed queries.',
    'Percentages use the full retained charge after the v3 external 4,096-document workload. Budgeted runs start empty. Charges exclude process and query memory.',
    '',...timings,'','## Retained cache per reader after six searches',
    'Broad p95 measures guide, which matches every document. Used is estimated cache charge, excluding the manifest and query workspace.',
    '',...cacheRows,'','## JavaScript reader I/O',
    'Median totals per reader across open and six queries. Local object bytes include compressed files. Cache hooks also count manifest and engine reuse. These are distinct from native retained charges.',
    '',...jsRows,'','## Static publication size','192 documents, fuzzy search and passages. Zero orphan bytes. Index totals exclude browser assets. Gzip estimates retain precompressed files. Inline columns count towards the manifest.','',...sizes,'','## Reuse after one document changes','Same path and bytes in the new snapshot, excluding assets. Each change starts from the original corpus.','',...reuse,''].join('\n');
  mkdirSync('target/matrix',{recursive:true});
  writeFileSync('target/matrix/reader-modes.json',JSON.stringify({queries,samples,unit:'ns',observations})+'\n');
  writeFileSync('target/matrix/publication.md',report);
  console.log(report);
} finally {
  rmSync(scratch,{recursive:true,force:true});
}
