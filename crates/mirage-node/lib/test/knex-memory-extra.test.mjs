// Testes exclusivos do caminho em memória (ADR 0003): o que não faz sentido no protocolo.
// O fluxo de knex é a suíte compartilhada, em knex-memory.test.mjs.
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
    const error = await new Promise((resolve) => {
      const s = knex.raw('select 1').stream();
      s.on('error', resolve);
      s.on('data', () => {});
    });
    assert.equal(error.code, '0A000');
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

// `typeParsers` do createKnex: como `pg.types.setTypeParser`, por instância.
test('typeParsers por OID: int8 vira número, NULL não passa pelo conversor', async () => {
  const m = new Mirage();
  const knex = m.createKnex({ typeParsers: { 20: (v) => parseInt(v, 10) } });
  try {
    await knex.schema.createTable('conv', (t) => {
      t.integer('id');
      t.bigInteger('valor').nullable();
      t.text('texto').nullable();
    });
    await knex('conv').insert([
      { id: 1, valor: 12, texto: '12' },
      { id: 2, valor: null, texto: null },
    ]);
    const rows = await knex('conv').orderBy('id');
    assert.equal(rows[0].valor, 12);
    assert.equal(typeof rows[0].valor, 'number');
    assert.equal(rows[0].texto, '12');
    assert.equal(rows[1].valor, null);
  } finally {
    await knex.destroy();
  }
});

test('typeParsers: sem a opção, int8 continua texto como antes', async () => {
  const knex = new Mirage().createKnex();
  try {
    await knex.schema.createTable('conv', (t) => t.bigInteger('valor'));
    await knex('conv').insert({ valor: 7 });
    const [row] = await knex('conv');
    assert.equal(row.valor, '7');
  } finally {
    await knex.destroy();
  }
});

test('typeParsers: chave que não é OID ou valor que não é função dá TypeError', () => {
  const m = new Mirage();
  assert.throws(() => m.createKnex({ typeParsers: { abc: (v) => v } }), TypeError);
  assert.throws(() => m.createKnex({ typeParsers: { 20: 'parseInt' } }), TypeError);
});
