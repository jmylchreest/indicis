import type {Enriched, Reader, ReaderOptions, TextTools} from './dist/reader.js';
export * from './dist/reader.js';
export function createReader<T extends object = {}>(options:ReaderOptions<T>): Reader<Enriched<T>> &
  Pick<TextTools,'analyse'|'highlight'|'snippet'|'countMatches'>;
export const analyse:TextTools['analyse'];
export const highlight:TextTools['highlight'];
export const snippet:TextTools['snippet'];
export const countMatches:TextTools['countMatches'];
export const matchRanges:TextTools['matchRanges'];
export const matchedTerms:TextTools['matchedTerms'];
export function trigrams(term:string):string[];
export function maxEditDist(term:string):number;
export function levenshtein(a:string,b:string):number;
export function prefixLevenshtein(a:string,b:string):number;
