# Plano: índice na chave primária, UPDATE e DELETE

Status: proposto em 2026-12-15, aguardando aprovação. Nenhum código de produção foi alterado.

## 1. Contexto

Medição do bench (1 execução, mediana, `docs/PLANO-BENCH.md`):
- C2-lote com 10.000 linhas: mirage 238 ms com PK e 102 ms sem PK.
  - Causa: `check_primary_keys` (`crates/mirage-core/src/exec.rs`) varre `table.rows()` e as linhas pendentes a cada linha inserida. O custo é O(n²).
- C4-U e C4-D (1000 chamadas `where('id', k).update(...)` / `.del()` sobre 10.000 linhas) dão `0A000` "comando SQL" no mirage. No pg-mem rodam.
- `WHERE id = $1` é varredura linear em `select_rows`.

Estado do código, verificado na leitura:
- `Table { name, columns, rows: Vec<Vec<Value>> }`. A única escrita é `rows_mut().extend(built)` no `insert`. As linhas ficam na ordem de inserção, e o corpus depende disso em `SELECT` sem `ORDER BY`.
- `Value` deriva só `PartialEq`, sem `Eq`/`Hash` (por causa do `f64`). Toda célula gravada já passou por `coerce_to(col.ty)`, então os valores de uma coluna são homogêneos.
- PK: só de uma coluna (`PRIMARY KEY (a, b)` dá 0A000); `mark_primary_key` liga `not_null`. Duas colunas com `PRIMARY KEY` inline são aceitas hoje e verificadas isoladamente; no Postgres isso é `42P16`.
- Não existe `ALTER TABLE` nem `DROP TABLE`. "Criação/alteração de tabela" se reduz a `CREATE TABLE`.
- O WHERE aceita `Column`, `Literal`, `Param`, `Function` (sem argumentos), `Not`, `And`, `Or`, `Compare` (`= <> < <= > >=`), `IsNull` e `IN (lista)` (vira `OR` de igualdades). **Não há aritmética**: `BinaryOperator::Plus` cai em `unsupported("operador +")`, então `SET n = n + 1` dá 0A000 no parse.
- `Expr::Default` só nasce em `insert_value`. Em qualquer outro lugar, `check_expr`/`eval` devolvem 0A000.
- `for_each_expr_mut` e `prepare` tratam só `Select` e `Insert`. Num `UPDATE ... $1`, `bind` não substituiria `$n`, e `prepare` contaria 0 parâmetros (o knex receberia 08P01).
- Tags: o Node já trata `UPDATE n`/`DELETE n` (`row_count` em `crates/mirage-node/src/lib.rs` e a regex `TAG` em `lib/knex.js`). O pgwire (`execution_tag` em `crates/mirage-pgwire/src/valores.rs`) só tem caso especial para `INSERT 0 n`.
- Três testes esperam 0A000 para UPDATE: `corpus/cases/09-errors.slt` (`UPDATE nada SET a = 1`), `crates/mirage-sql/tests/fluxo.rs::comando_nao_suportado_gera_0a000` e `crates/mirage-node/lib/test/fluxo.test.mjs:44`.
- O runner do corpus não tem `statement count N`. Contagens de linhas afetadas vão para testes Rust e Node.
- O bench usa `definirTabela()` com PK por padrão (`bench/dados.mjs`). Então C3, C4-U e C4-D passam pelo índice.

## 2. Item 1: índice hash na chave primária

### 2.1 Objetivo e critério de sucesso

Inserir com PK custa O(1) por linha (amortizado), e `WHERE <pk> = valor` não varre a tabela.

Critérios mensuráveis:
- `C2-lote-pk-10000` / `C2-lote-sempk-10000` (medianas do mirage) ≤ 1,3. Hoje é 2,33.
- Informativo: a mediana de `C2-unit-pk-10000` cai em relação à linha de base da mesma sessão. O custo fixo por chamada (knex, napi, parse) domina o insert unitário, então não há meta.
- O portão (`node bench/verificar.mjs`) continua `ok` em C0 a C3 e em C5-B.
- O comportamento observável não muda: o corpus inteiro passa nos três caminhos (Rust, protocolo e Node). A única mudança deliberada é o `42P16`.

### 2.2 Decisões de desenho

