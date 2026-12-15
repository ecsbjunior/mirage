// Adaptador do pg-mem: knex em processo, via db.adapters.createKnex(queryLatency, config).
import { createRequire } from 'node:module';
import { newDb } from 'pg-mem';
import { CONFIG_KNEX } from '../dados.mjs';

const require = createRequire(import.meta.url);

export const nome = 'pg-mem';

export function versao() {
  return require('pg-mem/package.json').version;
}

/**
 * Um banco novo. queryLatency vai explícito como 0 (sem atraso artificial).
 * `criarKnex(cfg)` devolve um knex ligado a este banco.
 */
export function criarBanco() {
  const db = newDb();
  return {
    criarKnex: (cfg = {}) => db.adapters.createKnex(0, { ...CONFIG_KNEX, ...cfg }),
    fechar() {},
  };
}
