# ADR 0003: Driver em memória para o knex

- **Status:** aceito e implementado (etapas 1 a 7 do [plano](../PLANO-KNEX-EM-MEMORIA.md)). As decisões 1 e 2 foram conversadas com o usuário. As marcadas com **[Sugestão]** foram adotadas como padrão na implementação, porque o usuário pediu para avançar; ver "Itens em aberto".
- **Data:** 2026-12-15
- **Revisa:** [ADR 0002](0002-servidor-pgwire.md), alternativas descartadas 1 ("cliente customizado do knex") e 2 ("substituto do módulo `pg`"). O ADR 0002 não muda: o servidor pgwire continua sendo o caminho de compatibilidade. Este ADR acrescenta um caminho mais curto, só para o knex.

## Contexto

Hoje o knex funciona com o mirage pelo protocolo (ADR 0002, etapas 8, 8b e 9 do [PLANO-PGWIRE](../PLANO-PGWIRE.md)). O setup de um teste fica assim:

```js
const m = new Mirage();
const servidor = await m.listen({ port: 0 });
const knex = knexFabrica({ client: 'pg', connection: { host: '127.0.0.1', port: servidor.port, user: 'teste', database: 'mirage' } });
// ...
await knex.destroy();
servidor.close();
```

O usuário quer uma API como o `createKnex` do pg-mem: `const knex = m.createKnex()`, sem socket, sem porta, sem o pacote `pg` e sem processo externo. O teardown é só `knex.destroy()`.

### O que o knex usa do `pg`

Conferido no código do knex 3.3.0 (`node_modules/knex/lib`). Os números são linhas de `dialects/postgres/index.js`, salvo indicação.

| Ponto | O que o knex faz |
|---|---|
| Escolha do driver | `_driver()` (l. 63–65) devolve `require('pg')`. `initializeDriver()` (`client.js`, l. 218–227) o chama e guarda em `this.driver`. |
| Quando o driver e o pool existem | Só se `config.connection` (ou `connectionPool`) for verdadeiro (`client.js`, l. 100–108). Sem `connection`, o knex não cria driver nem pool. |
| Cliente como classe | `config.client` pode ser uma classe (`knex-builder/internal/config-resolver.js`). O knex usa a classe direto. |
| Abrir conexão | `_acquireOnlyConnection` (l. 81–93): `new this.driver.Client(this.connectionSettings)`, `on('error')` e `on('end')` (marcam `__knex__disposed`), `connect()` como Promise. |
| Depois de conectar | `acquireRawConnection` (l. 98–115): se `client.version` não existe, `checkVersion` manda `query('select version();', cb)` e aplica `/^PostgreSQL (.*?)( \|$)/` em `resp.rows[0].version`. Depois, `setSchemaSearchPath` manda `query('set search_path to "a","b"', cb)` se `searchPath` estiver configurado. As duas chamadas passam uma string, não um objeto. |
| Fechar conexão | `destroyRawConnection`: `connection.end(cb)`, embrulhado em `promisify`. |
| Consultar | `_query`: `connection.query({ text, values, ...obj.options }, cb)`. `values` é sempre um array (vazio sem bindings). |
| Ler a resposta | `processResponse`: `resp.command === 'SELECT'` devolve `resp.rows` (ou `rows[0]` em `first`, ou `pluck`); com `returning`, `resp.rows`; `'UPDATE'`/`'DELETE'`, `resp.rowCount`; `raw` e os demais devolvem `resp` inteiro. |
| Stream | `_stream`: exige `pg-query-stream` e chama `connection.query(new PGQueryStream(...))` (um objeto com `submit`). |
| Cancelamento | `canCancelQuery: true`. `cancelQuery` abre outra conexão e manda `SELECT pg_cancel_backend($1)` com `connection.processID`. |
| Pool externo | `wrapNativePool` só é usado com `connectionPool` (um `pg.Pool` do usuário). Fica fora deste caminho. |
| Transação | `Transaction_PG` manda `BEGIN;`, `COMMIT;`, `ROLLBACK`, `SAVEPOINT` pelo mesmo `_query`. |
| Importação | O `package.json` do knex 3.3.0 não tem `exports`, então `require('knex/lib/dialects/postgres')` funciona. |

### O que o binding entrega hoje

Conferido em `crates/mirage-node/src/lib.rs` e com chamadas a `m.query` no binding compilado:

