import {resolve} from 'node:path';
import {readFileSync} from 'node:fs';
import pkg from '../package.json';

process.chdir(resolve(import.meta.dir,'..'));
const check = Bun.argv.includes('--check');
if (pkg.packageManager !== 'bun@'+Bun.version) throw Error('Use '+pkg.packageManager+' to reproduce browser assets');

const banner = '// Adapted from Colophon search (Apache-2.0). Modified for Indicis.\n';
const unicodeLicense = readFileSync('go/search/UNICODE-LICENSE','utf8').trim();
const groups = {
  core:['reader.js'], shared:['scorer.js'], 'bm25-v1':['bm25.js'],
  'fields-v1':['fields.js'], unicode:['unicode.js'],
};
const goDirs: Record<string,string> = {
  'bm25.js':'engines/bm25/', 'fields.js':'engines/fields/', 'unicode.js':'unicode/',
};
const scanner = new Bun.Transpiler({loader:'js'});

async function compile(name:string) {
  const entry = name === 'reader.js';
  const standalone = name === 'standalone.js';
  const output = await Bun.build({
    entrypoints:['js/src/'+name], target:'browser', format:'esm', minify:true,
    plugins:standalone ? [] : [{
      name:'portable-modules',
      setup(build) {
        // Only the entry bundles common.js. Adapters reuse its public exports.
        build.onResolve({filter:/^\.\//}, ({path}) => {
          if (name === 'scorer.js' && ['./composition.js','./extensions.js','./sources.js','./compact.js','./pages.js'].includes(path)) return;
          if (entry && ['./common.js','./core.js','./registry.js'].includes(path)) return;
          return {path:path === './common.js' ? './reader.js' : path, external:true};
        });
      },
    }],
  });
  if (!output.success || output.outputs.length !== 1) throw new AggregateError(output.logs,name);
  let code = banner + await output.outputs[0].text();
  if ((standalone || name === 'unicode.js') && !code.includes(unicodeLicense)) {
    code = '/*!\n'+unicodeLicense+'\n*/\n'+code;
  }
  for (const {path,kind} of scanner.scanImports(code)) {
    if (standalone || !Object.values(groups).flat().some(f=>'./'+f===path) ||
        (entry && kind !== 'dynamic-import')) throw Error('Unexpected import in '+name+' '+path);
  }
  return code;
}

const files = new Map<string,string>();
for (const name of Object.values(groups).flat()) files.set(name,await compile(name));
const standalone = await compile('standalone.js');
files.set('distribution.json',JSON.stringify({version:1,groups},null,2)+'\n');
files.set('LICENSE',await Bun.file('js/LICENSE').text());

console.log('Distribution       raw bytes  gzip bytes');
for (const [name,keys] of Object.entries({...groups,standalone:[]})) {
  const names = name.endsWith('-v1') ? [...groups.core,...groups.shared,...keys] : keys;
  const sources = names.length ? names.map(k=>files.get(k)!) : [standalone];
  const bytes = sources.reduce((n,s)=>n+Buffer.byteLength(s),0);
  const gzip = sources.reduce((n,s)=>n+Bun.gzipSync(s,{level:9}).length,0);
  console.log(name.padEnd(17),String(bytes).padStart(9),String(gzip).padStart(11));
  if (name === 'core' && gzip > 5120) throw Error('Core exceeds 5 KiB gzip');
}

async function emit(path:string,source:string) {
  if (!check) return Bun.write(path,source);
  const file = Bun.file(path);
  if (!await file.exists() || !Buffer.from(await file.arrayBuffer()).equals(Buffer.from(source))) {
    throw Error(path+' is stale. Run bun run build');
  }
}
await emit('js/search.js',standalone);
await emit('embed/go/search.js',standalone);
for (const [name,source] of files) {
  await emit('js/dist/'+name,source);
  await emit('embed/go/'+(goDirs[name] ?? '')+name,source);
  await emit('embed/rust/'+name,source);
}
