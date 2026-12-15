# Plano do knex em memória

Plano de etapas que leva o mirage do knex pelo protocolo (`listen()` + `pg`) a `m.createKnex()`, um knex ligado ao banco em memória sem socket, sem porta e sem o pacote `pg`.

Convenção:

- **[Decidido]**: decidido no [ADR 0003](adr/0003-driver-em-memoria-para-knex.md). O número indica a decisão (§1 a §6).
- **[Sugestão]**: proposta ainda não aprovada pelo usuário (lista em "Itens em aberto" do ADR 0003). Se mudar na implementação, registre no ADR.

## 1. Objetivo

O caminho em memória está pronto quando este fluxo roda em `npm test` (sem `listen()`, sem `pg` carregado no processo):

1. `const m = new Mirage(); m.query('create schema teste_1; create schema teste_2');`
2. `const knex = m.createKnex({ searchPath: ['teste_1'] });`
   - O knex manda `select version();` e `set search_path to "teste_1"` pelo shim.
3. `knex.schema.createTable('contas', t => { t.increments('id'); t.string('nome', 20); t.boolean('ativo'); t.bigInteger('saldo') })`.
4. `knex('contas').insert([...])` com 2 linhas resolve com `rowCount === 2` e `command === 'INSERT'`.
5. `knex('contas').where({ ativo: true }).select('id', 'nome')` devolve as linhas (não o objeto de resposta).
6. `where('id', '>', 0).orderBy('id', 'desc').limit(1).offset(1)` devolve o id 1.
7. `saldo` (`int8`) volta como string.
8. Tabela inexistente rejeita com `err.code === '42P01'`; `'abc'` em coluna `int4` rejeita com `22P02`.
9. Uma segunda instância, `m.createKnex({ searchPath: ['teste_2'] })`, não enxerga `teste_1.contas` sem qualificar o schema.
10. `m.query('select id from teste_1.contas')` vê os dados gravados pelo knex. (`count(*)` ainda dá `0A000` no motor.)
11. `await knex.destroy()` encerra tudo, e o processo termina sem handles abertos.

A mesma suíte roda também pelo protocolo (`npm run test:wire`), com o mesmo resultado.

## 2. Estrutura e dependências

| Onde | Muda o quê |
|---|---|
| `mirage-pgwire` | Torna público o mapa `DataType`→OID (`valores::pg_type`), ou expõe uma função `oid_of(DataType) -> (u32, i16)`. **[Sugestão §3]** |
| `mirage-node` (Rust) | Classe napi `MirageSession` e método `Mirage.session()`. **[Sugestão §3]** |
| `mirage-node` (JS) | `lib/knex.js` (shim + subclasse), `lib/index.js` e `lib/index.d.ts` escritos à mão, loader do napi em `lib/binding.js`. **[Sugestão §5]** |
| `package.json` do `mirage-node` | `knex` em `peerDependencies` (opcional) e em `devDependencies` com versão exata; `files` ampliado; `--js`/`--dts` no `build`. |
| `mirage-core`, `mirage-sql` | Nada. Transações e `RETURNING` continuam `0A000`. |

**Regras do projeto:**
- Nenhuma dependência Rust nova. Se aparecer alguma, ela vai em `[workspace.dependencies]` na raiz, com `dep.workspace = true` no crate.
- Dependências Node ficam no `package.json` de `crates/mirage-node`.
- O shim não importa `pg`.

## 3. Etapas

Cada etapa é um commit (Conventional Commits em inglês) e só começa quando as dependências dela passam no aceite. As etapas 1 e 3 podem andar em paralelo.

### Etapa 1: sessão própria no binding

- **Objetivo:** cada conexão em memória com a sua `Session`, como no protocolo. **[Sugestão §3]**
- **Entregáveis:**
  - `Mirage.session()` devolve `MirageSession`, que guarda o `Arc<Mutex<Database>>` da instância e uma `Session` nova.
  - `MirageSession.query(sql, params?)` com a mesma semântica de `Mirage.query`. O código comum é extraído para uma função usada pelas duas classes.
  - `fields` de `MirageSession.query` ganha `dataTypeID` e `dataTypeSize`, vindos do mapa do `mirage-pgwire`, que passa a ser público. `Mirage.query` não muda.
  - Commit sugerido: `feat(node): add MirageSession with its own session state`.
