'use strict';

// Ponto de entrada escrito à mão. O loader do napi fica em binding.js (gerado).
const { Mirage, MirageServer, MirageSession } = require('./binding.js');

// O binding devolve o resultado como texto JSON (mais rápido que montar objetos no napi).
// Aqui ele vira objeto, então `query` mantém a mesma forma de sempre.
const parseQuery = (texto) => JSON.parse(texto);
Mirage.prototype.query = function query(sql, params) {
  return parseQuery(this.queryJson(sql, params));
};
MirageSession.prototype.query = function query(sql, params) {
  return parseQuery(this.queryJson(sql, params));
};
const { criarClienteKnex } = require('./knex.js');

/**
 * Cria um knex ligado a este banco em memória, sem socket e sem o pacote `pg`.
 * `client` e `connection` são definidos pelo mirage, então não podem vir em `config`.
 */
Mirage.prototype.createKnex = function createKnex(config = {}) {
  // `conversores`: OID → função, como `pg.types.setTypeParser`. Só desta instância.
  const { conversores = {}, ...resto } = config;
  if (resto.client !== undefined || resto.connection !== undefined) {
    throw new TypeError("createKnex: 'client' e 'connection' são definidos pelo mirage");
  }
  for (const [oid, fn] of Object.entries(conversores)) {
    if (!/^\d+$/.test(oid) || typeof fn !== 'function') {
      throw new TypeError(`createKnex: conversores['${oid}'] precisa ser OID numérico com função`);
    }
  }
  // Carregado aqui para que `require('mirage')` não puxe o knex.
  const knexFabrica = require('knex');
  const Cliente = criarClienteKnex(this, conversores);
  return knexFabrica({ ...resto, client: Cliente, connection: {} });
};

module.exports = { Mirage, MirageServer, MirageSession };
