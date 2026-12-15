# Plano: DROP TABLE, ALTER TABLE ADD COLUMN, CREATE INDEX e timestamp

Status: concluído (etapas A a E). Commits: A `50c5eea`, B `0b8a88c`, C `db78779`, D `9a6edef`, E `881c9cc` e `d38f72a`. A revisão com o advisor veio depois do primeiro commit deste plano (`ea6a0f7`).

## 1. Escopo

| Etapa | Conteúdo |
|---|---|
| A | `DROP TABLE [IF EXISTS] a, b` |
| B | `ALTER TABLE t ADD COLUMN ...` com vários comandos numa só instrução, aplicados de forma atômica |
| C | Índices (`CREATE [UNIQUE] INDEX`, `DROP INDEX`), `ALTER TABLE ... ADD CONSTRAINT ... UNIQUE` e `UNIQUE` inline no `CREATE TABLE` |
| D | `timestamp` e `timestamptz`, `DEFAULT now()` e `CURRENT_TIMESTAMP` |
| E | knex: `dropTable`, `alterTable`, `index`, `unique`, `timestamps` e datas (`Date` de ida e volta) |

Fora do escopo: `ALTER COLUMN`, `DROP COLUMN`, `RENAME`, chaves estrangeiras, `CASCADE` com dependentes (não há dependentes no mirage), `timestamp(p)`, `interval`, `date`, `time`, funções de data (`extract`, `date_trunc`, somas com intervalo), fuso horário diferente de UTC.

## 2. Decisões

**A. DROP TABLE.** Remove a tabela do schema, com os índices dela (eles vivem na `Table`, então somem junto e liberam os nomes). Sem `IF EXISTS`, tabela inexistente dá `42P01` e nenhuma tabela da lista sai. Com `IF EXISTS`, o nome inexistente é ignorado (o Postgres emitiria aviso). `CASCADE` e `RESTRICT` são aceitos e equivalentes. Tag `DROP TABLE`.

**B. ALTER TABLE.** A instrução vira `Statement::AlterTable { table, ops: Vec<AlterOp> }`, e `AlterOp::AddColumn { column, if_not_exists }` é o único tipo de operação por enquanto. Todas as operações são validadas e aplicadas em cópia; se uma falhar, nenhuma entra (atomicidade da instrução, como o Postgres).
- Coluna já existente: `42701`; com `IF NOT EXISTS`, a operação é ignorada.
- `DEFAULT` constante: as linhas existentes recebem o valor. Sem `DEFAULT`, recebem `NULL`.
- `DEFAULT now()` ou `CURRENT_TIMESTAMP`: um único instante, calculado uma vez para a instrução, preenche todas as linhas existentes.
- `NOT NULL` sem `DEFAULT` em tabela com linhas: `23502`. Em tabela vazia, passa.
- `PRIMARY KEY` em coluna nova: `42P16` se a tabela já tem chave; senão `0A000`.
- `UNIQUE` em coluna nova: fica para a etapa C (`ADD CONSTRAINT UNIQUE`).
- `serial`: `0A000`.
- Tag `ALTER TABLE`.

