// Etapa 7: o driver `pg` conversa com o mirage-server pelo protocolo do PostgreSQL.
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import pg from 'pg';
import { iniciarServidor } from './servidor.mjs';

const { Client, Pool } = pg;
let servidor;

before(async () => {
  servidor = await iniciarServidor();
});

after(() => servidor.parar());

const config = (extra = {}) => ({
  host: '127.0.0.1',
  port: servidor.porta,
  user: 'teste',
  database: 'mirage',
  ...extra,
});

async function conectar(extra) {
  const client = new Client(config(extra));
  await client.connect();
  return client;
}

test('select 1 as n devolve number', async () => {
  const client = await conectar();
  try {
    const { rows } = await client.query('select 1 as n');
    assert.equal(rows[0].n, 1);
    assert.equal(typeof rows[0].n, 'number');
  } finally {
    await client.end();
  }
});

test('consulta com parâmetros de texto, inteiro e booleano', async () => {
  const client = await conectar();
  try {
    await client.query('CREATE TABLE pessoas (id int4, nome text, ativo bool)');
    await client.query('INSERT INTO pessoas VALUES ($1, $2, $3)', [1, 'Ana', true]);
    const { rows } = await client.query('SELECT id, nome, ativo FROM pessoas WHERE id = $1', [1]);
    assert.deepEqual(rows, [{ id: 1, nome: 'Ana', ativo: true }]);
  } finally {
    await client.end();
  }
});

test('int8 volta como string e float8 como number', async () => {
  const client = await conectar();
  try {
    await client.query('CREATE TABLE medidas (grande int8, fracao float8)');
    await client.query('INSERT INTO medidas VALUES ($1, $2)', ['9007199254740993', 1.5]);
    const { rows } = await client.query('SELECT grande, fracao FROM medidas');
    assert.equal(rows[0].grande, '9007199254740993');
    assert.equal(typeof rows[0].grande, 'string');
    assert.equal(rows[0].fracao, 1.5);
    assert.equal(typeof rows[0].fracao, 'number');
  } finally {
    await client.end();
  }
});

test("'abc' em parâmetro int4 gera 22P02", async () => {
  const client = await conectar();
  try {
    await client.query('CREATE TABLE contagens (n int4)');
    await assert.rejects(
      client.query('SELECT n FROM contagens WHERE n = $1', ['abc']),
      (err) => err.code === '22P02',
    );
    // A conexão continua utilizável depois do erro.
    const { rows } = await client.query('SELECT 2 AS dois');
    assert.equal(rows[0].dois, 2);
  } finally {
    await client.end();
  }
});

test('pool com 3 conexões em paralelo, cada uma com search_path próprio', async () => {
  const admin = await conectar();
  await admin.query('CREATE SCHEMA a1; CREATE SCHEMA a2; CREATE SCHEMA a3;');
  await admin.end();

  // Cada conexão nova recebe um search_path diferente, antes de qualquer consulta do teste.
  const pool = new Pool(config({ max: 3 }));
  let proxima = 0;
  pool.on('connect', (client) => {
    proxima += 1;
    client.query(`SET search_path TO a${proxima}`);
  });

  const clientes = await Promise.all([pool.connect(), pool.connect(), pool.connect()]);
  try {
    const schemas = await Promise.all(
      clientes.map(async (c) => (await c.query('SELECT current_schema() AS s')).rows[0].s),
    );
    assert.deepEqual(schemas.sort(), ['a1', 'a2', 'a3']);
  } finally {
    clientes.forEach((c) => c.release());
    await pool.end();
  }
});

test('update e delete: rowCount e command vêm da tag pelo protocolo', async () => {
  const client = await conectar();
  try {
    await client.query('create table ud_wire (id int4 primary key, nome text)');
    await client.query('insert into ud_wire values (1, $1), (2, $2)', ['a', 'b']);
    const up = await client.query('update ud_wire set nome = $1 where id = $2', ['novo', 1]);
    assert.equal(up.rowCount, 1);
    assert.equal(up.command, 'UPDATE');
    const zero = await client.query('update ud_wire set nome = $1 where id = $2', ['x', 99]);
    assert.equal(zero.rowCount, 0);
    const del = await client.query('delete from ud_wire where id = $1', [2]);
    assert.equal(del.rowCount, 1);
    assert.equal(del.command, 'DELETE');
    const { rows } = await client.query('select id, nome from ud_wire');
    assert.deepEqual(rows, [{ id: 1, nome: 'novo' }]);
  } finally {
    await client.end();
  }
});
