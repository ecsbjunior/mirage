// Etapa 8: o knex, com o driver `pg`, usa o mirage-server como um Postgres qualquer.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import knexFabrica from 'knex';
import { iniciarServidor } from './servidor.mjs';

let servidor;
let knex;

before(async () => {
  servidor = await iniciarServidor();
  knex = knexFabrica({
    client: 'pg',
    connection: { host: '127.0.0.1', port: servidor.porta, user: 'teste', database: 'mirage' },
    pool: { min: 0, max: 3 },
  });
});

after(async () => {
  await knex?.destroy();
  servidor?.parar();
});

test('create table, insert e select com where, order, limit e offset', async () => {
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

  const linhas = await knex('usuarios')
    .where('id', '>', 1)
    .orderBy('id', 'desc')
    .limit(1)
    .offset(1);

  // id > 1 deixa 3 e 2, em ordem decrescente; o offset 1 pula o 3.
  assert.deepEqual(linhas, [{ id: 2, nome: 'Bruno', ativo: false, nota: 7, visitas: '3' }]);
});

test('increments, string(n), whereIn e chave repetida com a erro 23505', async () => {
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

  const linhas = await knex('contas').whereIn('id', [1, 3]).orderBy('id');
  assert.deepEqual(linhas, [
    { id: 1, nome: 'Ana', saldo: '10' },
    { id: 3, nome: 'Carla', saldo: '0' },
  ]);

  await assert.rejects(
    knex('contas').insert({ id: 1, nome: 'repetida', saldo: 0 }),
    (err) => err.code === '23505',
  );
  await assert.rejects(
    knex('contas').insert({ nome: 'x'.repeat(21), saldo: 0 }),
    (err) => err.code === '22001',
  );
});

test('insert com chaves diferentes: DEFAULT misturado com $n', async () => {
  // O knex manda DEFAULT para as colunas que faltam em uma linha e $n para as outras.
  await knex('contas').insert([{ nome: 'Dani' }, { id: 50, nome: 'Eva', saldo: 7 }]);

  // Os INSERTs que falharam antes já gastaram valores do serial (como no Postgres),
  // então o id de Dani não é fixo: confere-se que veio do serial, depois de 3.
  const [dani] = await knex('contas').where('nome', 'Dani');
  assert.ok(dani.id > 3, `id de Dani veio do serial: ${dani.id}`);
  assert.equal(dani.saldo, null);

  const [eva] = await knex('contas').where('nome', 'Eva');
  assert.deepEqual(eva, { id: 50, nome: 'Eva', saldo: '7' });
});

test('float() gera real, ainda sem suporte: erro 0A000 com mensagem clara', async () => {
  await assert.rejects(
    knex.schema.createTable('sem_real', (t) => {
      t.float('nota');
    }),
    (err) => err.code === '0A000' && /real/i.test(err.message),
  );
});
