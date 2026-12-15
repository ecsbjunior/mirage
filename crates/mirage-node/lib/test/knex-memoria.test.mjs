// Etapa 4 do plano do knex em memória: m.createKnex() sem socket e sem o pacote pg.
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

test('fluxo: create, insert, select, increments, whereIn, chave repetida e DEFAULT misturado', async () => {
  const m = new Mirage();
  const knex = m.createKnex({ pool: { min: 0, max: 3 } });
  try {
    await knex.schema.createTable('usuarios', (t) => {
      t.integer('id');
      t.text('nome');
      t.boolean('ativo');
      t.double('nota');
      t.bigInteger('visitas');
    });
    await knex('usuarios').insert([
      { id: 1, nome: 'Ana', ativo: true, nota: 9.5, visitas: 10 },
      { id: 2, nome: 'Bruno', ativo: false, nota: 7, visitas: 3 },
      { id: 3, nome: 'Carla', ativo: true, nota: 8.25, visitas: 0 },
    ]);
    const linhas = await knex('usuarios').where('id', '>', 1).orderBy('id', 'desc').limit(1).offset(1);
    assert.deepEqual(linhas, [{ id: 2, nome: 'Bruno', ativo: false, nota: 7, visitas: '3' }]);

    await knex.schema.createTable('contas', (t) => {
      t.increments('id');
      t.string('nome', 20).notNullable();
      t.bigInteger('saldo');
    });
    await knex('contas').insert([
      { nome: 'Ana', saldo: 10 },
      { nome: 'Bruno', saldo: 5 },
      { nome: 'Carla', saldo: 0 },
    ]);
    assert.deepEqual(await knex('contas').whereIn('id', [1, 3]).orderBy('id'), [
      { id: 1, nome: 'Ana', saldo: '10' },
      { id: 3, nome: 'Carla', saldo: '0' },
    ]);
    await assert.rejects(knex('contas').insert({ id: 1, nome: 'x', saldo: 0 }), (e) => e.code === '23505');
    await assert.rejects(knex('contas').insert({ nome: 'x'.repeat(21), saldo: 0 }), (e) => e.code === '22001');

    await knex('contas').insert([{ nome: 'Dani' }, { id: 50, nome: 'Eva', saldo: 7 }]);
    const [dani] = await knex('contas').where('nome', 'Dani');
    assert.ok(dani.id > 3);
    assert.equal(dani.saldo, null);
  } finally {
    await knex.destroy();
  }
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
