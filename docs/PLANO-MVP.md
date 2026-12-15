# Plano do MVP

Plano de etapas que leva o mirage do estado atual (um `Cargo.toml` e um `src/main.rs` de exemplo) a um MVP testável a partir do Node.js.

Convenção usada neste documento:

- **[Decidido]**: já está decidido no [ADR 0001](adr/0001-escopo-e-arquitetura-inicial.md). O número indica a decisão (§1 a §8).
- **[Sugestão]**: proposta deste plano. Pode mudar durante a implementação. Se mudar, registre em um novo ADR.

## 1. Objetivo do MVP

- Banco em memória que imita o PostgreSQL, usado em testes automatizados. **[Decidido §1, §7]**
- Consumido a partir do Node.js via napi-rs. **[Decidido §2]**
- SQL suportado: `CREATE`, `INSERT` e `SELECT`. **[Decidido §4]**
- Schemas como namespaces: `schema.tabela`, `search_path`, criar e remover schema. **[Decidido §6]**
  - Por causa do §6, `CREATE SCHEMA`, `DROP SCHEMA` e `SET search_path` entram no MVP, mesmo não sendo `CREATE`, `INSERT` ou `SELECT` de tabela.

### Critério de "testável"

O MVP está pronto quando este fluxo roda de ponta a ponta em um teste Node (`node --test`), sem Postgres instalado:

1. Criar uma instância do banco.
2. `CREATE SCHEMA teste_1;`
3. `SET search_path TO teste_1;`
4. `CREATE TABLE usuarios (id int4 NOT NULL, nome text, ativo bool);`
5. `INSERT INTO usuarios VALUES (1, 'Ana', true), (2, NULL, false);`
6. `SELECT id, nome FROM usuarios WHERE ativo = true;` retorna `[{ id: 1, nome: 'Ana' }]`.
7. `SELECT * FROM teste_1.usuarios` (nome qualificado) retorna as 2 linhas.
8. Um segundo schema `teste_2` não enxerga `usuarios` sem qualificação.
9. `DROP SCHEMA teste_1 CASCADE;` remove o schema e as tabelas dele.
10. SQL inválido ou tabela inexistente gera erro JS com mensagem e código SQLSTATE.

## 2. Estrutura de crates

Workspace Cargo. **[Decidido §1]** Nomes e fronteiras abaixo: **[Sugestão]**, exceto onde indicado.

| Crate | Responsabilidade |
|---|---|
| `mirage-core` | Tipos de valor, catálogo (schemas, tabelas, colunas), armazenamento em memória, plano lógico e executor, erros com SQLSTATE. **[Decidido §1, §3]** |
| `mirage-sql` | Parsing com `sqlparser-rs` (dialeto PostgreSQL) e tradução da AST para os tipos de plano do core. |
| `mirage-node` | Binding napi-rs: API JS, conversão de valores Rust para JS, mapeamento de erros. **[Decidido §2]** (nome: sugestão) |
| `mirage-tests` (opcional) | Testes de integração Rust e comparação com Postgres real. Pode ser só a pasta `tests/` de `mirage-sql`. |

### Dependências permitidas

- `mirage-core` não depende de nenhum outro crate do workspace, nem de `sqlparser`, `napi` ou rede. **[Decidido §1, em parte]**
- `mirage-sql` depende de `mirage-core` e `sqlparser`.
- `mirage-node` depende de `mirage-core`, `mirage-sql` e `napi`/`napi-derive`.
- Proibido: o core depender de `mirage-sql` (a AST do sqlparser não vaza para o core); qualquer crate depender de `mirage-node`.
- Ponto de entrada sugerido: `mirage_sql::execute(&mut Database, sql) -> Result<Vec<QueryResult>, Error>`.

## 3. Etapas

Cada etapa só começa quando as dependências dela passam no critério de aceite.

### Etapa 0: workspace

- **Objetivo:** transformar o repositório em workspace.
- **Entregáveis:** `Cargo.toml` raiz como workspace virtual; pastas `crates/mirage-core`, `crates/mirage-sql`, `crates/mirage-node`; remover `src/main.rs` **[Sugestão]**; CI com `cargo fmt --check`, `cargo clippy -D warnings` e `cargo test`.
- **Aceite:** `cargo build --workspace` e `cargo test --workspace` passam sem warnings.
- **Depende de:** nada.

### Etapa 1: tipos de valor

- **Objetivo:** representar valores e tipos SQL do MVP.
- **Entregáveis:** `enum DataType` e `enum Value` (com `Null`); coerção de literais (por exemplo, `'1'` para `int4`); comparação com lógica de três valores; formatação de texto igual à do Postgres (`t`/`f` para bool).
- **Aceite:** `cargo test -p mirage-core types::` cobre coerções válidas e inválidas, `NULL = NULL` resultando em `NULL` e overflow de `int4` gerando erro `22003`.
- **Depende de:** etapa 0.