- **Aceite:**
  - `cargo clippy -p mirage-node -p mirage-pgwire --all-targets -- -D warnings` e `cargo test --workspace` passam.
  - `cd crates/mirage-node && npm run build && npm test` passa, com `lib/test/sessao-propria.test.mjs` cobrindo:
    - duas sessões com `set search_path` diferentes não enxergam as tabelas uma da outra sem qualificar o schema;
    - `set search_path` numa sessão não muda o `m.query`;
    - escrita por uma sessão é vista por `m.query` e pela outra sessão;
    - `dataTypeID` é `23`, `20`, `701`, `25` e `16` para `int4`, `int8`, `float8`, `text` e `bool`;
    - erro com `code` SQLSTATE, como em `m.query`.
- **Depende de:** nada.

### Etapa 2: shim do `pg` testado isoladamente

- **Objetivo:** um `Client` com a interface do `pg` que o knex usa, sem o knex no teste. **[Decidido §4, com detalhes em Sugestão]**
- **Entregáveis:**
  - `lib/knex.js` exporta `criarDriver(mirage)` (nome interno), que devolve `{ Client }`. Ele ainda não exporta `createKnex`.
  - `Client`:
    - estende `EventEmitter`;
    - `connect(cb?)` cria `mirage.session()`;
    - `end(cb?)` emite `'end'` e pode ser chamado de novo sem efeito;
    - `processID` vem de um contador.
  - `query`:
    - assinaturas `(text)`, `(text, values)`, `(text, cb)`, `(text, values, cb)`, `(config)` e `(config, cb)`;
    - sem `cb`, devolve uma Promise;
    - entrega sempre assíncrona, com `setImmediate`. **[Sugestão]**
  - Conversão de parâmetros como o `prepareValue` do `pg` (tabela do ADR §4). `Buffer` e `TypedArray` dão `0A000`.
  - Resultado: `command`, `rowCount` e `oid` pela regex do `pg`; `rows`; `fields` no formato do `pg`.
  - Erros:
    - `Error` com `code`, `message` e `severity: 'ERROR'`;
    - `code` que não é SQLSTATE vira `XX000`;
    - consulta após `end()` dá `Client was closed and is not queryable`.
  - Sem suporte, com erro `0A000`: objeto com `submit`, `rowMode: 'array'` e `types`. `name` é ignorado.
  - Commit sugerido: `feat(node): add in-memory pg driver shim for knex`.
- **Aceite:** `cd crates/mirage-node && npm test`, com `lib/test/driver-memoria.test.mjs` (sem importar `knex` nem `pg`) cobrindo:
  - `create table` dá `command: 'CREATE'` e `rowCount: null`;
  - `insert` de 2 linhas dá `command: 'INSERT'`, `rowCount: 2` e `oid: 0`;
  - `select` dá `command: 'SELECT'`, `rowCount` igual a `rows.length` e `fields[0].dataTypeID`;
  - `query('')` dá `command: null`;
  - `select id from t where id = $1` com `[1]`, `['1']`, `[1n]` e `[null]`, e `where ativo = $1` com `[true]`. `insert` com `[undefined]` grava NULL;
  - `'abc'` em `int4` dá `22P02`, e `1.5` em `int4` também dá `22P02` (e não `42804`, como hoje em `m.query`);
  - uma variável marcada logo depois da chamada de `query` já está marcada quando o callback roda: a entrega nunca é síncrona;
  - assinaturas com e sem `cb` e com Promise;
  - dois `Client` com `search_path` diferentes ficam isolados;
  - `end()` duas vezes; consulta após `end()`;
  - `submit`, `rowMode` e `Buffer` dão `0A000`.
- **Depende de:** etapa 1.

### Etapa 3: entrada JS escrita à mão

- **Objetivo:** abrir espaço para código JS no pacote sem que o `npm run build` o apague. Nada muda no comportamento. **[Sugestão §5]**
- **Entregáveis:**
  - `build` e `build:debug` com `--js binding.js --dts binding.d.ts`.
  - `lib/index.js` escrito à mão reexporta o que `lib/binding.js` exporta. `lib/index.d.ts` faz o mesmo com os tipos.
  - `files` do `package.json` inclui `lib/binding.js` e `lib/binding.d.ts`.
  - `lib/binding.js` e `lib/binding.d.ts` gerados ficam versionados, como os `lib/index.*` gerados são hoje.
  - Commit sugerido: `build(node): generate napi loader as lib/binding.js`.
