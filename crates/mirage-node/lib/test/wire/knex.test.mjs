// Caminho pelo protocolo: o knex fala com o servidor pelo driver pg de verdade.
// Ver ADR 0003 e o plano docs/PLANO-KNEX-EM-MEMORIA.md, etapa 5.
import { after } from 'node:test';
import knexFabrica from 'knex';
import { Mirage } from '../../index.js';
import { registerKnexSuite } from '../knex-suite.mjs';

// Um banco e um servidor por arquivo, fechados ao fim do arquivo.
const mirageDb = new Mirage();
const server = await mirageDb.listen({ port: 0 });
after(() => server.close());

registerKnexSuite('protocolo', {
  createFn: async (config = {}) =>
    knexFabrica({
      client: 'pg',
      connection: { host: '127.0.0.1', port: server.port, user: 'teste', database: 'mirage' },
      pool: { min: 0, max: 3 },
      ...config,
    }),
  destroyFn: async (knex) => knex.destroy(),
});