**D1. O que o índice guarda: chave -> posição (`usize`) em `Table.rows`.**
- Alternativa 1, chave -> linha. Exige que a linha viva no índice (duplicada, ou em `Rc`), ou mudar `Table.rows` para um mapa ordenado.
  - Duplicar dobra a memória e cria duas fontes de verdade.
  - Mudar `rows` quebra `rows() -> &[Vec<Value>]`, usado no SELECT, e a ordem de inserção.
  - Rejeitada.
- Alternativa 2, chave -> posição. Mantém `Vec<Vec<Value>>` intacto e cabe nas três operações: o insert empurra no fim, o update substitui no lugar e o delete renumera.
  - **Escolhida.**

**D2. Remoção: `retain` mantendo a ordem, e renumeração das posições.**
- `swap_remove` é O(1) e conserta uma entrada só, mas troca a ordem das linhas.
  - Hoje `SELECT` sem `ORDER BY` devolve na ordem de inserção. No Postgres, apagar também não reordena as demais.
  - Trocar a ordem quebraria testes de usuários que dependem disso sem saber. Rejeitada.
- Lápides (`Vec<Option<Row>>`) mudam o formato de `rows` e exigem compactação. Rejeitada.
- **Escolhida:** as chaves das linhas apagadas saem do mapa, as linhas saem num `retain` com contador de posição (preserva a ordem), e cada posição restante desconta quantas removidas havia antes dela (`p -= removed.partition_point(|r| r < p)`).
- Custo: O(n) por comando DELETE, sem rehash. Para C4-D, isso é 1000 × (memmove de ~10k ponteiros + 10k decrementos), da ordem de dezenas de ms no total.
- A reconstrução completa (`rebuild`) fica como função de teste e de fallback, não como caminho normal.

**D3. Tipo da chave: `IndexKey`, num módulo novo `crates/mirage-core/src/index.rs`.**
- Definição: `enum IndexKey { Int(i64), Text(String), Bool(bool), Float(u64) }`.
- Gravação: `IndexKey::stored(&Value)`, a partir de um valor já coercido para o tipo da coluna.
  - `Int4` e `Int8` viram `Int(i64)`.
  - `Float8` vira `Float(bits)`, com `-0.0` normalizado para `0.0` e NaN canônico. No Postgres, `0 = -0` e `NaN = NaN` para unicidade.
  - `NULL` não chega aqui, porque a PK implica NOT NULL. Fica como `expect` documentado.
- Consulta: `IndexKey::probe(&Value, col_ty) -> Probe { Key(k), Nenhuma, Varrer }`. **Sem `coerce_to`**, porque `WHERE pk_int4 = 9999999999` precisa devolver vazio, não `22003`.
  - `NULL` dá `Nenhuma`.
  - `Int4`/`Int8` contra coluna inteira dá `Key(Int)`.
  - `Text` com `Text` e `Bool` com `Bool` dão `Key`.
  - Qualquer mistura (float contra coluna inteira, inteiro contra coluna float) e **toda coluna `Float8`** dão `Varrer`. `sql_cmp` usa `total_cmp`, que separa `-0.0` de `0.0`; varrer evita que o caminho com índice e o sem índice discordem.
- Estrutura: `struct PkIndex { col: usize, map: HashMap<IndexKey, usize> }`, guardada em `Table` como `pk: Option<PkIndex>`.
  - Usa o `HashMap` da std, sem dependência nova.

**D4. O índice é encapsulado em `Table` (`catalog.rs`).**
- `rows_mut()` sai. Entram métodos infalíveis que mantêm o índice:
  - `append(Vec<Row>)`
  - `replace(Vec<(usize, Row)>)`
  - `delete(&[usize])`
- Entram também os métodos de leitura `pk_column()` e `pk_lookup(&IndexKey) -> Option<usize>`.
- Toda validação acontece antes, em `exec.rs`. Assim o `exec.rs` não consegue dessincronizar o índice.
- `Table::new` cria o índice vazio quando há coluna PK.

**D5. Atomicidade do INSERT.**
- O fluxo atual já monta `built` inteiro antes de gravar.
- A verificação passa a ser: a chave não pode estar em `pk_lookup`, nem num `HashSet<IndexKey>` local com as chaves pendentes do mesmo comando.
- O índice só é tocado dentro de `append`, depois de todas as linhas serem válidas. Uma falha no meio não deixa entrada de linha não gravada.
- O contador de `serial` continua sendo gravado mesmo com falha, como hoje e como o `nextval` do Postgres.

