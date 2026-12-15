// Testes exclusivos do caminho em memória (ADR 0003): o que não faz sentido no protocolo.
// O fluxo de knex é a suíte compartilhada, em knex-memoria.test.mjs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { Mirage } from '../index.js';

const require = createRequire(import.meta.url);

// Antes de qualquer createKnex, carregar o pacote principal não puxa o knex.
test('require do pacote não carrega o knex', () => {
  assert.equal(
    Object.keys(require.cache).some((k) => k.includes('/node_modules/knex/')),
    false,
  );
});

test('knex.client.driver.Client é o do shim e canCancelQuery é false', async () => {
  const m = new Mirage();
  const knex = m.createKnex();
  try {
    assert.equal(knex.client.canCancelQuery, false);
    assert.equal(typeof knex.client.driver.Client, 'function');
    assert.equal(knex.client.driver.Client.name, 'Client');
    const r = await knex.raw('select 1 as n');
    assert.equal(r.rows[0].n, 1);
  } finally {
    await knex.destroy();
  }
});

test('stream() emite erro 0A000 no caminho em memória', async () => {
  const m = new Mirage();
  const knex = m.createKnex();
  try {
    const erro = await new Promise((resolve) => {
      const s = knex.raw('select 1').stream();
      s.on('error', resolve);
      s.on('data', () => {});
    });
    assert.equal(erro.code, '0A000');
  } finally {
    await knex.destroy();
  }
});

test("createKnex({ client: 'pg' }) e connection lançam TypeError", () => {
  const m = new Mirage();
  assert.throws(() => m.createKnex({ client: 'pg' }), TypeError);
  assert.throws(() => m.createKnex({ connection: {} }), TypeError);
});

test('sem pg no processo', async () => {
  const m = new Mirage();
  const knex = m.createKnex();
  await knex.raw('select 1');
  await knex.destroy();
  assert.equal(
    Object.keys(require.cache).some((k) => k.includes('/node_modules/pg/')),
    false,
  );
});
