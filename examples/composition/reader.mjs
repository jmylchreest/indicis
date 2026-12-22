// Run with bun examples/composition/reader.mjs
import {compose} from '../../js/dist/reader.js';

const docs = {
  source:'docs', fusion:'weighted-rrf-v1',
  inputs:[
    {engine:'title',weight:3,ranked:[{id:'install',score:1}]},
    {engine:'body',weight:1,ranked:[{id:'setup',score:90},{id:'install',score:20}]},
  ],
};
const blog = {
  source:'blog', fusion:'rrf-v1',
  inputs:[{engine:'text',weight:1,ranked:[{id:'install',score:9}]}],
};

// A single source fuses its engine results. Add another to federate.
console.log((await compose([docs],1))[0].contributions);
for (const hit of await compose([docs,blog],2)) console.log(hit.source,hit.id);
