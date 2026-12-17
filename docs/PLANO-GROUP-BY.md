# Plano: GROUP BY, HAVING, DISTINCT e DISTINCT ON

Status: implementado (commit de `feat(core): add GROUP BY, HAVING and DISTINCT`). Motivação: 17 falhas da suíte do Nimbus pedem GROUP BY (vendas,
estoque, financeiro), e 2 pedem DISTINCT ou DISTINCT ON.

## Escopo

Dentro:

- `GROUP BY expr, expr, ...` com expressões quaisquer (colunas, expressões de data, etc.);
- `HAVING` com agregados e chaves de grupo;
- `SELECT DISTINCT` e `SELECT DISTINCT ON (expr, ...)`;
- `ORDER BY` em consulta agrupada, usando chaves e agregados;
- JOIN com GROUP BY (a resolução de nomes cobre GROUP BY, HAVING e DISTINCT ON);
- parâmetros `$n` em HAVING, GROUP BY e DISTINCT ON;
- valores NULL formam um grupo próprio, e NULL é igual a NULL em DISTINCT (como no Postgres).

Fora (ficam para depois):

- `GROUP BY ROLLUP`, `CUBE`, `GROUPING SETS` e `GROUP BY ALL`;
- `GROUP BY 1` (posição) e GROUP BY por alias de coluna de saída;
- `FILTER` e `WITHIN GROUP` em agregado.

## Semântica

1. WHERE filtra as linhas.
2. Sem GROUP BY e sem HAVING, com agregado na projeção: um grupo com todas as linhas (caminho que já existia: sempre devolve uma linha).
3. Com GROUP BY: as linhas são agrupadas pelos valores das expressões de grupo. Grupos aparecem na ordem da primeira ocorrência.
4. HAVING é avaliado por grupo. Só entra o grupo em que o resultado é verdadeiro.
5. Cada expressão da projeção, do ORDER BY e do HAVING é reescrita por grupo: uma subexpressão igual a uma chave de grupo vira o valor da chave; um agregado vira o valor calculado sobre as linhas do grupo.
6. Uma coluna que sobra fora de agregado e de chave de grupo é erro `42803` ("must appear in the GROUP BY clause"). A checagem é estática, então também vale com zero linhas.
7. DISTINCT: depois do ORDER BY, remove linhas de saída repetidas (a primeira ocorrência fica). DISTINCT ON: depois do ORDER BY, fica a primeira linha de cada valor das expressões.
8. OFFSET e LIMIT são aplicados por último.

## Implementação

- `plan::Select` ganha `group_by: Vec<Expr>`, `having: Option<Expr>` e `distinct: Option<Distinct>` (`Distinct::Todos` ou `Distinct::Em(Vec<Expr>)`).
- O tradutor (`mirage-sql`) aceita as três cláusulas e recusa `ROLLUP`, `CUBE`, `GROUPING SETS` e `GROUP BY ALL`.
- O executor (`exec.rs`): consultas sem essas cláusulas seguem o caminho antigo, sem mudança de custo. Quando há GROUP BY, HAVING ou DISTINCT, as linhas passam por um caminho único que monta "itens" (chaves de ordenação, chave de DISTINCT ON e linha de saída), ordena, remove repetidos e aplica a janela.
- JOIN: `join.rs` resolve nomes também em GROUP BY, HAVING e DISTINCT ON.
- `prepare.rs` e a coerção de literais percorrem as novas expressões.

## Verificação

- Corpus `36-group-by.slt`, conferido contra o PostgreSQL 17: agrupamento simples, com expressão, NULL como grupo, HAVING com agregado e com parâmetro, DISTINCT, DISTINCT ON, ORDER BY em agregado, consulta agrupada sobre tabela vazia, JOIN com GROUP BY, e os erros `42803`.
- Testes Rust e clippy.
- Suíte Node (memória e protocolo) e, depois, a suíte do Nimbus.
- Benchs não entram nesta etapa, conforme pedido.

## Como ficou

- `crates/mirage-core/src/group.rs`: agrupamento (NULL forma um grupo), avaliação por grupo
  (troca chaves e agregados por literais e calcula), checagem estática `42803`, regras de
  DISTINCT (`42P10`), ordenação, remoção de repetidos e janela.
- Consulta sem GROUP BY e sem agregado segue o caminho antigo, sem custo extra.
- `count(*)` sem linhas e sem GROUP BY continua dando 0 (o grupo único existe mesmo vazio).
- `sum(count(*))` dá `42803` (agregado aninhado), checado antes do tipo do argumento.

## Limitações que ficaram de fora

- GROUP BY por posição (`GROUP BY 1`) e por alias de coluna de saída.
- `ROLLUP`, `CUBE`, `GROUPING SETS`, `GROUP BY ALL`.
- `DATE_PART` e `DATE_TRUNC` ainda não existem: `Expr` não tem chamada de função com argumentos.
  Isso é o item 2 do mapeamento.
- `ORDER BY` por alias numa consulta de tabela única continua dando `42703` (não apareceu na suíte do Nimbus, então não foi estendido).
- Dependência funcional pela chave primária dentro de JOIN: a vista do JOIN não guarda chave, então `GROUP BY l.id` com `l.nome` dá `42803`, onde o Postgres aceita.

## Regras que valem (além do plano original)

- **Chave primária agrupada** (tabela única): se o `GROUP BY` contém a coluna da chave primária, as outras colunas da tabela valem, com o valor da primeira linha do grupo. Conferido no PG17 (`SELECT id, cat FROM gv GROUP BY id`).
- **DISTINCT ON** com ORDER BY mais curto: as expressões que faltam entram no fim da ordenação, como no Postgres. O início do ORDER BY tem de ser só de expressões do DISTINCT ON; senão, `42P10`. Conferido no PG17.
- **DISTINCT** sem DISTINCT ON: toda expressão do ORDER BY tem de estar na lista de seleção (`42P10`).
- **Parâmetro em HAVING** (`sum(valor) >= $1`): a inferência de tipo dá ao agregado o tipo do resultado (bigint para `count` e `sum` de int4), como no `check_aggregate`.

## Números da suíte do Nimbus

- Antes da etapa (`db11`): 1658 passando, 60 falhando.
- Depois do commit `714c80a` (`db12`): 1659 passando, 59 falhando. Nenhuma mensagem de GROUP BY restante.
- Depois de `ec9fbfc` (`db13`): 1662 passando, 56 falhando, sem falha nova.
- Dos 16 testes que falhavam por GROUP BY: 14 continuam falhando, todos com `0A000` de recursos de outras etapas (7 `sum(bigint)` precisando de numeric, 4 `DATE_PART`, 3 subconsulta). 2 passaram.
- Duas falhas novas em `knex-nf-merchants` (delete e update, `duplicate key`): passam sozinhas (17/17, duas vezes). Atribuídas a dados compartilhados na suíte completa, como a instabilidade de `shopping-entries`. Não é regressão do GROUP BY.

## Verificação final

- Corpus `36-group-by.slt`: 40+ casos, conferidos contra o PG17, incluindo JOIN com GROUP BY e dependência pela PK.
- Testes Rust, clippy, `npm test` (115) e `npm run test:wire` (34), com caso knex de HAVING com parâmetro nos dois modos.