- **Aceite:**
  - `cd crates/mirage-node && npm run build && git status --short lib/index.js lib/index.d.ts` não mostra mudança nos dois arquivos.
  - `npm test` e `npm run test:wire` passam sem mudar os testes, que continuam importando `../index.js`.
- **Depende de:** nada.

### Etapa 4: subclasse do cliente do knex e `m.createKnex()`

- **Objetivo:** a API pedida. **[Decidido §1, §2]**
- **Entregáveis:**
  - Em `lib/knex.js`:
    - `require('knex')` e `require('knex/lib/dialects/postgres')` sob demanda;
    - `MirageKnexClient extends Client_PG`, com `_driver()` devolvendo o shim da instância;
    - `canCancelQuery = false` e `_stream` com `0A000`. **[Sugestão]**
  - `Mirage.prototype.createKnex(config?)` em `lib/index.js`:
    - chama `knex({ ...config, client: MirageKnexClient, connection: {} })`;
    - `client` ou `connection` em `config` dão `TypeError`. **[Sugestão]**
  - Tipo em `lib/index.d.ts`: `createKnex(config?: Omit<Knex.Config, 'client' | 'connection'>): Knex`.
  - `package.json`:
    - `peerDependencies: { "knex": ">=3.3.0 <4" }`;
    - `peerDependenciesMeta.knex.optional: true`;
    - `lib/knex.js` em `files`.
  - Commit sugerido: `feat(node): add Mirage.createKnex backed by the in-memory driver`.
- **Aceite:** `cd crates/mirage-node && npm test`, com `lib/test/knex-memoria.test.mjs` cobrindo:
  - fluxo da seção 1, itens 1 a 8, 10 e 11;
  - `knex.client.driver.Client` é o do shim;
  - `knex.client.canCancelQuery === false`;
  - consumir `knex.raw('select 1').stream()` emite erro com `code === '0A000'`;
  - `createKnex({ client: 'pg' })` lança `TypeError`;
  - **sem `pg` no processo:** no fim do arquivo, `createRequire(import.meta.url).cache` não tem caminho com `/node_modules/pg/`. O `node --test` roda cada arquivo em um processo próprio, então o teste vale para este arquivo.
  - `require('../index.js')` sozinho não carrega o knex: confere-se `require.cache` antes do primeiro `createKnex`.
- **Depende de:** etapas 2 e 3.

### Etapa 5: suíte de paridade (wire e memória)

- **Objetivo:** o mesmo conteúdo de teste nos dois caminhos, com o mesmo resultado. **[Sugestão §6]**
- **Entregáveis:**
  - `lib/test/knex-suite.mjs` (não casa com `*.test.mjs`) exporta `registrarSuiteKnex(nome, { criar, destruir })`. O corpo vem do `lib/test/wire/knex.test.mjs` atual.
  - Casos que a suíte acrescenta:
    - schema por teste: duas instâncias com `searchPath` diferentes;
    - `knex.raw('select 1 as n')` com `command === 'SELECT'` e `rowCount === 1`;
    - `insert` sem `returning` com `rowCount`;
    - `'abc'` em `int4` dá `22P02`.
  - Limites do motor, com o mesmo erro nos dois caminhos:
    - `knex.transaction(...)` rejeita com `0A000`;
    - `insert(...).returning('id')` rejeita com `0A000`.
  - `lib/test/wire/knex.test.mjs` só monta a fábrica pelo protocolo (`listen({ port: 0 })` + `client: 'pg'`) e chama a suíte.
  - `lib/test/knex-memoria.test.mjs` só monta a fábrica com `createKnex` e chama a suíte. Os testes exclusivos do caminho em memória (etapa 4) vão para `lib/test/knex-memoria-extra.test.mjs`.
  - As divergências registradas no ADR 0003 ficam fora da suíte, ou com `if (caminho === 'memoria')` e um comentário que aponta o ADR.
  - Medição: tempo da suíte nos dois caminhos, anotado no commit. Também anotar se `setImmediate` pesa em relação a `process.nextTick`.
  - Commit sugerido: `test(node): run the knex suite over wire and in memory`.
- **Aceite:**
  - `cd crates/mirage-node && npm test && npm run test:wire` passam.
  - `! grep -qE '^\s*test\(' lib/test/wire/knex.test.mjs lib/test/knex-memoria.test.mjs` termina com status 0: todo teste está na suíte.
  - A saída do `node --test` lista os mesmos nomes de teste nos dois caminhos. O nome do caminho vai só no `describe`.
