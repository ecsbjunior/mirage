# Plano: `SELECT ... FOR UPDATE` e `FOR SHARE` (etapa 7 do mapeamento do Nimbus)

Status: implementado. Motivação: o Nimbus usa `forUpdate()` do knex em três consultas de estoque,
dentro de `knex.transaction`. Antes, o mirage recusava com `0A000` ("WITH, FETCH, locks ou FOR em
SELECT").

## Decisão: aceitar sem travas

O mirage roda uma transação por vez no processo. Não há outra sessão que espere por uma trava.
Dentro de uma transação, a proteção contra escrita concorrente é a que já existe: o COMMIT confere
as linhas e devolve `40001` quando há conflito, então nenhuma atualização se perde. Por isso,
`FOR UPDATE` e `FOR SHARE` simples são aceitos e não seguram nada. O efeito observável (a leitura
e a escrita seguintes dentro da transação) é o mesmo do PostgreSQL para um único processo.

Não foi aceito, de propósito, o que muda a espera ou o conjunto de linhas:

- `OF tabela`, `NOWAIT` e `SKIP LOCKED`: o PostgreSQL aceita, e o mirage dá `0A000`, porque essas
  opções só fazem sentido com travas de verdade.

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

Os três testes de `forUpdate` (knex-stocks.repository.spec.ts) passam. Saiu da lista de falhas
da rodada anterior.
