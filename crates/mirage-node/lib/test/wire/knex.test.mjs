// Caminho pelo protocolo: o knex fala com o servidor pelo driver pg de verdade.
// Ver ADR 0003 e o plano docs/PLANO-KNEX-EM-MEMORIA.md, etapa 5.
import { after } from 'node:test';
import knexFabrica from 'knex';
import { Mirage } from '../../index.js';
import { registrarSuiteKnex } from '../knex-suite.mjs';

// Um banco e um servidor por arquivo, fechados ao fim do arquivo.
const banco = new Mirage();
const servidor = await banco.listen({ port: 0 });
after(() => servidor.close());

registrarSuiteKnex('protocolo', {
  criar: async (config = {}) =>
    knexFabrica({
      client: 'pg',
      connection: { host: '127.0.0.1', port: servidor.port, user: 'teste', database: 'mirage' },
      pool: { min: 0, max: 3 },
      ...config,
    }),
  destruir: async (knex) => knex.destroy(),
});
