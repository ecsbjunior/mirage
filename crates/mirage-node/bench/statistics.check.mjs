// Asserts da estatística com vetores conhecidos. Fica fora do glob de `npm test` (não termina em .test.mjs).
// Uso: node bench/statistics.check.mjs
import assert from 'node:assert/strict';
import { median, percentile, summarize } from './statistics.mjs';

assert.equal(median([3, 1, 2]), 2);
assert.equal(median([4, 1, 3, 2]), 2.5);
assert.equal(median([7]), 7);

// nearest-rank: n=20, p95 -> ceil(19) = 19ª amostra (1-based)
const twenty = Array.from({ length: 20 }, (_, i) => i + 1);
assert.equal(percentile(twenty, 95), 19);
assert.equal(percentile(twenty, 100), 20);
assert.equal(percentile(twenty, 50), 10);

// n=30, p95 -> ceil(28.5) = 29
const trinta = Array.from({ length: 30 }, (_, i) => i + 1);
assert.equal(percentile(trinta, 95), 29);

assert.deepEqual(summarize([5, 1, 3]), { n: 3, median: 3, p95: 5, min_value: 1, max_value: 5 });

// entrada não é modificada
const input = [3, 1, 2];
median(input);
assert.deepEqual(input, [3, 1, 2]);

assert.throws(() => median([]), /without samples/);
assert.throws(() => percentile([1], 0), /p must/);

console.log('estatistica.check: ok');