| Ponto | `m.query` | `pg` pelo protocolo |
|---|---|---|
| `command` | Tag inteira: `"SELECT 1"`, `"INSERT 0 2"`, `"CREATE TABLE"`, `""` | Primeira palavra da tag: `"SELECT"`, `"INSERT"`, `"CREATE"`, `null` |
| `rowCount` | Número de linhas devolvidas (`0` num INSERT de 2 linhas) | Número da tag (`2` no INSERT), `null` sem número |
| `fields` | `{ name, type: 'integer' }` | `{ name, dataTypeID: 23, ... }` |
| Parâmetros | Valor JS tipado: `1.5` em coluna `int4` dá `42804`; `undefined` e `BigInt` dão `InvalidArg` (não é SQLSTATE) | Tudo vai como texto (`prepareValue` do `pg`): `'1.5'` em `int4` dá `22P02`; `undefined` vira `null`; `BigInt` vira string |
| Vários comandos sem parâmetros | Resultado do último | Array de resultados |
| Sessão | **Uma `Session` por instância de `Mirage`**, usada por todo `m.query` | Uma `Session` por conexão (ADR 0002 §9) |
| Erro | `Error` com `code` (SQLSTATE) e `message`, lançado de forma síncrona | `DatabaseError` com `code`, `message`, `severity` e outros campos, entregue de forma assíncrona |

Duas linhas dessa tabela impedem usar `m.query` direto no shim:

- Com `command` igual a `"SELECT 1"`, o `processResponse` do knex devolve o objeto inteiro em vez das linhas.
- Com uma sessão só, todas as conexões do pool e todos os `createKnex()` da mesma instância dividem o `search_path`. O último `set search_path` vale para todos. Isso quebra o isolamento por schema (ADR 0001 §6), que é um dos diferenciais do mirage.

## Decisões

### 1. API: `m.createKnex(config?)`

- `m.createKnex(config?)` devolve uma instância do knex ligada ao banco da instância `m`. `knex.destroy()` é o teardown.
- Sem socket, sem porta, sem `pg` e sem `listen()`. O banco é o mesmo de `m.query` e de `m.listen()`, então os três caminhos enxergam os mesmos dados.
- `config` aceita as opções do knex (`searchPath`, `pool`, `debug`, `log`, `useNullAsDefault`, `asyncStackTraces`...). **[Sugestão]** `client` e `connection` em `config` geram `TypeError`, porque o mirage os define.
- O `createKnex` passa `connection: {}`. O valor não é usado pelo shim, mas precisa ser verdadeiro para o knex criar driver e pool (ver Contexto).
- O knex segue o fluxo normal: `select version();` na primeira conexão e `set search_path` em cada conexão nova. **[Sugestão]** Não passar `version` em `config` por padrão, para o caminho em memória mandar as mesmas consultas que o caminho pelo protocolo.

### 2. Troca do driver por subclasse do cliente Postgres do knex

```js
const Client_PG = require('knex/lib/dialects/postgres');

class MirageKnexClient extends Client_PG {
  _driver() { return shimDoPg; }   // shim ligado à instância de Mirage
}
```

- `knex({ ...config, client: MirageKnexClient, connection: {} })`. Herda dialeto, compiladores, `positionBindings` (`?` vira `$n`), `searchPath` e transações do knex.
- **[Sugestão]** `canCancelQuery = false` no protótipo. Assim `.timeout(ms, { cancel: true })` lança, já na montagem da consulta, o erro do knex "Query cancelling not supported for this dialect" (`assertCanCancelQuery`, chamado em `querybuilder.js` e `raw.js`), em vez de mandar `pg_cancel_backend`, que o mirage não tem. A execução é síncrona, então nenhum timeout dispara durante uma consulta.
- **[Sugestão]** `_stream` sobrescrito: lança `Error` com `code = '0A000'` e mensagem que cita `createKnex`, em vez de pedir `pg-query-stream`.
- A classe é criada uma vez por instância de `Mirage` (ou recebe o shim por fechamento), para que cada `createKnex` use o banco certo.
- **[Sugestão]** Se uma versão do knex passar a ter `exports` e bloquear o caminho interno, a saída é obter a classe por `knexFabrica({ client: 'pg' }).client.constructor`. Sem `connection`, essa chamada não carrega o `pg`.

### 3. Sessão por conexão no binding **[Sugestão]**

