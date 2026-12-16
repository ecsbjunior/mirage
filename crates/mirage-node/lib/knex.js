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
function prepararValor(valor) {
  if (valor == null) return null;
  if (typeof valor === 'string') return valor;
  if (ArrayBuffer.isView(valor)) {
    throw erroSemSuporte('parâmetro binário (Buffer ou TypedArray) não é suportado');
  }
  if (valor instanceof Date) return dataParaTexto(valor);
  if (Array.isArray(valor)) {
    throw erroSemSuporte('parâmetro array não é suportado');
  }
  if (typeof valor === 'object') return JSON.stringify(valor);
  return String(valor);
}

/** OIDs de data no `pg`: `timestamp` sem fuso e `timestamptz`. */
const OID_TIMESTAMP = 1114;
const OID_TIMESTAMPTZ = 1184;
const OID_JSONB = 3802;

/** `jsonb` vem como texto; o `pg` devolve o valor decodificado, então o shim faz o mesmo. */
function converterJsonb(rows, fields) {
  const jsons = fields.filter((f) => f.dataTypeID === OID_JSONB);
  if (jsons.length === 0) return rows;
  return rows.map((linha) => {
    const nova = { ...linha };
    for (const f of jsons) {
      if (typeof nova[f.name] === 'string') nova[f.name] = JSON.parse(nova[f.name]);
    }
    return nova;
  });
}

/**
 * `Date` como texto com a hora local e o deslocamento, igual ao `dateToString` do `pg`:
 * `2026-12-15T07:00:00.000-03:00`.
 */
function dataParaTexto(d) {
  if (Number.isNaN(d.getTime())) throw erroSemSuporte('Date inválida não pode ser enviada');
  const pad = (n, w = 2) => String(n).padStart(w, '0');
  const offset = -d.getTimezoneOffset();
  const sinal = offset >= 0 ? '+' : '-';
  const abs = Math.abs(offset);
  return (
    `${pad(d.getFullYear(), 4)}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}` +
    `T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}.${pad(d.getMilliseconds(), 3)}` +
    `${sinal}${pad(Math.floor(abs / 60))}:${pad(abs % 60)}`
  );
}

const DATA_DO_MIRAGE = /^(-?\d{4,})-(\d{2})-(\d{2})[ T](\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,6}))?(?:([+-])(\d{2})(?::?(\d{2}))?)?$/;

/**
 * Texto de `timestamp` ou `timestamptz` (como o mirage devolve) para `Date`, como o `pg-types`:
 * `timestamptz` e texto com deslocamento viram o instante; `timestamp` sem deslocamento é hora local.
 */
function textoParaData(texto, oid) {
  const m = DATA_DO_MIRAGE.exec(texto);
  if (!m) return texto;
  const [ano, mes, dia, h, mi, s] = m.slice(1, 7).map(Number);
  const ms = m[7] ? Number(m[7].padEnd(3, '0').slice(0, 3)) : 0;
  if (m[8]) {
    const offMin = (m[8] === '-' ? -1 : 1) * (Number(m[9]) * 60 + Number(m[10] || 0));
    return new Date(Date.UTC(ano, mes - 1, dia, h, mi, s, ms) - offMin * 60000);
  }
  if (oid === OID_TIMESTAMPTZ) return new Date(Date.UTC(ano, mes - 1, dia, h, mi, s, ms));
  return new Date(ano, mes - 1, dia, h, mi, s, ms);
}

/** Converte as colunas de data das linhas em `Date`, pelos OIDs dos campos. */
function converterDatas(rows, fields) {
  const datas = fields.filter((f) => f.dataTypeID === OID_TIMESTAMP || f.dataTypeID === OID_TIMESTAMPTZ);
  if (datas.length === 0) return rows;
  return rows.map((linha) => {
    const nova = { ...linha };
    for (const f of datas) {
      if (typeof nova[f.name] === 'string') nova[f.name] = textoParaData(nova[f.name], f.dataTypeID);
    }
    return nova;
  });
}

function erroSemSuporte(mensagem) {
  const err = new Error(mensagem);
  err.code = '0A000';
  err.severity = 'ERROR';
  return err;
}

/** Erro do binding vira erro com `code` SQLSTATE. Um código que não é SQLSTATE vira XX000. */
function erroDoBinding(e) {
  const code = typeof e.code === 'string' && /^[0-9A-Z]{5}$/.test(e.code) ? e.code : 'XX000';
  const err = new Error(e.message);
  err.code = code;
  err.severity = 'ERROR';
  return err;
}

/**
 * Conversores por OID, como `pg.types.setTypeParser`. `NULL` não passa pelo conversor.
 * Um OID sem conversor deixa o valor como está.
 */
