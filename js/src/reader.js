import {reader} from './core.js';
import {registry} from './registry.js';
export {createHybridReader, createMultiReader} from './core.js';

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
