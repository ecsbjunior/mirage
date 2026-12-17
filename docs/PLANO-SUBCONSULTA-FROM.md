# Plano: subconsulta no FROM (tabela derivada) e UNION ALL

Status: implementado. Motivação: item 5 do mapeamento do Nimbus (`docs/` do clone de teste,
`MAPEAMENTO-PENDENTE-MIRAGE.md`): `from (select ...) as s` em vendas, e `UNION ALL` em
movimentações de estoque (`latest` em `findLatestByPositions`).

## Escopo entregue

- `FROM (SELECT ...) AS x`, com ou sem alias (sem alias, o nome é `unnamed_subquery`, como no PG).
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
   A reescrita de qualificadores (`alias.coluna` → `coluna`) não entra na derivada: o corpo dela
   é escondido durante a reescrita, como o de IN. Sem isso, a reescrita da consulta de fora
   mudava nomes de dentro da derivada.
2. **Materialização** (`crates/mirage-core/src/derivada.rs`): antes de executar, cada derivada é
   calculada e registrada no próprio `Database`, num schema reservado (`$derivada`, nomes `d1`, `d2`...).
   O FROM e o JOIN são reescritos para esse nome. Daí em diante, o JOIN, o IN e as checagens
   veem uma tabela comum, e nada no executor muda.
3. **Fim do comando**: `run` limpa o registro. `executar` (sem limpar) é o que as derivadas usam
   por dentro, para não apagar as que já foram calculadas.
4. **UNION ALL**: colunas e tipos vêm do primeiro ramo. Os demais ramos são convertidos para esses
   tipos (`22P02` se não couber, como o PG com literal). Número de colunas diferente: `42601`.

## Parâmetros

A inferência de tipo roda antes da execução, então ela não vê a derivada calculada. Por isso:

- `derivada::estatica` monta uma forma do comando em que cada derivada vira uma tabela de
  nome reservado **sem linhas**, com as colunas e os tipos calculados pelo `projection` (o mesmo
  do `describe`). Nada é executado.
- A inferência anda sobre essa forma (`busca` em vez de `Database`), e as consultas internas das
  derivadas entram na mesma fila que as de IN.
- Assim, `where s.valor < $2` com `valor int4` infere `int4`, e não `text`.

Teste que pegou o problema: `select s.id from (select id from t where id > $1) s where s.id < $2`
com `$2 = 3`. Antes, `operator does not exist: integer = text`.

## describe (protocolo estendido)

Descrever uma consulta com derivada precisa das colunas, então o `describe` materializa numa
**cópia** do banco (`db.clone()`). Só entra nesse caminho quando há derivada, e o custo é a cópia.

## Limitações conhecidas

- **Nomes duplicados na derivada**: `select s.id from (select t.id, t.id from t) s` devolve a
  primeira coluna. O PG dá `42702` (ambíguo). Registrado, não corrigido.
- **Casts**: `$7::uuid` ou `?::bigint` em um ramo do UNION dão `0A000` (`expressão não suportada`),
  porque o mirage ainda não tem `::` no SELECT. Isso é a etapa 8 (`UPDATE ... FROM`), que usa esse
  padrão. O `latest` do Nimbus (item 5) não usa cast e passa.
- **Parâmetro em JOIN com derivada**: o tipo vem da mesma forma estática, então vale o mesmo caso.

## Corpus e testes

- `corpus/cases/39-derivada.slt`: FROM com alias e `s.*`, JOIN, aninhamento, UNION ALL, contagem
  com alias implícito, GROUP BY dentro da derivada, IN com derivada, e os erros `42601` (colunas)
  e `42P01` (tabela inexistente, e nome de derivada fora da consulta). Conferido contra PG17.
- `crates/mirage-node/lib/test/knex-suite.mjs`: derivada com parâmetros dos dois lados, JOIN e
  `unionAll(...).as('latest')`. Passa no binding e no protocolo (`test:wire`).

## Nimbus

Suíte `packages/db`: antes 1668 passando e 50 falhando; depois 1669 e 49. Nenhuma falha nova.
Resolvido: `findLatestByPositions` (o `latest`). Os demais testes com derivada passam ou param
em outros itens (`numeric`, `FOR UPDATE`, `UPDATE ... FROM`).
