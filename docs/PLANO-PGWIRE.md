# Plano do servidor pgwire

Plano de etapas que leva o mirage do MVP atual (biblioteca + binding Node) a um servidor TCP que fala o wire protocol do PostgreSQL, até o knex funcionar sem mudança de código.

Convenção:

- **[Decidido]**: decidido no [ADR 0002](adr/0002-servidor-pgwire.md) (status: proposto). O número indica a decisão (§1 a §10).
- **[Sugestão]**: proposta deste plano. Se mudar na implementação, registre no ADR.

## 1. Objetivo

O servidor está pronto quando este fluxo roda em um teste Node (`node --test`), com knex 3.x e `pg` 8.x reais, sem Postgres instalado:

1. Iniciar `mirage-server --port 0` e ler a porta impressa.
2. Criar `knex({ client: 'pg', connection: { host: '127.0.0.1', port, user: 'teste', database: 'mirage' } })`.
   - O knex manda `select version();` sozinho e precisa receber `PostgreSQL 17.0 ...`.
3. `knex.raw('create schema teste_1')`, depois criar uma instância com `searchPath: ['teste_1']`.
4. `knex.schema.createTable('usuarios', t => { t.integer('id').notNullable(); t.text('nome'); t.boolean('ativo'); t.bigInteger('saldo') })`.
5. `knex('usuarios').insert([{ id: 1, nome: 'Ana', ativo: true, saldo: 10 }, { id: 2, nome: null, ativo: false, saldo: 20 }])` resulta em `rowCount` 2.
6. `knex('usuarios').where({ ativo: true }).select('id', 'nome')` retorna `[{ id: 1, nome: 'Ana' }]`.
7. `knex('usuarios').where('id', '>', 0).orderBy('id', 'desc').limit(1).offset(1)` retorna o id 1.
   - Prova `$n` em `WHERE`, `LIMIT` e `OFFSET`. O knex omite `offset 0`, por isso o offset é 1.
8. `saldo` (`int8`) volta como string, como no Postgres real.
9. Consulta a tabela inexistente rejeita com `err.code === '42P01'`.
10. `knex.raw('drop schema teste_1 cascade')`, depois `knex.destroy()`.

## 2. Estrutura de crates e dependências

| Crate | Muda o quê |
|---|---|
| `mirage-core` | `Expr::Param`, `prepare`/`describe`/`bind`, `Value::from_text`, GUCs na `Session`. Continua sem rede. **[Decidido §1, §3, §4]** |
| `mirage-sql` | `$n`, `parse()` sem executar, execução comando a comando, `SET`/`SHOW` genéricos, `version()`, `current_schema()`, `current_database()`. |
| `mirage-pgwire` (novo) | Lib `serve(...)` + binário `mirage-server`; handlers do `pgwire`, mapa de OIDs, codificação binária. **[Decidido §1]** |
| `mirage-node` | Sem mudança obrigatória; `pg` e `knex` entram em `devDependencies` para os testes. **[Decidido §10]** |

**Exigência do usuário:** toda versão fica em `[workspace.dependencies]` no `Cargo.toml` raiz, e os crates declaram só `dep.workspace = true`. Nenhum crate fixa versão local.

```toml
# Cargo.toml (raiz)
[workspace]
members = ["crates/mirage-core", "crates/mirage-sql", "crates/mirage-node", "crates/mirage-pgwire"]

[workspace.dependencies]
mirage-pgwire = { path = "crates/mirage-pgwire" }
pgwire = { version = "0.43", default-features = false, features = ["server-api"] }
tokio = { version = "1", features = ["rt-multi-thread", "net", "macros", "sync"] }
async-trait = "0.1"   # os traits do pgwire usam #[async_trait]
futures = "0.3"       # bounds de Sink nos handlers

# crates/mirage-pgwire/Cargo.toml: mirage-core, mirage-sql, tokio, async-trait e futures no mesmo formato
[dependencies]
pgwire.workspace = true
[dev-dependencies]
postgres.workspace = true
```

