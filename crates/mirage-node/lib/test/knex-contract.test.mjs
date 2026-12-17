// Contrato com os internos do knex que o caminho em memória usa (ADR 0003, decisão 2 e plano B).
// Se uma versão do knex mudar isso, este teste falha com o nome do método que sumiu.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { Mirage } from '../index.js';

const require = createRequire(import.meta.url);
const METHODS = [
  '_driver',
  '_acquireOnlyConnection',
  'acquireRawConnection',
  '_query',
  'processResponse',
  '_stream',
  'setSchemaSearchPath',
];

test('o caminho interno do cliente Postgres do knex resolve e é uma classe', () => {
  const PgClient = require('knex/lib/dialects/postgres');
  assert.equal(typeof PgClient, 'function');
  assert.equal(PgClient.prototype.driverName, 'pg');
});

test('o protótipo tem os métodos que createKnex sobrescreve ou usa', () => {
  const PgClient = require('knex/lib/dialects/postgres');
  for (const m of METHODS) {
    assert.equal(
      typeof PgClient.prototype[m],
      'function',
      `knex ${require('knex/package.json').version} não tem ${m}: revisar lib/knex.js (ADR 0003)`,
    );
  }
});

test('o plano B funciona: knex({ client: "pg" }) expõe a mesma classe', async () => {
  const PgClient = require('knex/lib/dialects/postgres');
  const knexFabrica = require('knex');
  const k = knexFabrica({ client: 'pg' });
  try {
    assert.equal(k.client.constructor, PgClient);
  } finally {
    // Sem connection, nenhum pool foi aberto; destroy() só libera o que existe.
    await k.destroy();
  }
});

test('a versão instalada do knex satisfaz o peerDependency', () => {
  const version = require('knex/package.json').version;
  const [larger, smaller] = version.split('.').map(Number);
  assert.equal(larger, 3, `major do knex: ${version}`);
  assert.ok(smaller >= 3, `knex ${version} é anterior a 3.3.0`);
});

test('o pacote principal segue expondo createKnex', () => {
  assert.equal(typeof new Mirage().createKnex, 'function');
});
