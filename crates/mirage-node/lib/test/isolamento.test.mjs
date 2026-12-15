// Vários schemas usados de forma intercalada na mesma instância.
// Nomes sempre qualificados: cada schema só vê as próprias linhas.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Mirage } from '../index.js';

const SCHEMAS = ['iso_a', 'iso_b', 'iso_c'];
const LINHAS = 100;

test('schemas intercalados não se misturam', () => {
  const db = new Mirage();
  for (const s of SCHEMAS) {
    db.query(`CREATE SCHEMA ${s}; CREATE TABLE ${s}.itens (valor int4);`);
  }
  // Intercala as inserções entre os schemas.
  for (let v = 0; v < LINHAS; v++) {
    SCHEMAS.forEach((s, idx) => db.query(`INSERT INTO ${s}.itens VALUES (${idx * 1000 + v});`));
  }
  SCHEMAS.forEach((s, idx) => {
    const r = db.query(`SELECT valor FROM ${s}.itens ORDER BY valor;`);
    assert.equal(r.rowCount, LINHAS);
    assert.deepEqual(
      r.rows.map((row) => row.valor),
      Array.from({ length: LINHAS }, (_, v) => idx * 1000 + v),
    );
  });
  for (const s of SCHEMAS) db.query(`DROP SCHEMA ${s} CASCADE;`);
});

test('um schema não enxerga a tabela de outro sem qualificação', () => {
  const db = new Mirage();
  db.query('CREATE SCHEMA x1; CREATE SCHEMA x2; CREATE TABLE x1.t (v int4);');
  db.query('SET search_path TO x2;');
  assert.throws(() => db.query('SELECT v FROM t;'), (err) => err.code === '42P01');
});
