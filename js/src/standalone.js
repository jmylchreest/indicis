import {reader, multiReader, hybridReader} from './core.js';
import {registry} from './registry.js';
import * as bm25 from './bm25.js';
import * as fields from './fields.js';
import * as unicode from './unicode.js';
import * as helpers from './scorer.js';

export {matchRanges, matchedTerms, analyse, highlight, snippet, countMatches, trigrams, levenshtein, prefixLevenshtein, maxEditDist} from './scorer.js';

helpers.installUnicode(unicode.scan17);
export const engines = registry(() => bm25, () => fields);
const tables = () => unicode;
function presentation(analyser, strategy) {
  return {
    snippet: (text, query, options) => helpers.snippet(text, query, {...options, snippetStrategy: options?.snippetStrategy ?? strategy, analyser:analyser()}),
    analyse: text => helpers.analyse(text, analyser()),
    highlight: (text, query) => helpers.highlight(text, query, analyser()),
    countMatches: (text, query) => helpers.countMatches(text, query, analyser()),
  };
}
export function createReader(opts) {
  return reader(opts, opts.engines ?? engines, presentation, tables, scorer);
}
export async function compose(collections,limit) { return helpers.compose(collections,limit); }

export async function loadTextTools(options) { return helpers.textTools(options); }

const scorer = () => helpers;
export const createMultiReader = (sources, options) => multiReader(scorer, sources, options);
export const createHybridReader = readers => hybridReader(scorer, readers);
