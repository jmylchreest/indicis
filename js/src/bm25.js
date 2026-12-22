import {open} from './scorer.js';
export {installUnicode} from './scorer.js';
export function create({index}, context) {
  return open(index, context);
}