**Fronteiras:**
- O core não pode depender de `pgwire`, `tokio` nem conhecer OIDs.
- `mirage-node` não depende de `mirage-pgwire`, exceto na etapa 9 (opcional).
- O crate novo herda `[lints] workspace = true` (`unsafe_code = "forbid"`).

## 3. Etapas

Cada etapa só começa quando as dependências dela passam no critério de aceite. As etapas 1–2, 3 e 4 podem andar em paralelo.

### Etapa 1: parâmetros `$n` no plano e no parser

- **Status:** concluída.

- **Objetivo:** representar parâmetros sem executá-los. **[Decidido §3]**
- **Entregáveis:**
  - Core: `Expr::Param(usize)` (1-based), `Insert.rows: Vec<Vec<Expr>>`, `Select.limit`/`offset: Option<Expr>`.
  - O executor avalia essas expressões constantes. `LIMIT` negativo gera `2201W`; `OFFSET` negativo gera `2201X`.
  - `mirage-sql` aceita `Placeholder("$n")` em `expr()`, em `VALUES` e em `count()`. `?`, `$0` e `$abc` geram `42601`.
  - Nova função `pub fn parse(sql) -> Result<Vec<Statement>>`. `execute` com `$n` e sem valores gera `42P02`.
  - Literal inteiro vira `Int4` se couber em 32 bits, senão `Int8` (ADR §5). `count()` aceita os dois.
  - Muda a saída esperada de `select_sem_from_e_alias` (`crates/mirage-sql/tests/fluxo.rs`) e de `fluxo.test.mjs` (`{ um: '1' }` passa a ser `{ um: 1 }`).
- **Aceite:**
  - `cargo test -p mirage-sql parametros` traduz `WHERE id = $1`, `VALUES ($1, $2)` e `LIMIT $1 OFFSET $2`, e cobre os erros acima.
  - O caso novo `corpus/cases/11-parametros.slt` (`SELECT $1` dá `statement error 42P02`) passa em Rust, Node e fidelidade.
- **Depende de:** nada.

### Etapa 2: tipos dos parâmetros, `describe` e `bind` no core

- **Objetivo:** preparar um comando uma vez e executá-lo com valores. **[Decidido §3, §4]**
- **Entregáveis:**
  - `prepare(db, session, stmt, declarados: &[Option<DataType>]) -> Result<Prepared>`, com `Prepared { stmt, param_types }`.
  - Regra de tipos, nesta ordem: tipo declarado; coluna alvo do `INSERT`; outro lado da comparação; `int8` em `LIMIT`/`OFFSET`; `bool` em `NOT`/`AND`/`OR`; senão, `text`.
  - Tipos conflitantes para o mesmo `$n` geram `42P08`.
  - `describe(db, session, &Statement) -> Result<Vec<ColumnMeta>>`, extraído de `projection()`. Devolve vazio para comandos sem linhas.
  - `Value::from_text(ty, &str)`, reaproveitando `coerce_to`, com erros `22P02` e `22003`.
  - `bind(&Prepared, Vec<Value>) -> Result<Statement>` troca `Param` por `Literal`. Quantidade errada de valores gera `08P01`.
- **Aceite:** `cargo test -p mirage-core params::` verifica que:
  - `INSERT INTO t (a, b) VALUES ($1, $2)` infere `[Int4, Text]`;
  - `WHERE ativo = $1` infere `[Bool]`;
  - `LIMIT $1` infere `[Int8]`;
  - `SELECT $1` infere `[Text]`;
  - o tipo declarado vence;
  - `from_text(Int4, "x")` dá `22P02`;
  - `describe` de `SELECT id, nome FROM t` devolve `[int4, text]` sem varrer linhas.
- **Depende de:** etapa 1.

### Etapa 3: comandos de sessão e introspecção mínima

