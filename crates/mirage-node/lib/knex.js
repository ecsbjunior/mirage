// Driver em memória: uma classe `Client` com a interface do `pg` que o knex usa,
// falando direto com um `Mirage` (sem socket e sem o pacote `pg`). Ver ADR 0003.
'use strict';

const { EventEmitter } = require('node:events');

// Mesma regex de `pg/lib/result.js`: interpreta a tag de comando.
const TAG = /^([A-Za-z]+)(?: (\d+))?(?: (\d+))?/;

let processIds = 0;

/**
 * Converte um valor JavaScript para o texto que o protocolo recebe, como o `prepareValue` do `pg`.
 * Tudo vai como texto: o core converte para o tipo da coluna, e `1.5` em `int4` dá 22P02.
 */
function prepareValue(value) {
  if (value == null) return null;
  if (typeof value === 'string') return value;
  if (ArrayBuffer.isView(value)) {
    throw unsupportedError('parâmetro binário (Buffer ou TypedArray) não é suportado');
  }
  if (value instanceof Date) return dateToText(value);
  if (Array.isArray(value)) {
    throw unsupportedError('parâmetro array não é suportado');
  }
  if (typeof value === 'object') return JSON.stringify(value);
  return String(value);
}

/** OIDs de data no `pg`: `timestamp` sem fuso e `timestamptz`. */
const OID_TIMESTAMP = 1114;
const OID_TIMESTAMPTZ = 1184;
const OID_JSONB = 3802;

/** `jsonb` vem como texto; o `pg` devolve o valor decodificado, então o shim faz o mesmo. */
function converterJsonb(rows, fields) {
  const jsons = fields.filter((f) => f.dataTypeID === OID_JSONB);
  if (jsons.length === 0) return rows;
  return rows.map((row) => {
    const new_item = { ...row };
    for (const f of jsons) {
      if (typeof new_item[f.name] === 'string') new_item[f.name] = JSON.parse(new_item[f.name]);
    }
    return new_item;
  });
}

/**
 * `Date` como texto com a hora local e o deslocamento, igual ao `dateToString` do `pg`:
 * `2026-12-15T07:00:00.000-03:00`.
 */
function dateToText(d) {
  if (Number.isNaN(d.getTime())) throw unsupportedError('Date inválida não pode ser enviada');
  const pad = (n, w = 2) => String(n).padStart(w, '0');
  const offset = -d.getTimezoneOffset();
  const sign = offset >= 0 ? '+' : '-';
  const abs = Math.abs(offset);
  return (
    `${pad(d.getFullYear(), 4)}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}` +
    `T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)}` +
    `${sign}${pad(Math.floor(abs / 60))}:${pad(abs % 60)}`
  );
}

const DATE_OF_MIRAGE = /^(-?\d{4,})-(\d{2})-(\d{2})[ T](\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,6}))?(?:([+-])(\d{2})(?::?(\d{2}))?)?$/;

/**
 * Texto de `timestamp` ou `timestamptz` (como o mirage devolve) para `Date`, como o `pg-types`:
 * `timestamptz` e texto com deslocamento viram o instante; `timestamp` sem deslocamento é hora local.
 */
function textToDate(text, oid) {
  const m = DATE_OF_MIRAGE.exec(text);
  if (!m) return text;
  const [year, month, day, h, mi, s] = m.slice(1, 7).map(Number);
  const ms = m[7] ? Number(m[7].padEnd(3, '0').slice(0, 3)) : 0;
  if (m[8]) {
    const offMin = (m[8] === '-' ? -1 : 1) * (Number(m[9]) * 60 + Number(m[10] || 0));
    return new Date(Date.UTC(year, month - 1, day, h, mi, s, ms) - offMin * 60000);
  }
  if (oid === OID_TIMESTAMPTZ) return new Date(Date.UTC(year, month - 1, day, h, mi, s, ms));
  return new Date(year, month - 1, day, h, mi, s, ms);
}

/** Converte as colunas de data das linhas em `Date`, pelos OIDs dos campos. */
function convertDates(rows, fields) {
  const dates = fields.filter((f) => f.dataTypeID === OID_TIMESTAMP || f.dataTypeID === OID_TIMESTAMPTZ);
  if (dates.length === 0) return rows;
  return rows.map((row) => {
    const new_item = { ...row };
    for (const f of dates) {
      if (typeof new_item[f.name] === 'string') new_item[f.name] = textToDate(new_item[f.name], f.dataTypeID);
    }
    return new_item;
  });
}

function unsupportedError(message) {
  const err = new Error(message);
  err.code = '0A000';
  err.severity = 'ERROR';
  return err;
}

/** Erro do binding vira erro com `code` SQLSTATE. Um código que não é SQLSTATE vira XX000. */
function bindingError(e) {
  const code = typeof e.code === 'string' && /^[0-9A-Z]{5}$/.test(e.code) ? e.code : 'XX000';
  const err = new Error(e.message);
  err.code = code;
  err.severity = 'ERROR';
  return err;
}

/**
 * TypeParsers por OID, como `pg.types.setTypeParser`. `NULL` não passa pelo conversor.
 * Um OID sem conversor deixa o valor como está.
 */
