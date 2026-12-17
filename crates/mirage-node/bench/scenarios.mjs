// Cenários do bench. Cada um tem:
//   preparar(ctx, n)  fora do tempo: banco, knex, tabela e carga
//   executar(ctx, n)  o que é medido
//   observar(ctx, n)  devolve o valor a conferir (fora do tempo)
//   esperado(n)       valor que a conferência exige
// ctx = { adapter, dbs: [], knexes: [], ... } e é fechado pelo runner com close(ctx).
// Ver docs/PLANO-BENCH.md, seção 3.
import { row, rows, defineTable, CONFIG_KNEX } from './data.mjs';

/** Abre um banco novo e um knex principal, guardando ambos para fechar depois. */
async function open(ctx) {
  ctx.db = ctx.adapter.createDatabase();
  ctx.dbs.push(ctx.db);
  ctx.knex = ctx.db.createKnex(CONFIG_KNEX);
  ctx.knexes.push(ctx.knex);
  return ctx;
}

/** Fecha todos os knex e bancos do contexto. Chamado pelo runner, fora do tempo. */
export async function close(ctx) {
  for (const k of ctx.knexes) {
    try {
      await k.destroy();
    } catch {
      // um knex que já falhou pode não fechar limpo; o resultado já foi registrado
    }
  }
  for (const b of ctx.dbs) b.close();
  ctx.knexes = [];
  ctx.dbs = [];
}

const ids = (de, until, passo) => {
  const out = [];
  for (let i = de; passo > 0 ? i <= until_ms : i >= until; i += passo) out.push(i);
  return out;
};

const C0 = {
  id: 'C0',
  title: 'custo fixo por consulta',
  n: 1,
  async prepare(ctx) {
    await open(ctx);
  },
  async execute(ctx) {
    ctx.result = (await ctx.knex.raw('select 1 as n')).rows;
  },
  observe_fn: (ctx) => ctx.result,
  expectedValue: () => [{ n: 1 }],
};

const C1 = {
  id: 'C1',
  title: 'subida: banco, knex e primeira tabela',
  n: 1,
  async prepare() {},
  async execute(ctx) {
    await open(ctx);
    await ctx.knex.schema.createTable('itens', defineTable());
    ctx.result = await ctx.knex('itens');
  },
  observe_fn: (ctx) => ctx.result,
  expectedValue: () => [],
};

/** Escrita em lote: um único insert com N linhas. */
function C2Batch({ pk, n }) {
  return {
    id: `C2-lote-${pk ? 'pk' : 'sempk'}-${n}`,
    base: 'C2-lote',
    title: `escrita em lote${pk ? '' : ' sem chave primária'}`,
    n,
    async prepare(ctx, n) {
      await open(ctx);
      await ctx.knex.schema.createTable('itens', defineTable({ pk }));
      ctx.data = rows(n);
    },
    async execute(ctx) {
      await ctx.knex('itens').insert(ctx.data);
    },
    async observe_fn(ctx) {
      return ctx.knex('itens').orderBy('id');
    },
    expectedValue: (n) => rows(n),
  };
}

/** Escrita uma a uma: N inserts de uma linha. */
function C2Unit({ pk, n }) {
  return {
    id: `C2-unit-${pk ? 'pk' : 'sempk'}-${n}`,
    base: 'C2-unit',
    title: `escrita uma a uma${pk ? '' : ' sem chave primária'}`,
    n,
    async prepare(ctx, n) {
      await open(ctx);
      await ctx.knex.schema.createTable('itens', defineTable({ pk }));
      ctx.data = rows(n);
    },
    async execute(ctx) {
      for (const r of ctx.data) await ctx.knex('itens').insert(r);
    },
    async observe_fn(ctx) {
      return ctx.knex('itens').orderBy('id');
    },
    expectedValue: (n) => rows(n),
  };
}

/** Leitura: carga de 10.000 linhas e uma consulta com where, orderBy e limit. */
function C3({ id, title, sqlText: query, expectedValue }) {
  return {
    id,
    title,
    n: 10000,
    async prepare(ctx, n) {
      await open(ctx);
      await ctx.knex.schema.createTable('itens', defineTable());
      await ctx.knex('itens').insert(rows(n));
    },
    async execute(ctx) {
      ctx.result = await query(ctx.knex);
    },
    observe_fn: (ctx) => ctx.result,
    expectedValue,
  };
}

const C3L10 = C3({
  id: 'C3-L10',
  title: 'leitura: 10 linhas devolvidas',
  sqlText: (k) =>
    k('itens').where('grupo', 3).andWhere('id', '>', 5000).orderBy('id', 'desc').limit(10),
  expectedValue: () => ids(9993, 9903, -10).map(row),
});

const C3L1000 = C3({
  id: 'C3-L1000',
  title: 'leitura: 1000 linhas devolvidas',
  sqlText: (k) => k('itens').where('grupo', 3).orderBy('id', 'desc').limit(1000),
  expectedValue: () => ids(9993, 3, -10).map(row),
});

