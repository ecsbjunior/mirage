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

`expr::tipo` e `CAST(expr AS tipo)` aceitam: `uuid`, `bigint`/`int8`, `integer`/`int4`/`int`,
`smallint`/`int2`, `text`, `boolean`, `double precision`/`float8`, `jsonb`, `timestamp`,
`timestamptz`. Outros tipos dão `0A000`.

- `Expr::Cast { expr, ty }` no plano. Avaliação: converte com a mesma regra de atribuição
  (faixa, `22P02` para texto inválido).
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

## Diferença conhecida

Se mais de uma linha da fonte casa com a mesma linha alvo, o PostgreSQL escolhe uma sem garantia,
e o mirage usa a primeira. O Nimbus não gera esse caso: cada posição aparece uma vez por lote.
Custo O(alvo × fonte), como o JOIN.

## Onde está

- `crates/mirage-sql/src/lib.rs`: tradução de `UPDATE ... FROM`, `tipo_do_cast`.
- `crates/mirage-core/src/exec.rs`: `update_com_origem`, `planejar_com_origem`, `aplicar_novas`.
- `crates/mirage-core/src/prepare.rs` e `derivada.rs`: inferência, substituição e materialização
  da fonte.
- Corpus `corpus/cases/42-update-from.slt` (conferido contra o PG17). `09-errors.slt`: o caso
  `UPDATE nada ... FROM outra` agora dá `42P01`, como o PG.
- `crates/mirage-node/lib/test/knex-suite.mjs`: "updateFrom com subconsulta UNION ALL e
  parâmetros tipados (forma do Nimbus)".

## Resultado no Nimbus

Rodada `db20`: 1692 passam e 26 falham (antes 1688/30). Nenhuma falha nova. Passou o teste de
`addToCurrentQuantityMany` ("own position only").
