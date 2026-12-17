# Plano: `ALTER TABLE ... DROP COLUMN` (etapa 9 do mapeamento do Nimbus)

Status: implementado. Motivação: a migração de teste do Nimbus faz `alter table db_fixtures drop
column name`, e o `down` de uma migração depende disso. Antes, era `0A000`.

## Regras, conferidas no PostgreSQL 17

- A coluna some das linhas. As posições das outras colunas se deslocam, e tudo o que as usa
  (chave primária, índices, chaves estrangeiras, predicados parciais) é remapeado.
- Índice que usa a coluna cai, e cai também o índice parcial cujo **predicado** usa a coluna,
  mesmo quando a coluna não está na chave do índice. Um índice único que cai deixa de impor
  unicidade.
- Chave primária que usa a coluna cai. Depois disso, linhas repetidas passam a caber.
- Chave estrangeira desta tabela que usa a coluna cai. Chave que aponta para a coluna a partir de
  **outra** tabela impede a operação com `2BP01` ("cannot drop column ... because other objects
  depend on it"). Com `CASCADE`, essa chave cai e a operação passa.
- `IF EXISTS` com coluna inexistente não é erro (no PG, é um NOTICE). Sem `IF EXISTS`, `42703`.
- Dropar a última coluna é permitido, e a tabela fica sem colunas.
- Dentro de transação, `ROLLBACK` restaura a coluna (a operação roda numa cópia da tabela).

## Onde está

- `crates/mirage-sql/src/lib.rs`: `DROP COLUMN` com um nome só (`DROP COLUMN` de várias colunas dá
  `0A000`), `IF EXISTS` e `CASCADE`.
- `crates/mirage-core/src/plan.rs`: `AlterOp::DropColumn { name, if_exists, cascade }`.
- `crates/mirage-core/src/catalog.rs`: `alter_table` (checa dependências de outras tabelas e
  aplica o `CASCADE`), `Table::drop_column` (índices, chave, chaves estrangeiras e linhas) e
  `Index::menciona_coluna` (o predicado parcial).
- Corpus `corpus/cases/44-drop-column.slt`, conferido contra o PG17. Os casos de ROLLBACK ficam em
  `transacao-propria`.
- `crates/mirage-node/lib/test/knex-suite.mjs`: `dropColumn` do knex, como o Nimbus usa.

## Diferença conhecida

Dropar a coluna da chave primária (ou de uma chave estrangeira própria) não deixa rastro no
catálogo além da ausência da chave, como no PG. Não há visões nem `pg_depend` no mirage, então
dependências fora de tabelas e índices não existem para checar.
