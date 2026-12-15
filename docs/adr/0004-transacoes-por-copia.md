# ADR 0004: transações por cópia do banco

Status: aceita. Detalha o plano em `docs/PLANO-TRANSACOES.md`.

## Contexto

O ADR 0001 adiou transações. Agora o knex e o `pg` mandam `BEGIN`, `COMMIT` e `ROLLBACK`, e `knex.transaction` é comum em código de teste. O banco compartilhado é um `Arc<Mutex<Database>>` (no napi e no pgwire), e cada sessão tem a sua.

## Decisão

1. **Cópia no `BEGIN`.** A sessão guarda uma cópia do `Database` e roda os comandos sobre ela. A sessão vê as próprias escritas e não vê as de outras sessões até o `COMMIT`.
2. **Versão e conflito.** O banco compartilhado tem uma versão, incrementada por cada escrita. O `COMMIT` troca o banco compartilhado pela cópia só se a versão não mudou desde o `BEGIN`. Senão, dá `40001` e desfaz a transação.
3. **Transação abortada.** Um erro dentro da transação faz os comandos seguintes darem `25P02` até `ROLLBACK`. `COMMIT` nesse estado responde `ROLLBACK`, como no Postgres.
4. **Protocolo.** `BEGIN`, `COMMIT` e `ROLLBACK` voltam como `TransactionStart` e `TransactionEnd`, para que o pgwire calcule o status `T` ou `E` no `ReadyForQuery`. Isso substitui a regra do ADR 0002 de sempre responder `I`.

## Consequências

- Escritas concorrentes com transações sobrepostas dão `40001`, mesmo em tabelas diferentes. O Postgres aceitaria isso. Ficou como limitação documentada.
- `BEGIN` custa uma cópia do banco. Para banco de teste em memória, é aceitável. Medir se virar gargalo.
- `SAVEPOINT`, níveis de isolamento e `AND CHAIN` continuam `0A000`.
- `SET search_path` dentro de transação não é desfeito no `ROLLBACK`.