**C. Índices.**
- **Onde ficam:** na `Table`, em `indexes: Vec<IndexDef>`. Cada índice único tem seu mapa de chaves (`HashMap<Vec<IndexKey>, usize>`) e é mantido por `append`, `replace` e `delete`, nos mesmos pontos em que a chave primária é mantida.
- **Refatoração do `PkIndex`:** não há. Um mapa separado para índices únicos, com chave `Vec<IndexKey>`, evita mexer no caminho quente da chave primária. A duplicação é pequena e fica isolada em `index.rs`.
- **Espaço de nomes:** tabelas e índices do mesmo schema dividem os nomes. `CREATE INDEX t ON t` com a tabela `t` existente dá `42P07`, e o contrário também. Criar tabela com nome de índice existente dá `42P07`.
- **Nomes padrão** (iguais ao Postgres): índice `tabela_col1_col2_idx`; constraint `UNIQUE` `tabela_col1_col2_key`. Se o nome já existe, acrescenta-se `1`, `2`, ... até achar um livre.
- **`CREATE INDEX`:** colunas simples, uma ou mais, e só `btree` (ou sem `USING`). Expressões, `WHERE`, `INCLUDE`, `DESC`, `NULLS` e outros métodos: `0A000`. Coluna inexistente: `42703`.
- **Índice não único não acelera consultas nesta etapa.** O lookup continua só pela chave primária. Fica documentado.
- **`UNIQUE` é imposto.** Escritas que repetem a combinação dão `23505`. `NULL` não conta como repetido (vários `NULL` são permitidos, como no Postgres).
- **`CREATE UNIQUE INDEX` sobre dados com duplicatas:** `23505` ("could not create unique index").
- **`UNIQUE` inline no `CREATE TABLE`:** hoje dá `0A000` (a opção cai no `_ => unsupported`), sem falha silenciosa. Passa a funcionar com o nome `tabela_col_key`. Também vale para `UNIQUE (a, b)` no nível de tabela.
- **`ALTER TABLE ... ADD CONSTRAINT nome UNIQUE (cols)`:** mesmo mecanismo, com o nome dado. O knex gera isso para `t.unique([...])`.
- **`DROP INDEX [IF EXISTS] nome`:** procura o índice no schema do `search_path`; `42704` se não existe.
- **DDL no versionamento:** `AlterTable`, `CreateIndex` e `DropIndex` entram em `escreve()`, para que um `COMMIT` concorrente não sobrescreva o DDL sem erro.

**D. timestamp e timestamptz.**
- **Armazenamento:** `i64` em microssegundos desde 1970-01-01 UTC. Variantes `Value::Timestamp(i64)` e `Value::TimestampTz(i64)`; `DataType::Timestamp` e `DataType::TimestampTz` (OIDs 1114 e 1184).
- **Entrada de texto (`coerce_to`):** aceita
  - `YYYY-MM-DD` (vira meia-noite);
  - `YYYY-MM-DD[ T]HH:MM[:SS[.fração]]`, com fração de 1 a 6 dígitos;
  - deslocamento opcional `Z`, `+HH`, `+HH:MM` ou `-HH:MM`.
  - Em `timestamp`, o deslocamento é ignorado, como no Postgres. Em `timestamptz`, é convertido para UTC.
  - Entrada inválida: `22007`.
- **Formato do `pg` para `Date`:** `2026-12-15T07:00:00.000-03:00`, com milissegundos e offset com dois-pontos. Também aceito na entrada, porque é o que o shim do knex envia (etapa E).
- **Saída de texto:** `2026-12-15 10:00:00`; fração só quando há, sem zeros à direita. `timestamptz` acrescenta `+00`.
- **Binário no protocolo:** microssegundos desde 2000-01-01 (como o `integer_datetimes` do Postgres).
- **Comparação:** a mesma ordem dos inteiros, inclusive entre os dois tipos.
- **Literal contra coluna de data:** `where created_at > '2026-01-01'` converte o literal para o tipo da coluna, como já ocorre com inteiros. Não dá `42883`.
- **`DEFAULT now()` / `CURRENT_TIMESTAMP`:** a `Column` passa a ter `default: Option<Default>`, com `enum Default { Valor(Value), Agora }`. Em `INSERT`, o valor `Agora` é calculado uma vez por instrução e atribuído a cada linha que não informa a coluna. Isso cobre `t.timestamp('x').defaultTo(knex.fn.now())` e `t.timestamps(true, true)`, o uso mais comum de data no knex.
- **Parâmetros:** `compatible` e a inferência em `prepare.rs` aceitam os novos tipos. `data_type_of` no pgwire inclui os OIDs 1114 e 1184. Sem isso, um parâmetro declarado com OID 1184 é recusado.
- **Índice:** `IndexKey` ganha tratamento para as variantes de data (mapeadas para o inteiro de microssegundos, porque a comparação de chave já é por valor).
- **Conversão de dia civil** feita à mão (dias desde a época), sem dependência nova.

