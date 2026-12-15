# Plano: DROP TABLE, ALTER TABLE ADD COLUMN, CREATE INDEX e timestamp

Status: planejado. Etapas marcadas conforme forem verificadas e commitadas.

## 1. Escopo

Quatro frentes do roadmap, em cinco etapas:

| Etapa | Conteúdo |
|---|---|
| A | `DROP TABLE [IF EXISTS]` |
| B | `ALTER TABLE ... ADD COLUMN [IF NOT EXISTS]` |
| C | `CREATE [UNIQUE] INDEX`, `DROP INDEX`, `ALTER TABLE ... ADD CONSTRAINT ... UNIQUE` |
| D | tipos `timestamp` e `timestamptz`, `now()` e `CURRENT_TIMESTAMP` |
| E | knex: `dropTable`, `alterTable`, `index`, `unique` e datas (`Date` de ida e volta) |

Fora do escopo: `ALTER COLUMN`, `DROP COLUMN`, `RENAME`, chaves estrangeiras, `CASCADE` com dependentes (não há dependentes no mirage), `timestamp(p)`, `interval`, `date`, `time`, funções de data (`extract`, `date_trunc`, somas com intervalo), fuso horário diferente de UTC.

## 2. Decisões

**A. DROP TABLE.** Remove a tabela do schema. Sem `IF EXISTS`, tabela inexistente dá `42P01`. Com `IF EXISTS`, não dá erro (o Postgres emite um aviso, que o mirage não tem como transportar). `CASCADE` e `RESTRICT` são aceitos e equivalentes, porque não há dependências. Tag `DROP TABLE`.

**B. ADD COLUMN.** Regras do Postgres:
- Coluna já existente: `42701`; com `IF NOT EXISTS`, não faz nada.
- `DEFAULT` constante: as linhas existentes recebem o valor. Sem `DEFAULT`, recebem `NULL`.
- `NOT NULL` sem `DEFAULT` em tabela com linhas: `23502` ("column contains null values"). Em tabela vazia, passa.
- `PRIMARY KEY` em coluna nova: `42P16` se a tabela já tem chave; senão `0A000` (ficaria para a etapa C).
- `serial` e `DEFAULT` que não seja constante (`now()`): `0A000`.
- Tag `ALTER TABLE`.

**C. Índices.**
- `CREATE INDEX` aceita colunas simples, uma ou mais, e só `btree` (ou sem `USING`). Expressões, `WHERE`, `INCLUDE`, `DESC`, `NULLS` e outros métodos: `0A000`.
- Nome padrão igual ao do Postgres (`tabela_coluna_idx`). Nome repetido no schema: `42P07`. Coluna inexistente: `42703`.
- Índice não único é catalogado, mas **não acelera consultas nesta etapa**. O lookup continua só pela chave primária. Isso fica documentado; acelerar é trabalho posterior.
- `UNIQUE` (via `CREATE UNIQUE INDEX` ou `ALTER TABLE ... ADD CONSTRAINT ... UNIQUE`) é **imposto**: escritas que repetem a combinação dão `23505`. Valores `NULL` não contam como repetidos (igual ao Postgres: vários `NULL` são permitidos).
- Criar `UNIQUE` sobre tabela com duplicatas dá `23505` ("could not create unique index").
- Imposição com hash, como a chave primária: um mapa por índice único, mantido nos mesmos pontos (`append`, `replace`, `delete`). Para não duplicar lógica, o `PkIndex` vira um índice de chave genérica (uma ou mais colunas). A chave primária continua sendo o caso de uma coluna sem `NULL`.
- `DROP INDEX [IF EXISTS] nome`: `42704` se não existe. Schema é o do `search_path`.