**D6. Mais de uma PK: `42P16`.**
- `CREATE TABLE t (a int4 PRIMARY KEY, b int4 PRIMARY KEY)` passa a falhar como no Postgres, com `multiple primary keys for table "t" are not allowed`.
- Isso também vale para PK inline mais `PRIMARY KEY (x)` de tabela.
- Assim `pk: Option<PkIndex>` basta.

**D7. Caminho rápido no WHERE.**
- `fn candidates(table, filter) -> Result<Vec<usize>>`, usada pelo SELECT agora e por UPDATE e DELETE depois.
- Reconhece:
  - `Compare { Eq, Column(pk), Literal(v) }`, em qualquer ordem dos lados;
  - esse mesmo termo dentro de uma cadeia de `And` no topo.
- Depois do `bind`, o `$1` do knex já é `Literal`.
- Com `Probe::Key`, a candidata é no máximo uma posição. O **filtro completo é reavaliado** nela, então a semântica é a mesma da varredura.
- `check_select`/`check_expr` continuam rodando antes. Os erros estáticos (42703, 42883, 42804) não mudam.

### 2.3 Etapas

Cada etapa só vira commit com `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm test` e `npm run test:wire` (estes dois em `crates/mirage-node`, depois de `npm run build:debug`) verdes. Trailer de todo commit: `Co-Authored-By: Claude Haiku 5.5 <noreply@anthropic.com>`.

1. **Escrita só por métodos de `Table`.**
   - Entregável:
     - `Table::append(Vec<Row>)` substitui `rows_mut()`. `rows_mut` é removido.
     - Nenhuma mudança de comportamento.
   - Aceite: a suíte inteira verde sem alterar teste.
   - Commit: `refactor(core): route table writes through Table methods`
2. **Uma só PK por tabela.**
   - Entregável:
     - Em `mirage-sql`, `translate` de `CreateTable` conta as colunas marcadas e devolve `42P16`. A constante entra em `sqlstate`.
   - Aceite:
     - Casos novos no fim de `corpus/cases/13-ddl-knex.slt` (seção 4).
     - Um teste em `crates/mirage-sql/tests/fluxo.rs`.
   - Commit: `fix(sql): reject more than one primary key per table`
3. **Índice hash e verificação de chave por ele.**
   - Entregável:
     - `index.rs` com `IndexKey` e `PkIndex`, e `Table.pk`.
     - `append` mantém o mapa.
     - `check_primary_keys` usa `pk_lookup` e o `HashSet` de pendentes.
   - Aceite:
     - Unitários em `index.rs`: `Int4(1)`/`Int8(1)` dão a mesma chave; `-0.0`/`0.0` também; `probe` de `Int8(9999999999)` em `Int4` dá `Key` sem erro; `Float8(1.5)` em `Int4` dá `Varrer`; `NULL` dá `Nenhuma`.
     - Em `crates/mirage-core/tests/executor.rs`: duplicata no mesmo lote e contra linha existente dão 23505 sem gravar nada; depois de um lote que falha na 3ª linha, inserir a chave da 1ª funciona (o índice não ficou com entrada órfã); o `serial` avança mesmo com falha (já coberto); PK `int8`, `text` e `serial`.
     - Unitário em `catalog.rs`: o índice é igual a `rebuild()` depois de cada operação.
   - Commit: `perf(core): index primary keys with a hash map`
4. **Caminho rápido no SELECT.**
   - Entregável: `candidates()` em `exec.rs`, e `select_rows` filtra a partir das posições candidatas.
   - Aceite: em `executor.rs`, a mesma consulta numa tabela com PK e numa sem PK dá o mesmo resultado para `id = 5`, `5 = id`, `id = 5 AND nome = 'x'`, `id = NULL` (vazio), `id = 9999999999` em `int4` (vazio, sem erro), `id = 1.0` (encontra, pela varredura) e `id = 'abc'` (42883, igual a hoje). `id = $1` via `prepare`/`bind` em `tests/params.rs`. Corpus `16-pk-indice.slt`.
   - Commit: `perf(core): use the primary key index for equality filters`
