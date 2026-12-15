// Adaptador do mirage: knex em processo, via m.createKnex().
import { createRequire } from 'node:module';
import { Mirage } from '../../lib/index.js';
import { CONFIG_KNEX } from '../dados.mjs';

const require = createRequire(import.meta.url);

export const nome = 'mirage';

export function versao() {
  return require('../../package.json').version;
}

/** Um banco novo. `criarKnex(cfg)` devolve um knex ligado a ele (cfg vai por cima do CONFIG_KNEX). */
export function criarBanco() {
  const m = new Mirage();
  return {
    criarKnex: (cfg = {}) => m.createKnex({ ...CONFIG_KNEX, ...cfg }),
    fechar() {},
  };
}
