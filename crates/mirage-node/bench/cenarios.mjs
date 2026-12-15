// Cenários do bench. Cada um tem:
//   preparar(ctx, n)  fora do tempo: banco, knex, tabela e carga
//   executar(ctx, n)  o que é medido
//   observar(ctx, n)  devolve o valor a conferir (fora do tempo)
//   esperado(n)       valor que a conferência exige
// ctx = { adapter, bancos: [], knexes: [], ... } e é fechado pelo runner com fechar(ctx).
// Ver docs/PLANO-BENCH.md, seção 3.
import { linha, linhas, definirTabela, CONFIG_KNEX } from './dados.mjs';

/** Abre um banco novo e um knex principal, guardando ambos para fechar depois. */
async function abrir(ctx) {
  ctx.banco = ctx.adapter.criarBanco();
  ctx.bancos.push(ctx.banco);
  ctx.knex = ctx.banco.criarKnex(CONFIG_KNEX);
  ctx.knexes.push(ctx.knex);
  return ctx;
}

/** Fecha todos os knex e bancos do contexto. Chamado pelo runner, fora do tempo. */
export async function fechar(ctx) {
  for (const k of ctx.knexes) {
    try {
      await k.destroy();
    } catch {
      // um knex que já falhou pode não fechar limpo; o resultado já foi registrado
    }
  }
  for (const b of ctx.bancos) b.fechar();
  ctx.knexes = [];
  ctx.bancos = [];
}

const ids = (de, ate, passo) => {
  const out = [];
  for (let i = de; passo > 0 ? i <= ate : i >= ate; i += passo) out.push(i);
  return out;
};

const C0 = {
  id: 'C0',
  titulo: 'custo fixo por consulta',
  n: 1,
  async preparar(ctx) {
    await abrir(ctx);
  },
  async executar(ctx) {
    ctx.resultado = (await ctx.knex.raw('select 1 as n')).rows;
  },
  observar: (ctx) => ctx.resultado,
  esperado: () => [{ n: 1 }],
};

const C1 = {
  id: 'C1',
  titulo: 'subida: banco, knex e primeira tabela',
  n: 1,
  async preparar() {},
  async executar(ctx) {
    await abrir(ctx);
    await ctx.knex.schema.createTable('itens', definirTabela());
    ctx.resultado = await ctx.knex('itens');
  },
  observar: (ctx) => ctx.resultado,
  esperado: () => [],
};

/** Escrita em lote: um único insert com N linhas. */
function C2Lote({ pk, n }) {
  return {
    id: `C2-lote-${pk ? 'pk' : 'sempk'}-${n}`,
    base: 'C2-lote',
    titulo: `escrita em lote${pk ? '' : ' sem chave primária'}`,
    n,
    async preparar(ctx, n) {
      await abrir(ctx);
      await ctx.knex.schema.createTable('itens', definirTabela({ pk }));
      ctx.dados = linhas(n);
    },
    async executar(ctx) {
      await ctx.knex('itens').insert(ctx.dados);
    },
    async observar(ctx) {
      return ctx.knex('itens').orderBy('id');
    },
    esperado: (n) => linhas(n),
  };
}

/** Escrita uma a uma: N inserts de uma linha. */
function C2Unit({ pk, n }) {
  return {
    id: `C2-unit-${pk ? 'pk' : 'sempk'}-${n}`,
    base: 'C2-unit',
    titulo: `escrita uma a uma${pk ? '' : ' sem chave primária'}`,
    n,
    async preparar(ctx, n) {
      await abrir(ctx);
      await ctx.knex.schema.createTable('itens', definirTabela({ pk }));
      ctx.dados = linhas(n);
    },
    async executar(ctx) {
      for (const r of ctx.dados) await ctx.knex('itens').insert(r);
    },
    async observar(ctx) {
      return ctx.knex('itens').orderBy('id');
    },
    esperado: (n) => linhas(n),
  };
}

/** Leitura: carga de 10.000 linhas e uma consulta com where, orderBy e limit. */
function C3({ id, titulo, consulta, esperado }) {
  return {
    id,
    titulo,
    n: 10000,
    async preparar(ctx, n) {
      await abrir(ctx);
      await ctx.knex.schema.createTable('itens', definirTabela());
      await ctx.knex('itens').insert(linhas(n));
    },
    async executar(ctx) {
      ctx.resultado = await consulta(ctx.knex);
    },
    observar: (ctx) => ctx.resultado,
    esperado,
  };
}

