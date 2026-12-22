// Local HTTP only. Playwright is a test dependency, never shipped to readers.
import {createServer} from 'node:http';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve, sep} from 'node:path';
import {gzipSync} from 'node:zlib';
import assert from 'node:assert/strict';

import {chromium} from 'playwright-core';
const browser = await chromium.launch({executablePath: process.env.CHROME});
const tmp = mkdtempSync(join(tmpdir(), 'indicis-web-'));
const base = '/nested/docs/';
const requests = [];
let root;
const server = createServer((req,res) => {
  const url = req.url.slice(base.length);
  if (url === '') return res.end('<!doctype html><title>Indicis</title>');
  const folder = url.startsWith('fixture/') ? tmp : root;
  const path = resolve(folder, url);
  if (!req.url.startsWith(base) || !path.startsWith(folder + sep)) return res.writeHead(404).end();
  let data;
  try { data = readFileSync(path); } catch { return res.writeHead(404).end(); }
  if (path.endsWith('.html')) res.setHeader('Content-Type','text/html; charset=utf-8');
  if (path.endsWith('.js')) {
    data = gzipSync(data,{level:9});
    res.setHeader('Content-Encoding','gzip');
    res.setHeader('Content-Type','text/javascript');
  }
  requests.push({url, bytes:data.length});
  res.end(data);
});
const median = a => a.sort((a,b)=>a-b)[Math.floor(a.length/2)];
try {
  const docs = Array.from({length:1000}, (_,i)=>({id:String(i),url:'/p/'+i,title:'Guide '+i,
    body:'Install and configure project'+(i%50)+' with a local search index.'}));
  execFileSync(process.env.INDICIS_BIN, ['publish',join(tmp,'fixture')],{input:JSON.stringify(docs)});
  await new Promise(done=>server.listen(0,'127.0.0.1',done));
  const origin = 'http://127.0.0.1:'+server.address().port+base;
  if (process.env.SITE) {
    root = resolve(process.env.SITE);
    const page = await browser.newPage();
    await page.goto(origin);
    await page.evaluate(async () => {
      const {createReader} = await import('./reader.js');
      window.readers = [0,1].map(() => createReader({base:'./'}));
      const info = await readers[0].describe();
      if (info.version !== 2 || !info.plans.combined) throw Error('Missing plan');
    });
    assert.equal(requests.length,2); // Entry and manifest only.
    await page.evaluate(async () => {
      window.hits = await Promise.all(readers.map(r => r.rank('browser',1)));
    });
    const count = path => requests.filter(r => r.url.startsWith(path)).length;
    assert.equal(count('fragment/'),0);
    assert.equal(count('fields.js'),0);
    assert.equal(count('bm25.js'),1);
    assert.equal(count('scorer.js'),1);
    const manifest=JSON.parse(readFileSync(join(root,'manifest.json')));
    assert.equal(count('unicode.js'), Number(manifest.analyzer !== 'simple-1'));
    const highlighted = await page.evaluate(async () => {
      const {loadTextTools} = await import('./reader.js');
      const [hit] = await readers[0].hydrate(hits[0]);
      const text = await loadTextTools();
      return text.countMatches(hit.text || hit.excerpt,hit.match);
    });
    assert.ok(highlighted > 0);
    assert.equal(count('fragment/'),1);
    const before=requests.length;
    await page.evaluate(() => readers[0].query('browser',1));
    assert.equal(requests.length,before);
    const ids=await page.evaluate(async () => {
      const result=[];
      for (const plan of ['fields','combined']) {
        const rows=await readers[0].query('browser',1,{plan});
        result.push(rows[0].id);
      }
      return result;
    });
    assert.deepEqual(ids,['b','a']);
    assert.equal(count('fields.js'),1);
    assert.equal(count('scorer.js'),1);
    await page.goto(origin+'index.html');
    const top=page.locator('ol li').first();
    assert.match(await top.textContent(), /^Rust bindings/);
    for (const [plan,title] of [['fields','Browser search'],['combined','Rust bindings']]) {
      await page.selectOption('select',plan);
      await page.click('button');
      await page.waitForFunction(prefix=>document.querySelector('li')?.textContent.startsWith(prefix),title);
    }
    await page.close();
    console.log('Chromium nested path and network checks passed');
  }
  for (const entry of process.argv.slice(2)) {
    root = resolve(entry, '..');
    const cold=[], warm=[];
    let network;
    for(let i=0;i<9;i++) {
      const page=await browser.newPage();
      await page.goto(origin);
      requests.length=0;
      const first=await page.evaluate(async path=>{
        const start=performance.now();
        const api=await import(path);
        window.reader=api.createReader({base:'./fixture/'});
        const hits=await reader.query('project17',5);
        return [performance.now()-start,hits.map(h=>h.id)];
      },'./'+entry.split('/').at(-1));
      assert.equal(first[1].length,5);
      const count=requests.length;
      network={requests:count,bytes:requests.reduce((n,r)=>n+r.bytes,0)};
      const repeat=await page.evaluate(async ()=>{
        const start=performance.now();
        for(let i=0;i<25;i++)await reader.query('project17',5);
        return (performance.now()-start)/25;
      });
      assert.equal(requests.length,count,'warm request');
      cold.push(first[0]); warm.push(repeat);
      await page.close();
    }
    console.log(JSON.stringify({entry,cold_ms:median(cold),warm_ms:median(warm),...network}));
  }
} finally {
  await browser.close();
  server.close();
  rmSync(tmp,{recursive:true,force:true});
}
