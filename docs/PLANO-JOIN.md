# Plano: JOIN no SELECT

Status: em implementação. Motivação: 92 SQLs distintos que o Nimbus manda hoje falham com
`FROM com mais de uma tabela (JOIN)`. Ver `LEVANTAMENTO-SQL-MIRAGE.md` no clone do Nimbus.

## Escopo desta entrega

Dentro:

- `FROM a [AS x] [INNER|LEFT] JOIN b [AS y] ON <expr>`, com `JOIN` simples (= INNER) e `CROSS JOIN`;
- 2 a N tabelas na mesma consulta (o levantamento mostra no máximo 4 JOINs);
- colunas qualificadas (`x.col`) e não qualificadas, com resolução de nomes;
- `SELECT *` e `alias.*`;
- WHERE, ORDER BY, LIMIT, OFFSET, parâmetros `$n`, `count(*)` e agregados sem GROUP BY;
- self-join (a mesma tabela duas vezes, com alias diferente).

Fora (fica para depois):

- JOIN com subquery no FROM (`FROM (SELECT ...) AS s`): aparece em 3 consultas de dashboard de vendas, que hoje caem antes por `DATE_PART` e GROUP BY;
- `USING`, `NATURAL`, `RIGHT`, `FULL`;
- FROM com vírgula (`FROM a, b`);
- GROUP BY, HAVING, DISTINCT, CASE, BETWEEN (cada um tem item próprio).

## Modelo

- `plan::Select` ganha `from_alias: Option<String>` e `joins: Vec<Join>`.
- `plan::Join { kind: JoinKind (Inner | Left), table: TableName, alias: Option<String>, on: Option<Expr> }`. `on: None` é CROSS.
- `plan::SelectItem` ganha `QualifiedWildcard(String)` para `alias.*`.
- Coluna qualificada vira `Expr::Column("alias.col")`. Coluna sem qualificador continua `Expr::Column("col")` até a resolução.
- Consulta sem JOIN não muda nada: o caminho de tabela única (`normalizar_alias`, índice de chave primária) fica como está.

## Resolução de nomes (exec)

Uma função prepara a consulta antes de qualquer uso (execução, `describe`, `prepare`, coerção de literais):

1. Cria a lista de fontes: a tabela base e as juntadas, cada uma com o alias (ou o nome da tabela, se não há alias). Alias repetido dá `42712`.
2. Monta uma tabela virtual cujas colunas se chamam `alias.col`, na ordem das fontes. Não tem linhas.
3. Reescreve cada `Expr::Column` para o nome canônico:
   - `a.c`: `a` precisa ser alias visível (`42P01` se não for); `c` precisa existir nela (`42703`);
   - `c` sem qualificador: se existe em uma fonte visível, vira `alias.c`; em mais de uma, `42702` (ambígua); em nenhuma, `42703`.
   - No `ON` da junção `j`, só são visíveis as fontes até `j`, como no Postgres.
4. Expande `*` e `alias.*` em itens explícitos `alias.col`, para que a projeção seja uniforme.

Depois disso, a consulta usa só nomes canônicos. A projeção mostra o nome sem o alias (`id`, não `bri.id`), igual ao Postgres.

A resolução é idempotente: rodar duas vezes dá o mesmo resultado. Por isso o `describe` e o `prepare` podem resolver uma cópia.

## Execução

1. Lê as linhas da tabela base.
2. Para cada JOIN, laço aninhado: para cada linha da esquerda e cada linha da direita, junta as duas e avalia o `ON` sobre as colunas até essa junção. LEFT: se nenhuma linha da direita casa, sai a esquerda com NULLs.
3. WHERE sobre a linha completa.
4. Agregado, ORDER BY, OFFSET/LIMIT e projeção: os mesmos caminhos da tabela única, recebendo a tabela virtual.

Custo: O(n × m) por JOIN. Para os volumes de teste e de bench isso basta. Otimização por índice (lookup na chave primária da direita quando o `ON` é igualdade) fica para depois, se o bench pedir.

## Pontos que podem quebrar

- `prepare.rs`: a inferência de tipos de `$n` precisa enxergar a tabela virtual. Senão `where tf.product_id = $1` fica sem tipo.
- `coerce_text_literals`: literal de texto em comparação precisa usar a tabela virtual.
- `describe` (RowDescription do pgwire): usa a mesma projeção.
- Nomes de saída repetidos (`SELECT *` com self-join): o `pg` do Nimbus fica com a última coluna no objeto. Confirmar no corpus.

## Verificação

- Corpus `corpus/cases/33-join.slt`, conferido contra o PostgreSQL 17: inner, left com NULL, `42702`, `42P01`, `42703`, `x.*`, ordem das colunas no `*`, WHERE com parâmetro, ORDER BY qualificado, `count(*)` com JOIN, três tabelas, self-join.
- Testes unitários de resolução em `mirage-core`.
- Clippy, testes do workspace, corpus, fidelidade, suites Node (memória e protocolo).
- Bench: o caminho de tabela única não pode mudar (C2/C4).
- Clone do Nimbus: quantas das 92 falhas passam, e quantas só migram para o bloqueio de GROUP BY ou DISTINCT.

## Empurrar o WHERE para as fontes

O WHERE era aplicado só depois do join, sobre o produto das tabelas. Agora, cada conjunto `AND`
que cita uma só fonte filtra essa fonte antes do join (`join::empurrar_filtro`). A base sempre
aceita; uma tabela juntada só aceita se o join for INNER, porque no LEFT o lado nulável precisa
ver as linhas com NULL. O resto continua no WHERE.

Medido com 256 grupos e 16 384 vínculos, filtrando por empresa: 1877 ms para 21 ms no binding de
debug, e 376 ms para 5 ms em release. Corpus `47-join-pushdown.slt`, conferido no PG17.

Limite: um predicado empurrado é avaliado em todas as linhas da fonte, inclusive nas que não
entrariam no join. Um erro de execução (divisão por zero, por exemplo) pode aparecer por causa
de uma linha que o join descartaria. O PG também pode avaliar nessa ordem.
