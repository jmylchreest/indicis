import {reader, multiReader, hybridReader} from './core.js';
import {registry} from './registry.js';

// Start the shared scorer and the selected adapter in parallel on a cold load.
async function load(adapter) {
  const [engine] = await Promise.all([adapter, import('./scorer.js')]);
  return engine;
}
export const engines = registry(() => load(import('./bm25.js')), () => load(import('./fields.js')));
const unicode = () => import('./unicode.js');
export function createReader(opts) {
  return reader(opts, opts.engines ?? engines, null, unicode, scorer);
}
export * from './common.js';

const scorer = () => import('./scorer.js');
export async function compose(collections,limit) {
  return (await scorer()).compose(collections,limit);
}

// Simple sites can omit unicode.js. Queries install the selected tables too.
export async function loadTextTools({analyser = 'simple-1'} = {}) {
  const tools = await scorer();
  const api = tools.textTools({analyser});
  if (!['simple-1','simple','identifier-1','identifier'].includes(analyser)) tools.installUnicode((await unicode()).scan17);
  return api;
}
export const createMultiReader = (sources, options) => multiReader(scorer, sources, options);
export const createHybridReader = readers => hybridReader(scorer, readers);
