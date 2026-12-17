# Plano: IN (SELECT ...) com subconsulta não correlacionada

Status: implementado (commit `3b3d933`). Suíte do Nimbus: 1668 passando, 50 falhando, sem falha nova. Motivação: 8 falhas da suíte do Nimbus com `x IN (SELECT ...)` em vendas,
receitas e preços.

## Escopo

- `expr [NOT] IN (SELECT ...)` em WHERE, ON, HAVING, projeção, UPDATE e DELETE.
- Subconsulta com JOIN, GROUP BY, DISTINCT, parâmetros `$n`, e outra subconsulta dentro dela.
- Número de colunas da subconsulta tem de ser 1 (senão `42601`).
- Tipo incompatível (coluna int com texto) dá `42883`, como no Postgres.

Fora: `EXISTS`, subconsulta correlacionada (que usa coluna de fora), subconsulta escalar em
projeção, `ANY`/`ALL`. Continuam com `0A000` ou `expressão não suportada`.

## Implementação

- `plan::Expr::InSubquery { expr, select, negated }`.
- Antes de executar, `exec::preparar` troca cada subconsulta pelos seus valores, como uma cadeia
  `expr = v1 OR expr = v2 ...` (com `NOT` quando negado). A subconsulta roda uma vez, pelo mesmo
  pipeline da consulta principal (JOIN, funções, coerção, subconsultas aninhadas).
- Semântica de NULL vem da cadeia de OR: lista vazia dá falso, e `NOT IN` com NULL dá NULL,
  como no Postgres.
- O visitor de expressões desce só na expressão à esquerda do `IN`. A subconsulta tem escopo
  próprio: a reescrita de nomes de JOIN e a coerção de literais não podem mexer nela.
- Parâmetros dentro da subconsulta: a inferência de tipos anda na subconsulta com a própria
  tabela (`inferir_select`), e a substituição (`bind`) entra nela.

## Custo

- A cadeia de OR tem uma comparação por valor da subconsulta, e cada linha avalia a cadeia
  inteira. Com subconsultas grandes isso é O(linhas × valores). Um conjunto (hash) seria o próximo
  passo se aparecer lentidão real; não foi medido aqui, como pedido.

## Verificação

- Corpus `38-in-subconsulta.slt`: NULL na subconsulta, `NOT IN` com e sem NULL, lista vazia,
  JOIN dentro, aninhamento, `42601` (duas colunas), `42883` (tipo), UPDATE e DELETE com subconsulta.
- Knex: `whereIn` com subconsulta que tem parâmetro, e `whereNotIn`, nos dois modos.