### Etapa 2: catálogo com schemas

- **Objetivo:** catálogo de schemas e tabelas, com resolução de nomes. **[Decidido §6]**
- **Entregáveis:** `Database` com mapa de schemas; schema `public` criado por padrão; `search_path` por sessão (padrão `public`); criar e remover schema (com `CASCADE`/`RESTRICT`); resolução de nome qualificado e não qualificado; identificadores sem aspas convertidos para minúsculas.
- **Aceite:** testes do core `resolve_tabela_via_search_path`, `schema_isolado_nao_ve_tabela_de_outro`, `drop_schema_restrict_falha_com_tabelas` (erro `2BP01`) e `tabela_inexistente` (erro `42P01`) passam.
- **Depende de:** etapa 1.

### Etapa 3: armazenamento em memória

- **Objetivo:** guardar linhas por tabela. **[Decidido §7]**
- **Entregáveis:** armazenamento colunar ou por linhas (escolha na etapa; ver riscos); inserção em lote; varredura sequencial na ordem de inserção.
- **Aceite:** teste do core insere 100 mil linhas e as lê de volta em ordem; benchmark inicial com `criterion` registrado.
- **Depende de:** etapa 2.

### Etapa 4: parsing

- **Objetivo:** converter SQL em plano do core.
- **Entregáveis:** `mirage-sql` com `sqlparser-rs` **[Sugestão]**; tradução de `CREATE SCHEMA`, `DROP SCHEMA`, `SET search_path`, `CREATE TABLE`, `INSERT ... VALUES` e `SELECT`; vários comandos separados por `;`; erro `42601` para sintaxe inválida e `0A000` para comandos não suportados.
- **Aceite:** `cargo test -p mirage-sql` com tabela de casos (SQL de entrada e plano esperado), incluindo nomes com aspas e sem aspas.
- **Depende de:** etapa 2 (tipos de plano).

### Etapa 5: executor de CREATE

- **Objetivo:** executar DDL do MVP.
- **Entregáveis:** `CREATE TABLE` com tipos e `NOT NULL`; `IF NOT EXISTS`; `CREATE`/`DROP SCHEMA`; erros `42P07` (tabela já existe) e `42P06` (schema já existe).
- **Aceite:** teste de integração Rust executa o DDL por SQL e verifica o catálogo.
- **Depende de:** etapas 3 e 4.

### Etapa 6: executor de INSERT

- **Objetivo:** inserir linhas com validação de tipos.
- **Entregáveis:** `INSERT INTO t VALUES (...)`, com várias linhas e lista de colunas; colunas omitidas recebem `NULL`; violação de `NOT NULL` gera `23502`; tipo incompatível gera `22P02` ou `42804`; retorno com contagem de linhas.
- **Aceite:** testes Rust cobrem cada erro acima e a contagem retornada (`INSERT 0 2`).
- **Depende de:** etapa 5.

### Etapa 7: executor de SELECT

- **Objetivo:** consultas sobre uma tabela.
- **Entregáveis:** projeção (`*`, colunas, aliases); `WHERE` com comparações, `AND`/`OR`/`NOT`, `IS NULL`; `ORDER BY` e `LIMIT`/`OFFSET` **[Sugestão]**; `SELECT` sem `FROM` (`SELECT 1`); resultado com nomes e tipos de coluna.
- **Aceite:** testes Rust para cada construção, incluindo `WHERE nome = NULL` retornando zero linhas.
- **Depende de:** etapa 6.

### Etapa 8: binding napi-rs

- **Objetivo:** usar o mirage a partir do Node. **[Decidido §2]**
- **Entregáveis:** classe JS `Mirage` com `query(sql)` retornando `{ rows, fields, rowCount }`; erros JS com `code` (SQLSTATE) e `message`; tipos TypeScript (`.d.ts`) gerados; build local com `@napi-rs/cli`.
- **Aceite:** `npm test` no pacote do binding roda um teste mínimo (`SELECT 1`) no Linux.
- **Depende de:** etapa 7.

### Etapa 9: suíte de integração

- **Objetivo:** provar o critério de "testável" (seção 1).
- **Entregáveis:** corpus de casos SQL compartilhado (arquivos `.sql` com resultado esperado); executor desse corpus em Rust e em Node; teste Node com o fluxo completo da seção 1; teste de isolamento com vários schemas em paralelo.
- **Aceite:** `cargo test --workspace` e `npm test` passam no CI; o fluxo da seção 1 passa.
- **Depende de:** etapa 8.

### Etapa 10 (opcional): fidelidade contra Postgres real

