import {open,combine} from './scorer.js';
export {installUnicode} from './scorer.js';
export function create({fields}, context) {
  const readers = fields.map(field => open(field.index, context));
  const rule = {fusion:'max-v1',engines:fields.map(f=>f.name),weights:fields.map(f=>f.weight)};
  return {
    equality:true,
    cards: readers[0].cards,
    async rank(q, signal, analysis, accepts) {
      return combine(await Promise.all(readers.map(r => r.rank(q, signal, analysis, accepts))), rule);
    },
    async prefetch(q, signal, analysis) {
      await Promise.all(readers.map(r => r.prefetch(q, signal, analysis)));
    },
  };
}
