// Adaptador do mirage: knex em processo, via m.createKnex().
import { createRequire } from 'node:module';
import { Mirage } from '../../lib/index.js';
import { CONFIG_KNEX } from '../data.mjs';

const require = createRequire(import.meta.url);

export const name = 'mirage';

export function version() {
  return require('../../package.json').version;
}

/** Um banco novo. `createKnex(cfg)` devolve um knex ligado a ele (cfg vai por cima do CONFIG_KNEX). */
export function createDatabase() {
  const m = new Mirage();
  return {
    createKnex: (cfg = {}) => m.createKnex({ ...CONFIG_KNEX, ...cfg }),
    close() {},
  };
}