- **Depende de:** etapa 4.

### Etapa 6: proteção contra mudanças internas do knex

- **Objetivo:** perceber cedo quando uma versão do knex quebrar o caminho em memória. **[Sugestão]**
- **Entregáveis:**
  - `devDependencies.knex` com versão exata (`"3.3.0"`, sem `^`). O `package-lock.json` acompanha. Atualizar o knex vira tarefa explícita, como o `pgwire` no ADR 0002.
  - `lib/test/knex-contrato.test.mjs` confere o que o caminho em memória usa do knex:
    - `require('knex/lib/dialects/postgres')` resolve e é uma classe;
    - o protótipo tem `_driver`, `_acquireOnlyConnection`, `acquireRawConnection`, `_query`, `processResponse`, `_stream` e `setSchemaSearchPath`;
    - `driverName === 'pg'`;
    - `knexFabrica({ client: 'pg' }).client.constructor` é a mesma classe (base do plano B do ADR §2);
    - o `version` do `package.json` do knex instalado satisfaz o `peerDependencies`.
  - CI: job `knex-latest` (agendado semanal e manual), que faz `npm install knex@3 --no-save` e roda `npm test`. A falha não bloqueia PR, mas abre o assunto.
  - Commit sugerido: `test(node): pin knex and check the internals createKnex relies on`.
- **Aceite:**
  - `cd crates/mirage-node && npm test` passa.
  - Trocar `_driver` por outro nome numa cópia local do knex (teste manual) faz `knex-contrato.test.mjs` falhar com uma mensagem que cita o método.
- **Depende de:** etapa 4.

### Etapa 7: documentação de uso

- **Objetivo:** quem usa o pacote sabe escolher entre `createKnex()` e `listen()`.
- **Entregáveis:**
  - `crates/mirage-node/README.md` (novo) com:
    - instalação;
    - `m.query`, `m.session()`, `m.createKnex()` e `m.listen()`;
    - exemplo de schema por teste com `searchPath`;
    - teardown com `knex.destroy()`;
    - quando usar o protocolo (outros drivers, `psql`, teste de compatibilidade);
    - tabela de limitações e divergências do ADR 0003.
  - ADR 0003 com o status atualizado e as sugestões aprovadas ou trocadas. Este plano com o status de cada etapa.
  - Commit sugerido: `docs(node): document createKnex and the in-memory driver`.
- **Aceite:**
  - Os exemplos do README são cópias de trechos que existem em `lib/test/knex-memoria.test.mjs`; o PR aponta de onde cada um veio.
  - `cd crates/mirage-node && npm test && npm run test:wire` continuam passando.
- **Depende de:** etapa 5.

### CI

- O job `node` (`npm test`) passa a cobrir o shim, o `createKnex` e a suíte em memória.
- O job `wire` (`npm run test:wire`) continua obrigatório: é ele que exercita o protocolo com o `pg` real.
- O job `knex-latest` (etapa 6) é informativo.

## 4. Riscos

### Dependência de internos do knex

- **O risco:**
  - `knex/lib/dialects/postgres` não é API pública, e `_driver` é um método "privado";
  - o shim também depende do que o dialeto lê de `resp` (`command`, `rows`, `rowCount`) e de como abre e fecha conexões (`new Client`, `connect()`, `end(cb)`, `on('error'/'end')`).
- **O que pode quebrar:**
  - o knex adotar `exports` no `package.json`, o que bloqueia o caminho interno;
  - renomear `_driver`;
  - mudar o `processResponse`;
  - passar a usar `pg.Pool` ou `pg.types` no dialeto.
- **Detecção:**
  - versão exata do knex em `devDependencies`, com atualização explícita;
  - `knex-contrato.test.mjs` (etapa 6), que falha com nome de método em vez de um erro obscuro;
  - job `knex-latest`, que roda a suíte com o knex 3.x mais novo;
  - `peerDependencies` com faixa fechada (`<4`), para que o npm avise quem instalar o knex 4.
- **Mitigação:**
  - o contato fica em `lib/knex.js`;
  - o plano B (`client.constructor`, ADR §2) dispensa o caminho interno;
  - o caminho pelo protocolo não depende de nenhum interno e continua disponível.

### Divergência entre o caminho em memória e o protocolo

