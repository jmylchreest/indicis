// Build a local site and check both JavaScript distributions against native results.
import {execFileSync} from 'node:child_process';
import {mkdtempSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {parseArgs} from 'node:util';
import assert from 'node:assert/strict';
import input from './input.json';
import {evaluate,guides,queries} from "./relevance";
import {buildPublishers,cli,publish,run,type Rankings} from "./publication";

const {values:flags} = parseArgs({args:Bun.argv.slice(2), options:{
  compact:{type:'boolean'}, bench:{type:'boolean'}, browser:{type:'boolean'}, docs:{type:'boolean'},
  serve:{type:'boolean'}, out:{type:'string'}, port:{type:'string',default:'8000'},
}});
const here = import.meta.dir;
const root = resolve(here,'../..');
const repeat = flags.bench ? 100 : 1;
buildPublishers();

async function verify(site:string,data:typeof input,docs=false): Promise<Rankings> {
  const rows=publish(site,data);
  const expected=JSON.stringify(rows);
  if (!docs) {
    const hits = run(cli,['colophon',site],
      JSON.stringify({text:'browser',limit:1,fuzzy:true,plan:'combined'}));
    assert.equal(JSON.parse(hits)[0].id,rows.browser.combined[0][0]);
    assert.ok(Math.abs(JSON.parse(hits)[0].score-rows.browser.combined[0][1])<1e-9);
  }
  await Bun.write(join(site,'package.json'),'{"type":"module"}');
  await Bun.write(join(site,'index.html'),Bun.file(join(here,'index.html')));
  console.log(run(process.execPath,[join(here,'check.mjs'),site,String(data.repeat)],expected).trim());
  if (flags.browser && !docs) {
    execFileSync(process.execPath,[join(root,'benches/browser.mjs')],
      {stdio:'inherit', env:{...process.env,SITE:site,INDICIS_BIN:cli}});
  }
  return rows;
}

function relevance(results:Rankings) {
  console.log("Plan          Top 1  Hits@5  MRR@10  nDCG@10  Recall@5");
  for(const plan of Object.keys(results[queries[0]])) {
    const ids=Object.fromEntries(queries.map(q=>[q,results[q][plan].map(([id])=>id)]));
    const m=evaluate(ids);
    console.log(plan.padEnd(12),m.top1,m.hits5,...[m.mrr10,m.ndcg10,m.recall5].map(n=>n.toFixed(3)));
  }
}

async function serve(site:string) {
  // Only serve files the publisher emitted, even when the site is kept on disk.
  const paths = new Set(new Bun.Glob('**/*').scanSync({cwd:site,onlyFiles:true}));
  const server = Bun.serve({
    hostname:'127.0.0.1',port:Number(flags.port),
    fetch(req) {
      const path=new URL(req.url).pathname.slice(1) || 'index.html';
      if (!paths.has(path)) return new Response('Missing file',{status:404});
      return new Response(Bun.file(join(site,path)));
    },
  });
  console.log('Serving',server.url.href);
  await new Promise<void>(done=>{
    process.once('SIGINT',done);
    process.once('SIGTERM',done);
  });
  await server.stop(true);
}

const scratch = mkdtempSync(join(tmpdir(),'indicis-static-'));
try {
  const demo = flags.out ? resolve(flags.out) : join(scratch,'simple-1');
  for (const analyzer of ['simple-1','simple-2','simple-2-full']) {
    console.log(analyzer);
    const data = {...input,analyzer,repeat,...(flags.compact ? {compact:{}} : {})};
    const rows = await verify(analyzer==='simple-1' ? demo : join(scratch,analyzer),data);
    if (!flags.bench) {
      const other = {...input,analyzer,repeat,...(flags.compact ? {} : {compact:{inline_bytes:1}})};
      assert.deepEqual(await verify(join(scratch,analyzer+'-alternate'),other),rows);
    }
  }
  if (flags.docs) {
    const documents=await guides();
    console.log('Evaluating',documents.length,'guides');
    const data = {...input,documents,queries,...(flags.compact ? {compact:{}} : {})};
    relevance(await verify(join(scratch,'docs'),data,true));
  }
  if (flags.serve) await serve(demo);
} finally {
  rmSync(scratch,{recursive:true,force:true});
}
