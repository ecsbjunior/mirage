# Plano: date_part e date_trunc

Status: implementado (commit `cdee61d`). Motivação: o Nimbus usa `DATE_PART('hour' | 'year' ..., col)` e
`date_trunc` nos dashboards de vendas, quase sempre dentro de GROUP BY. São 6 falhas da suíte.

## Escopo

- `date_part(campo, origem)` com `timestamp` e `timestamptz`, devolve `double precision`.
  Campos: `year`, `month`, `day`, `hour`, `minute`, `second` (com fração), `quarter`, `dow`
  (domingo = 0), `doy`, `epoch`.
- `date_trunc(campo, origem)` devolve o mesmo tipo da origem. Campos: `microseconds`,
  `milliseconds`, `second`, `minute`, `hour`, `day`, `week` (começa na segunda), `month`,
  `quarter`, `year`.
- NULL em qualquer argumento dá NULL.

Fora (por enquanto): `week` em `date_part` (semana ISO), `decade`, `century`, `timezone`,
`extract(... from ...)`, e chamadas de função com argumentos fora dessas duas.

## Implementação

- `plan::Expr::Call { name, args }`: chamada escalar com argumentos. `Box<str>` e
  `Box<[Expr]>` mantêm o `Expr` em 40 bytes.
- `datetime::parte` e `datetime::truncar`: cálculo sobre microssegundos, sem fuso (sessão UTC).
- Checagem estática (`check_call`): tipos dos argumentos e `42883` para assinatura errada.
  Unidade inválida é `22023` em tempo de execução, como no Postgres.
- Nome da coluna de saída é o nome da função, como no Postgres.
- Parâmetro na unidade (`$1`) recebe tipo texto.

## Ajuste junto

- `Statement::Select` passou a ser `Select(Box<Select>)`: a struct cresceu com GROUP BY,
  HAVING e DISTINCT, e o clippy (`large_enum_variant`) passou a reclamar. Mesmo comportamento.
- `Statement::CreateIndex.predicate` é `Option<Box<Expr>>` pelo mesmo motivo.

## Verificação

- Corpus `37-date-part.slt`, conferido no PG17 (inclusive códigos `22023`, `42883`, `42803`).
- Knex: `date_part` em GROUP BY, nos dois modos.
- Suíte do Nimbus: ver `MAPEAMENTO-PENDENTE-MIRAGE.md`.

## Conferido no código do Nimbus

- `DATE_TRUNC` aparece com `groupBy` de `CommonGroupBy` (`'day' | 'month' | 'year'`).
- `DATE_PART` aparece com `'hour'`, `'year'`, `'month'` e `'dow'`. O `weekday` do dashboard vira `dow`.
- Não aparecem `'week'`, `EXTRACT(... FROM ...)` nem `AT TIME ZONE`. Por isso a semana ISO e o fuso ficaram fora.
- Suíte do Nimbus: 1662 passando e 56 falhando, sem mudança. Dos testes de data, 6 param em `sum(bigint)` (item 6) e 2 em subconsulta no FROM (item 5). Quando o item 6 estiver pronto, vale rodar de novo e olhar as `AssertionError`: uma data deslocada por fuso apareceria como valor fora do esperado.