- **Objetivo:** responder ao que drivers e o knex mandam ao conectar. **[Decidido §6]**
- **O que os clientes mandam de fato** (conferido no código de pg 8.23.1, knex 3.3.0 e tokio-postgres 0.7.19):
  - **`pg`:** nenhum SQL ao conectar. Só os parâmetros do StartupMessage (`user`, `database`, `application_name` e `options`, se configurados).
  - **knex:**
    - `select version();` uma vez por instância, e espera `^PostgreSQL <versão>`;
    - `set search_path to "..."` em cada conexão nova, se `searchPath` estiver configurado.
  - **`postgres` (Rust):** `client_encoding=UTF8` no startup. Só consulta `pg_type` para OIDs desconhecidos, então não consulta nada para os cinco tipos.
  - **`psql`:** SSLRequest antes do startup e nenhum SQL.
  - Os demais itens (`SET` e `SHOW` genéricos, `current_*`) não são exigidos por esses clientes. São o mínimo barato para ORMs e poolers.
- **Entregáveis:**
  - `Session` com mapa de GUCs e nome do banco.
  - `SET x = v` / `SET x TO v` genérico para a lista do ADR §6. `client_encoding` diferente de UTF8 gera `0A000`.
  - `SHOW x`: coluna com o nome do GUC e tag `SHOW`. GUC desconhecido gera `42704`.
  - `version()`, `current_schema()` e `current_database()` via `Expr::Function`, restrito a essa lista. Outras funções geram `42883`.
  - `pg_catalog.*` e `information_schema.*` seguem com `42P01` ou `0A000`.
- **Aceite:**
  - `corpus/cases/12-sessao.slt` cobre `SET`/`SHOW application_name`, `SET search_path TO x` seguido de `SHOW search_path`, `SELECT current_schema()` e `SHOW nao_existe` (`42704`).
    - O `SET` vem antes do `SHOW` porque o padrão do Postgres é `"$user", public`.
    - `version()` fica com `# skip: postgres`.
  - Teste Node: `m.query('select version();').rows[0].version` casa com `/^PostgreSQL (.*?)( |$)/`, a regex do knex.
- **Depende de:** nada.

### Etapa 4: crate `mirage-pgwire` e startup

- **Status:** concluída.

- **Objetivo:** aceitar conexões. **[Decidido §1, §7, §8, §9]**
- **Entregáveis:**
  - Dependências do workspace (seção 2) e o crate `crates/mirage-pgwire`.
  - `serve(listener, Arc<Mutex<Database>>)`: um `tokio::spawn` por conexão, cada uma com handlers e `Session` próprios.
  - Startup: StartupMessage aplicado à `Session` (`database`, `application_name`, `options=-c search_path=...`), depois `AuthenticationOk` (trust), `ParameterStatus` (lista do ADR §6), `BackendKeyData` e `ReadyForQuery('I')`.
  - SSLRequest e GSSENCRequest recusados com `N` (o `pgwire` já faz).
  - Binário `mirage-server` com `--host` (padrão `127.0.0.1`) e `--port` (padrão 5432; `0` escolhe porta livre). Imprime `mirage escutando em 127.0.0.1:<porta>` e lê os argumentos sem crate extra.
- **Aceite:**
  - `cargo test -p mirage-pgwire startup` sobe o servidor em uma thread com runtime próprio e porta 0. `postgres::Client::connect("host=127.0.0.1 port=<p> user=teste dbname=mirage", NoTls)` conecta.
  - Manual: `cargo run -p mirage-pgwire --bin mirage-server -- --port 55433` e `psql "host=127.0.0.1 port=55433 user=x"` (com `sslmode=prefer`) abre o prompt.
- **Depende de:** nada.

### Etapa 5: Simple Query

- **Status:** concluída.

