import {open,combine} from './scorer.js';
export {installUnicode} from './scorer.js';
export function create({fields}, context) {
  const readers = fields.map(field => open(field.index, context));
  const rule = {fusion:'max-v1',engines:fields.map(f=>f.name),weights:fields.map(f=>f.weight)};
  return {
    cards: readers[0].cards,
    async rank(q, signal, pool) {
      return combine(await Promise.all(readers.map(r => r.rank(q, signal, pool))), rule);
    },
    async prefetch(q, signal, pool) {
      await Promise.all(readers.map(r => r.prefetch(q, signal, pool)));
    },
  };
}
