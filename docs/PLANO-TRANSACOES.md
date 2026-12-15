# Plano: transações (item 4 do roadmap)

Status: etapas 1 a 4 implementadas e verificadas; etapa 5 (documentação e ADR) em andamento.

## 1. Objetivo

`BEGIN`, `COMMIT`, `ROLLBACK` (e as formas `START TRANSACTION`, `END`, `ABORT`) funcionam para:
- SQL direto em uma sessão;
- o protocolo (cada conexão tem sua sessão);
- o `knex.transaction(...)`, que usa uma conexão do pool só para a transação.

Critérios:
- Escritas feitas dentro da transação são invisíveis para outras sessões até o `COMMIT`.
- `ROLLBACK` desfaz tudo, inclusive `CREATE TABLE`.
- Erro dentro da transação aborta a transação: os comandos seguintes dão `25P02` até `ROLLBACK`; um `COMMIT` nesse estado devolve a tag `ROLLBACK`, como no Postgres.
- Dois commits concorrentes não se perdem em silêncio.

## 2. Decisões

**T1. Isolamento por cópia do banco.**
- `BEGIN` clona o `Database` e guarda a cópia na `Session` (`Session.tx`), com a versão do banco no momento do `BEGIN`.
- Dentro da transação, todo comando roda sobre a cópia. Assim a sessão enxerga as próprias escritas, e não enxerga as escritas concorrentes (snapshot).
- Alternativa rejeitada: log de desfazer (undo log) sobre o banco compartilhado. Ele seria mais barato em memória, mas um `ROLLBACK` teria de desfazer linha por linha, e leituras concorrentes veriam escritas não confirmadas. Para banco de teste em memória, a cópia é mais simples e correta. O custo é O(tamanho do banco) por `BEGIN`, e fica documentado.

**T2. Versão e conflito no `COMMIT`.**
- `Database` ganha `version: u64`, incrementado a cada comando de escrita (DDL ou DML) executado no banco compartilhado, mesmo em autocommit.
- `COMMIT`: se `shared.version != tx.base_version`, há escrita concorrente. Então a transação é desfeita e o comando dá `40001` ("could not serialize access due to concurrent update").
- Sem concorrência, o `COMMIT` troca o banco compartilhado pela cópia e incrementa a versão.
- Limitação: duas transações com escritas em tabelas diferentes também conflitam se se sobrepõem no tempo. O PostgreSQL aceitaria. Fica documentado; relaxar isso exigiria registrar as tabelas tocadas.

**T3. Transação abortada.**
- Erro em comando dentro da transação marca `tx.failed = true`.
- Com `failed`, todo comando dá `25P02` ("current transaction is aborted, commands ignored until end of transaction block"), exceto `ROLLBACK`, que encerra.
- `COMMIT` com `failed` encerra e devolve a tag `ROLLBACK`, como o Postgres.

**T4. Comandos de controle.**
- Tags: `BEGIN`, `COMMIT`, `ROLLBACK`. `BEGIN` dentro de transação e `COMMIT`/`ROLLBACK` fora dela não dão erro; devolvem a tag (o Postgres só dá aviso).
- Dão 0A000: `SAVEPOINT`, `ROLLBACK TO`, níveis de isolamento, `READ ONLY`/`READ WRITE`, `AND CHAIN`, `BEGIN ... END` com `statements`.
- `SET search_path` dentro da transação não é desfeito no `ROLLBACK` (diverge do Postgres; documentado).

**T5. Onde a escolha de banco acontece.**
- `mirage_core::execute` continua recebendo o banco compartilhado. Se a sessão tem transação, o comando roda sobre a cópia, retirada temporariamente da sessão (`take`/`put`) para evitar dois empréstimos mutáveis.
- Quem chama (`mirage-node`, `mirage-pgwire`, `mirage-sql::execute`) não muda.

**T6. knex e protocolo.**
- O shim do knex já cria uma sessão por conexão do pool, então `trx` tem a sua.
- O `pg` real envia `BEGIN`/`COMMIT`/`ROLLBACK` como consultas simples: cobre-se pelo teste de wire.

## 3. Etapas

1. **Core: versão, sessão e controle.** `Database.version`, `Session.tx`, `Statement::{Begin, Commit, Rollback}`, execução da transação em `exec.rs`, e o estado abortado. Testes em `crates/mirage-core/tests/transacoes.rs` com duas sessões sobre o mesmo banco. Commit: `feat(core): add transactions with snapshot copies`.
2. **Parse.** `StartTransaction`, `Commit`, `Rollback` traduzidos; formas não suportadas dão 0A000. Commit: `feat(sql): parse BEGIN, COMMIT and ROLLBACK`.
3. **Corpus.** `corpus/cases/20-transacoes.slt` com casos de uma sessão (tags, `ROLLBACK` de DDL, `25P02`). Validado contra o PostgreSQL. Commit: `test(corpus): add transaction cases`.
4. **Node.** Suíte knex: `knex.transaction` com commit, rollback e erro; teste do `pg` no wire com `BEGIN`/`ROLLBACK`. O teste antigo que esperava 0A000 é substituído. Commit: `test(mirage-node): cover knex transactions`.
5. **Documentação.** README (limitações e o que muda), ADR nova sobre o isolamento por cópia, roadmap. Commit: `docs: document transactions and their limits`.

## 4. Riscos

- Custo de `BEGIN` cresce com o banco. Medir com o bench depois (cenário novo, se necessário).
- `40001` pode aparecer em uso concorrente legítimo. A mensagem diz o motivo e o README explica.
- O status de `ReadyForQuery` (`I`, `T` ou `E`) é calculado pelo pgwire a partir da resposta: `Response::TransactionStart` (BEGIN), `TransactionEnd` (COMMIT e ROLLBACK) e `Error`. O `mirage-pgwire` devolve essas variantes, para que o `pg` e o knex vejam o estado certo.