/** Update por chave: 1000 chamadas, cada uma atualiza uma linha. */
const C4U = {
  id: 'C4-U',
  title: 'update por chave (1000 chamadas)',
  n: 10000,
  async prepare(ctx, n) {
    await open(ctx);
    await ctx.knex.schema.createTable('itens', defineTable());
    await ctx.knex('itens').insert(rows(n));
    ctx.counts = [];
  },
  async execute(ctx) {
    for (let k = 1; k <= 1000; k++) {
      const id = 10 * k;
      ctx.counts.push(
        await ctx.knex('itens').where('id', id).update({ nome: 'alterado-' + id, nota: 0.5 }),
      );
    }
  },
  async observe_fn(ctx) {
    return { counts: ctx.counts, row_lines: await ctx.knex('itens').orderBy('id') };
  },
  expectedValue(n) {
    const line_text = rows(n).map((r) =>
      r.id % 10 === 0 ? { ...r, nome: 'alterado-' + r.id, nota: 0.5 } : r,
    );
    return { counts: Array(1000).fill(1), row_lines: line_text };
  },
};

/** Delete por chave: 1000 chamadas, cada uma apaga uma linha. */
const C4D = {
  id: 'C4-D',
  title: 'delete por chave (1000 chamadas)',
  n: 10000,
  async prepare(ctx, n) {
    await open(ctx);
    await ctx.knex.schema.createTable('itens', defineTable());
    await ctx.knex('itens').insert(rows(n));
    ctx.counts = [];
  },
  async execute(ctx) {
    for (let k = 1; k <= 1000; k++) {
      ctx.counts.push(await ctx.knex('itens').where('id', 10 * k).del());
    }
  },
  async observe_fn(ctx) {
    return { counts: ctx.counts, row_lines: await ctx.knex('itens').orderBy('id') };
  },
  expectedValue(n) {
    return {
      counts: Array(1000).fill(1),
      row_lines: rows(n).filter((r) => r.id % 10 !== 0),
    };
  },
};

/** Testes em série: T testes, cada um com banco próprio (C5-B) ou schema próprio (C5-S). */
const T = 100;
const expectedSeries = () => Array.from({ length: T }, () => [5, 6, 7, 8, 9]);
const querySeries = (k) => k('itens').where('grupo', '>', 4).orderBy('id');

const C5B = {
  id: 'C5-B',
  title: `testes em série, banco por teste (T=${T})`,
  n: T,
  async prepare(ctx) {
    ctx.data = rows(10);
  },
  async execute(ctx, n) {
    const out = [];
    for (let i = 0; i < n; i++) {
      const db = ctx.adapter.createDatabase();
      ctx.dbs.push(db);
      const k = db.createKnex(CONFIG_KNEX);
      ctx.knexes.push(k);
      await k.schema.createTable('itens', defineTable());
      await k('itens').insert(ctx.data);
      out.push((await querySeries(k)).map((r) => r.id));
      await k.destroy();
      ctx.knexes.pop();
    }
    ctx.result = out;
  },
  observe_fn: (ctx) => ctx.result,
  expectedValue: () => expectedSeries(),
};

const C5S = {
  id: 'C5-S',
  title: `testes em série, schema por teste (T=${T})`,
  n: T,
  async prepare(ctx) {
    await open(ctx);
    ctx.data = rows(10);
  },
  async execute(ctx, n) {
    const out = [];
    for (let i = 0; i < n; i++) {
      const schema = `t_${i}`;
      await ctx.knex.schema.createSchema(schema);
      const k = ctx.db.createKnex({ searchPath: [schema] });
      ctx.knexes.push(k);
      await k.schema.createTable('itens', defineTable());
      await k('itens').insert(ctx.data);
      out.push((await querySeries(k)).map((r) => r.id));
      await k.destroy();
      ctx.knexes.pop();
      await ctx.knex.schema.dropSchema(schema, true);
    }
    ctx.result = out;
  },
  observe_fn: (ctx) => ctx.result,
  expectedValue: () => expectedSeries(),
};

/**
 * C6-TX: transações num banco de 10.000 linhas. 200 transações de uma linha cada: as pares
 * confirmam, as ímpares dão rollback. Mede o custo de abrir e fechar transações com o banco
 * cheio (no mirage, o BEGIN copia o banco). A conferência exige que só as confirmadas fiquem.
 */
