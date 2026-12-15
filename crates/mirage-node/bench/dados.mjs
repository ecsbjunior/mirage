// Dados determinísticos do bench. Sem Math.random: as duas bibliotecas recebem exatamente as mesmas linhas.
// Ver docs/PLANO-BENCH.md, seção 3.

/** Linha i (1-based). Nota múltipla de 0,25, exata em binário. */
export function linha(i) {
  return {
    id: i,
    nome: 'nome-' + i,
    grupo: i % 10,
    ativo: i % 2 === 0,
    nota: (i % 100) / 4,
  };
}

/** Linhas de 1 a n. */
export function linhas(n) {
  return Array.from({ length: n }, (_, k) => linha(k + 1));
}

/** Definição da tabela `itens`. Com `pk`, `id` é chave primária. */
export function definirTabela({ pk = true } = {}) {
  return (t) => {
    const id = t.integer('id');
    if (pk) id.primary();
    t.text('nome');
    t.integer('grupo');
    t.boolean('ativo');
    t.double('nota');
  };
}

/** Configuração do knex comum às duas bibliotecas. */
export const CONFIG_KNEX = Object.freeze({ pool: { min: 0, max: 1 } });

/**
 * JSON canônico: chaves ordenadas em qualquer profundidade.
 * Usado para comparar o resultado observado com o esperado, sem depender da ordem das chaves.
 */
export function canonico(valor) {
  if (Array.isArray(valor)) return '[' + valor.map(canonico).join(',') + ']';
  if (valor !== null && typeof valor === 'object') {
    const chaves = Object.keys(valor).sort();
    return '{' + chaves.map((k) => JSON.stringify(k) + ':' + canonico(valor[k])).join(',') + '}';
  }
  return JSON.stringify(valor);
}