const C3L10 = C3({
  id: 'C3-L10',
  titulo: 'leitura: 10 linhas devolvidas',
  consulta: (k) =>
    k('itens').where('grupo', 3).andWhere('id', '>', 5000).orderBy('id', 'desc').limit(10),
  esperado: () => ids(9993, 9903, -10).map(linha),
});

const C3L1000 = C3({
  id: 'C3-L1000',
  titulo: 'leitura: 1000 linhas devolvidas',
  consulta: (k) => k('itens').where('grupo', 3).orderBy('id', 'desc').limit(1000),
  esperado: () => ids(9993, 3, -10).map(linha),
});

/** Update por chave: 1000 chamadas, cada uma atualiza uma linha. */
const C4U = {
  id: 'C4-U',
  titulo: 'update por chave (1000 chamadas)',
  n: 10000,
  async preparar(ctx, n) {
    await abrir(ctx);
    await ctx.knex.schema.createTable('itens', definirTabela());
    await ctx.knex('itens').insert(linhas(n));
    ctx.contagens = [];
  },
  async executar(ctx) {
    for (let k = 1; k <= 1000; k++) {
      const id = 10 * k;
      ctx.contagens.push(
        await ctx.knex('itens').where('id', id).update({ nome: 'alterado-' + id, nota: 0.5 }),
      );
    }
  },
  async observar(ctx) {
    return { contagens: ctx.contagens, linhas: await ctx.knex('itens').orderBy('id') };
  },
  esperado(n) {
    const lin = linhas(n).map((r) =>
      r.id % 10 === 0 ? { ...r, nome: 'alterado-' + r.id, nota: 0.5 } : r,
    );
    return { contagens: Array(1000).fill(1), linhas: lin };
  },
};

/** Delete por chave: 1000 chamadas, cada uma apaga uma linha. */
const C4D = {
  id: 'C4-D',
  titulo: 'delete por chave (1000 chamadas)',
  n: 10000,
  async preparar(ctx, n) {
    await abrir(ctx);
    await ctx.knex.schema.createTable('itens', definirTabela());
    await ctx.knex('itens').insert(linhas(n));
    ctx.contagens = [];
  },
  async executar(ctx) {
    for (let k = 1; k <= 1000; k++) {
      ctx.contagens.push(await ctx.knex('itens').where('id', 10 * k).del());
    }
  },
  async observar(ctx) {
    return { contagens: ctx.contagens, linhas: await ctx.knex('itens').orderBy('id') };
  },
  esperado(n) {
    return {
      contagens: Array(1000).fill(1),
      linhas: linhas(n).filter((r) => r.id % 10 !== 0),
    };
  },
};

/** Testes em série: T testes, cada um com banco próprio (C5-B) ou schema próprio (C5-S). */
const T = 100;
const esperadoSerie = () => Array.from({ length: T }, () => [5, 6, 7, 8, 9]);
const consultaSerie = (k) => k('itens').where('grupo', '>', 4).orderBy('id');

const C5B = {
  id: 'C5-B',
  titulo: `testes em série, banco por teste (T=${T})`,
  n: T,
  async preparar(ctx) {
    ctx.dados = linhas(10);
  },
  async executar(ctx, n) {
    const out = [];
    for (let i = 0; i < n; i++) {
      const banco = ctx.adapter.criarBanco();
      ctx.bancos.push(banco);
      const k = banco.criarKnex(CONFIG_KNEX);
      ctx.knexes.push(k);
      await k.schema.createTable('itens', definirTabela());
      await k('itens').insert(ctx.dados);
      out.push((await consultaSerie(k)).map((r) => r.id));
      await k.destroy();
      ctx.knexes.pop();
    }
    ctx.resultado = out;
  },
  observar: (ctx) => ctx.resultado,
  esperado: () => esperadoSerie(),
};

const C5S = {
  id: 'C5-S',
  titulo: `testes em série, schema por teste (T=${T})`,
  n: T,
  async preparar(ctx) {
    await abrir(ctx);
    ctx.dados = linhas(10);
  },
  async executar(ctx, n) {
    const out = [];
    for (let i = 0; i < n; i++) {
      const schema = `t_${i}`;
      await ctx.knex.schema.createSchema(schema);
      const k = ctx.banco.criarKnex({ searchPath: [schema] });
      ctx.knexes.push(k);
      await k.schema.createTable('itens', definirTabela());
      await k('itens').insert(ctx.dados);
      out.push((await consultaSerie(k)).map((r) => r.id));
      await k.destroy();
      ctx.knexes.pop();
      await ctx.knex.schema.dropSchema(schema, true);
    }
    ctx.resultado = out;
  },
  observar: (ctx) => ctx.resultado,
  esperado: () => esperadoSerie(),
};

