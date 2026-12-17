'use strict';

// Ponto de entrada escrito à mão. O loader do napi fica em binding.js (gerado).
const { Mirage, MirageServer, MirageSession } = require('./binding.js');

// O binding devolve o resultado como texto JSON (mais rápido que montar objetos no napi).
// Aqui ele vira objeto, então `query` mantém a mesma forma de sempre.
const parseQuery = (text) => JSON.parse(text);
Mirage.prototype.query = function query(sql, params) {
  return parseQuery(this.queryJson(sql, params));
};
MirageSession.prototype.query = function query(sql, params) {
  return parseQuery(this.queryJson(sql, params));
};
const { createClientKnex } = require('./knex.js');

/**
 * Cria um knex ligado a este banco em memória, sem socket e sem o pacote `pg`.
 * `client` e `connection` são definidos pelo mirage, então não podem vir em `config`.
 */
Mirage.prototype.createKnex = function createKnex(config = {}) {
  // `typeParsers`: OID → função, como `pg.types.setTypeParser`. Só desta instância.
  const { typeParsers = {}, ...rest } = config;
  if (rest.client !== undefined || rest.connection !== undefined) {
    throw new TypeError("createKnex: 'client' e 'connection' são definidos pelo mirage");
  }
  for (const [oid, fn] of Object.entries(typeParsers)) {
    if (!/^\d+$/.test(oid) || typeof fn !== 'function') {
      throw new TypeError(`createKnex: typeParsers['${oid}'] precisa ser OID numérico com função`);
    }
  }
  // Carregado aqui para que `require('mirage')` não puxe o knex.
  const knexFabrica = require('knex');
  const KnexClientDriver = createClientKnex(this, typeParsers);
  return knexFabrica({ ...rest, client: KnexClientDriver, connection: {} });
};

module.exports = { Mirage, MirageServer, MirageSession };