const C6TX = {
  id: 'C6-TX',
  title: 'transações: 200 (metade com rollback) em banco de 10.000 linhas',
  n: 10000,
  async prepare(ctx, n) {
    await open(ctx);
    await ctx.knex.schema.createTable('itens', defineTable());
    await ctx.knex('itens').insert(rows(n));
  },
  async execute(ctx) {
    for (let k = 0; k < 200; k++) {
      const id = 20000 + k;
      const row = { id, nome: 'tx-' + id, grupo: 1, ativo: true, nota: 0 };
      try {
        await ctx.knex.transaction(async (trx) => {
          await trx('itens').insert(row);
          if (k % 2 === 1) throw new Error('desfazer');
        });
      } catch (e) {
        if (e.message !== 'desfazer') throw e;
      }
    }
  },
  async observe_fn(ctx) {
    const all = await ctx.knex('itens').where('id', '>=', 20000).orderBy('id');
    return all.map((r) => r.id);
  },
  expectedValue(n) {
    return Array.from({ length: 100 }, (_, i) => 20000 + 2 * i);
  },
};

/**
 * C7-DDL: testes em série com migração a cada teste (T=100). Cada teste cria tabela com
 * UNIQUE e timestamps, adiciona coluna e índice com alterTable, insere, confere uma violação
 * de UNIQUE e apaga a tabela.
 */
const C7DDL = {
  id: 'C7-DDL',
  title: `testes em série com DDL: unique, alterTable, índice e dropTable (T=${T})`,
  n: T,
  async prepare() {},
  async execute(ctx, n) {
    const out = [];
    for (let i = 0; i < n; i++) {
      const db = ctx.adapter.createDatabase();
      ctx.dbs.push(db);
      const k = db.createKnex(CONFIG_KNEX);
      ctx.knexes.push(k);
      await k.schema.createTable('usuarios', (t) => {
        t.integer('id').primary();
        t.text('email').unique();
        t.timestamps(true, true);
      });
      await k.schema.alterTable('usuarios', (t) => {
        t.integer('idade');
        t.index(['idade']);
      });
      const rows10 = Array.from({ length: 10 }, (_, j) => ({
        id: j + 1,
        email: `u${j + 1}@x`,
        idade: 20 + j + 1,
      }));
      await k('usuarios').insert(rows10);
      let error = null;
      try {
        await k('usuarios').insert({ id: 99, email: 'u1@x', idade: 1 });
      } catch (e) {
        error = e.code;
      }
      const biggest = (await k('usuarios').where('idade', '>', 25).orderBy('id').select('id')).map(
        (r) => r.id,
      );
      await k.schema.dropTable('usuarios');
      out.push({ failure: error, biggest });
      await k.destroy();
      ctx.knexes.pop();
    }
    ctx.result = out;
  },
  observe_fn: (ctx) => ctx.result,
  expectedValue: () =>
    Array.from({ length: T }, () => ({ failure: '23505', biggest: [6, 7, 8, 9, 10] })),
};

/**
 * C8-DATAS: 10.000 eventos com timestamptz. Uma consulta por intervalo de data com ORDER BY
 * e LIMIT 10. A conferência compara instantes (ISO), não o objeto Date.
 */
const C8_DATES = {
  id: 'C8-DATAS',
  title: 'datas: consulta por intervalo em timestamptz, 10 linhas devolvidas',
  n: 10000,
  async prepare(ctx, n) {
    await open(ctx);
    await ctx.knex.schema.createTable('eventos', (t) => {
      t.integer('id').primary();
      t.timestamp('criado', { useTz: true });
      t.text('nome');
    });
    await ctx.knex('eventos').insert(makeEvents(n));
  },
  async execute(ctx) {
    ctx.result = await ctx.knex('eventos')
      .where('criado', '>=', new Date(BASE_DATE + 5000 * 3600e3))
      .orderBy('criado')
      .limit(10);
  },
  async observe_fn(ctx) {
    return ctx.result.map((r) => ({
      id: r.id,
      criado: new Date(r.criado).toISOString(),
    }));
  },
  expectedValue() {
    return Array.from({ length: 10 }, (_, j) => ({
      id: 5000 + j,
      criado: new Date(BASE_DATE + (5000 + j) * 3600e3).toISOString(),
    }));
  },
};

const BASE_DATE = Date.UTC(2026, 0, 1);
function makeEvents(n) {
  return Array.from({ length: n }, (_, i) => ({
    id: i,
    criado: new Date(BASE_DATE + i * 3600e3),
    nome: 'evento-' + i,
  }));
}

/** Lista completa, na ordem de execução do relatório. */
export const scenarios = [
  C0,
  C1,
  C2Batch({ pk: true, n: 1000 }),
  C2Batch({ pk: true, n: 10000 }),
  C2Batch({ pk: false, n: 10000 }),
  C2Unit({ pk: true, n: 1000 }),
  C2Unit({ pk: true, n: 10000 }),
  C3L10,
  C3L1000,
  C4U,
  C4D,
  C5B,
  C5S,
  C6TX,
  C7DDL,
  C8_DATES,
];

export function byId(id) {
  const c = scenarios.find((x) => x.id === id);
  if (!c) throw new Error(`cenário desconhecido: ${id}`);
  return c;
}
