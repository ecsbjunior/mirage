# Plano: numeric (inteiro) para `sum(bigint)`

Status: implementado (etapa 6 do mapeamento do Nimbus). Motivação: `sum(bigint)` dava `0A000`
("precisa de numeric"), e 21 mensagens da suíte do Nimbus vinham daí (contas a receber e a pagar,
vendas por hora, estoque).

## O que o PostgreSQL faz

`sum(int2)` e `sum(int4)` dão `bigint`. `sum(int8)` dá `numeric`, que não estoura. Pelo protocolo,
`numeric` é o OID 1700, e o driver `pg` o devolve como string (como o `int8`).

## O que foi feito

- `DataType::Numeric` e `Value::Numeric(i128)`. Só inteiros (escala zero). É o tipo de `sum(int8)`,
  e não há coluna `numeric` no `CREATE TABLE`.
- `sum(int8)` soma em `i128`, então não estoura. `sum(int4)` continua dando `bigint` com a checagem de
  `22003`.
- Comparações (`=`, `<`, `>=` ...) e `HAVING` com `numeric` e inteiros; `DISTINCT` com chave própria
  (`IndexKey::Numeric`).
- Conversões: `numeric` para `bigint`/`integer` com checagem de faixa (`22003`), para `double`, para
  texto. Texto para `numeric` (inteiro) com `22P02`.
- Protocolo: o valor vai em binário do PostgreSQL (`ndigits`, `weight`, `sign`, `dscale` e grupos
  de 4 dígitos decimais), função `numeric_binario` em `mirage-pgwire/src/valores.rs`. Texto é o
  número. Grupos finais zerados não são enviados, como no PG.
- Node (binding): o valor vai como string, igual ao `int8`.

## Verificação

- Corpus `corpus/cases/40-sum-bigint.slt`, conferido contra o PG17 (soma, soma vazia, `sum(int4)`,
  comparação, `HAVING`, `DISTINCT`, soma de três ramos de UNION).
- Suíte do knex: `sum` de `bigint` vira texto exato (`7000000000`), e `HAVING sum(v) >= ?`.
- Pelo `pg` em modo texto e binário: `7000000000` como string, OID 1700.

## Limitações

- Sem casas decimais: `numeric(p, s)`, divisão e `avg` com fração continuam fora. `avg` de inteiro
  também não existe no mirage ainda.
- Sem `numeric` como tipo de coluna.
- Parâmetro do tipo `numeric` em binário: `0A000`. Nenhum parâmetro é inferido com esse tipo hoje.

## Nimbus

Suíte `packages/db`: 1688 passando e 30 falhando (antes: 1669 e 49). Nenhuma falha nova. Resolvidas:
19 testes. Os 30 que restam: 8 `ilike` em uuid (problema do Nimbus, ver mapeamento), 3 `FOR UPDATE`,
1 `UPDATE ... FROM`, 1 `ALTER TABLE ... DROP COLUMN`, e 4 de horário (`AssertionError`, ver abaixo).

Horário: os 4 testes de `date_part('hour', ...)` esperam a hora do fuso do processo
(`America/Sao_Paulo`, UTC-3). O mirage devolve a hora em UTC, porque a sessão é sempre UTC. Isso
estava escondido pelo erro de `numeric`. Além disso, o `set_config('TimeZone', ...)` do caminho
`pg` dá `0A000` ("função com argumentos"). Decisão pendente: ver a mensagem da etapa.
