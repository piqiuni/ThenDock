'use strict';

const path = require('node:path');
const root = path.resolve(__dirname, '../../../..');
const { runSearch } = require(path.join(root, 'tests/e2e/features/search.cjs'));

runSearch(process.argv.slice(2)).then(exitCode => {
  process.exitCode = exitCode;
}).catch(() => {
  console.error('FAIL');
  process.exitCode = 1;
});
