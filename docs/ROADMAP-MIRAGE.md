# Roadmap do mirage: o que implementar depois do MVP

Status: vivo. Cada item tem a evidência que o justifica (bench ou sondagem de SQL). A ordem é a prioridade atual. Itens concluídos ganham a data e o commit.

Decisão do usuário (2026-12-15): todos os itens abaixo serão implementados. Os itens 1 e 2 são planejados com o Opus (ver `docs/PLANO-PK-E-DML.md`) e implementados primeiro, depois o bench é medido de novo.

## Itens

### 1. Índice hash na chave primária (concluído: commits `9ca54aa`, `ac5f4de`)
- **Problema:** a verificação de chave varre a tabela a cada linha inserida (`check_primary_keys` em `crates/mirage-core/src/exec.rs`). `WHERE id = ?` também varre.
- **Evidência:** bench, lote de 10.000 linhas: 238 ms com PK, 102 ms sem PK (razão 2,3). Inserção uma a uma de 10.000: 859 ms.
- **Efeito esperado:** a escrita com PK perto da escrita sem PK, e `WHERE` por chave deixa de ser linear.
- **Plano:** `docs/PLANO-PK-E-DML.md` (a ser escrito pelo Opus).

### 2. UPDATE e DELETE (concluído: commits `c1695d1`, `509c71e`, `2c5b8b8`, `84bab6f`, `91ed226`)
- **Problema:** `UPDATE` e `DELETE` dão `0A000` ("comando SQL").
- **Evidência:** cenários C4-U e C4-D do bench ficam fora da comparação (o pg-mem roda). Knex `update()` e `del()` são comuns em testes.
- **Efeito esperado:** C4-U e C4-D entram no portão `ok` e são medidos.
- **Plano:** `docs/PLANO-PK-E-DML.md`.

### 3. Agregados sem GROUP BY: count(*), max, min, sum (concluído: commits `3547ab5`, `6f110b9`)
- **Problema:** `select count(*) from t` e `select max(id) from t` dão `0A000` ("função com argumentos").
- **Evidência:** sondagem de SQL (2026-12-15). Asserções de teste costumam usar `count`.
- **Plano:** a fazer. Começa por `count(*)` sem `GROUP BY`.

### 4. Transações: BEGIN, COMMIT, ROLLBACK e knex.transaction (concluído nas etapas 1 a 4 do plano)
- **Problema:** `BEGIN` dava `0A000`, e `knex.transaction(...)` também.
- **Resultado:** cada sessão guarda uma cópia do banco no `BEGIN`; `COMMIT` troca o banco compartilhado pela cópia se nenhuma escrita aconteceu desde o `BEGIN` (senão `40001`); `ROLLBACK` descarta a cópia. Transação abortada responde `25P02` até o fim. Plano em `docs/PLANO-TRANSACOES.md`.
- **Pendências:** `SAVEPOINT` e níveis de isolamento continuam `0A000`. Relaxar o `40001` exige registrar as tabelas tocadas por transação.

### 5. RETURNING (concluído: commits `c6560ad` e seguinte)
- **Problema:** `INSERT ... RETURNING` dava `0A000`.
- **Resultado:** INSERT, UPDATE e DELETE aceitam `RETURNING` com projeção, e o knex `.returning(...)` devolve as linhas.

### 6. Expressões pequenas: LIKE, ILIKE, coalesce
- **Problema:** `LIKE` dá `0A000` ("expressão não suportada"); `coalesce` dá `0A000` ("função com argumentos").
- **Evidência:** sondagem de SQL.