5. **Medição do item 1** (seção 6).
   - Entregável:
     - Atualizar a nota fixa "Chave primária no mirage não tem índice" em `crates/mirage-node/bench/relatorio.mjs`.
     - Atualizar o risco 4 em `docs/PLANO-BENCH.md`.
     - Os números ficam no relatório gerado, que não é commitado.
   - Aceite: os critérios de 2.1 batem. Se não baterem, ver [Verificar] V1 antes de seguir.
   - Commit: `docs(bench): note the primary key index in the report`

## 3. Item 2: UPDATE e DELETE

### 3.1 Objetivo e critério de sucesso

`UPDATE t SET c = expr [, ...] [WHERE ...]` e `DELETE FROM t [WHERE ...]` funcionam:
- pelo SQL simples, pelo protocolo estendido com `$n` e pelo knex;
- com a tag `UPDATE n` / `DELETE n`;
- de forma atômica;
- usando o índice do item 1.

Critérios:
- `node bench/verificar.mjs` mostra C4-U e C4-D `ok` nas duas bibliotecas, com contagens `1` × 1000 e estado final igual ao esperado.
- Mediana do mirage em C4-U e em C4-D ≤ 3 × (1000 × mediana de C0). O custo fica dominado pelo custo fixo por consulta, não pela tabela.
- `rowCount` do knex/pg igual ao número de linhas afetadas, em memória e pelo protocolo.

### 3.2 Decisões de desenho

**U1. Plano.**
- `Statement::Update { table: TableName, assignments: Vec<(String, Expr)>, filter: Option<Expr> }`.
- `Statement::Delete { table: TableName, filter: Option<Expr> }`.
- `for_each_expr_mut` visita o filtro e os valores de SET. Sem isso, `bind` e `resolve_functions` não enxergam `$n` nem `version()`.

**U2. Parse (sqlparser 0.64).**
- Para `ast::Update`:
  - `table` precisa ser `TableFactor::Table` sem alias e sem joins.
  - `AssignmentTarget::ColumnName` com nome simples.
  - `from`, `returning`, `or`, `limit`, `order_by` não vazio, `output`, `settings` e `AssignmentTarget::Tuple` dão 0A000.
  - O valor de SET passa por um auxiliar igual a `insert_value`, então `DEFAULT` sem aspas vira `Expr::Default`.
- Para `ast::Delete`:
  - `tables` vazio e `FromTable::WithFromKeyword` com exatamente uma tabela simples.
  - `using`, `returning`, `limit`, `order_by` e `output` dão 0A000.
- O resto segue no `unsupported` atual.

**U3. Execução em duas fases, para garantir a atomicidade.**
- Fase 1, só leitura: checagem estática, `candidates(table, filter)`, cálculo das linhas novas e validação completa.
- Fase 2: `Table::replace` ou `Table::delete`, que são infalíveis.
- Falha na fase 1 não altera linha nem índice. A exceção é o contador de `serial`, ver U6.

**U4. Semântica de SET.**
- Todas as expressões são avaliadas sobre a **linha antiga**. `SET a = b, b = a` troca os valores, como no Postgres.
- Cada valor passa por um auxiliar `assign_value(col, table, v)`, extraído de `build_row`:
  - `coerce_to`;
  - NULL em NOT NULL dá 23502;
  - `varchar(n)` estourado dá 22001.
  - O INSERT passa a usar o mesmo auxiliar.
- Erros estáticos (antes de ler linhas):
  - coluna inexistente no SET: 42703, `column "x" of relation "t" does not exist`;
  - coluna repetida: 42601, `multiple assignments to same column "x"`;
  - colunas e tipos das expressões: `check_expr`;
  - WHERE: `expect_boolean`.
- Aritmética não existe. `SET n = n + 1` dá 0A000 no parse; fica fora deste plano.
- `SET n = outra_coluna` funciona, porque `Expr::Column` já é avaliado sobre a linha.

**U5. PK no UPDATE: verificação ao fim do comando.**
- Monta o conjunto das posições atualizadas e o das chaves novas.
- Gera 23505 quando:
  - duas linhas atualizadas ficam com a mesma chave nova; ou
  - uma chave nova está em `pk_lookup` numa posição que **não** está entre as atualizadas.
