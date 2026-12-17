// Introspecção mínima que o knex dispara ao conectar.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Mirage } from '../index.js';

test('version() casa com a regex que o knex usa', () => {
  const m = new Mirage();
  const v = m.query('select version();').rows[0].version;
  assert.match(v, /^PostgreSQL (.*?)( |$)/);
});

test('SET search_path e current_schema seguem a sessão', () => {
  const m = new Mirage();
  m.query('CREATE SCHEMA knex_s; SET search_path TO knex_s;');
  assert.equal(m.query('SELECT current_schema();').rows[0].current_schema, 'knex_s');
  assert.equal(m.query('SHOW search_path;').rows[0].search_path, 'knex_s');
});
