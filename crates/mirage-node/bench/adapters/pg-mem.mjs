// Adaptador do pg-mem: knex em processo, via db.adapters.createKnex(queryLatency, config).
import { createRequire } from 'node:module';
import { newDb } from 'pg-mem';
import { CONFIG_KNEX } from '../data.mjs';

const require = createRequire(import.meta.url);

export const name = 'pg-mem';

export function version() {
  return require('pg-mem/package.json').version;
}

/**
 * Um banco novo. queryLatency vai explícito como 0 (sem atraso artificial).
 * `createKnex(cfg)` devolve um knex ligado a este banco.
 */
export function createDatabase() {
  const db = newDb();
  return {
    createKnex: (cfg = {}) => db.adapters.createKnex(0, { ...CONFIG_KNEX, ...cfg }),
    close() {},
  };
}
