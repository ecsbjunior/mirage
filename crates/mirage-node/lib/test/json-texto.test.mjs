// Transporte do resultado como texto JSON: escapes, tipos e formato devem continuar iguais.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Mirage } from '../index.js';

test('strings com aspas, barra invertida, quebras, tabulação, controles e UTF-8 voltam intactas', () => {
  const m = new Mirage();
  const textos = [
    'aspas " e barra \\ fim',
    'linha\nnova\ttab\r',
    'controle \u0001 e \u001f',
    'acentuação ção ✓ 😀',
    '',
  ];
  m.query('create table t (id int4, s text)');
  textos.forEach((s, i) => m.query('insert into t values ($1, $2)', [i, s]));
  const r = m.query('select s from t order by id');
  assert.deepEqual(r.rows.map((x) => x.s), textos);
});

test('tipos: int4 número, int8 string, float8 número, bool, null', () => {
  const m = new Mirage();
  m.query('create table t (a int4, b int8, c float8, d bool, e text)');
  m.query("insert into t values (7, 9007199254740993, 0.25, true, null)");
  const [linha] = m.query('select * from t').rows;
  assert.deepEqual(linha, { a: 7, b: '9007199254740993', c: 0.25, d: true, e: null });
  assert.equal(typeof linha.a, 'number');
  assert.equal(typeof linha.b, 'string');
});

test('float8 sem parte fracionária e negativos seguem como número', () => {
  const m = new Mirage();
  m.query('create table t (c float8)');
  m.query('insert into t values (1), (-0.5), (1e20)');
  const valores = m.query('select c from t order by c').rows.map((x) => x.c);
  assert.deepEqual(valores, [-0.5, 1, 1e20]);
});

test('resultado vazio e tags de comando', () => {
  const m = new Mirage();
  m.query('create table t (id int4)');
  const vazio = m.query('select id from t');
  assert.deepEqual(vazio.rows, []);
  assert.equal(vazio.rowCount, 0);
  // A tag do motor leva a contagem: "SELECT 0" (igual ao caminho anterior).
  assert.equal(vazio.command, 'SELECT 0');
  assert.match(m.query('insert into t values (1), (2)').command, /^INSERT /);
  // rowCount conta as linhas devolvidas (nenhuma, num INSERT); a contagem está na tag.
  // Comportamento anterior, mantido nesta mudança.
  assert.equal(m.query('insert into t values (1), (2)').rowCount, 0);
});

test('fields: nome e tipo sempre; OID só na sessão', () => {
  const m = new Mirage();
  m.query('create table t (id int4, nome text)');
  const r = m.query('select id, nome from t');
  assert.deepEqual(r.fields.map((f) => [f.name, f.type]), [['id', 'integer'], ['nome', 'text']]);
  assert.equal('dataTypeID' in r.fields[0], false);
  const s = m.session().query('select id, nome from t');
  assert.equal(s.fields[0].dataTypeID, 23);
  assert.equal(s.fields[1].dataTypeID, 25);
});

test('coluna repetida: o último valor vence, como no objeto montado antes', () => {
  const m = new Mirage();
  const r = m.query('select 1 as x, 2 as x');
  assert.equal(r.rows[0].x, 2);
});

test('erro continua com SQLSTATE em code', () => {
  const m = new Mirage();
  assert.throws(() => m.query('select * from nao_existe'), (e) => e.code === '42P01');
});