### 7. Cache de AST por SQL (medido: não implementado)
- **Problema:** cada chamada faz parse do SQL.
- **Medição (2026-12-15, `cargo run --release`, 20.000 repetições):** parse de `select 1 as n` = 2,9 µs; de um select com 3 parâmetros = 10,5 µs; de um insert com 1000 linhas = 3,4 ms (texto diferente a cada chamada, então o cache não ajudaria).
- **Comparação com o bench (`bench/resultados/ultimo.md`, mediana):** C0 = 520 µs, então o parse é ~0,6%; C3-L10 = 1,89 ms, parse ~0,5%.
- **Decisão:** não implementar. O ganho seria inferior a 1% nas consultas de leitura, e o cache teria que ser invalidado quando o estado do banco muda (`resolve_functions` e `prepare` dependem dele). Revisar só se o custo fixo cair abaixo de ~50 µs.

## Outros itens sinalizados pela sondagem (sem prioridade ainda)

- `DISTINCT`, `GROUP BY` e `HAVING`.
- `DROP TABLE` (hoje só `DROP SCHEMA` funciona).
- `ALTER TABLE ... ADD COLUMN`.
- `CREATE INDEX` (pode ser aceito como índice nomeado sobre o índice do item 1).
- Tipos `float4`/`real`, `numeric` com casas decimais, `date` e `timestamp`. `numeric` inteiro já existe para `sum(bigint)` (ver `docs/PLANO-NUMERIC.md`).

## Já concluídos nesta frente

