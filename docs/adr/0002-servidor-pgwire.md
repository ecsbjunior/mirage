# ADR 0002: Servidor com o wire protocol do PostgreSQL

- **Status:** aceito (decisões de 1 a 5 confirmadas em 2026-12-15; demais decisões mantidas como propostas)
- **Data:** 2026-12-15
- **Revisa:** [ADR 0001](0001-escopo-e-arquitetura-inicial.md), decisão §2 ("o servidor com o wire protocol fica adiado") e o item em aberto "Protocolo de rede compatível com Postgres". O ADR 0001 não é alterado; este o complementa.

## Contexto

O MVP (ver [PLANO-MVP](../PLANO-MVP.md)) entregou o mirage como biblioteca: `mirage-core`, `mirage-sql` e o binding `mirage-node` (napi-rs), com corpus compartilhado e teste de fidelidade contra Postgres real.

Para ser usado em testes reais, o mirage precisa atender clientes que já existem sem que o usuário mude o código: knex (via driver `pg`), `psql` e drivers como o crate `postgres`. Todos falam o wire protocol do PostgreSQL (versão 3.0).

O que cada cliente faz de fato (conferido no código-fonte de knex 3.3.0, pg 8.23.1 e tokio-postgres 0.7.19):

| Cliente | Ao conectar | Ao consultar |
|---|---|---|
| `pg` | StartupMessage com `user`, `database` e, se configurados, `application_name`, `options`, timeouts. Nenhum SQL. | Sem parâmetros: Simple Query. Com parâmetros: Parse (sem nome, sem tipos), Bind (texto), Describe de portal, Execute, Sync, tudo de uma vez. |
| knex (dialeto `pg`) | `select version();` (Simple Query) e espera `^PostgreSQL <versão>`. Se `searchPath` estiver configurado, `set search_path to "a","b"`. | Converte `?` em `$1..$n` antes de enviar. `limit` e `offset` também viram parâmetros (`limit $3`). |
| `postgres` (Rust) | StartupMessage com `client_encoding=UTF8`, `user`, `database`. | Parse + Describe de statement + Sync; depois Bind + Execute + Sync. **Parâmetros e resultados em formato binário.** Para OIDs fora dos tipos nativos, consulta `pg_catalog.pg_type`. |
| `psql` | SSLRequest (e às vezes GSSENCRequest) antes do startup, com `sslmode=prefer`. Nenhum SQL. | Simple Query. Meta-comandos (`\d`) consultam `pg_catalog`. |

Hoje o parser não aceita `$1` (`literal()` devolve `0A000`), não há como descrever o resultado de uma consulta sem executá-la e `mirage_sql::execute` descarta os resultados anteriores quando um comando de um script falha.

## Decisões confirmadas pelo usuário

Respostas às decisões em aberto do plano (confirmadas em 2026-12-15):

1. **`BEGIN`, `COMMIT` e `ROLLBACK` geram `0A000`.** Aceitar como no-op daria falso positivo em testes de rollback. Transações ficam para uma etapa própria depois do knex.
2. **Etapa extra depois da etapa 8** para `varchar(n)`, `serial`, `PRIMARY KEY`, `DEFAULT` e `IN`, com o mesmo critério de fidelidade do corpus.
3. **Testes Node sobem o servidor com `listen()` no binding**, em uma porta livre dentro do processo. O `mirage-server` fica para uso manual.
4. **Versão anunciada ao cliente: `17.0`**, igual à versão do Postgres usada na fidelidade.
5. **Literal inteiro que cabe em 32 bits é `int4`**, como no Postgres. `SELECT 1` passa a devolver `1` no binding. Os testes `fluxo.rs` e `fluxo.test.mjs` foram ajustados.

## Decisões

### 1. Crate `pgwire`, em um crate novo `mirage-pgwire`