- A chave antiga da própria linha não conflita. `SET id = id` e `SET nome = 'x'` numa tabela com PK não dão erro.
- Alternativa: imitar o Postgres, que verifica linha a linha na ordem física. Exige simular a ordem do heap. Rejeitada por complexidade.
- Diferença conhecida: uma troca de chaves entre linhas (por exemplo `SET id = outra`) passa no mirage e falha no Postgres. Fica no corpus com `# skip: postgres`.
- `replace` reindexa em duas passadas: remove todas as chaves antigas que mudaram e depois insere as novas. Assim uma troca não colide no meio.
- UPDATE que não toca a PK não mexe no mapa.

**U6. DEFAULT em SET: suportado.**
- `Expr::Default` no topo de um valor de SET usa a mesma regra do INSERT: valor de `DEFAULT`, ou `nextval` se for `serial`, ou NULL.
  - Para isso, a escolha do padrão sai de `build_row` para um auxiliar `column_default(col, &mut serial)`.
- Motivo: custa pouco (a lógica existe) e evita uma divergência deliberada.
- O `serial` avança por linha afetada e é gravado mesmo com falha, como no INSERT.
- `SET a = (DEFAULT)`: o parse desembrulha o `Nested` e `default` vira `Expr::Column("default")`, que dá 42703. Não vale a pena tratar; não entra no corpus.

**U7. DELETE.**
- `candidates`, depois `Table::delete(&posições_ordenadas)` (D2), e a tag `DELETE n`.
- `DELETE FROM t` sem WHERE apaga tudo e zera o mapa.

**U8. Parâmetros e protocolo.**
- `prepare` ganha os braços:
  - `Update`: cada valor de SET é percorrido com `expect = tipo da coluna alvo`, e o WHERE com a tabela e `Bool`.
  - `Delete`: o WHERE com a tabela e `Bool`.
  - Sem isso, `$3` em `id = $3` cairia em `text` e daria 42883.
- `describe` roda a checagem estática de UPDATE e DELETE e devolve colunas vazias. Com isso, um 42703 aparece no Parse, como no Postgres.
- No pgwire, `execution_tag` passa a reconhecer `UPDATE n` e `DELETE n` e monta `Tag::new("UPDATE").with_rows(n)`.

### 3.3 Etapas

(Continua a numeração do item 1. As mesmas verificações valem antes de cada commit.)

6. **Plano e parse.**
   - Entregável:
     - Variantes `Update` e `Delete`.
     - `for_each_expr_mut` atualizado.
     - `translate` com as recusas de U2.
     - No executor, um braço provisório que devolve 0A000 `UPDATE/DELETE not executed yet`. Assim os três testes atuais que esperam 0A000 continuam verdes.
   - Aceite: testes em `crates/mirage-sql` (`fluxo.rs`, ou unitários em `lib.rs`) conferindo o plano de:
     - `UPDATE t SET a = 1, b = DEFAULT WHERE id = $1`;
     - `DELETE FROM s.t WHERE x IS NULL`;
     - os 0A000 de `RETURNING`, `FROM`, alias, `SET (a, b) = ...`, `DELETE ... USING` e `n + 1`.
   - Commit: `feat(sql): parse UPDATE and DELETE into the plan`
7. **DELETE.**
   - Entregável:
     - `Table::delete` com renumeração (D2).
     - `candidates` passa a ser compartilhada.
     - Execução, tag e `describe`.
   - Aceite:
     - `corpus/cases/14-delete.slt`.
     - Testes em `executor.rs`: tag `DELETE 1`/`DELETE 0`; apagar no meio mantém a ordem das demais; o índice continua consistente (teste unitário com `rebuild`); reinserir uma chave apagada funciona.
   - Commit: `feat(core): execute DELETE with the primary key index`
