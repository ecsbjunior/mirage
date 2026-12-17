// Etapa 1 do plano do knex em memória: MirageSession tem estado próprio sobre o mesmo banco.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Mirage } from '../index.js';

test('sessões com search_path diferentes não enxergam as tabelas uma da outra', () => {
  const m = new Mirage();
  m.query('CREATE SCHEMA a; CREATE SCHEMA b;');
  const sa = m.session();
  const sb = m.session();
  sa.query('SET search_path TO a');
  sb.query('SET search_path TO b');
  sa.query('CREATE TABLE t (x int4)');
  sb.query('CREATE TABLE t (x int4)');
  sa.query('INSERT INTO t VALUES (1)');

  assert.equal(sa.query('SELECT x FROM t').rowCount, 1);
  assert.equal(sb.query('SELECT x FROM t').rowCount, 0);
  assert.throws(() => m.query('SELECT x FROM t'), (err) => err.code === '42P01');
});

test('SET search_path numa sessão não muda m.query', () => {
  const m = new Mirage();
  m.query('CREATE SCHEMA c;');
  const before = m.query('SHOW search_path').rows[0].search_path;
  m.session().query('SET search_path TO c');
  assert.equal(m.query('SHOW search_path').rows[0].search_path, before);
});

test('escrita por uma sessão é vista por m.query e pela outra sessão', () => {
  const m = new Mirage();
  m.query('CREATE SCHEMA d;');
  const s1 = m.session();
  const s2 = m.session();
  s1.query('CREATE TABLE d.compartilhada (x int4)');
  s1.query('INSERT INTO d.compartilhada VALUES ($1)', [7]);
  assert.equal(m.query('SELECT x FROM d.compartilhada').rows[0].x, 7);
  assert.equal(s2.query('SELECT x FROM d.compartilhada').rows[0].x, 7);
});

test('fields trazem dataTypeID e dataTypeSize como o pg', () => {
  const m = new Mirage();
  const s = m.session();
  s.query('CREATE TABLE tipos (i int4, b int8, f float8, t text, o bool)');
  s.query("INSERT INTO tipos VALUES (1, 2, 1.5, 'x', true)");
  const { fields } = s.query('SELECT i, b, f, t, o FROM tipos');
  assert.deepEqual(
    fields.map((f) => f.dataTypeID),
    [23, 20, 701, 25, 16],
  );
  assert.deepEqual(
    fields.map((f) => f.dataTypeSize),
    [4, 8, 8, -1, 1],
  );
});

test('m.query não ganha dataTypeID (o formato não muda)', () => {
  const m = new Mirage();
  m.query('CREATE TABLE z (i int4)');
  const { fields } = m.query('SELECT i FROM z');
  assert.equal(fields[0].dataTypeID, undefined);
});

test('erro de sessão carrega o SQLSTATE', () => {
  const m = new Mirage();
  assert.throws(() => m.session().query('SELECT * FROM nao_existe'), (err) => err.code === '42P01');
});