function applyTypeParsers(rows, fields, typeParsers) {
  const field_list = fields.filter((f) => Object.prototype.hasOwnProperty.call(typeParsers, f.dataTypeID));
  if (field_list.length === 0) return rows;
  return rows.map((row) => {
    const new_item = { ...row };
    for (const f of field_list) {
      if (new_item[f.name] !== null && new_item[f.name] !== undefined) {
        new_item[f.name] = typeParsers[f.dataTypeID](new_item[f.name]);
      }
    }
    return new_item;
  });
}

/** Resultado no formato do `pg`, a partir da resposta de `session.query`. */
function resultOfPg(response, typeParsers = {}) {
  const match = TAG.exec(response.command || '');
  let command = null;
  let rowCount = null;
  let oid = null;
  if (match) {
    command = match[1];
    if (match[3]) {
      oid = parseInt(match[2], 10);
      rowCount = parseInt(match[3], 10);
    } else if (match[2]) {
      rowCount = parseInt(match[2], 10);
    }
  }
  const fields = response.fields.map((f) => ({
    name: f.name,
    tableID: 0,
    columnID: 0,
    dataTypeID: f.dataTypeID,
    dataTypeSize: f.dataTypeSize,
    dataTypeModifier: -1,
    format: 'text',
  }));
  const rows = applyTypeParsers(
    convertDates(converterJsonb(response.rows, fields), fields),
    fields,
    typeParsers,
  );
  return { command, rowCount, oid, rows, fields };
}

function createDriver(mirage, typeParsers = {}) {
  class Client extends EventEmitter {
    constructor(settings) {
      super();
      this.settings = settings || {};
      this.processID = ++processIds;
      this._session = null;
      this._closed = false;
    }

    connect(cb) {
      const open = () => {
        if (!this._session) this._session = mirage.session();
        return this;
      };
      if (typeof cb === 'function') {
        setImmediate(() => cb(null, open()));
        return undefined;
      }
      return Promise.resolve().then(open);
    }

    end(cb) {
      const close = () => {
        if (!this._closed) {
          this._closed = true;
          this._session = null;
          this.emit('end');
        }
      };
      close();
      if (typeof cb === 'function') {
        setImmediate(() => cb());
        return undefined;
      }
      return Promise.resolve();
    }

    query(text, values, cb) {
      // Assinaturas: (config), (config, cb), (texto), (texto, cb), (texto, valores), (texto, valores, cb).
      let config = text;
      let callback = cb;
      if (typeof values === 'function') {
        callback = values;
        values = undefined;
      }
      if (typeof config === 'string') {
        config = { text: config, values: values };
      }
      if (typeof config === 'function') {
        callback = config;
        config = { text: '' };
      }

      let reply;
      try {
        reply = this._executar(config);
      } catch (e) {
        reply = { failure: e };
      }

      if (typeof callback === 'function') {
        // Sempre assíncrono, como num socket: nunca chama o callback no mesmo tick.
        setImmediate(() => (reply.failure ? callback(reply.failure) : callback(null, reply.ok)));
        return undefined;
      }
      return new Promise((resolve, reject) => {
        setImmediate(() => (reply.failure ? reject(reply.failure) : resolve(reply.ok)));
      });
    }

    _executar(config) {
      if (this._closed || !this._session) {
        throw new Error('Client was closed and is not queryable');
      }
      if (config.submit) throw unsupportedError('submit (Query customizada) não é suportado');
      if (config.rowMode === 'array') throw unsupportedError("rowMode: 'array' não é suportado");
      if (config.types) throw unsupportedError('types (parsers customizados) não é suportado');
      const values = config.values ? config.values.map(prepareValue) : undefined;
      const params = values && values.length > 0 ? values : undefined;
      let response;
      try {
        response = this._session.query(config.text ?? '', params);
      } catch (e) {
        throw bindingError(e);
      }
      return { ok: resultOfPg(response, typeParsers) };
    }
  }

  return { Client };
}

/**
 * Cliente do knex que usa o driver em memória de `mirage`. Carrega o knex só quando é chamado,
 * então `require('mirage')` sozinho não puxa o knex. Ver ADR 0003, decisão 2.
 */
function createClientKnex(mirage, typeParsers = {}) {
  // Caminho interno do knex: ver o item "Plano B" do ADR 0003 se ele fechar esse caminho.
  const PgClient = require('knex/lib/dialects/postgres');
  const { Client } = createDriver(mirage, typeParsers);

  class MirageKnexClient extends PgClient {
    _driver() {
      return { Client };
    }

    // `.timeout(ms, { cancel: true })` lança ao montar a consulta, em vez de mandar
    // pg_cancel_backend, que o mirage não tem.
    get canCancelQuery() {
      return false;
    }

    // Streams dependem de pg-query-stream, que não existe no caminho em memória.
    // Contrato do knex: o erro sai pelo próprio stream, e a promise resolve.
    _stream(connection, obj, stream) {
      const err = unsupportedError(
        'stream() não é suportado no caminho em memória (use createKnex com o protocolo ou consulte em lotes)'
      );
      setImmediate(() => stream.emit('error', err));
      return Promise.resolve();
    }
  }

  return MirageKnexClient;
}

module.exports = { createDriver, createClientKnex, prepareValue, resultOfPg, dateToText, textToDate };