- **O risco:** o shim é um segundo "driver" com regras próprias, e o resultado pode diferir do `pg`. Exemplos:
  - conversão de parâmetros;
  - `command`/`rowCount`;
  - tipos no JS;
  - momento do callback;
  - campos do erro.
  - Um teste pode passar em memória e falhar contra o Postgres real, ou o contrário.
- **Pontos já conhecidos:** a tabela "Divergências registradas" do ADR 0003. Os pontos que já seriam divergência sem cuidado:
  - `command` com a tag inteira;
  - `rowCount` 0 em INSERT;
  - `1.5` em `int4` dando `42804`;
  - `undefined`/`BigInt` sem SQLSTATE;
  - sessão única.
  - Etapas 1 e 2 tratam todos eles.
- **Mitigação:**
  - parâmetros como texto, iguais ao `pg`, para usar o mesmo `coerce_to` do protocolo;
  - regex do `pg` para a tag;
  - `fields` com o mapa de OIDs do servidor;
  - sessão por conexão;
  - suíte de paridade (etapa 5).
- **O que o caminho em memória não testa:** OID no `RowDescription`, formato texto dos valores (`float8`, `bool`), ordem Parse/Bind/Describe/Execute/Sync, estado de erro até o Sync. Só a suíte de wire e os testes Rust do `mirage-pgwire` pegam isso.

### Manter as duas suítes sincronizadas

- **O risco:** alguém acrescenta um teste só no caminho em memória, que é o mais rápido, e a paridade se perde sem ninguém notar.
- **Mitigação:**
  - todo teste de knex fica em `lib/test/knex-suite.mjs`;
  - os arquivos de entrada não declaram testes, e a regra é checada por `grep` no aceite da etapa 5 (pode virar passo de CI);
  - teste exclusivo de um caminho fica em arquivo com sufixo explícito (`knex-memoria-extra`) e testa só o que é do caminho (shim, `createKnex`, ausência do `pg`);
  - divergência aceita vira linha no ADR 0003 antes de virar `if` na suíte.

### Outros

- **Protótipo da classe napi:** o `createKnex` é posto em `Mirage.prototype` por JS. Foi conferido que funciona no binding atual. Se uma versão do napi-rs congelar o protótipo, a saída é a alternativa 5 do ADR (função separada).
- **Tipos TypeScript:** `lib/index.d.ts` importa tipos de `knex`. Quem usa TypeScript sem o knex instalado e com `skipLibCheck: false` vê erro de tipo. Se for problema, mover `createKnex` para uma declaração separada.
- **Bloqueio do event loop:** a execução é síncrona. Uma consulta pesada trava o processo inteiro, inclusive um `listen()` no mesmo processo. Para testes isso é aceitável, como no binding atual.
- **`setImmediate` e desempenho:** cada consulta cede o event loop uma vez. Medir na etapa 5. Se pesar, trocar por `process.nextTick` e registrar no ADR.

## 5. Fora deste plano

- Transações (`BEGIN`/`COMMIT`/`ROLLBACK`/`SAVEPOINT`) e `INSERT ... RETURNING`. São do motor (ADR 0001 §5, ADR 0002, decisão confirmada 1) e dão `0A000` nos dois caminhos.
- `pg.Pool`, `pg.types`, `pg-query-stream`, `pg-cursor`, `rowMode: 'array'` e `LISTEN`/`NOTIFY` no shim.
- Adaptadores para outros clientes (TypeORM, Sequelize, Prisma, Drizzle). O shim pode crescer para um substituto do `pg` mais tarde (ADR 0003, alternativa 2).
- `connectionPool` (pool externo do usuário) com `createKnex`.
- `connection.database` e `application_name` aplicados à sessão (item em aberto do ADR 0003).

## Status

| Etapa | Situação | Commit |
|---|---|---|
| 1. `m.session()` | concluída | `b5da3eb` |
| 2. Shim `lib/knex.js` | concluída | `f080c5d` |
| 3. Empacotamento (`binding.js`) | concluída | `5e0ca46` |
| 4. `createKnex` | concluída | `ee86566` |
| 5. Suíte compartilhada | concluída | `ecb774e` |
| 6. Versão fixa e contrato | concluída | `75cdec5` |
| 7. Documentação | concluída | ver o commit de docs |

Pendências conhecidas, fora das etapas: medir `setImmediate` contra `process.nextTick`; `connection.database` e `application_name` no `createKnex` (ver ADR 0003, "Fora destas decisões").