- Nova classe napi, `MirageSession`, criada por `m.session()`. Ela guarda o mesmo `Arc<Mutex<Database>>` da instância e uma `Session` própria.
- `session.query(sql, params?)` tem a mesma semântica de `m.query`: síncrona, vários comandos sem parâmetros, um comando com parâmetros, `Error` com `code`.
- Cada conexão do shim cria a sua `MirageSession`. Assim, `set search_path` em uma conexão não afeta as outras, nem o `m.query` do usuário, como acontece pelo protocolo.
- `Mirage.query` não muda de formato. O binding atual continua compatível.
- **[Sugestão]** `session.query` devolve em `fields` também `dataTypeID` e `dataTypeSize`, vindos do mapa `DataType`→OID do `mirage-pgwire` (`valores::pg_type`, hoje privado). O `mirage-node` já depende do `mirage-pgwire` por causa de `listen()`. Isso evita duplicar o mapa de OIDs em JavaScript.

### 4. Shim do `pg`: só o que o knex usa

Módulo JavaScript escrito à mão, no pacote do `mirage-node`. Ele exporta `{ Client }`, sem `Pool`, `types`, `native` ou `defaults`.

**`Client`:**
- Estende `EventEmitter`.
- `constructor(settings)` ignora `host`, `port`, `user`, `password` e `database`.
- `processID` é um contador por processo. O knex só o usa em `cancelQuery`, que fica desligado.
- `connect(cb?)` cria a `MirageSession` e devolve uma Promise, ou chama `cb`.
- `end(cb?)` descarta a sessão, emite `'end'` e devolve uma Promise, ou chama `cb`. Chamar de novo não faz nada.
- Consulta depois de `end()`: erro `Client was closed and is not queryable`, a mesma mensagem do `pg`.

**`query(textOuConfig, valoresOuCb?, cb?)`:**
- Aceita `(string)`, `(string, values)`, `(string, cb)`, `(string, values, cb)`, `(config)` e `(config, cb)`, com `config = { text, values, ... }`.
- Sem `cb`, devolve uma Promise.
- A execução é síncrona, via `session.query(text, params)`.
- **O callback e a Promise são sempre assíncronos.** **[Sugestão]** Com `setImmediate`, e não `process.nextTick`: uma cadeia longa de consultas com `await` deixa timers e I/O rodarem entre elas, como num socket de verdade. Isso importa para o `acquireConnectionTimeout` do knex, para o `timeout` de 5 s do `ROLLBACK` e para o servidor pgwire rodando no mesmo processo. O custo é medido na etapa de paridade.

**Parâmetros:** **[Sugestão]** Convertidos como o `prepareValue` do `pg`, sem importar o `pg`. Assim o core recebe texto e faz o mesmo `coerce_to`/`from_text` do protocolo.

| Valor JS | Vai para o binding como |
|---|---|
| `null`, `undefined` | `null` |
| `boolean`, `number`, `bigint`, `string` | `String(v)` |
| `Date` | Texto no formato do `dateToString` do `pg`, com o fuso local |
| Array | Literal de array do Postgres (`{1,2}`), como o `arrayString` do `pg` |
| Objeto com `toPostgres()` | Resultado de `toPostgres`, convertido de novo |
| Outro objeto | `JSON.stringify(v)` |
| `Buffer`, `TypedArray` | Erro `0A000`. O `pg` os manda em formato binário, e o mirage não tem `bytea`. |

**Resultado:**
- `rows` vem do binding.
- `command` e `rowCount` vêm da tag, com a mesma regex do `pg` (`/^([A-Za-z]+)(?: (\d+))?(?: (\d+))?/`, `pg/lib/result.js`):
  - `command` é o grupo 1;
  - `rowCount` é o grupo 3, senão o grupo 2, senão `null`;
  - `oid` é o grupo 2 quando o grupo 3 existe;
  - tag vazia dá `command: null`.
- `fields` traz `name`, `dataTypeID`, `dataTypeSize`, `dataTypeModifier: -1`, `tableID: 0`, `columnID: 0` e `format: 'text'`, como o `RowDescription` do servidor (ADR 0002 §5).

**Erros:**
- `Error` com `code` (SQLSTATE), `message` e `severity: 'ERROR'`, entregue de forma assíncrona.
- **[Sugestão]** Um erro do binding cujo `code` não é um SQLSTATE de 5 caracteres (por exemplo, `InvalidArg` do napi) vira `XX000`, com a mensagem original.

**Recursos não suportados:** geram erro `0A000` com mensagem clara, nunca um comportamento silencioso.
- `query` com objeto que tem `submit` (`pg-query-stream`, `pg-cursor`).
- `config.rowMode = 'array'` **[Sugestão]**: o binding devolve objetos, e colunas com o mesmo nome se perdem.
- `config.types` (parsers de tipo próprios). Também não há `pg.types.setTypeParser`.
- `config.name` (statement nomeado) é ignorado, porque só afeta desempenho.

