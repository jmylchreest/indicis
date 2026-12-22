import {reader} from './core.js';
import {registry} from './registry.js';
import * as bm25 from './bm25.js';
import * as fields from './fields.js';
import * as unicode from './unicode.js';
import * as helpers from './scorer.js';
export {createHybridReader, createMultiReader} from './core.js';
export {analyse, highlight, snippet, countMatches, trigrams, levenshtein, prefixLevenshtein, maxEditDist} from './scorer.js';

helpers.installUnicode(unicode.scan17);
const engines = registry(() => bm25, () => fields);
const tables = () => unicode;
export function createReader(opts) {
  return reader(opts, opts.engines ?? engines, helpers, tables, () => helpers);
}
export async function compose(collections,limit) { return helpers.compose(collections,limit); }