**D. timestamp e timestamptz.**
- Armazenamento: `i64` em microssegundos desde 1970-01-01 UTC. Novas variantes `Value::Timestamp(i64)` e `Value::TimestampTz(i64)`, e `DataType::Timestamp`/`TimestampTz` (OIDs 1114 e 1184).
- Entrada de texto: `YYYY-MM-DD[ T]HH:MM[:SS[.ffffff]]`, com `+HH[:MM]` opcional. Em `timestamp` o deslocamento é ignorado (como o Postgres); em `timestamptz` é convertido para UTC. Entrada inválida: `22007`.
- Saída de texto: `2026-12-15 10:00:00` (fração só quando há, sem zeros à direita). `timestamptz` acrescenta `+00`. Sessão sempre em UTC (já é o `TimeZone` do GUC).
- Binário no protocolo: microssegundos desde 2000-01-01 (como o `integer_datetimes` do Postgres).
- Comparação: mesma ordem dos inteiros, entre os dois tipos também.
- `now()` e `CURRENT_TIMESTAMP` devolvem `timestamptz`: uma vez por comando (como a transação do Postgres, mas por comando). Usados como `DEFAULT` em `ADD COLUMN` ou `CREATE TABLE`: `0A000` nesta etapa, porque o valor precisaria ser calculado por linha.
- Conversão de dia civil feita à mão (algoritmo de dias desde a época), sem dependência nova.

**E. knex.**
- `dropTable`, `dropTableIfExists`, `alterTable` com `addColumn`, `index` e `unique` passam a funcionar.
- `t.timestamp` gera `timestamptz` (padrão do knex com `useTz`). O driver em memória devolve `Date` para OIDs 1114 e 1184, como o `pg`.
- `Date` como parâmetro: o `pg` converte para texto com o deslocamento local. O shim faz a mesma conversão antes de chegar ao napi, para que o `createKnex` aceite `Date` (hoje dá `0A000`).

## 3. Etapas

**A.** Core (`Statement::DropTable`, `Database::drop_table`), tradução, testes em `crates/mirage-core/tests/ddl.rs`, corpus `corpus/cases/21-drop-table.slt`. Commit: `feat(core): add DROP TABLE`.

**B.** Core (`Statement::AlterAddColumn`, `Table::add_column` preenchendo as linhas), tradução, testes e corpus `22-alter-add-column.slt`. Commit: `feat(core): add ALTER TABLE ADD COLUMN`.

**C.** Índice genérico em `index.rs` (refatoração do `PkIndex`, com testes existentes passando sem mudança de comportamento), `Schema` guarda índices, `CREATE/DROP INDEX`, `ADD CONSTRAINT UNIQUE`, imposição em insert, update e delete. Corpus `23-indices.slt`. Commits: `refactor(core): generalize the key index`, depois `feat(core): add indexes and unique constraints`.

**D.** Tipos e valores em `types.rs`, parse em `Session`/`coerce_to`, saída e binário em `mirage-pgwire/src/valores.rs`, `now()` no executor. Corpus `24-timestamp.slt`, fidelidade contra PostgreSQL 17. Commit: `feat(core): add timestamp and timestamptz`.

**E.** Shim do knex (`lib/knex.js`) para `Date` e OIDs de data, suíte `knex-suite.mjs` com `dropTable`, `alterTable`, `unique`, `index` e datas, e atualização do README. Commit: `feat(mirage-node): support knex DDL and dates`.

Cada etapa: `cargo fmt`, `cargo clippy -D warnings`, `cargo test --workspace`, fidelidade com PostgreSQL 17, e `npm test` / `npm run test:wire` quando a etapa tocar o Node. Só depois do verde, commit.

## 4. Riscos

- A refatoração do índice (C) mexe no caminho quente da chave primária. Medir o bench C2 com PK depois da etapa C (`pk-indice.md`). Se piorar mais de 10%, reverter a refatoração e manter dois tipos.
- `timestamptz` no protocolo: o `pg` decide pelo OID. Errado, o `Date` vira texto. Coberto pelo teste de wire.
- `Date` como parâmetro depende do fuso da máquina de teste (o `pg` usa o local). Os testes do knex comparam com o instante, não com a string.