### 5. Empacotamento **[Sugestão]**

O `npm run build` gera `lib/index.js` e `lib/index.d.ts`. Para não perder código escrito à mão:

**Arquivos:**
- O loader do napi passa a ser gerado como `lib/binding.js` e `lib/binding.d.ts` (`napi build ... --js binding.js --dts binding.d.ts`).
- `lib/index.js` é escrito à mão:
  - reexporta `Mirage` e `MirageServer`;
  - acrescenta `Mirage.prototype.createKnex`. Foi conferido que o protótipo da classe napi aceita métodos novos.
- `lib/index.d.ts` é escrito à mão e declara `createKnex(config?): Knex` com `import type { Knex } from 'knex'`.
- O shim e a subclasse ficam em `lib/knex.js`.

**Dependências:**
- `createKnex` faz `require('knex')` sob demanda. Assim, `require('mirage')` funciona sem o knex instalado.
- `knex` entra em `peerDependencies` (`>=3.3.0 <4`), com `peerDependenciesMeta.knex.optional = true`.
- `knex` continua em `devDependencies` para os testes.
- O `pg` não é dependência do caminho em memória. Fica só em `devDependencies`, para a suíte de wire.
- `files` do `package.json` passa a listar `lib/index.js`, `lib/index.d.ts`, `lib/binding.js`, `lib/binding.d.ts` e `lib/knex.js`.

### 6. Duas suítes, um conteúdo

- O caminho em memória não passa pelo protocolo. A suíte de wire continua como teste de compatibilidade com o `pg` real.
- **[Sugestão]** Os testes de knex ficam em um módulo compartilhado (`lib/test/knex-suite.mjs`, que não casa com `*.test.mjs`). Ele recebe uma fábrica de knex e registra os testes.
- Dois arquivos de entrada finos ligam a suíte aos dois caminhos:
  - `lib/test/wire/knex.test.mjs` usa `listen()` e o `pg`, em `npm run test:wire`;
  - `lib/test/knex-memoria.test.mjs` usa `createKnex()`, em `npm test`.
- Os arquivos de entrada não declaram testes próprios. Diferença de resultado entre os caminhos é bug, ou divergência registrada neste ADR.

## Consequências

- O teste com knex fica sem rede, sem porta e sem o `pg`. É mais rápido e não sofre com porta ocupada.
- O mirage passa a depender de detalhes internos do knex: o caminho `knex/lib/dialects/postgres`, o método `_driver` e o que o dialeto lê de `resp`. Uma versão nova do knex pode quebrar o caminho em memória sem quebrar o de wire. A detecção está no plano: versão fixada e teste do contrato interno.
- O caminho em memória não exercita o protocolo. Erros de OID, formato texto, ordem de mensagens e `Describe` só aparecem na suíte de wire, que continua obrigatória no CI.
- Ganha-se um segundo "driver" para manter em paridade com o `pg`: conversão de parâmetros, `command`/`rowCount` e formato de erro. A suíte compartilhada é o mecanismo de controle.
- O binding ganha `MirageSession`, uma API pública nova, mas pequena, que também serve para quem usa `query` sem o knex e quer sessões separadas.
- `transaction`, `returning` e o resto do SQL que o knex gera continuam limitados pelo motor, não pelo shim:
  - `BEGIN` dá `0A000` (ADR 0002, decisão confirmada 1);
  - `INSERT ... RETURNING` dá `0A000` (`mirage-sql`).
  - Os dois caminhos dão o mesmo erro.

### Divergências registradas entre os caminhos

| Ponto | Em memória | Pelo protocolo |
|---|---|---|
| `knex.raw` com vários comandos e sem parâmetros | Só o último resultado | Array de resultados (`pg`) |
| `float8` `NaN`/`Infinity` | `null` (o `serde_json` não representa) | `NaN`/`Infinity` (`pg`) |
| Classe do erro | `Error` com `code`, `message`, `severity` | `DatabaseError` do `pg-protocol`, com `detail`, `position` etc. (o mirage não preenche) |
| Streams, cursores, `rowMode`, `pg.types` | `0A000` | Funcionam no `pg` (portal suspenso não testado; ver PLANO-PGWIRE) |
| Cancelamento | Desligado no knex | Chave emitida e ignorada pelo servidor |

## Alternativas descartadas

1. **Usar `m.query` direto no shim**, sem sessão por conexão:
   - é mais simples e não mexe em Rust;
   - mas todas as conexões e todos os `createKnex()` dividem o `search_path`, o que quebra o isolamento por schema.