8. **UPDATE.**
   - Entregável:
     - Os auxiliares `assign_value` e `column_default`, extraídos de `build_row`.
     - Validação de U4 e U5, `Table::replace` e `DEFAULT` (U6).
     - Troca dos três testes de 0A000 no mesmo commit:
       - `09-errors.slt`: `UPDATE nada SET a = 1` passa a esperar `42P01` (igual ao Postgres, sem skip). Entra um caso novo `UPDATE ... RETURNING` com 0A000 e `# skip: postgres`.
       - `fluxo.rs` e `fluxo.test.mjs`: trocar o UPDATE por `SELECT 1 UNION SELECT 2`, ou por `UPDATE ... RETURNING`.
   - Aceite:
     - `corpus/cases/15-update.slt`.
     - Testes em `executor.rs`:
       - atomicidade: um UPDATE de 3 linhas que viola NOT NULL ou PK na 2ª não altera nenhuma, e o índice segue igual ao `rebuild`;
       - UPDATE que muda a PK, seguido de `WHERE id = novo` (encontra) e `WHERE id = antigo` (vazio);
       - `SET id = id` sem erro.
   - Commit: `feat(core): execute UPDATE with atomic constraint checks`
9. **Parâmetros.**
   - Entregável: os braços de `prepare` (U8) e `describe` com checagem estática.
   - Aceite: em `crates/mirage-core/tests/params.rs`, `UPDATE t SET nome = $1, nota = $2 WHERE id = $3` infere `[text, float8, int4]`; `bind` com `[Text, Int4(1), Int4(10)]` coage `nota` para `float8`; `DELETE FROM t WHERE id = $1` infere `[int4]`; o número errado de valores dá 08P01.
   - Commit: `feat(core): infer and bind parameters in UPDATE and DELETE`
10. **Tag no protocolo.**
    - Entregável: `execution_tag` para UPDATE e DELETE.
    - Aceite:
      - Em `crates/mirage-pgwire/tests/estendido.rs`, `client.execute("UPDATE ... WHERE id = $1", &[&10i32])` devolve `1`, e o mesmo vale para DELETE.
      - O corpus pelo protocolo (`corpus_protocolo.rs`) passa com os arquivos novos.
      - Em `lib/test/wire/`, um teste com `pg` real mostra `rowCount` 1 e `command` `UPDATE`.
    - Commit: `feat(pgwire): report UPDATE and DELETE row counts in the command tag`
11. **knex.**
    - Entregável:
      - Em `lib/test/knex-suite.mjs` (roda em memória e pelo protocolo): `where('id', 2).update({ nome: 'x' })` devolve `1`; `where('id', 99).del()` devolve `0`; o estado final confere.
      - Em `fluxo.test.mjs`: `m.query('UPDATE ...').rowCount`.
    - Aceite: `npm test` e `npm run test:wire` verdes. `node bench/verificar.mjs` dá C4-U e C4-D `ok`.
    - Commit: `test(mirage-node): cover knex update and del`
12. **Medição do item 2.**
    - Entregável:
      - Atualizar os "Achados da sondagem" de `docs/PLANO-BENCH.md`: C4 passa a ser comparado.
      - Atualizar `docs/adr/0001` se ele listar UPDATE/DELETE como fora do escopo [Verificar].
    - Aceite: os critérios de 3.1 batem.
    - Commit: `docs: record UPDATE/DELETE support and C4 results`

## 4. Casos de corpus

Toda consulta depois de UPDATE ou DELETE leva `ORDER BY`. O Postgres move a tupla atualizada para o fim do heap, e o mirage atualiza no lugar; sem `ORDER BY`, o teste de fidelidade divergiria.

**`13-ddl-knex.slt`** (acréscimo, etapa 2): `statement error 42P16` para `CREATE TABLE pk2 (a int4 PRIMARY KEY, b int4 PRIMARY KEY)` e para `CREATE TABLE pk3 (a int4 PRIMARY KEY, b int4, PRIMARY KEY (b))`.

**`16-pk-indice.slt`** (etapa 4; nome e número livres):
```
statement ok
CREATE TABLE pi (id int4 PRIMARY KEY, nome text);

statement ok
INSERT INTO pi VALUES (1, 'a'), (2, 'b'), (3, 'c');

statement error 23505
INSERT INTO pi VALUES (4, 'd'), (5, 'e'), (4, 'f');

statement ok
INSERT INTO pi VALUES (4, 'd');

query IT
SELECT id, nome FROM pi WHERE id = 2
----
2	b

query IT
SELECT id, nome FROM pi WHERE 3 = id AND nome = 'c'
----
3	c

query I
SELECT id FROM pi WHERE id = 9999999999
----

statement error 42883
SELECT id FROM pi WHERE id = true;
```
- O `INSERT` que falha e o seguinte com `(4, 'd')` provam a atomicidade pelo SQL. Incluir também `id = NULL` (vazio), PK `text` duplicada (23505) e `INSERT` sem a PK (23502).
- Não usar `id = 'abc'`: no Postgres dá 22P02 (literal desconhecido vira `int4`), no mirage 42883. É uma divergência anterior a este plano.

