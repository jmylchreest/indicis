// Compile both package entry points as a publisher would.
import {createReader,createMultiReader,loadTextTools} from '@indicis/search/reader';
import * as standalone from '@indicis/search';

const reader = createReader({
  base:'./',
  hooks:{onQueryEnd:({durationMs})=>durationMs.toFixed(2)},
  filter:({id})=>id!=='draft',
  rerank:({score})=>score,
  transform:hit=>({label:hit.title}),
});
const [hit] = await reader.query('deploy');
const text = await loadTextTools({analyser:(await reader.describe()).analyser});
text.matchRanges(hit.label,hit.match);
const multi = createMultiReader([{name:'local',reader}]);
const {results} = await multi.queryWithStatus('deploy');
text.highlight(results[0].label,results[0].match);
standalone.createReader({base:'/'}).highlight(hit.title,hit.match);
standalone.snippet(hit.text ?? hit.excerpt,hit.match);
// @ts-expect-error A filter is synchronous and must return a boolean.
createReader({base:'/',filter:async()=>true});
// @ts-expect-error Synchronous text helpers require the standalone entry.
reader.highlight('deploy','dep');
// Historical fragments may provide only an excerpt.
text.snippet(hit.text ?? hit.excerpt,hit.match);
// @ts-expect-error A preview must be checked for null before using string methods.
hit.text.toLowerCase();
