// Asserts da estatística com vetores conhecidos. Fica fora do glob de `npm test` (não termina em .test.mjs).
// Uso: node bench/estatistica.check.mjs
import assert from 'node:assert/strict';
import { mediana, percentil, resumir } from './estatistica.mjs';

assert.equal(mediana([3, 1, 2]), 2);
assert.equal(mediana([4, 1, 3, 2]), 2.5);
assert.equal(mediana([7]), 7);

// nearest-rank: n=20, p95 -> ceil(19) = 19ª amostra (1-based)
const vinte = Array.from({ length: 20 }, (_, i) => i + 1);
assert.equal(percentil(vinte, 95), 19);
assert.equal(percentil(vinte, 100), 20);
assert.equal(percentil(vinte, 50), 10);

// n=30, p95 -> ceil(28.5) = 29
const trinta = Array.from({ length: 30 }, (_, i) => i + 1);
assert.equal(percentil(trinta, 95), 29);

assert.deepEqual(resumir([5, 1, 3]), { n: 3, mediana: 3, p95: 5, minimo: 1, maximo: 5 });

// entrada não é modificada
const entrada = [3, 1, 2];
mediana(entrada);
assert.deepEqual(entrada, [3, 1, 2]);

assert.throws(() => mediana([]), /sem amostras/);
assert.throws(() => percentil([1], 0), /p deve/);

console.log('estatistica.check: ok');