- **Objetivo:** executar SQL em texto pelo protocolo.
- **Entregáveis:**
  - `do_query` usa `mirage_sql::parse` e executa comando a comando. Cada comando concluído envia `RowDescription`, os `DataRow` e o `CommandComplete`.
  - No primeiro erro, o servidor envia `ErrorResponse` (`S`/`V`=`ERROR`, `C`=SQLSTATE, `M`) e para. Um `ReadyForQuery` fecha a mensagem. Os comandos anteriores persistem (ADR §9).
  - `do_query` devolve um `Vec<Response>` terminado em `Response::Error`. O `pgwire` 0.43 envia tudo em ordem e mantém o `ReadyForQuery` em `I`, então não é preciso sobrescrever `on_query`.
  - `RowDescription` com OIDs `int4`=23, `int8`=20, `float8`=701, `text`=25, `bool`=16; `typlen` 4, 8, 8, -1 e 1; `typmod` -1; OID de tabela 0.
  - `DataRow` em texto via `Value::to_text`. `NULL` vai com tamanho -1.
  - `CommandComplete` com a `command_tag`: `CREATE SCHEMA`, `DROP SCHEMA`, `SET`, `SHOW`, `CREATE TABLE`, `INSERT 0 n`, `SELECT n`.
  - Consulta vazia ou só `;` gera `EmptyQueryResponse`.
  - Pânico no core é capturado com `catch_unwind` e vira `XX000`.
- **Aceite:**
  - `cargo test -p mirage-pgwire corpus_via_protocolo` roda todo `corpus/cases/*.slt` com `simple_query`:
    - um servidor novo por arquivo, já que o mirage não tem `BEGIN`/`SAVEPOINT`;
    - mesma renderização do `fidelidade.rs`;
    - zero divergências.
  - O teste `erro_tem_sqlstate` confere `e.code().unwrap().code() == "42P01"`.
  - Manual: `psql ... -c "select 1; select 'a'"` imprime duas tabelas.
- **Depende de:** etapas 3 e 4.

### Etapa 6: Extended Query

- **Status:** concluída.

- **Objetivo:** consultas com parâmetros, como fazem o `pg` e o crate `postgres`. **[Decidido §2–§5]**
- **Entregáveis:**
  - **Parse:** `QueryParser::parse_sql` usa `mirage_sql::parse`; zero comandos geram statement vazio e mais de um gera `42601`. Os OIDs declarados viram `DataType` (OID 0 conta como não declarado; OID desconhecido gera `0A000`), e `prepare` fixa os `param_types`.
  - **Describe S:** `ParameterDescription` com OIDs concretos (nunca 0 nem 705), depois `RowDescription` ou `NoData`.
  - **Describe P:** `RowDescription`, com os formatos pedidos no Bind, ou `NoData`. Vem de `describe` com a `Session` atual; `do_describe_*` são sobrescritos.
  - **Bind:**
    - texto via `Value::from_text`;
    - binário em big-endian, IEEE, UTF-8 ou 1 byte; falha gera `22P03`;
    - NULL tem tamanho -1.
  - **Execute:** `bind` mais o executor. As linhas saem em texto ou binário pelo encoder do `pgwire`.
  - **Sync, Close, Flush e descarte até o Sync após erro:** vêm do `pgwire`; conferir em teste.
  - **Execute com `max_rows > 0`:** usar o portal suspenso do `pgwire` se funcionar direto; senão, `0A000`.
- **Aceite:** `cargo test -p mirage-pgwire estendido`, usando o crate `postgres`, que trabalha em binário:
  - `prepare("SELECT id, nome FROM t WHERE id = $1")`: `params() == [INT4]` e colunas `[INT4, TEXT]`;
  - `execute("INSERT INTO t VALUES ($1, $2)", &[&1i32, &"Ana"])` devolve 1;
  - `query` com `WHERE ativo = $1` (`&true`) e com `LIMIT $1` (`&1i64`);
  - `query_one("SELECT $1", &[&"x"])`;
  - `prepare` sobre tabela inexistente dá `42P01`, e a mesma conexão responde à consulta seguinte;
  - duas conexões com `search_path` diferentes não se enxergam.
