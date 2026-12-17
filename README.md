# mirage

Banco de dados em memória que imita o PostgreSQL, feito para testes automatizados. Você conecta com o `knex` (ou com o `pg`) como faria num Postgres de verdade, sem instalar nem subir nada.

Escrito em Rust, com um binding para Node.js (napi-rs). O objetivo é ser rápido para criar e descartar bancos de teste, e fiel ao PostgreSQL no subconjunto que implementa.

> **Status:** em desenvolvimento. Publicado no npm como [`@ecsbjunior/mirage`](https://www.npmjs.com/package/@ecsbjunior/mirage) (só Linux x64); os crates Rust não são publicados. Implementa um subconjunto do PostgreSQL. O que não existe é recusado com SQLSTATE, mas há divergências silenciosas conhecidas (ver [Limitações](#limitações)). Não substitui um Postgres real para validar comportamento em produção.

## Por que existe

Para testes que dependem de banco, as opções comuns são:

- **Postgres real** (Docker ou serviço compartilhado): fiel, mas precisa de infraestrutura para subir e para isolar os testes.
- **pg-mem**: implementação em JavaScript, mais lenta que o mirage nos cenários medidos.
- **PGlite**: Postgres compilado para WASM. Não foi medido aqui.

O mirage fica entre essas opções. A fidelidade é conferida caso a caso contra o PostgreSQL 17 (ver [Testes](#testes)). O benchmark em `crates/mirage-node/bench/` compara o mirage com o pg-mem; os números e as condições ficam no relatório que ele gera.

## Como funciona

```
  seu código / testes
        │
   knex / pg / Rust
        │
┌───────┴────────────────────────────────────┐
│ mirage-node   (binding Node, napi-rs)      │  createKnex, query, session, listen
│ mirage-pgwire (protocolo PostgreSQL)       │  servidor TCP opcional
├────────────────────────────────────────────┤
│ mirage-sql    (parser SQL → plano)         │  dialeto PostgreSQL via sqlparser
├────────────────────────────────────────────┤
│ mirage-core   (catálogo, dados, executor)  │  tipos, índices, transações por cópia
└────────────────────────────────────────────┘
```

- **`mirage-core`**: tipos de valor, catálogo, armazenamento em memória e executor. Não depende de SQL textual, de rede nem de Node.
- **`mirage-sql`**: lê o SQL (dialeto PostgreSQL) e traduz para o plano do `mirage-core`.
- **`mirage-pgwire`**: servidor no protocolo de rede do PostgreSQL. Cada conexão recebe uma sessão própria sobre o mesmo banco.
- **`mirage-node`**: o binding para Node.js. Expõe `query`, `session`, `createKnex` e `listen`.

As decisões de arquitetura estão em [`docs/adr/`](docs/adr/):

- [0001 — Escopo e arquitetura inicial](docs/adr/0001-escopo-e-arquitetura-inicial.md)
- [0002 — Servidor com o protocolo do PostgreSQL](docs/adr/0002-servidor-pgwire.md)
- [0003 — Driver em memória para o knex](docs/adr/0003-driver-em-memoria-para-knex.md)
- [0004 — Transações por cópia do banco](docs/adr/0004-transacoes-por-copia.md)

## Pré-requisitos

- **Rust** 1.88 ou superior (o código usa `let` em cadeias da edição 2024).
- **Node.js**: o desenvolvimento e os testes foram feitos com Node 26. Versões anteriores não foram testadas.
- **Plataforma**: testado só em Linux x86-64 (`x86_64-unknown-linux-gnu`), que é o único alvo declarado.

## Uso com Node.js

```sh
npm install @ecsbjunior/mirage
npm install knex                            # só para createKnex
```

Requer Linux x64 (o pacote declara `os` e `cpu`, então a instalação falha em outras plataformas). Para desenvolver o próprio mirage, veja [Testes](#testes).

Quatro formas de uso:

| Chamada | O que devolve | Quando usar |
|---|---|---|
| `m.query(sql, params?)` | Resultado direto, sem socket | Montar o schema e checar dados no teste |
| `m.session()` | Sessão própria, com `search_path` e `SET` isolados | Dois "usuários" ou dois schemas |
| `m.createKnex(config?)` | Um `knex` ligado ao banco, em memória | Código de aplicação que já usa knex |
| `await m.listen({ port? })` | Servidor no protocolo PostgreSQL | Outros drivers, `psql`, teste de compatibilidade |

Exemplo (ESM, em um arquivo `.mjs`):

```js
import { Mirage } from '@ecsbjunior/mirage';

const m = new Mirage();
const knex = m.createKnex();

await knex.schema.createTable('usuarios', (t) => {
  t.integer('id').primary();
  t.text('nome');
});
await knex('usuarios').insert({ id: 1, nome: 'Ana' });
console.log(await knex('usuarios').where('id', 1)); // [ { id: 1, nome: 'Ana' } ]

await knex.destroy();
```

Um schema por teste, com `searchPath`:

```js
const a = m.createKnex({ searchPath: ['suite_a'] });
await a.raw('create schema suite_a');
```

Detalhes da API, incluindo `conversores` (conversão de tipos por OID), estão em [`crates/mirage-node/README.md`](crates/mirage-node/README.md).

## Uso em Rust

Os crates são internos ao workspace (`publish = false`). Para usar o executor diretamente, dependa de `mirage-core` e `mirage-sql` por caminho:

```rust
use mirage_core::{Database, Session};
use mirage_sql::execute;

fn main() -> mirage_core::Result<()> {
    let mut db = Database::new();
    let mut session = Session::new();
    execute(&mut db, &mut session, "create table t (id int4 primary key)")?;
    Ok(())
}
```

## O que já funciona

Um recorte para o uso típico em testes de aplicação:

- **DDL**: `CREATE TABLE`, `CREATE SCHEMA`, `CREATE INDEX` (colunas simples, `UNIQUE`, índice parcial com `WHERE`), `ALTER TABLE ADD COLUMN`, `DROP COLUMN`, `DROP TABLE`, `DROP SCHEMA`, `DROP INDEX`, `ADD CONSTRAINT` (`UNIQUE` e `FOREIGN KEY`). Chaves estrangeiras com `ON DELETE` (`NO ACTION`, `RESTRICT`, `CASCADE`, `SET NULL`).
- **DML**: `INSERT` (com `ON CONFLICT`), `UPDATE` (inclusive `UPDATE ... FROM` com uma fonte), `DELETE`, `RETURNING`.
- **Consultas**: `WHERE`, `ORDER BY`, `LIMIT`/`OFFSET`, `JOIN` (`INNER`, `LEFT` e `CROSS`), `GROUP BY` e `HAVING`, `DISTINCT`, subconsultas no `FROM`, `UNION ALL` dentro de subconsulta no `FROM`, `IN (SELECT ...)` não correlacionado, `IN (lista)`, `BETWEEN`, `CASE WHEN`, `COALESCE`, `LIKE`/`ILIKE`, agregados `count`, `sum`, `min` e `max` (`sum` de `bigint` devolve `numeric` inteiro, como texto).
- **Tipos**: `int2`, `int4`, `int8`, `double precision` (`float8`), `text`, `varchar(n)`, `boolean`, `uuid`, `serial`, `timestamp`, `timestamptz` e `jsonb`.
- **Operadores**: comparações, `AND`, `OR`, `NOT`, `IS NULL` e `+`, `-` (inclusive unário).
- **Funções**: `now()`, `current_timestamp`, `current_schema()`, `date_part`, `date_trunc`, `set_config`, casts `::tipo` e `CAST`.
- **Catálogo**: `information_schema.tables` e `information_schema.columns`, somente leitura.
- **Transações**: `BEGIN`, `COMMIT`, `ROLLBACK`, com `knex.transaction(...)`. Cada transação trabalha sobre uma cópia do banco (ver [ADR 0004](docs/adr/0004-transacoes-por-copia.md)).
- **Parâmetros**: `$1, $2, ...` no SQL e no protocolo.
- **Fuso**: `SET TimeZone`, `SET TIME ZONE` e `set_config('TimeZone', ...)` valem para `date_part` e `date_trunc`.

## Limitações

O mirage recusa com erro, com SQLSTATE, a maior parte do que não implementa. Os casos completos e seus códigos estão na tabela em [`crates/mirage-node/README.md`](crates/mirage-node/README.md#limitações). Os mais relevantes para quem chega:

**Recusados com `0A000` (feature not supported):**
- Tipos `numeric`/`decimal` como coluna (só existe como resultado de `sum(bigint)`), `json`, `real` e `double` sem `precision`, `interval`, `date` e `time`.
- Operadores `*`, `/` e `||`, e operadores de `jsonb` (`->`, `@>`).
- `PRIMARY KEY` composta.
- `EXISTS`, `count(DISTINCT ...)`.
- `UNION` sem `ALL`, e `UNION` no topo da consulta (só `UNION ALL` dentro de subconsulta no `FROM`).
- `SAVEPOINT`, níveis de isolamento, `RIGHT`/`FULL JOIN`, `LATERAL`, `WITH` (CTE).
- `RENAME` e `ALTER COLUMN`.

**Recusados com outro SQLSTATE:**
- `gen_random_uuid()` dá `42883`. Gere o uuid na aplicação (por exemplo, com `uuid` ou `uuidv7`).

**Divergências silenciosas (o mirage aceita, e o resultado ou o efeito difere do PostgreSQL):**
- **`FOR UPDATE` não trava linhas.** É aceito, mas não bloqueia outra transação. Em conflito, quem comita por último recebe `40001`.
- **Conflito de transação é mais amplo.** O `COMMIT` falha com `40001` se outra sessão escreveu *qualquer coisa* desde o `BEGIN`, mesmo em outra tabela. Isso importa se vários testes compartilham uma instância `Mirage` em paralelo.
- **Fuso de `timestamptz`.** O texto de `timestamptz` sai sempre em UTC. Entrada sem offset também é lida em UTC. O fuso da sessão só afeta `date_part` e `date_trunc`.
- **`SET search_path` dentro de transação** não é desfeito pelo `ROLLBACK`.
- **Coluna duplicada em subconsulta derivada** não dá `42702`.
- **`UPDATE ... FROM`** com mais de uma linha casando usa a primeira linha, sem erro.

**Fora de escopo por ora:**
- **Sem persistência.** Os dados existem só enquanto o processo vive.
- **Índices não únicos** são catalogados, mas não aceleram consultas. A chave primária tem índice hash.

## Testes

Antes de um commit, rode:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd crates/mirage-node
npm install                                 # na primeira vez, para ter o @napi-rs/cli
npm run build                               # compila o binding
npm test                                    # suíte knex em memória
npm run test:wire                           # mesma suíte pelo protocolo, com o driver pg
```

### Corpus e fidelidade com o PostgreSQL

Os casos de SQL ficam em `corpus/cases/*.slt`, com formato inspirado no sqllogictest (com diretivas próprias). O corpus roda em três caminhos: `cargo test` (direto no núcleo), protocolo (`crates/mirage-pgwire/tests/corpus_protocolo.rs`) e Node (`lib/test/corpus.test.mjs`).

Para conferir os casos contra um PostgreSQL 17 de verdade:

```sh
MIRAGE_PG_URL=postgres://usuario:senha@localhost:5432/mirage_fidelity \
  cargo test -p mirage-sql --test fidelidade
```

Sem `MIRAGE_PG_URL`, o teste é pulado. Use um banco dedicado: o teste apaga tabelas com os nomes usados no corpus (listados em `# limpar:`) e as deixa até a próxima execução. Registros com `# skip: postgres` são recusas próprias do mirage e não são conferidos.

### Adicionando um caso ao corpus

Um arquivo `.slt` é uma sequência de registros separados por linha em branco:

```
statement ok
CREATE TABLE t (id int4 PRIMARY KEY);

statement error 23505
INSERT INTO t VALUES (1), (1);

query I
SELECT count(*) FROM t
----
0
```

- `statement ok` / `statement error <SQLSTATE>` para comandos; `query <tipos>` seguido de `----` e do resultado esperado.
- Diretivas no cabeçalho: `# transacao-propria` (o arquivo faz `BEGIN`/`ROLLBACK` por conta própria), `# limpar: t1, t2` (tabelas apagadas antes do arquivo rodar), `# skip: postgres` (não conferir no PostgreSQL).
- Escreva o resultado esperado conferindo no PostgreSQL 17 antes de commitar. Uma divergência aparece como `arquivo.slt:linha`.

## Benchmark

```sh
cd crates/mirage-node
npm run bench                               # build de release, portão de equivalência, medições e relatório
npm run bench -- --rapido                   # só valida o fluxo, com poucas rodadas: não é número final
```

O benchmark compara o mirage com o pg-mem no caminho knex em processo. Não roda em `npm test` e o resultado depende da máquina e da carga. O relatório sai em `crates/mirage-node/bench/resultados/` (ignorado pelo git) com máquina, versões, tempos, GC e memória. A execução completa demorou cerca de 8 minutos na última medição; o padrão grava `bench/resultados/ultimo.md`, então use `--saida` para não sobrescrever um relatório anterior. O plano está em [`docs/PLANO-BENCH.md`](docs/PLANO-BENCH.md).

## Estrutura do repositório

```
crates/
  mirage-core/    núcleo: catálogo, dados, executor
  mirage-sql/     parser SQL e tradução para o plano
  mirage-pgwire/  servidor do protocolo PostgreSQL
  mirage-node/    binding Node.js, testes e benchmark
corpus/cases/     casos de SQL (fidelidade com o PostgreSQL)
docs/             planos por funcionalidade, roadmap e ADRs
```

Planos de funcionalidades: [`docs/`](docs/). Roadmap: [`docs/ROADMAP-MIRAGE.md`](docs/ROADMAP-MIRAGE.md).

## Contribuindo

- Commits seguem [Conventional Commits](https://www.conventionalcommits.org/) em inglês: `feat(core): ...`, `fix(sql): ...`, `docs: ...`.
- Toda funcionalidade de SQL ganha caso no corpus e, quando possível, conferência contra o PostgreSQL 17.
- Rode o bloco de [Testes](#testes) antes de cada commit.
- Dependências novas entram no `Cargo.toml` raiz do workspace.

## Licença

O `Cargo.toml` do workspace declara MIT, mas o arquivo `LICENSE` ainda não foi adicionado ao repositório.
