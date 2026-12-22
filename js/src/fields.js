import {open} from './scorer.js';
import {combine} from './common.js';
export {installUnicode} from './scorer.js';
export function create({fields}, context) {
  const readers = fields.map(field => open(field.index, context));
  const weights = fields.map(field => field.weight);
  return {
    cards: readers[0].cards,
    async rank(q, signal) {
      return combine(await Promise.all(readers.map(r => r.rank(q, signal))), weights);
    },
    async prefetch(q, signal) {
      await Promise.all(readers.map(r => r.prefetch(q, signal)));
    },
  };
}