- **Depende de:** etapas 2 e 5.

### Etapa 7: teste com o driver `pg` em Node

- **Status:** concluída.

- **Objetivo:** provar o fluxo do `pg`: Parse, Bind, Describe P, Execute e Sync no mesmo envio, com parâmetros em texto.
- **Entregáveis:**
  - `pg` em `devDependencies` de `crates/mirage-node`.
  - Helper `lib/test/wire/servidor.mjs`: sobe o servidor com `listen({ port: 0 })` do binding, e fecha com `close()` no `after`. **[Mudou na etapa 9]** Antes era um `spawn` do `mirage-server`. O binário passa a ser testado só em Rust (`startup`, `corpus_protocolo` e `estendido`).
  - Script `test:wire` separado. `npm test` continua sem exigir o binário.
- **Aceite:** `cargo build -p mirage-pgwire && npm run test:wire` em `crates/mirage-node`, com `pg.test.mjs` cobrindo:
  - `select 1 as n` devolve `n === 1` (`number`);
  - consulta com `[1, 'Ana', true]`;
  - `int8` volta como `string` e `float8` como `number`;
  - `'abc'` em parâmetro `int4` gera `22P02`;
  - `pg.Pool` com 3 conexões em paralelo e `search_path` distintos.
- **Depende de:** etapa 6.

### Etapa 8: teste com knex real

- **Status:** concluída.

- **Objetivo:** o fluxo da seção 1.
- **Entregáveis:**
  - `knex` em `devDependencies` e `lib/test/wire/knex.test.mjs`.
  - Tabelas só com `integer`, `bigInteger`, `text`, `boolean` e `double`. `string()` gera `varchar(255)` e `increments()` gera `serial primary key`, que ainda não são suportados.
  - Teste extra: `t.string()` falha com `0A000` e mensagem clara.
- **Aceite:**
  - `npm run test:wire` passa.
  - Com `DEBUG=knex:query`, o log mostra `select version();`, `create table "usuarios" (...)`, `insert into "usuarios" (...) values ($1, ...)` e `where "id" > $1 order by "id" desc limit $2 offset $3`.
- **Depende de:** etapa 7.

### Etapa 8b: DDL que o knex gera

- **Status:** concluída.

- **Objetivo:** aceitar `varchar(n)`, `serial`, `PRIMARY KEY`, `DEFAULT` e `IN`, com o mesmo critério de fidelidade do corpus. **[Decidido §2]**
- **Entregáveis:**
  - **`varchar(n)` e `varchar`:** coluna de texto com limite. Valor mais longo que `n` gera `22001`. Sem `n`, sem limite. Protocolo: OID `text` (25); o Postgres usa `varchar` (1043). **[Sugestão]** é uma divergência registrada, sem efeito no knex.
  - **`serial` e `bigserial`:** `int4` e `int8` `NOT NULL` com contador próprio da coluna, começando em 1. Linha sem valor, ou com `DEFAULT`, pega o próximo valor. Valor explícito não move o contador, como no Postgres (sequência não é ajustada). **[Sugestão]**
  - **`PRIMARY KEY`:** em coluna (`id int4 PRIMARY KEY`) ou em constraint de tabela com uma coluna. Implica `NOT NULL`. Nulo gera `23502`; duplicado gera `23505`. Chave com mais de uma coluna gera `0A000`. **[Sugestão]** A checagem é linear sobre as linhas; índice fica para depois.
  - **`DEFAULT`:** só constante (literal, número negativo, string, booleano, `NULL`). Função ou expressão gera `0A000`. A palavra `DEFAULT` em `VALUES` usa o padrão da coluna. **[Sugestão]**
  - **`IN (...)`:** vira um `OR` de comparações de igualdade, então o NULL segue a lógica de três valores. `NOT IN` vira `NOT` dessa expressão. Subconsulta em `IN` continua `0A000`. **[Sugestão]**
  - **Atomicidade:** um INSERT que falha em qualquer linha (nulo, duplicado, tamanho) não grava nenhuma. Também valem para as linhas do mesmo INSERT entre si.
  - **Erros novos no `sqlstate`:** `22001` (valor longo demais) e `23505` (chave duplicada).