function aplicarConversores(rows, fields, conversores) {
  const campos = fields.filter((f) => Object.prototype.hasOwnProperty.call(conversores, f.dataTypeID));
  if (campos.length === 0) return rows;
  return rows.map((linha) => {
    const nova = { ...linha };
    for (const f of campos) {
      if (nova[f.name] !== null && nova[f.name] !== undefined) {
        nova[f.name] = conversores[f.dataTypeID](nova[f.name]);
      }
    }
    return nova;
  });
}

/** Resultado no formato do `pg`, a partir da resposta de `session.query`. */
function resultadoDoPg(resp, conversores = {}) {
  const match = TAG.exec(resp.command || '');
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
  const fields = resp.fields.map((f) => ({
    name: f.name,
    tableID: 0,
    columnID: 0,
    dataTypeID: f.dataTypeID,
    dataTypeSize: f.dataTypeSize,
    dataTypeModifier: -1,
    format: 'text',
  }));
  const rows = aplicarConversores(
    converterDatas(converterJsonb(resp.rows, fields), fields),
    fields,
    conversores,
  );
  return { command, rowCount, oid, rows, fields };
}

function criarDriver(mirage, conversores = {}) {
  class Client extends EventEmitter {
    constructor(settings) {
      super();
      this.settings = settings || {};
      this.processID = ++processIds;
      this._sessao = null;
      this._fechado = false;
    }

    connect(cb) {
      const abrir = () => {
        if (!this._sessao) this._sessao = mirage.session();
        return this;
      };
      if (typeof cb === 'function') {
        setImmediate(() => cb(null, abrir()));
        return undefined;
      }
      return Promise.resolve().then(abrir);
    }

    end(cb) {
      const fechar = () => {
        if (!this._fechado) {
          this._fechado = true;
          this._sessao = null;
          this.emit('end');
        }
      };
      fechar();
      if (typeof cb === 'function') {
        setImmediate(() => cb());
        return undefined;
      }
      return Promise.resolve();
    }

    query(texto, valores, cb) {
      // Assinaturas: (config), (config, cb), (texto), (texto, cb), (texto, valores), (texto, valores, cb).
      let config = texto;
      let callback = cb;
      if (typeof valores === 'function') {
        callback = valores;
        valores = undefined;
      }
      if (typeof config === 'string') {
        config = { text: config, values: valores };
      }
      if (typeof config === 'function') {
        callback = config;
        config = { text: '' };
      }

      let resposta;
      try {
        resposta = this._executar(config);
      } catch (e) {
        resposta = { erro: e };
      }

      if (typeof callback === 'function') {
        // Sempre assíncrono, como num socket: nunca chama o callback no mesmo tick.
        setImmediate(() => (resposta.erro ? callback(resposta.erro) : callback(null, resposta.ok)));
        return undefined;
      }
      return new Promise((resolve, reject) => {
        setImmediate(() => (resposta.erro ? reject(resposta.erro) : resolve(resposta.ok)));
      });
    }

    _executar(config) {
      if (this._fechado || !this._sessao) {
        throw new Error('Client was closed and is not queryable');
      }
      if (config.submit) throw erroSemSuporte('submit (Query customizada) não é suportado');
      if (config.rowMode === 'array') throw erroSemSuporte("rowMode: 'array' não é suportado");
      if (config.types) throw erroSemSuporte('types (parsers customizados) não é suportado');
      const values = config.values ? config.values.map(prepararValor) : undefined;
      const params = values && values.length > 0 ? values : undefined;
      let resp;
      try {
        resp = this._sessao.query(config.text ?? '', params);
      } catch (e) {
        throw erroDoBinding(e);
      }
      return { ok: resultadoDoPg(resp, conversores) };
    }
  }

  return { Client };
}

/**
 * Cliente do knex que usa o driver em memória de `mirage`. Carrega o knex só quando é chamado,
 * então `require('mirage')` sozinho não puxa o knex. Ver ADR 0003, decisão 2.
 */
function criarClienteKnex(mirage, conversores = {}) {
  // Caminho interno do knex: ver o item "Plano B" do ADR 0003 se ele fechar esse caminho.
  const ClientePG = require('knex/lib/dialects/postgres');
  const { Client } = criarDriver(mirage, conversores);

  class MirageKnexClient extends ClientePG {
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
      const err = erroSemSuporte(
        'stream() não é suportado no caminho em memória (use createKnex com o protocolo ou consulte em lotes)'
      );
      setImmediate(() => stream.emit('error', err));
      return Promise.resolve();
    }
  }

  return MirageKnexClient;
}

module.exports = { criarDriver, criarClienteKnex, prepararValor, resultadoDoPg, dataParaTexto, textoParaData };