**E. knex.**
- `dropTable`, `dropTableIfExists`, `alterTable` com `addColumn`, `index`, `unique` e `timestamps` passam a funcionar. O knex junta as `add column` de um `alterTable` num comando só, por isso a etapa B já trata vários comandos.
- `t.timestamp` gera `timestamptz` (padrão do knex com `useTz`). O driver em memória devolve `Date` para os OIDs 1114 e 1184, como o `pg`. O JSON do napi passa a informar o OID de cada coluna para o shim decidir.
- Para o OID 1114 (`timestamp` sem fuso), o `pg` interpreta o texto como hora local. O shim imita o `pg-types`. O teste roda com `TZ` diferente de UTC para pegar essa diferença.
- `Date` como parâmetro: o `pg` converte para texto com o deslocamento local. O shim faz a mesma conversão antes de chegar ao napi, para que o `createKnex` aceite `Date` (hoje dá `0A000`).
- Os testes do knex comparam instantes, não strings, para não depender do fuso da máquina.

## 3. Etapas

**A. DROP TABLE.** Core (`Statement::DropTable`, `Database::drop_tables`), tradução, `DropTable` em `escreve()`, testes em `crates/mirage-core/tests/ddl.rs`. Corpus `corpus/cases/21-drop-table.slt` com:
- `DROP TABLE` normal;
- `DROP TABLE IF EXISTS existe, nao_existe`;
- `DROP TABLE` dentro de `BEGIN` seguido de `ROLLBACK`, com a tabela voltando.

Commit: `feat(core): add DROP TABLE`.

**B. ALTER TABLE ADD COLUMN.** `AlterTable` com `ops`, aplicação atômica, `DEFAULT` constante e `now()` (este último pode ser adiado para a etapa D, se o tipo ainda não existir). Testes e corpus `22-alter-add-column.slt`. Commit: `feat(core): add ALTER TABLE ADD COLUMN`.

**C. Índices e UNIQUE.** `IndexDef` na `Table`, mapas únicos mantidos em `append`, `replace`, `delete`; `CREATE [UNIQUE] INDEX`, `DROP INDEX`, `ADD CONSTRAINT UNIQUE`, `UNIQUE` inline. Corpus `23-indices.slt`. Medir o bench C2 com PK depois (`pk-indice.md`); a chave primária não muda de código, então não deve piorar. Commits: `feat(core): add indexes and unique constraints`.

**D. timestamp.** Tipos e valores em `types.rs`, `Default` com `Agora`, parse, saída e binário em `valores.rs`, `data_type_of` e `compatible`, `IndexKey`. Corpus `24-timestamp.slt`, fidelidade contra PostgreSQL 17. Commit: `feat(core): add timestamp and timestamptz`.

**E. knex e datas.** Shim (`lib/knex.js`) para `Date` e OIDs de data, JSON do napi com OID por coluna, suíte `knex-suite.mjs` com DDL e datas, e rodada com `TZ=America/Sao_Paulo` além de UTC. README atualizado. Commit: `feat(mirage-node): support knex DDL and dates`.

Cada etapa: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, fidelidade com PostgreSQL 17, e `npm test` / `npm run test:wire` quando a etapa tocar o Node. Só depois do verde, commit.

## 4. Riscos

- Índices únicos em tabela grande: a checagem é por hash, então o custo por escrita é constante. Índice sobre tabela com muitas linhas na criação é O(n), aceitável para banco em memória.
- `timestamptz` no protocolo: o `pg` decide pelo OID. Errado, o `Date` vira texto. Coberto pelo teste de wire.
- Fuso da máquina: o `pg` converte `timestamp` sem fuso pela hora local. O teste roda em dois fusos para pegar isso.
- `DEFAULT now()` calculado uma vez por instrução: diverge do Postgres quando uma instrução roda longo. Dentro da mesma instrução, o Postgres também usa o instante da transação; o mirage usa o da instrução. Documentado.