- **Aceite:**
  - corpus novo `corpus/cases/13-ddl-knex.slt` com os casos acima, rodando no runner Rust, no Node e em `fidelidade.rs` (com Postgres real, sem `# skip`);
  - `cargo test -p mirage-pgwire` cobre o corpus pelo protocolo com a mesma regra;
  - `npm run test:wire` com um teste knex que cria tabela com `increments()`, `string(20)`, `.primary()` e `whereIn`, insere, lê e espera `23505` ao repetir uma chave.
- **Depende de:** etapa 8.

### Etapa 9: binding Node com parâmetros e `listen()`

- **Status:** concluída.

- **Objetivo:** o mesmo `Database` acessível pelo napi e pela rede. **[Decidido §10]**
- **Entregáveis:**
  - `Mirage.query(sql, params?)`: parse, `prepare`, `bind` e execução. Com parâmetros, a SQL precisa ter um único comando (`42601` se tiver mais). Número inteiro que cabe em 32 bits vai como `int4`, outro inteiro como `int8`, o resto como `float8`; string como `text`; booleano como `bool`; `null` como NULL. O `bind` ajusta ao tipo que o servidor fixou. **[Sugestão]**
  - `Mirage.listen({ host?, port? }) -> Promise<MirageServer>`, em que `MirageServer` tem `port` e `close()`. `close()` para de aceitar conexões e encerra as abertas. **[Sugestão]** A instância guarda `Arc<Mutex<Database>>`, e a `Session` própria fica no objeto.
  - `mirage_pgwire` expõe um `serve` cancelável: as conexões vivem num `JoinSet`, então abortar a tarefa encerra tudo.
  - Os testes de wire (etapas 7 e 8) passam a usar `listen({ port: 0 })`, como manda a decisão 3 do ADR 0002. O binário `mirage-server` fica coberto pelos testes Rust.
- **Aceite:** `lib/test/listen.test.mjs` cria a tabela com `m.query`, conecta com `pg` em `m.listen({ port: 0 })` e lê as linhas. Também cobre `close()` e `query` com parâmetros.
- **Depende de:** etapa 8b (a DDL, para que o knex funcione contra o binding).

### CI

- O job `rust` já roda `cargo test --workspace`, que inclui `mirage-pgwire`. O job `wire` faz `npm ci`, `npm run build` e `npm run test:wire`. O `psql` fica manual.

## 4. Riscos e pontos em aberto

Tudo é **[Sugestão]**, salvo indicação.

### Decisões a revisar antes de implementar

- **`BEGIN`/`COMMIT`/`ROLLBACK`:** `knex.transaction()` e as migrações do knex mandam esses comandos.
  - Proposta: rejeitar com `0A000`.
  - Aceitar como no-op destrava mais código, mas um `ROLLBACK` que não desfaz nada engana o teste.
- **Tipos e SQL que o knex gera e o mirage não suporta:**
  - `varchar(n)` (`string()`);
  - `serial`/`PRIMARY KEY` (`increments()`);
  - `real` (`float()`);
  - `timestamptz` (`timestamps()`);
  - `DEFAULT` (insert com chaves diferentes);
  - `IN (...)` (`whereIn`).
  - Sem eles, a maioria dos schemas knex reais falha. Sugestão: uma etapa logo após a 8, começando por `varchar(n)` e `serial`.
