# Plano: `SELECT ... FOR UPDATE` e `FOR SHARE` (etapa 7 do mapeamento do Nimbus)

Status: implementado. Motivação: o Nimbus usa `forUpdate()` do knex em três consultas de estoque,
dentro de `knex.transaction`. Antes, o mirage recusava com `0A000` ("WITH, FETCH, locks ou FOR em
SELECT").

## Decisão: aceitar sem travas (limite conhecido)

`FOR UPDATE` e `FOR SHARE` simples são aceitos e não seguram linha nenhuma. O mirage não tem
travas de linha. Cada transação trabalha numa cópia do banco, e o COMMIT só passa se o banco
compartilhado não mudou desde o `BEGIN`. Se mudou, o COMMIT falha com `40001`
("could not serialize access due to concurrent update"), e nenhuma escrita se perde em silêncio.

O que muda em relação ao PostgreSQL, medido com duas transações intercaladas:

| Cenário (qtd = 10, as duas leem com `FOR UPDATE` e somam 5) | PostgreSQL 17 | mirage |
| --- | --- | --- |
| Uma comita, depois a outra | a segunda espera no `FOR UPDATE`, lê 15 e grava 20, sem erro | a que comitou por último falha com `40001`; o total é 15 |

Ou seja: o `FOR UPDATE` não serializa. Ele não transforma a espera em leitura nova, e o erro chega
ao aplicativo, que precisa repetir a transação. O Nimbus não repete hoje, então esse caso aparece
como erro. Os testes que fixam esse comportamento são `knex-suite.mjs` ("forUpdate não serializa")
e `wire/update-from-lock.test.mjs` (pelo protocolo, com dois clientes `pg`).

Implementar travas de verdade (a segunda espera) é uma decisão de produto. Não foi feito sem
confirmação.

Não foi aceito, de propósito:

- `OF tabela`, `NOWAIT` e `SKIP LOCKED`: o PostgreSQL aceita, e o mirage dá `0A000`, porque essas
  opções só têm efeito com travas de verdade.

## Recusas que o PostgreSQL também faz

Conferidas contra o PostgreSQL 17 (todas com `0A000`):

- `FOR UPDATE` com função de agregação na projeção (`count(*)`).
- `FOR UPDATE` com `GROUP BY`.
- `FOR UPDATE` com `DISTINCT`.

`HAVING` também é recusado, com a mensagem `HAVING clause` (a mensagem não foi conferida no PG17).

## Onde está

- `crates/mirage-sql/src/lib.rs`, em `translate_query` (checa `q.locks`) e `tem_agregado`.
- Corpus `corpus/cases/41-for-update.slt`, marcado como `transacao-propria` porque controla
  `BEGIN`/`COMMIT` por conta própria (o runner da fidelidade põe cada registro num savepoint).
  Conferido contra o PG17.
- `crates/mirage-node/lib/test/knex-suite.mjs`: `forUpdate` dentro de `knex.transaction` lê e
  atualiza a linha.

## Resultado no Nimbus

Os três testes de `forUpdate` (knex-stocks.repository.spec.ts) passam: eles só leem a linha dentro
da transação, e o cenário de conflito não aparece neles.