- Usar o crate [`pgwire`](https://github.com/sunng87/pgwire) 0.43, com `default-features = false, features = ["server-api"]`.
  - O default inclui `aws-lc-rs` (build em C, pesado), que só serve para TLS e SCRAM, fora deste escopo.
  - Sem a feature de TLS, o `pgwire` recusa SSLRequest e GSSENCRequest com `N`, o que o `psql` aceita.
- Motivos:
  - Já resolve enquadramento de mensagens, negociação de SSL/GSS, `BackendKeyData`, armazenamento de statements e portais, Close, Flush, o estado "descartar até o Sync" depois de erro no protocolo estendido e codificação texto/binária via `postgres-types`.
  - O mirage implementa só os pontos de extensão: `SimpleQueryHandler`, `ExtendedQueryHandler` e `QueryParser`.
- Exige Rust 1.89 ou mais novo (o toolchain local é 1.98) e traz `tokio`.
- Dependências declaradas em `[workspace.dependencies]` na raiz; os crates usam `dep.workspace = true`.
- Novo crate `mirage-pgwire`:
  - Biblioteca: `serve(listener, Arc<Mutex<Database>>)`.
  - Binário `mirage-server`.
  - Depende de `mirage-core`, `mirage-sql`, `pgwire` e `tokio`. O core continua sem rede, como manda o ADR 0001 §1.

### 2. Escopo do protocolo no MVP do servidor

| Entra | Fica fora |
|---|---|
| Startup sem senha, `ParameterStatus`, `BackendKeyData`, `ReadyForQuery` | TLS, SCRAM, MD5, senha em texto |
| Simple Query, inclusive vários comandos em uma mensagem | COPY, replicação, `LISTEN`/`NOTIFY` |
| Extended Query: Parse, Bind, Describe (S e P), Execute, Sync, Close, Flush | Function Call, cancelamento efetivo (a chave é emitida e o cancelamento é ignorado) |
| Statements e portais nomeados e sem nome | Execute com `max_rows > 0` (portal suspenso): só se o `pgwire` já fizer sem custo; senão `0A000` |
| Formato texto e binário para `int4`, `int8`, `float8`, `text`, `bool` | Unix socket (o `pgwire` suporta; fica para depois) |

- `ReadyForQuery` sempre informa estado `I` (ocioso), porque não há transações (ADR 0001 §5).
- Parse com mais de um comando gera `42601` ("cannot insert multiple commands into a prepared statement"), como o Postgres.

### 3. Parâmetros `$n` no parser e no executor

**Plano:**
- Novo `Expr::Param(n)` (1-based) no core.
- `Insert.rows` passa a ser `Vec<Vec<Expr>>`, restrito pelo `mirage-sql` a literal ou parâmetro.
- `Select.limit` e `Select.offset` passam a ser `Option<Expr>`.

**Parser:**
- `mirage-sql` traduz `ast::Value::Placeholder("$n")`, com `n >= 1`.
- `?`, `$0` e `$nome` dão erro `42601`.
- Nova função `mirage_sql::parse(sql) -> Result<Vec<Statement>>`, que traduz sem executar.

**Tipos dos parâmetros:** decididos no Parse. Uma função do core, `prepare(db, session, stmt, declarados)`, os resolve nesta ordem:
1. Tipo informado no Parse (OID diferente de 0) vence.
2. Inferência pelo contexto:
   - coluna alvo no `INSERT`;
   - o outro lado de uma comparação (coluna ou literal);
   - `int8` em `LIMIT`/`OFFSET`;
   - `bool` em `NOT`, `AND` e `OR`.
3. Sem contexto (`SELECT $1`, `$1 = $2`): `text`, como o Postgres faz com `unknown`.
4. OID informado que o mirage não conhece: `0A000`.

O tipo é sempre concreto (nunca `unknown`/705), porque o crate `postgres` recusa ligar um `i32` a um parâmetro `unknown`.

**Bind:**
- Cada valor é decodificado no tipo resolvido:
  - texto: `Value::from_text(ty, &str)`, no core;
  - binário: decodificação no `mirage-pgwire`, que conhece o protocolo.
- Erros de conversão: `22P02` (texto) ou `22P03` (binário).
- Número de valores diferente do esperado: `08P01`.

**Execução:**
- `bind(stmt, valores)` substitui cada `Param` por `Literal` e chama o executor atual, que fica inalterado.
- A otimização de avaliar parâmetros sem clonar o plano fica para depois.

**Simple Query com `$1`:** erro `42P02` ("there is no parameter $1"), como o Postgres.

### 4. Resolução de nomes, Describe e mudanças de catálogo

- Os tipos dos parâmetros ficam fixos no Parse, como no Postgres.
- Tabelas e colunas do resultado são resolvidas de novo no Describe e no Execute, com o `search_path` da sessão naquele momento. Isso evita servir metadados velhos se o `search_path` mudar entre Parse e Execute.
- O core ganha `describe(db, session, &Statement) -> Result<Vec<ColumnMeta>>`, extraído de `projection()`. Ele não executa nada.
- `do_describe_statement` e `do_describe_portal` do `pgwire` são sobrescritos: os padrões usam `QueryParser::get_result_schema`, que não recebe a sessão.

### 5. Tipos, OIDs e formatos

| `DataType` | OID | Texto (DataRow) | Binário |
|---|---|---|---|
| `Int4` | 23 (`int4`) | decimal | 4 bytes big-endian |
| `Int8` | 20 (`int8`) | decimal | 8 bytes big-endian |
| `Float8` | 701 (`float8`) | `Value::to_text` (ver riscos) | IEEE 754, 8 bytes |
| `Text` | 25 (`text`) | UTF-8 | UTF-8 |
| `Bool` | 16 (`bool`) | `t` / `f` | 1 byte |

- O mapa `DataType`↔OID fica no `mirage-pgwire`, que é detalhe de protocolo. O core não conhece OIDs.
- **Literal inteiro passa a ser `int4` se couber em 32 bits, senão `int8`, como no Postgres.**
  - Hoje todo literal inteiro vira `Int8`. Pelo protocolo, `SELECT 1` sairia com OID 20, e o `pg` devolveria a string `'1'`.
  - A mudança altera a saída do binding (`SELECT 1 AS um` passa de `'1'` para `1`).
  - Literal decimal continua `float8`. No Postgres ele é `numeric`, e o `pg` o devolve como string. Essa divergência fica documentada.
- **RowDescription:** OID da tabela 0, número de coluna 0, `typlen` do tipo, `typmod -1`, formato pedido no Bind (padrão texto).
- **Formatos:**
  - O padrão é texto, que é o que `pg`, knex e `psql` usam.
  - O binário dos cinco tipos sai quase de graça pelo `pgwire` e é necessário para o crate `postgres`.
- **Tag (CommandComplete):** a `command_tag` atual (`INSERT 0 n`, `SELECT n`, `CREATE TABLE`, `SET`...). Comando vazio gera EmptyQueryResponse.
- **Erros:** `ErrorResponse` com `S`/`V`=`ERROR`, `C`=SQLSTATE e `M`=mensagem. Pânico interno vira `XX000`, sem derrubar o servidor.

### 6. Consultas de introspecção e comandos de sessão

O caminho é ensinar o motor (`mirage-sql` + core), em vez de interceptar texto no `mirage-pgwire`. Assim o binding Node e o corpus também ganham, e o comportamento é testável no corpus.

| Entrada | Quem manda | Resposta |
|---|---|---|
| `select version();` | knex, uma vez por instância (na primeira conexão; pulado se `version` estiver na config) | 1 linha, coluna `version` (`text`): `PostgreSQL 16.0 (mirage 0.1.0) on x86_64-pc-linux-gnu, 64-bit` |
| `set search_path to "a","b"` | knex com `searchPath`, em cada conexão nova do pool | Já suportado (identificador com aspas) |
| `SET <guc> = / TO <valor>` (`client_encoding`, `application_name`, `DateStyle`, `TimeZone`, `extra_float_digits`, `statement_timeout`) | JDBC, ORMs, poolers | Guarda em `Session`, tag `SET`. `client_encoding` diferente de UTF8 gera `0A000`. |
| `SHOW <guc>` | Alguns drivers e ferramentas | 1 linha `text` com o valor da sessão, tag `SHOW`; GUC desconhecido gera `42704` |
| `current_schema()`, `current_database()` | knex `hasTable`, migrações | Funções do motor: o primeiro schema existente do `search_path`; o banco do startup |
| Parâmetros do startup (`application_name`, `options=-c x=y`) | `pg`, `psql` | Aplicados à `Session` (`search_path` incluso) |
| `pg_catalog.*`, `information_schema.*` | `psql \d`, knex `hasTable`/`hasColumn` | `0A000` neste MVP |

- `ParameterStatus` no startup:
  - `server_version=16.0`, `server_encoding=UTF8`, `client_encoding=UTF8`;
  - `DateStyle=ISO, MDY`, `integer_datetimes=on`, `standard_conforming_strings=on`;
  - `TimeZone=UTC`, `is_superuser=on`.
- A versão anunciada deve ser a mesma major do Postgres usado no teste de fidelidade.

### 7. Autenticação: trust

- Aceita qualquer usuário, com ou sem senha. É o `NoopStartupHandler` do `pgwire`.
- **Risco:** quem alcançar a porta lê e altera tudo.
- **Mitigação:**
  - o servidor escuta em `127.0.0.1` por padrão;
  - `--host 0.0.0.0` exige ser explícito e imprime aviso;
  - os dados são de teste e vivem só em memória.
- Senha (cleartext/MD5) e SCRAM ficam para quando houver uso fora da máquina local.

### 8. TLS fora do MVP

- SSLRequest e GSSENCRequest são recusados com `N`.
- Clientes com `sslmode=require` falham. Isso fica documentado.

### 9. Concorrência e `Session` por conexão

- Um `Database` por processo servidor, em `Arc<std::sync::Mutex<Database>>`.
- Cada conexão aceita cria uma instância própria dos handlers, com `Session` própria (`search_path`, GUCs, nome do banco).
  - Os handlers do `pgwire` são passados por conexão em `process_socket`.
  - Os statements e portais nomeados ficam no armazenamento por conexão do `pgwire`.
- O lock é tomado só durante a chamada síncrona ao core e nunca atravessa `.await`. Os comandos são serializados, o que basta para testes. `RwLock` (SELECT em paralelo) fica para depois e exige separar caminhos de leitura e escrita no executor.
- Sem transações, cada comando é atômico isoladamente.
  - Em Simple Query com vários comandos, os comandos anteriores ao erro **persistem**. No Postgres, a mensagem toda seria desfeita (transação implícita). Essa divergência fica documentada.
- O isolamento por schema (ADR 0001 §6) funciona entre conexões, porque o `search_path` é por sessão.

### 10. O binding Node continua funcionando

- `mirage-node` não depende de `mirage-pgwire` e mantém `Mirage.query(sql)` síncrono, sem mudança de API.
- As mudanças no plano (`Insert.rows`, `limit`) ficam escondidas atrás de `mirage_sql::execute`.
- **Opcional (última etapa do plano):**
  - `query(sql, params)` no binding, usando o mesmo `prepare`/`bind`;
  - `Mirage.listen({ port })`, que sobe o servidor na mesma instância. Isso exige trocar `Mutex<(Database, Session)>` por `Arc<Mutex<Database>>` mais uma `Session` própria.
- Para os testes Node com `pg` e knex, o caminho principal é iniciar o binário `mirage-server --port 0`, que imprime a porta escolhida.

## Consequências

- O core ganha parâmetros, inferência de tipos, `describe` e GUCs de sessão. Isso serve ao binding também.
- O workspace passa a ter código assíncrono (`tokio`) só no `mirage-pgwire`. Os outros crates continuam síncronos.
- O tempo de compilação aumenta (`tokio`, `pgwire`, `postgres-types`). Sem a feature de TLS, nada de C.
- O `pgwire` é pré-1.0 e quebra API com frequência. A versão fica fixada em `0.43` no workspace, e a atualização é tarefa explícita.
- O corpus passa a rodar também pelo protocolo, o que pega diferenças de formatação de texto (`float8`, `bool`) que o binding esconde.
- A fidelidade de erros continua medida só pelo SQLSTATE, não pelo texto.

## Alternativas descartadas

1. **Cliente customizado do knex** (subclasse de `Client` que chama o binding napi):
   - não passa pela rede e é rápido;
   - mas só serve ao knex, depende de detalhes internos que mudam entre versões (processamento de resposta do dialeto `pg`) e não atende `psql` nem outros drivers.
2. **Substituto do módulo `pg`** (shim com a mesma API, como o pg-mem faz):
   - atende knex, TypeORM e outros que usam `pg`;
   - mas exige imitar `Client`, `Pool`, eventos e o parsing de tipos, fica frágil e não atende `psql`. Pode virar complemento de desempenho no futuro.
3. **Implementar o protocolo à mão:**
   - o subconjunto é pequeno e bem documentado;
   - mas negociação SSL/GSS, estado de erro até o Sync, portais e codificação binária somam muitos detalhes sutis que o `pgwire` já testa;
   - fica como saída se o custo de acompanhar o `pgwire` ficar alto.
4. **Aceitar só Simple Query** (sem `$1`): o `pg` usa o protocolo estendido sempre que há parâmetros, então o knex quebraria em qualquer `where`.
5. **Postgres real ou PGlite por trás do servidor:** contraria o ADR 0001 §3 (motor próprio) e §8 (desempenho).

## Itens em aberto

- `BEGIN`/`COMMIT`/`ROLLBACK`: rejeitar com `0A000` (proposta) ou aceitar como no-op. Um no-op faz o `ROLLBACK` não desfazer nada em silêncio, e `knex.transaction` e as migrações do knex dependem disso.
- `varchar(n)`, `serial`, `PRIMARY KEY` e `DEFAULT`: o knex gera esses tipos para `string()`, `increments()` e linhas heterogêneas em `insert`.
- Um `Database` por nome de banco do startup, como forma extra de isolamento.
