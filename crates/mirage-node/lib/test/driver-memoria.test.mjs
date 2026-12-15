// Etapa 2 do plano do knex em memória: o shim do `pg` testado sem o knex e sem o pacote `pg`.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Mirage } from '../index.js';
import knexDriver from '../knex.js';

const { criarDriver } = knexDriver;

function novoCliente(m) {
  const { Client } = criarDriver(m);
  return new Client({});
}

test('create table: command CREATE e rowCount null', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  const r = await c.query('CREATE TABLE t (id int4, ativo bool)');
  assert.equal(r.command, 'CREATE');
  assert.equal(r.rowCount, null);
});

test('insert de 2 linhas: command INSERT, rowCount 2, oid 0', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  await c.query('CREATE TABLE t (id int4, ativo bool)');
  const r = await c.query('INSERT INTO t VALUES (1, true), (2, false)');
  assert.equal(r.command, 'INSERT');
  assert.equal(r.rowCount, 2);
  assert.equal(r.oid, 0);
});

test('select: command SELECT, rowCount igual a rows.length, dataTypeID', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  await c.query('CREATE TABLE t (id int4, ativo bool)');
  await c.query('INSERT INTO t VALUES (1, true), (2, false)');
  const r = await c.query('SELECT id, ativo FROM t ORDER BY id');
  assert.equal(r.command, 'SELECT');
  assert.equal(r.rowCount, r.rows.length);
  assert.equal(r.fields[0].dataTypeID, 23);
  assert.equal(r.fields[1].dataTypeID, 16);
});

test("query('') dá command null", async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  const r = await c.query('');
  assert.equal(r.command, null);
});

test('parâmetros são convertidos para texto: número, string, BigInt, null e booleano', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  await c.query('CREATE TABLE t (id int4, ativo bool)');
  await c.query('INSERT INTO t VALUES (1, true)');
  for (const v of [1, "1", 1n]) {
    const r = await c.query('select id from t where id = $1', [v]);
    assert.equal(r.rows.length, 1, `valor ${String(v)}`);
  }
  assert.equal((await c.query('select id from t where id = $1', [null])).rows.length, 0);
  assert.equal((await c.query('select id from t where ativo = $1', [true])).rows.length, 1);
});

test('insert com undefined grava NULL', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  await c.query('CREATE TABLE t (id int4, ativo bool)');
  await c.query('INSERT INTO t VALUES ($1, $2)', [undefined, true]);
  const r = await c.query('SELECT id FROM t');
  assert.equal(r.rows[0].id, null);
});

test("'abc' e 1.5 em int4 dão 22P02, não 42804", async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  await c.query('CREATE TABLE t (id int4)');
  await assert.rejects(c.query('select id from t where id = $1', ['abc']), (e) => e.code === '22P02');
  await assert.rejects(c.query('select id from t where id = $1', [1.5]), (e) => e.code === '22P02');
});

test('o callback nunca roda no mesmo tick da chamada', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  let marcado = false;
  let dentro = null;
  c.query('select 1 as n', () => {
    dentro = marcado;
  });
  marcado = true;
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  assert.equal(dentro, true);
});

test('assinaturas: (texto, cb), (texto, valores, cb), (config, cb) e Promise', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  const cb = (f) => new Promise((resolve, reject) => f((err, r) => (err ? reject(err) : resolve(r))));
  assert.equal((await cb((k) => c.query('select 1 as n', k))).rows[0].n, 1);
  assert.equal((await cb((k) => c.query('select $1 as n', [2], k))).rows[0].n, '2');
  assert.equal((await cb((k) => c.query({ text: 'select 3 as n' }, k))).rows[0].n, 3);
  assert.equal((await c.query('select 4 as n')).rows[0].n, 4);
});

test('dois clientes com search_path diferentes ficam isolados', async () => {
  const m = new Mirage();
  const c1 = novoCliente(m);
  const c2 = novoCliente(m);
  await c1.connect();
  await c2.connect();
  await c1.query('CREATE SCHEMA s1; CREATE SCHEMA s2;');
  await c1.query('SET search_path TO s1');
  await c2.query('SET search_path TO s2');
  await c1.query('CREATE TABLE t (x int4)');
  await c1.query('INSERT INTO t VALUES (9)');
  assert.equal((await c1.query('SELECT x FROM t')).rowCount, 1);
  await assert.rejects(c2.query('SELECT x FROM t'), (e) => e.code === '42P01');
});

test('end() duas vezes não falha; consulta depois de end() dá erro', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  let fim = 0;
  c.on('end', () => fim++);
  await c.end();
  await c.end();
  assert.equal(fim, 1);
  await assert.rejects(c.query('select 1'), /Client was closed and is not queryable/);
});

test('submit, rowMode: array e Buffer dão 0A000', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  await assert.rejects(c.query({ text: 'select 1', submit: {} }), (e) => e.code === '0A000');
  await assert.rejects(c.query({ text: 'select 1', rowMode: 'array' }), (e) => e.code === '0A000');
  await assert.rejects(c.query('select $1', [Buffer.from('x')]), (e) => e.code === '0A000');
});

test('erro do binding carrega o SQLSTATE', async () => {
  const m = new Mirage();
  const c = novoCliente(m);
  await c.connect();
  await assert.rejects(c.query('select * from nao_existe'), (e) => e.code === '42P01');
});