- Tipo `uuid` (16 bytes, comparação byte a byte, OID 2950 no protocolo, entrada em várias formas com erro 22P02). Commit `25de765`. Corpus `26-uuid.slt`, checado contra PostgreSQL 17.
- `information_schema.tables` e `information_schema.columns` como views somente leitura, para `hasTable` e `hasColumn` do knex. Commit `ab27b1c`. Corpus `25-information-schema.slt`, checado contra PostgreSQL 17.
- Alias de tabela no `FROM` (`FROM t AS x`, com `x.coluna` no `WHERE`, `SELECT` e `ORDER BY`) e o tipo `smallint` (valores em `Int4`, faixa checada com 22003). Corpus `27-alias-smallint.slt`, checado contra PostgreSQL 17.
- Chaves estrangeiras: `REFERENCES` na coluna e `FOREIGN KEY` na tabela, em `CREATE` e `ADD CONSTRAINT`. Imposição de `23503` em INSERT e UPDATE da filha; `NO ACTION`/`RESTRICT`, `CASCADE` e `SET NULL` no DELETE do pai; `RESTRICT` no UPDATE da chave do pai; `DROP TABLE` com dependentes dá `2BP01` e `CASCADE` tira só as chaves. Corpus `28-foreign-key.slt`, checado contra PostgreSQL 17. Limites: `ON UPDATE` com ação, `DEFERRABLE` e `MATCH FULL` dão `0A000`.
- `+` e `-` em expressões, com promoção de tipos do Postgres. Corpus `30-aritmetica.slt`.
- `ON CONFLICT (colunas) DO NOTHING | DO UPDATE SET`, com `excluded.c`, conflito com a mesma linha duas vezes (`21000`), alvo que não é chave única (`42P10`) e atomicidade do comando. Corpus `31-on-conflict.slt`, conferido contra PG17. O UPDATE de upsert roda pelas mesmas checagens de chave, FK e RESTRICT do pai.
- `jsonb` como coluna: entrada validada e canonizada como o Postgres (ordem das chaves, chave repetida, escala de número, escape). Exibe como o PG no protocolo, em texto e binário (byte de versão 1). Corpus `32-jsonb.slt`. Limites: operadores (`->`, `@>`) e comparação de `jsonb` com texto literal não canonizado dão diferença; `json` é recusado.
- Índice parcial: `CREATE UNIQUE INDEX ... WHERE` (commit `8afc01a`, corpus `35-indice-parcial.slt`).
- Pendentes para as migrations do Nimbus: `CREATE INDEX` com método, `INCLUDE` ou opções avançadas.
- DROP TABLE, ALTER TABLE ADD COLUMN, CREATE/DROP INDEX, UNIQUE (inline, de tabela e por ALTER), timestamp e timestamptz, e o knex com DDL e datas (plano em `docs/PLANO-DDL-E-TIMESTAMP.md`, commits `50c5eea`, `0b8a88c`, `db78779`, `9a6edef`, `881c9cc`, `d38f72a`). Índice não único ainda não acelera consultas.
- Bench após a etapa de índices: C2 lote de 10.000 com PK 104,2 ms (antes 103,7), sem PK 102,3 ms (antes 101,9). Diferença de 0,5%, dentro do limite de 10%.
- Transações: BEGIN, COMMIT e ROLLBACK, `knex.transaction`, e transação abortada com `25P02` (etapas 1 a 4 de `docs/PLANO-TRANSACOES.md`).
- Uma só chave primária por tabela, com 42P16 (commit `95fbd76`).
- Índice hash na chave primária: lote de 10.000 com PK ficou em 1,02 vez o lote sem PK, antes 2,33 (`bench/resultados/pk-indice.md`).
- count(*), count(expr), max, min e sum sem GROUP BY (commit `3547ab5`).
- GROUP BY com expressões, HAVING (com parâmetros), DISTINCT e DISTINCT ON, com a regra de dependência pela chave primária (commits `714c80a` e `5516991`, plano em `docs/PLANO-GROUP-BY.md`). Pendentes: `GROUP BY` por posição ou alias, `ROLLUP`/`CUBE`, dependência pela chave dentro de JOIN, e funções de data em GROUP BY (`DATE_PART`, `DATE_TRUNC`).
- JOIN: INNER, LEFT e CROSS, com colunas qualificadas e `alias.*`, 2 ou mais tabelas (plano em `docs/PLANO-JOIN.md`). Pendentes: `USING` e `NATURAL`. JOIN com subconsulta no FROM já funciona (ver abaixo).
- `IN (SELECT ...)` com subconsulta não correlacionada, em SELECT, UPDATE e DELETE (plano em `docs/PLANO-SUBCONSULTA-IN.md`, corpus `38-in-subconsulta.slt`).
- Subconsulta no FROM (tabela derivada), JOIN com derivada e `UNION ALL` dentro dela, com parâmetros (plano em `docs/PLANO-SUBCONSULTA-FROM.md`, corpus `39-derivada.slt`).
- `date_part` e `date_trunc` com os campos usuais, para `timestamp` e `timestamptz` (plano em `docs/PLANO-DATE-PART.md`, corpus `37-date-part.slt`).
- LIKE, ILIKE e coalesce (commit `071c5da`).
- `sum` de `bigint` dá `numeric` exato (inteiro), com protocolo binário (plano em `docs/PLANO-NUMERIC.md`, corpus `40-sum-bigint.slt`).
- `SELECT ... FOR UPDATE` e `FOR SHARE` aceitos sem travas, com as recusas do PG para agregado, `GROUP BY` e `DISTINCT` (plano em `docs/PLANO-FOR-UPDATE.md`, corpus `41-for-update.slt`).
- `UPDATE ... FROM` com subconsulta `UNION ALL` e casts `::tipo` (plano em `docs/PLANO-UPDATE-FROM.md`, corpus `42-update-from.slt`).
- `ALTER TABLE ... DROP COLUMN` com `IF EXISTS` e `CASCADE`: deslocamento de posições, índices e predicados parciais que usam a coluna, chave primária e chaves estrangeiras (plano em `docs/PLANO-DROP-COLUMN.md`, corpus `44-drop-column.slt`).
- `CASE WHEN` pesquisada e simples, com `ELSE` opcional (plano em `docs/PLANO-CASE.md`, corpus `45-case.slt`).
- UPDATE e DELETE, com `DEFAULT`, parâmetros, tags do protocolo e knex. C4-U ~70 ms e C4-D ~86 ms por 1000 chamadas (`bench/resultados/dml.md`).

- `rowCount` de INSERT, UPDATE e DELETE vem da tag (commit `0acf527`).
- Transporte do resultado como texto JSON: leitura de 1.000 linhas de 3,5 ms para 1,4 ms (commit `0c51152`).
