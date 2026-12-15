// Executa o corpus compartilhado (../../../../corpus/cases) pelo binding Node.
// Mesmo formato e mesma renderização do runner Rust em crates/mirage-sql/tests/corpus.rs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Mirage } from '../index.js';

const CASES_DIR = fileURLToPath(new URL('../../../../corpus/cases/', import.meta.url));

function parse(text) {
  const lines = text.split('\n');
  const records = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i].trimEnd();
    if (line === '' || line.startsWith('#')) {
      i++;
      continue;
    }
    const start = i + 1;
    let kind;
    if (line === 'statement ok') kind = { type: 'ok' };
    else if (line.startsWith('statement error ')) kind = { type: 'error', code: line.slice('statement error '.length).trim() };
    else if (line.startsWith('query')) kind = { type: 'query' };
    else throw new Error(`linha ${i + 1}: registro desconhecido: ${line}`);
    i++;

    const sql = [];
    while (i < lines.length && lines[i].trim() !== '' && lines[i].trim() !== '----') {
      sql.push(lines[i]);
      i++;
    }
    const expected = [];
    if (i < lines.length && lines[i].trim() === '----') {
      i++;
      while (i < lines.length && lines[i].trim() !== '') {
        expected.push(lines[i]);
        i++;
      }
    }
    records.push({ line: start, kind, sql: sql.join('\n'), expected });
  }
  return records;
}

// Texto de uma célula, igual ao to_text do Rust: null vira NULL, bool vira t/f, vazio vira (empty).
function cell(v) {
  if (v === null) return 'NULL';
  if (typeof v === 'boolean') return v ? 't' : 'f';
  const s = String(v);
  return s === '' ? '(empty)' : s;
}

function render(result) {
  return result.rows.map((row) => result.fields.map((f) => cell(row[f.name])).join('\t'));
}

for (const file of readdirSync(CASES_DIR).filter((f) => f.endsWith('.slt')).sort()) {
  test(`corpus ${file}`, () => {
    const db = new Mirage();
    const failures = [];
    for (const rec of parse(readFileSync(join(CASES_DIR, file), 'utf8'))) {
      const where = `${file}:${rec.line}`;
      if (rec.kind.type === 'ok') {
        try {
          db.query(rec.sql);
        } catch (e) {
          failures.push(`${where}: esperava ok, veio ${e.code} (${e.message})`);
        }
      } else if (rec.kind.type === 'error') {
        try {
          db.query(rec.sql);
          failures.push(`${where}: esperava erro ${rec.kind.code}, mas executou`);
        } catch (e) {
          if (e.code !== rec.kind.code) failures.push(`${where}: esperava ${rec.kind.code}, veio ${e.code} (${e.message})`);
        }
      } else {
        let result;
        try {
          result = db.query(rec.sql);
        } catch (e) {
          failures.push(`${where}: erro inesperado ${e.code} (${e.message})`);
          continue;
        }
        const actual = render(result);
        if (JSON.stringify(actual) !== JSON.stringify(rec.expected)) {
          failures.push(`${where}: resultado diferente\n    esperado: ${JSON.stringify(rec.expected)}\n    obtido:   ${JSON.stringify(actual)}`);
        }
      }
    }
    assert.deepEqual(failures, [], failures.join('\n'));
  });
}