- **Objetivo:** medir quanto o mirage se parece com o Postgres.
- **Entregáveis:** o mesmo corpus executado no Postgres (Docker) e no mirage; comparação de linhas, tipos e códigos SQLSTATE.
- **Aceite:** com `MIRAGE_PG_URL` definida, o job de fidelidade passa; sem a variável, o job é pulado.
- **Depende de:** etapa 9.

## 4. Estratégia de testes

- **Unitários por crate:**
  - `mirage-core`: tipos, coerção, lógica de NULL, catálogo, armazenamento. Sem SQL em texto.
  - `mirage-sql`: SQL para plano, sem executar.
- **Integração Rust:** SQL em texto até o resultado, via `mirage_sql::execute`. Usa o corpus compartilhado.
- **Node:** `node:test` contra o binding compilado. Foco em conversão de tipos, erros e no fluxo da seção 1.
- **Corpus compartilhado [Sugestão]:** formato no estilo do `sqllogictest` (comando, resultado esperado ou erro esperado). Serve para Rust, Node e Postgres.
- **Fidelidade [Sugestão]:** opcional e controlada por `MIRAGE_PG_URL`; diferenças conhecidas ficam marcadas no corpus como `-- skip: postgres`.
- **Desempenho:** benchmarks com `criterion` desde a etapa 3; comparação com pg-mem e PGlite depois do MVP. **[Decidido §8: desempenho é diferencial]**

## 5. Riscos e decisões em aberto

Tudo nesta seção é **[Sugestão]**, salvo indicação.

### Decisões a tomar

- **Tipos do MVP:** `int4`, `int8`, `float8`, `text`, `bool`. Em aberto: `numeric`, `varchar(n)`, `timestamp`, `uuid`, `serial`. O ADR deixa a lista em aberto. **[Decidido: está em aberto]**
- **Semântica de NULL:** lógica de três valores no `WHERE` (só `true` passa); `NULL` ordenado por último em `ASC`, como no Postgres.
- **Erros:** um `enum` de erro com código SQLSTATE e mensagem próxima à do Postgres. Comparar apenas o código nos testes de fidelidade, não o texto.
- **Ordem sem `ORDER BY`:** devolver na ordem de inserção, mas documentar que testes não devem depender disso (o Postgres não garante).
- **`int8` no JS:** `BigInt` ou `string`. O driver `pg` usa `string`; pode ser configurável.
- **Parâmetros (`$1`):** desejável no MVP, porque testes reais usam consultas parametrizadas.
- **API síncrona ou assíncrona no napi:** síncrona é mais rápida e mais simples; assíncrona combina melhor com o driver `pg`. Começar síncrona.
- **Isolamento em testes:** uma instância por teste ou um schema por teste. Suportar os dois; documentar o schema por teste como caminho principal. **[Decidido §6: isolamento por schema]**
- **Escopo do `SELECT`:** sem `JOIN`, `GROUP BY`, agregações e subconsultas no MVP.
- **Restrições:** só `NOT NULL`. `PRIMARY KEY`, `UNIQUE` e `DEFAULT` ficam pendentes.
- **`DROP TABLE`:** não está no ADR. Decidir se entra, já que testes costumam limpar tabelas.
- **Armazenamento:** por linhas (mais simples) ou colunar (melhor para varredura). Decidir na etapa 3 com benchmark.

### Riscos

- **Fidelidade incompleta:** usuários vão esbarrar em SQL não suportado. Mitigação: erro `0A000` claro, com o nome do recurso.
- **Limitações do sqlparser-rs:** pode aceitar SQL que o Postgres rejeita, ou o contrário. Mitigação: corpus de fidelidade.
- **Distribuição de binários napi:** builds por plataforma (Linux, macOS, Windows, arm64). Fora do MVP, mas o CI de build deve começar cedo. **[Decidido: consequência do ADR]**
- **Concorrência sem transações:** testes Node em paralelo na mesma instância. Mitigação: `Database` protegido por lock; MVCC só com transações. **[Decidido §5: transações adiadas]**

## 6. Fora do MVP

- `UPDATE`, `DELETE`, `ALTER TABLE`, `TRUNCATE`. **[Decidido §4]**
- Transações (`BEGIN`, `COMMIT`, `ROLLBACK`) e níveis de isolamento. **[Decidido §5]**
- Wire protocol do Postgres (`pgwire`). **[Decidido §2]**
- Snapshot ou persistência em disco. **[Decidido §7]**
- `JOIN`, agregações, `GROUP BY`, subconsultas, CTEs, funções de janela.
- Índices, `PRIMARY KEY`, `UNIQUE`, chaves estrangeiras, sequências.
- Views, funções, triggers, extensões, `information_schema` e `pg_catalog`.
- Publicação no npm com binários pré-compilados.
- Compatibilidade com o pg-mem. **[Decidido §8: não é objetivo]**
