# Plano: `CASE WHEN` (etapa 3 do mapeamento do Nimbus, feita a pedido do usuário)

Status: implementado. No Nimbus atual, o uso de `CASE` já foi removido upstream (commit `f2ff0de2c`),
então nenhuma suíte depende dele hoje. Foi implementado porque fazia parte do pedido de 1 a 9.

## O que foi feito

- Forma pesquisada: `CASE WHEN c1 THEN r1 [WHEN ...] [ELSE d] END`.
- Forma simples: `CASE x WHEN v1 THEN r1 ...`. O tradutor a converte em `x = v1` em cada condição,
  então a avaliação é a mesma. `x` é avaliada uma vez por ramo, o que não muda o resultado porque
  a expressão não tem efeito colateral.
- Sem `ELSE`, o resultado é NULL. Uma condição NULL não conta como verdadeira, como no PG.
- `Expr::Case { whens, default }` no plano. Funciona em SELECT, WHERE, ORDER BY, HAVING,
  agregação (`sum(CASE ...)`) e em parâmetros dentro das ramificações.
- Tipo do resultado: a união dos tipos das ramificações, como no `COALESCE`. Tipos
  incompatíveis dão `42804` ("CASE types ... cannot be matched"). Um inteiro e um bigint viram
  bigint, e o valor escolhido é convertido para esse tipo.
- Nome de saída sem alias: `case`, como no PG.

## Limite conhecido

Texto literal numa ramificação com outro tipo: o PG resolve o literal como o tipo do outro ramo
(`CASE WHEN true THEN 1 ELSE 'x' END` dá `22P02`, porque `'x'` vira inteiro). O mirage trata o
literal como texto e dá `42804`. Mesma diferença que o `COALESCE` já tinha. Não está no corpus.

## Onde está

- `crates/mirage-sql/src/lib.rs`: tradução da forma pesquisada e da simples.
- `crates/mirage-core/src/plan.rs`: `Expr::Case`, e o visitor.
- `crates/mirage-core/src/exec.rs`: checagem de tipo, avaliação, tipo estático, nome de saída.
- `crates/mirage-core/src/group.rs` e `prepare.rs`: substituição em agrupamento e a inferência de
  parâmetros.
- Corpus `corpus/cases/45-case.slt`, conferido contra o PG17. A suíte Node roda esse caso pelo
  binding (`corpus.test.mjs`).