- **Como os testes obtêm um servidor:** binário com `--port 0` (este plano) ou `Mirage.listen()` (etapa 9), que compartilha o estado.
- **Versão anunciada:** `17.0`. Deve ser a mesma major do Postgres da fidelidade, porque clientes ligam recursos pela versão.
- **Motor ou interceptação:** este plano ensina `SET`, `SHOW` e `version()` ao motor. Interceptar o texto no `mirage-pgwire` é mais rápido, mas não serve ao binding nem ao corpus.

### Diferenças conhecidas (registradas)

- **Tag de `SHOW`:** o `pgwire` acrescenta o número de linhas à tag, então sai `SHOW 1` onde o Postgres manda `SHOW`. O valor é o mesmo.
- **OID do `varchar`:** `varchar(n)` vai como `text` (OID 25). O Postgres usa `varchar` (1043). Não afeta o knex.
- **Portal suspenso (`max_rows`):** o `pgwire` guarda o stream do resultado e envia por partes, mas não há teste para isso.
- **`select version();`:** o knex 3.3 manda essa consulta ao abrir cada conexão (`checkVersion`, em `acquireRawConnection`). O `DEBUG=knex:query` não a mostra, porque é uma consulta interna. A regex de versão é coberta pelo teste de `sessao`, e os testes de wire passam por esse caminho.
- **`serial`:** o contador avança quando um INSERT falha, como no Postgres. Um valor explícito não move o contador, também como no Postgres. Chave com mais de uma coluna é `0A000` (o Postgres aceita).

### Riscos

- **Sequência de mensagens do `pg`:** Parse, Bind, Describe P, Execute e Sync chegam juntos. Se o Describe responder `NoData` e o Execute mandar linhas, ou se sair `RowDescription` duplicado, o `pg` quebra.
  - Mitigação: `describe` e a execução usam a mesma `projection()`, e a etapa 7 cobre o caso.
- **`?` do knex:** o knex troca `?` por `$n` antes de enviar (`positionBindings`), então o mirage nunca vê `?`.
- **OID errado:** o OID do `RowDescription` decide o tipo no JS, e um OID errado muda o tipo sem erro.
  - Mitigação: checar `typeof` nos testes da etapa 7.
  - Literal decimal sai como `float8` (número no JS), e no Postgres seria `numeric` (string no JS). Ver ADR §5.
- **Fidelidade de erros:**
  - Só o SQLSTATE é comparado.
  - Faltam os campos `P` (posição), `D` (detalhe) e `H` (dica).
  - A mensagem em que o erro aparece (Parse, Bind ou Execute) precisa bater com o Postgres. Os testes da etapa 6 fixam isso.
- **`float8` em texto:** `f64::to_string` diverge do Postgres em expoentes (`1e+21`) e infinitos (`Infinity`). Corrigir `to_text` e adicionar casos ao corpus.
- **Limites do protocolo estendido:**
  - portais suspensos (`pg-cursor`, `pg-query-stream`) e cancelamento ignorado;
  - DDL depois do Parse: tabelas e colunas são resolvidas de novo no Describe e no Execute, mas os `param_types` ficam fixos.
- **Simple Query com vários comandos:** não há transação implícita, então os efeitos parciais persistem após um erro (ADR §9).
- **Introspecção:** `psql \d` e `hasTable` do knex consultam `pg_catalog` e `information_schema`, que estão fora deste plano.
- **`pgwire` pré-1.0 e autenticação trust:** ver ADR, Consequências e §7.

## 5. Fora deste plano

- TLS, SCRAM, MD5 e senha. **[Decidido §7, §8]**
- Transações, `UPDATE`, `DELETE`, `JOIN` e agregações. **[ADR 0001 §4, §5]**
- COPY, `LISTEN`/`NOTIFY`, replicação e Function Call.
- `pg_catalog` e `information_schema` além de `version()`, `current_schema()` e `current_database()`.
- Distribuição do `mirage-server` como binário pré-compilado.