/**
 * C6-TX: transações num banco de 10.000 linhas. 200 transações de uma linha cada: as pares
 * confirmam, as ímpares dão rollback. Mede o custo de abrir e fechar transações com o banco
 * cheio (no mirage, o BEGIN copia o banco). A conferência exige que só as confirmadas fiquem.
 */
const C6TX = {
  id: 'C6-TX',
  titulo: 'transações: 200 (metade com rollback) em banco de 10.000 linhas',
  n: 10000,
  async preparar(ctx, n) {
    await abrir(ctx);
    await ctx.knex.schema.createTable('itens', definirTabela());
    await ctx.knex('itens').insert(linhas(n));
  },
  async executar(ctx) {
    for (let k = 0; k < 200; k++) {
      const id = 20000 + k;
      const linha = { id, nome: 'tx-' + id, grupo: 1, ativo: true, nota: 0 };
      try {
        await ctx.knex.transaction(async (trx) => {
          await trx('itens').insert(linha);
          if (k % 2 === 1) throw new Error('desfazer');
        });
      } catch (e) {
        if (e.message !== 'desfazer') throw e;
      }
    }
  },
  async observar(ctx) {
    const todas = await ctx.knex('itens').where('id', '>=', 20000).orderBy('id');
    return todas.map((r) => r.id);
  },
  esperado(n) {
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
  titulo: `testes em série com DDL: unique, alterTable, índice e dropTable (T=${T})`,
  n: T,
  async preparar() {},
  async executar(ctx, n) {
    const out = [];
    for (let i = 0; i < n; i++) {
      const banco = ctx.adapter.criarBanco();
      ctx.bancos.push(banco);
      const k = banco.criarKnex(CONFIG_KNEX);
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
      const linhas10 = Array.from({ length: 10 }, (_, j) => ({
        id: j + 1,
        email: `u${j + 1}@x`,
        idade: 20 + j + 1,
      }));
      await k('usuarios').insert(linhas10);
      let erro = null;
      try {
        await k('usuarios').insert({ id: 99, email: 'u1@x', idade: 1 });
      } catch (e) {
        erro = e.code;
      }
      const maiores = (await k('usuarios').where('idade', '>', 25).orderBy('id').select('id')).map(
        (r) => r.id,
      );
      await k.schema.dropTable('usuarios');
      out.push({ erro, maiores });
      await k.destroy();
      ctx.knexes.pop();
    }
    ctx.resultado = out;
  },
  observar: (ctx) => ctx.resultado,
  esperado: () =>
    Array.from({ length: T }, () => ({ erro: '23505', maiores: [6, 7, 8, 9, 10] })),
};

/**
 * C8-DATAS: 10.000 eventos com timestamptz. Uma consulta por intervalo de data com ORDER BY
 * e LIMIT 10. A conferência compara instantes (ISO), não o objeto Date.
 */
const C8DATAS = {
  id: 'C8-DATAS',
  titulo: 'datas: consulta por intervalo em timestamptz, 10 linhas devolvidas',
  n: 10000,
  async preparar(ctx, n) {
    await abrir(ctx);
    await ctx.knex.schema.createTable('eventos', (t) => {
      t.integer('id').primary();
      t.timestamp('criado', { useTz: true });
      t.text('nome');
    });
    await ctx.knex('eventos').insert(eventos(n));
  },
  async executar(ctx) {
    ctx.resultado = await ctx.knex('eventos')
      .where('criado', '>=', new Date(BASE_DATA + 5000 * 3600e3))
      .orderBy('criado')
      .limit(10);
  },
  async observar(ctx) {
    return ctx.resultado.map((r) => ({
      id: r.id,
      criado: new Date(r.criado).toISOString(),
    }));
  },
  esperado() {
    return Array.from({ length: 10 }, (_, j) => ({
      id: 5000 + j,
      criado: new Date(BASE_DATA + (5000 + j) * 3600e3).toISOString(),
    }));
  },
};

const BASE_DATA = Date.UTC(2026, 0, 1);
function eventos(n) {
  return Array.from({ length: n }, (_, i) => ({
    id: i,
    criado: new Date(BASE_DATA + i * 3600e3),
    nome: 'evento-' + i,
  }));
}

/** Lista completa, na ordem de execução do relatório. */
export const cenarios = [
  C0,
  C1,
  C2Lote({ pk: true, n: 1000 }),
  C2Lote({ pk: true, n: 10000 }),
  C2Lote({ pk: false, n: 10000 }),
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
  C8DATAS,
];

export function porId(id) {
  const c = cenarios.find((x) => x.id === id);
  if (!c) throw new Error(`cenário desconhecido: ${id}`);
  return c;
}