2. **Substituto completo do módulo `pg`** (`Pool`, `types`, eventos, `pg-cursor`), como o pg-mem:
   - atenderia TypeORM, Slonik e outros;
   - mas o custo e a fragilidade são os do ADR 0002 (alternativa 2), e o objetivo agora é só o knex.
   - O shim deste ADR pode crescer nessa direção se houver demanda.
3. **Interceptar `require('pg')`** (hook de `Module._resolveFilename` ou `--import` com loader):
   - funcionaria com `client: 'pg'` sem subclasse;
   - mas é global ao processo, afeta quem usa o `pg` de verdade no mesmo teste (a suíte de wire) e é mais frágil que a subclasse.
4. **Reescrever `processResponse`/`_query` na subclasse** e chamar o binding sem shim:
   - menos uma camada;
   - mas depende de mais métodos internos do knex (`_query`, `processResponse`, `acquireRawConnection`), e não só de `_driver`. O shim isola o contato com o knex na interface do `pg`, que é pública e estável.
5. **`createKnex` como função separada** (`createKnex(m, config)` em `mirage/knex`):
   - evita mexer no protótipo da classe napi;
   - mas foge da API pedida (`m.createKnex()`). Fica como alternativa se o protótipo der problema.
6. **Callback síncrono:**
   - mais rápido;
   - mas viola o contrato do `pg` (callback sempre depois do retorno de `query`) e pode reordenar efeitos no código do knex e do usuário.

## Itens em aberto

Decisões marcadas como **[Sugestão]**. Todas foram adotadas como padrão na implementação (o usuário pediu para avançar com o plano). Se alguma for trocada depois, atualize esta lista e o código:

1. `client` e `connection` em `createKnex(config)` geram `TypeError` (§1).
2. Não passar `version` por padrão, para manter `select version();` nos dois caminhos (§1).
3. `canCancelQuery = false` e `_stream` com `0A000` (§2).
4. Plano B para obter `Client_PG` se o knex adotar `exports` (§2).
5. **`m.session()` / `MirageSession`** com `Session` própria e `fields` com OID vindo do `mirage-pgwire` (§3). Exige mudança em Rust no `mirage-node` e tornar público o mapa de OIDs do `mirage-pgwire`.
6. Callback com `setImmediate` (§4).
7. Conversão de parâmetros igual ao `prepareValue` do `pg`, com `Buffer` dando `0A000` (§4).
8. Erros sem SQLSTATE viram `XX000` (§4).
9. `rowMode: 'array'` com `0A000` (§4).
10. Empacotamento: loader em `lib/binding.js`, `index.js`/`index.d.ts` escritos à mão, knex como `peerDependency` opcional (§5).
11. Suíte compartilhada com dois arquivos de entrada (§6).

Fora destas decisões:

- `connection.database` e `application_name` no `createKnex`, aplicados à `MirageSession` (`current_database()`), como o startup do protocolo faz. Hoje a sessão usa o padrão `mirage`.
- Expor no binding todos os resultados de um script com vários comandos, para igualar o `pg`.

## Situação da implementação

| Item | Onde ficou |
|---|---|
| 1. `TypeError` para `client`/`connection` | `lib/index.js` (`createKnex`), testado em `knex-memoria.test.mjs` |
| 2. Sem `version` | `criarClienteKnex` não passa `version`; o `select version();` roda nos dois caminhos |
| 3. `canCancelQuery` falso; `_stream` com `0A000` | `lib/knex.js`, `MirageKnexClient` |
| 4. Plano B | `knex-contrato.test.mjs` (`knexFabrica({client:'pg'}).client.constructor`) |
| 5. `m.session()` | `MirageSession` no binding, OIDs vindos de `mirage-pgwire::type_oid` |
| 6. Callback com `setImmediate` | `lib/knex.js` (`query`); a medição contra `process.nextTick` ficou para depois |
| 7. Parâmetros como texto; `Buffer`/`Date`/arrays dão `0A000` | `prepararValor` em `lib/knex.js` |
| 8. Erro sem SQLSTATE vira `XX000` | `erroDoBinding` em `lib/knex.js` |
| 9. `rowMode: 'array'` com `0A000` | `_executar` em `lib/knex.js` |
| 10. Empacotamento | `lib/binding.js` gerado; `lib/index.js` escrito à mão; knex é `peerDependency` opcional |
| 11. Suíte compartilhada | `lib/test/knex-suite.mjs`, usada por `wire/knex.test.mjs` e `knex-memoria.test.mjs` |

