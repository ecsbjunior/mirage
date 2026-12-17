# Plano: `UPDATE ... FROM` e casts (etapa 8 do mapeamento do Nimbus)

Status: implementado. Motivação: o Nimbus atualiza o estoque em lote com um `UPDATE` cuja fonte é
um `UNION ALL` de linhas literais com casts, e cada linha vira um incremento:

```sql
UPDATE stock_movements SET current_quantity = current_quantity + increment.quantity, updated_at = $n
FROM (SELECT $1::uuid AS company, $2::timestamptz AS moved, $3::bigint AS quantity
      UNION ALL SELECT ...) AS increment
WHERE company_id = increment.company AND product_id = increment.product
  AND location_id = increment.location AND moved_at > increment.moved
```

(`knex-stocks-movements.repository.ts`, `addToCurrentQuantityMany`.)

## Casts

Cast explícito segue a regra do PostgreSQL, que não é a de atribuição. Booleano vai para inteiro
e volta (`true::int4` é `1`). Estouro dá `22003`, e texto inválido dá `22P02`. Para arredondar,
depende da origem do número:

- `float8` (coluna ou expressão) arredonda metade para o par: `2.5::float8::int4` é `2`, e
  `3.5::float8::int4` é `4`.
- Literal decimal é `numeric` no PostgreSQL, que arredonda metade para longe de zero: `2.5::int4` é
  `3`, e `-2.5::int4` é `-3`. O mirage guarda o literal como `float8`, então o tradutor arredonda
  o texto do literal antes (`arredonda_decimal`).

Corpus `43-cast.slt`, conferido contra o PG17.

`-expr` sobre expressão vira `0 - expr`, então `-2.5::int4` é `-3`, como no PG.

`expr::tipo` e `CAST(expr AS tipo)` aceitam: `uuid`, `bigint`/`int8`, `integer`/`int4`/`int`,
`smallint`/`int2`, `text`, `boolean`, `double precision`/`float8`, `jsonb`, `timestamp`,
`timestamptz`. Outros tipos dão `0A000`.

- `Expr::Cast { expr, ty }` no plano. Avaliação: `Value::cast_to`, a regra de cast explícito
  descrita acima. Texto inválido dá `22P02`, e estouro dá `22003`.
- Parâmetro dentro de cast ganha o tipo pedido (`$1::uuid` declara `uuid`), como no PG.
- Os nomes curtos (`int4`, `timestamptz`) vêm do sqlparser como variantes próprias
  (`Int4(None)`, `Timestamp(None, Tz)`). Confirmado pela árvore do parser.

## UPDATE ... FROM

- Uma fonte só: tabela ou subconsulta com alias (com `UNION ALL` dentro). `JOIN` dentro da fonte,
  mais de uma fonte, e `FROM` antes do `SET` (forma do Snowflake) dão `0A000`.
- `Statement::Update` ganhou `from: Option<Box<Join>>`.
- A execução monta um SELECT equivalente (alvo JOIN fonte ON condição, com cada atribuição na
  projeção, em `exec::select_de_update`). Os nomes são resolvidos pelo mesmo resolvedor do JOIN.
- Cada linha alvo casa com a primeira linha da fonte que satisfaz a condição. A linha combinada é
  avaliada pelos SET, e daí em diante o UPDATE é o mesmo (chave primária, índices únicos, chave
  estrangeira, `serial`, tag de contagem). Os dois caminhos compartilham `aplicar_novas`.
- Parâmetros: a fonte é inferida como o SELECT com JOIN (estática da derivada e `inferir_select`),
  e a substituição alcança a subconsulta da fonte.

## Literais de texto

Com FROM, a condição é ajustada contra a vista do SELECT sintético, como no JOIN. Sem isso,
`uuid = 'texto'` dava `42883`, e o PostgreSQL aceita. Corpus 42 cobre os dois casos.

## RETURNING

`RETURNING` com `UPDATE ... FROM` dá `0A000`. O RETURNING só enxerga a tabela alvo, e o PostgreSQL
aceita a fonte nele. Não implementado ainda; o Nimbus não usa.

## Diferença conhecida

Se mais de uma linha da fonte casa com a mesma linha alvo, o PostgreSQL escolhe uma sem garantia,
e o mirage usa a primeira. O Nimbus não gera esse caso: cada posição aparece uma vez por lote.
Custo O(alvo × fonte), como o JOIN.

## Onde está

- `crates/mirage-sql/src/lib.rs`: tradução de `UPDATE ... FROM`, `tipo_do_cast`.
- `crates/mirage-core/src/exec.rs`: `update_com_origem`, `planejar_com_origem`, `aplicar_novas`.
- `crates/mirage-core/src/prepare.rs` e `derivada.rs`: inferência, substituição e materialização
  da fonte.
- Corpus `corpus/cases/42-update-from.slt` e `43-cast.slt` (conferidos contra o PG17).
- `crates/mirage-node/lib/test/wire/update-from-lock.test.mjs`: a forma do Nimbus com parâmetros
  tipados pelo protocolo estendido, e a concorrência de `FOR UPDATE` com dois clientes. `09-errors.slt`: o caso
  `UPDATE nada ... FROM outra` agora dá `42P01`, como o PG.
- `crates/mirage-node/lib/test/knex-suite.mjs`: "updateFrom com subconsulta UNION ALL e
  parâmetros tipados (forma do Nimbus)".

## Resultado no Nimbus

Rodada `db20`: 1692 passam e 26 falham (antes 1688/30). Nenhuma falha nova. Passou o teste de
`addToCurrentQuantityMany` ("own position only").
