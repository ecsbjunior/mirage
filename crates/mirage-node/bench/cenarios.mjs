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
];

export function porId(id) {
  const c = cenarios.find((x) => x.id === id);
  if (!c) throw new Error(`cenário desconhecido: ${id}`);
  return c;
}