**`14-delete.slt`** (etapa 7):
```
statement ok
CREATE TABLE dl (id int4 PRIMARY KEY, g int4);

statement ok
INSERT INTO dl VALUES (1, 1), (2, 1), (3, 2), (4, 2), (5, NULL);

statement ok
DELETE FROM dl WHERE id = 3;

statement ok
DELETE FROM dl WHERE g = 1 OR g IS NULL;

query II
SELECT id, g FROM dl ORDER BY id
----
4	2

statement error 42804
DELETE FROM dl WHERE g;

# skip: postgres
statement error 0A000
DELETE FROM dl WHERE id = 1 RETURNING id;
```
- Motivo do skip: `RETURNING` não é suportado no mirage, e o Postgres executaria o comando.
- Incluir também: reinserir `(3, 9)` depois do delete (a chave saiu do índice), `DELETE ... WHERE id = 42` (ok, 0 linhas), tabela inexistente (42P01), coluna inexistente (42703) e `DELETE FROM dl` seguido de `SELECT` vazio.

**`15-update.slt`** (etapa 8):
```
statement ok
CREATE TABLE up (id int4 PRIMARY KEY, nome varchar(3) NOT NULL, a int4, b int4 DEFAULT 7);

statement ok
INSERT INTO up VALUES (1, 'x', 10, 20), (2, 'y', 30, 40), (3, 'z', NULL, NULL);

statement ok
UPDATE up SET nome = 'ok' WHERE id = 2;

statement ok
UPDATE up SET a = b, b = a WHERE id = 1;

statement ok
UPDATE up SET b = DEFAULT WHERE id = 3;

statement ok
UPDATE up SET id = 10 WHERE id = 1;

query ITII
SELECT id, nome, a, b FROM up ORDER BY id
----
2	ok	30	40
3	z	NULL	7
10	x	20	10

statement error 23505
UPDATE up SET id = 2 WHERE id = 3;

statement error 23505
UPDATE up SET id = 50;

query ITII
SELECT id, nome, a, b FROM up ORDER BY id
----
2	ok	30	40
3	z	NULL	7
10	x	20	10

statement error 23502
UPDATE up SET nome = NULL WHERE id = 2;

statement error 42601
UPDATE up SET a = 1, a = 2;

# skip: postgres
statement error 0A000
UPDATE up SET a = a + 1;

statement ok
CREATE TABLE sw (id int4 PRIMARY KEY, o int4);

statement ok
INSERT INTO sw VALUES (1, 2), (2, 1);

# skip: postgres
statement ok
UPDATE sw SET id = o;

# skip: postgres
query II
SELECT id, o FROM sw ORDER BY id
----
1	1
2	2
```
- Incluir também: `varchar(3)` estourado (22001), coluna inexistente no SET (42703), `SET id = id` (ok, sem 23505) e `UPDATE ... RETURNING` (0A000, `# skip: postgres`).
- Motivos dos skips:
  - `+`: não há aritmética no mirage.
  - Troca de chaves em `sw`: o mirage verifica a unicidade ao fim do comando (U5), e o estado final é único. O Postgres verifica linha a linha e dá 23505 ao levar a linha 1 para `id = 2` enquanto a linha 2 ainda existe ([Verificar] V6).
- O 23505 de `SET id = 50` sem WHERE (três linhas para a mesma chave) prova a atomicidade: o `query` seguinte repete o estado anterior.

**`09-errors.slt`** (etapa 8): trocar o caso descrito na etapa 8.

## 5. Riscos e o que NÃO fazer

