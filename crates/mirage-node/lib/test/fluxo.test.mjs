import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Mirage } from '../index.js';

test('SELECT 1 retorna uma linha', () => {
  const db = new Mirage();
  const r = db.query('SELECT 1 AS um;');
  assert.deepEqual(r.rows, [{ um: 1 }]);
  assert.equal(r.rowCount, 1);
  assert.equal(r.command, 'SELECT 1');
});

test('fluxo completo do critério de testável', () => {
  const db = new Mirage();
  db.query('CREATE SCHEMA teste_1; CREATE SCHEMA teste_2;');
  db.query('SET search_path TO teste_1;');
  db.query('CREATE TABLE usuarios (id int4 NOT NULL, nome text, ativo bool);');
  const ins = db.query("INSERT INTO usuarios VALUES (1, 'Ana', true), (2, NULL, false);");
  assert.equal(ins.command, 'INSERT 0 2');

  const filtrado = db.query('SELECT id, nome FROM usuarios WHERE ativo = true;');
  assert.deepEqual(filtrado.rows, [{ id: 1, nome: 'Ana' }]);
  assert.deepEqual(filtrado.fields, [
    { name: 'id', type: 'integer' },
    { name: 'nome', type: 'text' },
  ]);

  const todas = db.query('SELECT * FROM teste_1.usuarios;');
  assert.equal(todas.rowCount, 2);
  assert.deepEqual(todas.rows[1], { id: 2, nome: null, ativo: false });

  db.query('SET search_path TO teste_2;');
  assert.throws(() => db.query('SELECT * FROM usuarios;'), (err) => err.code === '42P01');

  db.query('DROP SCHEMA teste_1 CASCADE;');
});

test('erros trazem SQLSTATE em code', () => {
  const db = new Mirage();
  assert.throws(() => db.query('SELEC 1'), (err) => {
    assert.equal(err.code, '42601');
    return true;
  });
  assert.throws(() => db.query('DELETE FROM x USING y'), (err) => err.code === '0A000');
});

test('int8 vai como string e bool como booleano', () => {
  const db = new Mirage();
  db.query('CREATE TABLE t (a int8, b bool);');
  db.query('INSERT INTO t VALUES (9007199254740993, true);');
  const r = db.query('SELECT a, b FROM t;');
  assert.deepEqual(r.rows, [{ a: '9007199254740993', b: true }]);
});

test('update e delete: rowCount vem das linhas afetadas, em memória', () => {
  const db = new Mirage();
  db.query('create table ud (id int4 primary key, nome text)');
  db.query("insert into ud values (1, 'a'), (2, 'b')");
  assert.equal(db.query("update ud set nome = 'z' where id = 1").rowCount, 1);
  assert.equal(db.query('update ud set nome = $1 where id = $2', ['q', 99]).rowCount, 0);
  assert.equal(db.query('delete from ud').rowCount, 2);
});

test('set_config com parâmetro define o fuso da sessão, como o pool do Nimbus', () => {
  const db = new Mirage();
  const r = db.query("SELECT set_config('TimeZone', $1, false)", ['America/Sao_Paulo']);
  assert.deepEqual(r.rows, [{ set_config: 'America/Sao_Paulo' }]);
  db.query("CREATE TABLE tz (ts timestamptz)");
  db.query("INSERT INTO tz VALUES ('2026-12-15 02:00:00+00')");
  const h = db.query("SELECT DATE_PART('day', ts) AS d FROM tz");
  assert.deepEqual(h.rows, [{ d: 14 }]);
  assert.throws(() => db.query("SELECT set_config('TimeZone', $1, false)", ['Foo/Bar']), /22023|invalid value/);
});
