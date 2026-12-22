// Build a local site and check both JavaScript distributions against native results.
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readdirSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {parseArgs} from 'node:util';
import assert from 'node:assert/strict';
import input from './input.json';
import judgments from './judgments.json';

const {values:flags} = parseArgs({args:Bun.argv.slice(2), options:{
  bench:{type:'boolean'}, browser:{type:'boolean'}, docs:{type:'boolean'},
  serve:{type:'boolean'}, out:{type:'string'}, port:{type:'string',default:'8000'},
}});
const here = import.meta.dir;
const root = resolve(here,'../..');
const bin = resolve(root,'target/release');
const cli = join(bin,'indicis');
const repeat = flags.bench ? 100 : 1;
process.env.CGO_ENABLED='0';
execFileSync('cargo',['build','--locked','--release','-p','indicis-cli','-p','static-example'],
  {cwd:root,stdio:'inherit'});
execFileSync('go',['build','-o',join(bin,'static-go'),'.'],{cwd:join(here,'go'),stdio:'inherit'});

type Rankings = Record<string, Record<string, [string,number][]>>;
function run(command:string,args:string[],stdin:string) {
  return execFileSync(command,args,{input:stdin,encoding:'utf8',stdio:['pipe','pipe','inherit']});
}

async function verify(site:string,data:typeof input,docs=false): Promise<Rankings> {
  const go = run(join(bin,'static-go'),[site],JSON.stringify(data));
  const expected = run(join(bin,'static-example'),[site,String(data.repeat)],go);
  const rows:Rankings = JSON.parse(expected);
  if (!docs) {
    const hits = run(cli,['colophon',site,'--manifest','full.json'],
      JSON.stringify({text:'browser',limit:1,fuzzy:true}));
    assert.equal(JSON.parse(hits)[0].id,rows.browser.default[0][0]);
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
  function dcg(ids:string[],relevant:string[]) {
    return ids.slice(0,10).reduce((n,id,i)=>n+(relevant.includes(id) ? 1/Math.log2(i+2) : 0),0);
  }
  console.log('Plan          MRR@10  nDCG@10  Recall@5');
  for (const plan of ['default','fields','combined']) {
    const totals=[0,0,0];
    for (const [query,relevant] of Object.entries(judgments)) {
      const ids=results[query][plan].map(([id])=>id);
      const first=ids.slice(0,10).findIndex(id=>relevant.includes(id));
      if (first>=0) totals[0]+=1/(first+1);
      totals[1]+=dcg(ids,relevant)/dcg(relevant,relevant);
      totals[2]+=relevant.filter(id=>ids.slice(0,5).includes(id)).length/relevant.length;
    }
    console.log(plan.padEnd(12),...totals.map(n=>(n/Object.keys(judgments).length).toFixed(3).padStart(7)));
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
    await verify(analyzer==='simple-1' ? demo : join(scratch,analyzer),{...input,analyzer,repeat});
  }
  if (flags.docs) {
    const dir=join(root,'docs');
    const documents=await Promise.all(readdirSync(dir).filter(f=>f.endsWith('.md')).sort().map(async f=>{
      const text=await Bun.file(join(dir,f)).text();
      const end=text.indexOf('\n');
      return {id:f.slice(0,-3),title:text.slice(0,end).replace(/^# /,''),body:text.slice(end+1),url:'/'+f};
    }));
    console.log('Evaluating',documents.length,'guides');
    relevance(await verify(join(scratch,'docs'),{...input,documents,queries:Object.keys(judgments)},true));
  }
  if (flags.serve) await serve(demo);
} finally {
  rmSync(scratch,{recursive:true,force:true});
}
