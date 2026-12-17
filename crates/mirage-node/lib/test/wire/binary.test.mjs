// Resultado em formato binário pelo protocolo: uuid (16 bytes) e timestamptz (microssegundos
// desde 2000). O `pg` pede o formato com `binary: true`. Ver docs/PLANO-DDL-E-TIMESTAMP.md.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import pg from 'pg';
import { Mirage } from '../../index.js';

const mirageDb = new Mirage();
const server = await mirageDb.listen({ port: 0 });
after(() => server.close());

test('resultado binário: uuid, timestamptz e smallint voltam como o pg devolve', async () => {
  const c = new pg.Client({
    host: '127.0.0.1',
    port: server.port,
    user: 'teste',
    database: 'mirage',
  });
  await c.connect();
  try {
    await c.query('create table bin_a (id uuid primary key, quando timestamptz, n smallint)');
    await c.query(
      "insert into bin_a values ('a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '2026-12-15 10:00:00+00', -7)",
    );
    const r = await c.query({
      text: 'select id, quando, n from bin_a',
      binary: true,
    });
    assert.equal(r.rows[0].id, 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11');
    assert.ok(r.rows[0].quando instanceof Date);
    assert.equal(r.rows[0].quando.toISOString(), '2026-12-15T10:00:00.000Z');
    assert.equal(r.rows[0].n, -7);
  } finally {
    await c.end();
  }
});
