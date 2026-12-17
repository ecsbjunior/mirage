# Plano: subconsulta no FROM (tabela derivada) e UNION ALL

Status: implementado. Motivação: item 5 do mapeamento do Nimbus (`docs/` do clone de teste,
`MAPEAMENTO-PENDENTE-MIRAGE.md`): `from (select ...) as s` em vendas, e `UNION ALL` em
movimentações de estoque (`latest` em `findLatestByPositions`).

## Escopo entregue

- `FROM (SELECT ...) AS x`. Sem alias, a derivada não tem nome: `unnamed_subquery.id` dá `42P01`, como no PG.
- `JOIN (SELECT ...) AS x ON ...`, `LEFT JOIN` e `CROSS JOIN` com derivada.
- `UNION ALL` de SELECTs, **dentro de uma derivada**: `FROM ((SELECT ...) UNION ALL (SELECT ...)) AS x`.
- Derivada aninhada, derivada dentro de `IN (SELECT ...)`, e parâmetros (`$n`) em qualquer nível.
- `s.*`, e `alias.coluna` nas consultas de fora.

Fora (continuam com erro):

- `UNION` sem `ALL`, e `UNION`/`INTERSECT`/`EXCEPT` no nível de topo: `0A000`.
- `ORDER BY`, `LIMIT` ou `WITH` dentro de um `UNION`: `0A000`.
- `LATERAL`, e alias de derivada com lista de colunas (`AS x (a, b)`): `0A000`.
- Subconsulta correlacionada dentro da derivada: `42P01` (mesma limitação do IN).

## Como funciona

1. **Tradução** (`mirage-sql`): a derivada vira `Consulta` no plano (`Select` ou `UniaoTodos`).
   O FROM fica sem tabela (`from: None`) e `from_sub` guarda a consulta. Num JOIN, `Join.sub`.
   A reescrita de qualificadores (`alias.coluna` → `coluna`) não entra em subconsulta: o corpo de
   cada IN e de cada derivada é escondido durante a reescrita e restaurado depois.
   Cada corpo escondido vira um marcador numerado (`SELECT 'mirage-marcador-<k>'`), e a
   restauração troca cada marcador pelo original certo, repetindo a varredura até não sobrar
   nenhum. Isso vale para IN dentro de IN: antes, com a restauração por ordem de visita, o
   `IN (SELECT ref ... WHERE ref IN (SELECT ...))` devolvia `2, 3` no lugar de `3`. Caso no corpus 38.
2. **Materialização** (`crates/mirage-core/src/derivada.rs`): antes de executar, cada derivada é
   calculada e registrada no próprio `Database`, num schema reservado (`$derivada`, nomes `d1`, `d2`...).
   O FROM e o JOIN são reescritos para esse nome. Daí em diante, o JOIN, o IN e as checagens
   veem uma tabela comum, e nada no executor muda.
3. **Fim do comando**: `run` limpa o registro. `executar` (sem limpar) é o que as derivadas usam
   por dentro, para não apagar as que já foram calculadas.
4. **UNION ALL**: o tipo de cada coluna sai de todos os ramos (`tipo_uniao`, o mesmo para execução
   e para a forma estática), com as regras do PG, conferidas no PG17:
   - `NULL`, texto entre aspas e `$n` sem tipo são *desconhecidos*: assumem o tipo do outro ramo.
     Todos desconhecidos: `text`.
   - Tipos iguais ficam como estão. Numéricos dão o maior (`int4` + `int8` = `int8`; os valores
     `1` e `3000000000` voltam nas duas ordens).
   - `timestamp` + `timestamptz` dão `timestamptz`.
   - Outros tipos diferentes (texto e inteiro): `42804` "UNION types text and integer cannot be matched".
   - Texto entre aspas com inteiro: o literal é convertido, e `'a'` dá `22P02`, como no PG.
   - Número de colunas diferente: `42601`.

## Parâmetros

A inferência de tipo roda antes da execução, então ela não vê a derivada calculada. Por isso:

- `derivada::estatica` monta uma forma do comando em que cada derivada vira uma tabela de
  nome reservado **sem linhas**, com as colunas e os tipos calculados pelo `projection` (o mesmo
  do `describe`). Nada é executado.
- A inferência anda sobre essa forma (`busca` em vez de `Database`), e as consultas internas das
  derivadas entram na mesma fila que as de IN.
- Assim, `where s.valor < $2` com `valor int4` infere `int4`, e não `text`.

Teste que pegou o problema: `select s.id from (select id from t where id > $1) s where s.id < $2`
com `$2 = 3`. Antes, `operator does not exist: integer = text`. O mesmo vale para JOIN com derivada
(`where s.valor < $1` com a derivada em `join`): confirmado no PG17 e no knex.

## describe (protocolo estendido)

`describe` usa a forma estática (`derivada::estatica` e `metas_de`): as colunas saem da projeção,
sem executar nada. Antes ele materializava uma cópia do banco, e dava `42P02` (`there is no
parameter $1`) quando o comando ainda tinha `$n` sem valor. Teste em
`crates/mirage-sql/tests/derivada_describe.rs`.

## Limitações conhecidas

- **Nomes duplicados na derivada**: `select s.id from (select t.id, t.id from t) s` devolve a
  primeira coluna. O PG dá `42702` (ambíguo). Registrado, não corrigido.
- **Casts**: `$7::uuid` ou `?::bigint` em um ramo do UNION dão `0A000` (`expressão não suportada`),
  porque o mirage ainda não tem `::` no SELECT. Isso é a etapa 8 (`UPDATE ... FROM`), que usa esse
  padrão. O `latest` do Nimbus (item 5) não usa cast e passa.
- **Estática só para SELECT**: a forma estática de derivada existe só para `SELECT`. Um `UPDATE`
  ou `DELETE` com derivada não tem tipo para as colunas da derivada na inferência (ver etapa 8).

## Corpus e testes

- `corpus/cases/39-derivada.slt`: FROM com alias e `s.*`, JOIN, aninhamento, UNION ALL, contagem
  com alias implícito, GROUP BY dentro da derivada, IN com derivada, e os erros `42601` (colunas)
  e `42P01` (tabela inexistente, e nome de derivada fora da consulta). Conferido contra PG17.
- `crates/mirage-node/lib/test/knex-suite.mjs`: derivada com parâmetros dos dois lados, JOIN e
  `unionAll(...).as('latest')`. Passa no binding e no protocolo (`test:wire`).

## Nimbus

Suíte `packages/db`: antes 1668 passando e 50 falhando; depois 1669 e 49. Nenhuma falha nova.
Resolvido: `findLatestByPositions` (o `latest`). Dos testes que tinham "subconsulta no FROM" na
rodada anterior, 3 param agora em `numeric` (soma de `bigint`, etapa 6) e 1 passa. Nenhum
`AssertionError`, então nenhum número saiu errado da derivada.

## Etapa 8 (UPDATE ... FROM), escopo planejado

O `UPDATE ... FROM` do Nimbus (`increment` em `addToCurrentQuantityMany`) precisa de três coisas
que ainda não existem:

1. `::uuid`, `::timestamptz` e `::bigint` (cast) em literal ou em `$n`. O cast também deve
   dar o tipo do `$n` na inferência.
2. `derivada::estatica` para comandos que não são SELECT. Hoje ela devolve `None`, e
   `company_id = increment.company` ficaria sem o tipo da coluna da derivada.
3. `increment.quantity` no `SET` (`current_quantity = current_quantity + increment.quantity`).
