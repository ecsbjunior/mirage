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

test('string() gera varchar(255), ainda sem suporte: erro 0A000 com mensagem clara', async () => {
  await assert.rejects(
    knex.schema.createTable('sem_varchar', (t) => {
      t.string('nome');
    }),
    (err) => err.code === '0A000' && /varchar/i.test(err.message),
  );
});
