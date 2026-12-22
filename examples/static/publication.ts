import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {join,resolve} from 'node:path';
import type input from './input.json';

const root = resolve(import.meta.dir,'../..');
const bin = join(root,'target/release');
export const cli = join(bin,'indicis');
export type Rankings = Record<string, Record<string, [string,number][]>>;

export function buildPublishers() {
  execFileSync('cargo',['build','--locked','--release','-p','indicis-cli','-p','static-example'],
    {cwd:root,stdio:'inherit'});
  execFileSync('go',['build','-o',join(bin,'static-go'),'.'],
    {cwd:join(import.meta.dir,'go'),stdio:'inherit',env:{...process.env,CGO_ENABLED:'0'}});
}

export function run(command:string,args:string[],stdin:string) {
  return execFileSync(command,args,{input:stdin,encoding:'utf8',stdio:['pipe','pipe','inherit']});
}

// Give each native reader only the queries and the shared publication.
// Compare their outputs before any benchmark consumes the rankings.
export function readNative(site:string,data:typeof input) {
  const Go:Rankings=JSON.parse(run(join(bin,'static-go'),[site],JSON.stringify(data)));
  const Rust:Rankings=JSON.parse(
    run(join(bin,'static-example'),[site,String(data.repeat)],JSON.stringify(data.queries)));
  for(const query of data.queries) {
    assert.deepEqual(Object.keys(Go[query]).sort(),Object.keys(Rust[query]).sort());
    for(const name of Object.keys(Rust[query])) {
      const label='Go vs Rust '+name+' '+query;
      const rows=Go[query][name], expected=Rust[query][name];
      assert.equal(rows.length,expected.length,label);
      rows.forEach(([id,score],i)=>{
        assert.equal(id,expected[i][0],label);
        assert.ok(Math.abs(score-expected[i][1])<1e-9,label+' '+id);
      });
    }
  }
  return {Go,Rust};
}

export function publish(site:string,data:typeof input): Rankings {
  return readNative(site,data).Rust;
}
