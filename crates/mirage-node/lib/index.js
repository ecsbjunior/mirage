'use strict';

// Ponto de entrada escrito à mão. O loader do napi fica em binding.js (gerado).
const { Mirage, MirageServer, MirageSession } = require('./binding.js');
const { criarClienteKnex } = require('./knex.js');

/**
 * Cria um knex ligado a este banco em memória, sem socket e sem o pacote `pg`.
 * `client` e `connection` são definidos pelo mirage, então não podem vir em `config`.
 */
Mirage.prototype.createKnex = function createKnex(config = {}) {
  if (config.client !== undefined || config.connection !== undefined) {
    throw new TypeError("createKnex: 'client' e 'connection' são definidos pelo mirage");
  }
  // Carregado aqui para que `require('mirage')` não puxe o knex.
  const knexFabrica = require('knex');
  const Cliente = criarClienteKnex(this);
  return knexFabrica({ ...config, client: Cliente, connection: {} });
};

module.exports = { Mirage, MirageServer, MirageSession };
