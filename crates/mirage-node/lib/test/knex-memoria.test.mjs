// Caminho em memória (createKnex, sem socket): a suíte compartilhada roda aqui.
// Ver ADR 0003 e o plano docs/PLANO-KNEX-EM-MEMORIA.md, etapa 5.
import { Mirage } from '../index.js';
import { registrarSuiteKnex } from './knex-suite.mjs';

// Um banco só para o arquivo: os testes de schema precisam enxergar o que os outros criaram.
const banco = new Mirage();

registrarSuiteKnex('memoria', {
  criar: async (config = {}) => banco.createKnex({ pool: { min: 0, max: 3 }, ...config }),
  destruir: async (knex) => knex.destroy(),
});