Não fazer:
- **Não mudar o formato de `Table.rows`** nem a assinatura `rows() -> &[Vec<Value>]`. O índice se adapta ao `Vec`.
- **Não usar `swap_remove`.** Ele troca a ordem observável das linhas.
- **Não usar `coerce_to` na consulta ao índice.** Ele transformaria uma busca vazia em erro (22003, 22P02).
- **Não indexar colunas que não são PK** nem fazer índice secundário: fora de escopo.
- **Não adicionar aritmética, `RETURNING`, `UPDATE ... FROM` ou `DELETE ... USING`** neste plano. Eles dão 0A000 e ficam como divergência explícita.
- **Não trocar o hasher** (FxHash, ahash) sem medir antes; ver V1. Se trocar, a dependência entra no `Cargo.toml` da raiz.
- **Não deixar `exec.rs` mexer no mapa diretamente.** Só os métodos infalíveis de `Table` o alteram, e um teste compara com `rebuild()` (risco de dessincronização).

Riscos:
- **`pub columns` em `Table`.** Quem mudar `primary_key` ou reordenar colunas por fora quebra `PkIndex.col`. Hoje só `serial_next` é alterado. Documentar no campo.
- **Erros dependentes de dados.** Com o índice, o filtro só é avaliado na linha candidata. Um erro de execução que só apareceria em outra linha deixa de aparecer. Hoje não há erro de execução no WHERE que a checagem estática não pegue (os parâmetros chegam tipados). Reavaliar se surgir aritmética (divisão por zero).
- **Ordem física diferente do Postgres depois de UPDATE.** Mitigação: `ORDER BY` em todo caso de corpus; documentar no README que a ordem sem `ORDER BY` é a de inserção.
- **Memória.** PK `text` guarda a string duas vezes (linha e chave). Aceito para tabelas de teste.
- **Custo O(n) do DELETE por comando** (D2). Aceito no escopo do bench.
- **Tags no pgwire.** O pgwire acrescenta o número de linhas à tag quando há `with_rows`. Testar que não sai `UPDATE 1 1`.

## 6. Como medir

Em `crates/mirage-node`:
```
node bench/verificar.mjs
npm run bench -- --cenarios C0,C2-lote-pk-10000,C2-lote-sempk-10000,C2-unit-pk-1000,C2-unit-pk-10000,C4-U,C4-D --repeticoes 3
```
- Antes da etapa 3, rodar uma vez para registrar a linha de base na mesma máquina e na mesma sessão. Hoje: 238 / 102 ms no lote.
- Critérios: os de 2.1 e 3.1, mais C3-L10 e C3-L1000 sem regressão acima de 10%. A razão contra o pg-mem é registrada, sem meta.
- Se `--repeticoes 3` mostrar dispersão acima de 15% na mediana, repetir com a carga da máquina baixa antes de concluir.

## 7. Pontos [Verificar]

- **V1:** se o SipHash da std deixa o lote com PK acima de 1,3×, medir o hasher como causa (perfil com `perf` ou `cargo flamegraph`) antes de trocar.
- **V2:** no Postgres, a unicidade de PK `float8` trata `-0.0` e `0.0` como iguais, e `NaN` com `NaN` também. Confirmar com o banco de fidelidade; se não tratar, ajustar `IndexKey::stored`.
- **V3:** o pgwire com `Tag::new("UPDATE").with_rows(n)` produz exatamente `UPDATE n`, e o `tokio-postgres` lê `rows_affected` certo.
- **V4:** os nomes de campos de `ast::Update`/`ast::Delete` no sqlparser 0.64 (lidos em `dml.rs`). Confirmar ao implementar que `UPDATE t AS x` e `UPDATE ONLY t` chegam como alias ou flag recusável, e não são ignorados em silêncio.
- **V5:** a mensagem e o SQLSTATE do Postgres para coluna repetida no SET (esperado 42601), `SET` de coluna inexistente (42703) e duas PKs (42P16).
- **V6:** confirmar no Postgres que `UPDATE sw SET id = o` (seção 4) dá 23505. Se der, a divergência fica documentada no corpus. Se não der, remover os dois `# skip: postgres` desse caso.
- **V7:** se `describe` com checagem estática no Parse muda algum teste de `estendido.rs`, por exemplo um teste que hoje espera o erro só no Execute.
- **V8:** se `docs/adr/0001` lista UPDATE/DELETE como fora de escopo. Se listar, registrar a mudança numa ADR curta ou numa nota de status, conforme a convenção das ADRs.
- **V9:** se a SQL que o knex gera para `update` traz algo que o U2 recusa (por exemplo `returning` vazio). Hoje o knex só acrescenta `returning` quando é pedido.
