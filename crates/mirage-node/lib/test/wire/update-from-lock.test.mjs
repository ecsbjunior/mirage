// UPDATE ... FROM com parâmetros tipados pelo protocolo estendido (a forma do Nimbus), e o
// comportamento de FOR UPDATE com duas transações concorrentes. Ver docs/PLANO-FOR-UPDATE.md.
import { test, after } from 'node:test';
import assert from 'node:assert/strict';
import pg from 'pg';
import { Mirage } from '../../index.js';

const mirageDb = new Mirage();
const server = await mirageDb.listen({ port: 0 });
after(() => server.close());

function makeClient() {
  return new pg.Client({ host: '127.0.0.1', port: server.port, user: 'teste', database: 'mirage' });
}

const EMPRESA = 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11';

test('UPDATE ... FROM com $n::uuid, $n::timestamptz e $n::bigint pelo protocolo', async () => {
  const c = makeClient();
  await c.connect();
  try {
    await c.query('create table uw1 (id int4 primary key, empresa uuid, qtd int8, movido timestamptz)');
    await c.query(`insert into uw1 values (1, '${EMPRESA}', 10, '2026-01-01 00:00:00+00'), (2, '${EMPRESA}', 20, '2026-06-01 00:00:00+00')`);
    const r = await c.query({
      text: `UPDATE uw1 SET qtd = uw1.qtd + increment.quantidade
             FROM (SELECT $1::uuid AS empresa, $2::timestamptz AS movido, $3::bigint AS quantidade) AS increment
             WHERE uw1.empresa = increment.empresa AND uw1.movido < increment.movido`,
      values: [EMPRESA, '2026-03-01 00:00:00+00', '5'],
    });
    assert.equal(r.rowCount, 1);
    const s = await c.query('select id, qtd from uw1 order by id');
    assert.deepEqual(s.rows.map((l) => [l.id, l.qtd]), [[1, '15'], [2, '20']]);
  } finally {
    await c.end();
  }
});

test('FOR UPDATE com duas transações concorrentes: a que comita depois da outra falha com 40001', async () => {
  const a = makeClient();
  const b = makeClient();
  await a.connect();
  await b.connect();
  try {
    await a.query('create table uw2 (id int4 primary key, qtd int8)');
    await a.query('insert into uw2 values (1, 10)');
    await a.query('BEGIN');
    await b.query('BEGIN');
    const la = await a.query('select qtd from uw2 where id = 1 for update');
    const lb = await b.query('select qtd from uw2 where id = 1 for update');
    assert.equal(la.rows[0].qtd, '10');
    assert.equal(lb.rows[0].qtd, '10');
    await b.query('update uw2 set qtd = $1 where id = 1', ['15']);
    await b.query('COMMIT');
    await a.query('update uw2 set qtd = $1 where id = 1', ['15']);
    // Com o PostgreSQL, a segunda transação esperaria no FOR UPDATE e o total seria 20, sem erro.
    // Aqui a primeira a comitar falha, e o erro chega ao cliente com o SQLSTATE.
    await assert.rejects(a.query('COMMIT'), (err) => err.code === '40001');
    const s = await a.query('select qtd from uw2 where id = 1');
    assert.equal(s.rows[0].qtd, '15');
  } finally {
    await a.end();
    await b.end();
  }
});
