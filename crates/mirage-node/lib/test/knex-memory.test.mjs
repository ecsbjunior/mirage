// Caminho em memória (createKnex, sem socket): a suíte compartilhada roda aqui.
// Ver ADR 0003 e o plano docs/PLANO-KNEX-EM-MEMORIA.md, etapa 5.
import { Mirage } from '../index.js';
import { registerKnexSuite } from './knex-suite.mjs';

// Um banco só para o arquivo: os testes de schema precisam enxergar o que os outros criaram.
const mirageDb = new Mirage();

registerKnexSuite('memoria', {
  createFn: async (config = {}) => mirageDb.createKnex({ pool: { min: 0, max: 3 }, ...config }),
  destroyFn: async (knex) => knex.destroy(),
});
