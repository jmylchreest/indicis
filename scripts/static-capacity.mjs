// Run with Bun and a release CLI. Each query uses the same v4 publication in both readers.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdtempSync,readFileSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createReader} from '../js/dist/reader.js';

const binary = process.argv[2];
for (const n of [9999,10000,10001]) {
  const work = mkdtempSync(join(tmpdir(),'static-capacity-'));
  try {
    const root = join(work,'public');
    const text = Array.from({length:n},(_,i)=>'abc'+String(i).padStart(5,'0')).join(' ');
    const input = JSON.stringify({title:'Guide',url:'/a',id:'one',body:text})+'\n';
    const build = spawnSync(binary,['publish',root,'--paged'],{input});
    assert.equal(build.status,0,build.stderr.toString());
    const reader = createReader({base:'site/',fetch:async url=>{
      const body = readFileSync(join(root,url.slice(5)));
      requests++;
      bytes += body.length;
      return new Response(body);
    }});
    let requests=0, bytes=0;
    for(const q of ['abczzzzz','abc00000']){
      const rust = spawnSync(binary,['colophon',root],{input:JSON.stringify({text:q,limit:1,fuzzy:true})});
      const limited = n>10000 && q==='abczzzzz';
      if(limited) assert.notEqual(rust.status,0);
      else assert.equal(rust.status,0,rust.stderr.toString());
      for (const pass of [1,2]) {
        requests=0;
        bytes=0;
        const start=performance.now();
        if(limited) await assert.rejects(reader.query(q,1),RangeError);
        else {
          const ids = (await reader.query(q,1)).map(hit=>hit.id);
          assert.deepEqual(ids,JSON.parse(rust.stdout).map(hit=>hit.id));
          assert.deepEqual(ids,q==='abc00000'?['one']:[]);
        }
        console.log(n,q,pass,requests,'reads',bytes,'bytes',(performance.now()-start).toFixed(2),'ms');
      }
    }
  } finally {
    rmSync(work,{recursive:true,force:true});
  }
}
