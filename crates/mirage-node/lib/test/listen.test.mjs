// Etapa 9: o mesmo banco do binding fica acessível pela rede, com o driver `pg`.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import pg from 'pg';
import { Mirage } from '../index.js';

async function conectar(porta) {
  const client = new pg.Client({ host: '127.0.0.1', port: porta, user: 'teste', database: 'mirage' });
  await client.connect();
  return client;
}

test('m.query cria a tabela, o pg lê e escreve, e o binding vê a escrita', async () => {
  const m = new Mirage();
  m.query('CREATE TABLE pedidos (id int4, valor float8); INSERT INTO pedidos VALUES (1, 9.5), (2, 3);');

  const servidor = await m.listen({ port: 0 });
  const client = await conectar(servidor.port);
  try {
    const { rows } = await client.query('SELECT id, valor FROM pedidos ORDER BY id');
    assert.deepEqual(rows, [
      { id: 1, valor: 9.5 },
      { id: 2, valor: 3 },
    ]);

    await client.query('INSERT INTO pedidos VALUES ($1, $2)', [3, 1.25]);
  } finally {
    await client.end();
  }

  const depois = m.query('SELECT id FROM pedidos ORDER BY id');
  assert.deepEqual(
    depois.rows.map((r) => r.id),
    [1, 2, 3],
  );
  servidor.close();
});

test('query com parâmetros: número, texto, booleano e null', () => {
  const m = new Mirage();
  m.query('CREATE TABLE itens (id int4, nome text, ativo bool, extra text)');
  m.query('INSERT INTO itens VALUES ($1, $2, $3, $4)', [7, 'caneta', true, null]);
  const { rows } = m.query('SELECT id, nome, ativo, extra FROM itens WHERE id = $1', [7]);
  assert.deepEqual(rows, [{ id: 7, nome: 'caneta', ativo: true, extra: null }]);
});

test('query com parâmetros exige um único comando', () => {
  const m = new Mirage();
  assert.throws(
    () => m.query('SELECT 1; SELECT 2', [1]),
    (err) => err.code === '42601',
  );
});

test('close() encerra o servidor e pode ser chamado de novo', async () => {
  const m = new Mirage();
  const servidor = await m.listen();
  assert.ok(servidor.port > 0);
  servidor.close();
  servidor.close();
});
