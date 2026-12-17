# mirage (Node)

Banco em memória que imita PostgreSQL, para testes automatizados. Você usa o `knex` (ou o `pg`) como usaria contra um Postgres de verdade, mas sem instalar nem subir nada.

O pacote ainda não está publicado no registro do npm. Hoje ele se instala a partir do diretório do repositório, com o binário compilado:

```sh
cd crates/mirage-node && npm run build           # gera o binário para esta plataforma
cd /caminho/do/seu/projeto
npm install /caminho/para/mirage/crates/mirage-node
npm install knex   # só se for usar createKnex
```

Instalar pelo `.tgz` de `npm pack` não serve ainda: o binário `.node` não entra no tarball (ver "Distribuição" abaixo).

## Quatro formas de usar

| Chamada | O que devolve | Quando usar |
|---|---|---|
| `m.query(sql, params?)` | Resultado direto, sem socket | Montar o schema e checar dados no teste |
| `m.session()` | Sessão própria, com `search_path` e `SET` isolados | Dois "usuários" ou dois schemas no mesmo banco |
| `m.createKnex(config?)` | Um `knex` ligado ao banco, em memória | Código de aplicação que já usa knex |
| `await m.listen({ port? })` | Servidor no protocolo PostgreSQL | Outros drivers, `psql`, ou teste de compatibilidade |

```js
const { Mirage } = require('mirage');

const m = new Mirage();
m.query('create table usuarios (id int4 primary key, nome text)');
m.query('insert into usuarios values ($1, $2)', [1, 'Ana']);
```

## knex em memória

`createKnex` não abre socket nem porta. O `knex` fala direto com o banco em memória:

```js
// Em um arquivo .mjs (ou dentro de uma função async, com require)
import { Mirage } from 'mirage';

const m = new Mirage();
const knex = m.createKnex({ pool: { min: 0, max: 3 } });

await knex.schema.createTable('usuarios', (t) => {
  t.integer('id');
  t.text('nome');
});
await knex('usuarios').insert({ id: 1, nome: 'Ana' });
console.log(await knex('usuarios').where('id', 1)); // [ { id: 1, nome: 'Ana' } ]

await knex.destroy();
```

### Conversores de tipo

`conversores` troca a conversão de um tipo do PostgreSQL por OID, como `pg.types.setTypeParser`, só para esta instância. Os OIDs são os do catálogo do PostgreSQL (`20` é `int8`, `1114` é `timestamp`, `1184` é `timestamptz`):

```js
const m = new Mirage();
const knex = m.createKnex({ conversores: { 20: (v) => parseInt(v, 10) } });
```

`client` e `connection` não podem ser passados: o mirage define os dois. Passar qualquer um lança `TypeError`.

### Schema por teste com `searchPath`

Cada `createKnex` tem a própria sessão. Com `searchPath`, cada teste enxerga só o seu schema:

```js
const a = m.createKnex({ searchPath: ['suite_a'] });
const b = m.createKnex({ searchPath: ['suite_b'] });
await a.raw('create schema suite_a');
await a.raw('create schema suite_b');
```

Esse é o padrão de `lib/test/knex-suite.mjs` (teste "schema por instância").

### Encerrar

Chame `await knex.destroy()` no fim de cada teste (ou no `after`). Depois de `destroy()`, o pool do knex não entrega mais conexões: a consulta falha com `Unable to acquire a connection`.

## Quando usar o protocolo

`m.listen()` sobe um servidor PostgreSQL no protocolo, e qualquer driver conecta nele. Use quando o teste precisar de algo que só o protocolo tem:

- driver `pg` direto, ou outra ferramenta que fala o protocolo (como o `psql`);
- verificar a conversão de tipos pelo fio (por exemplo, `int8` como string);
- testar o código que usa o knex exatamente como em produção, com o `pg` real.

```js
const servidor = await m.listen({ port: 0 });
// conecte com o pg em 127.0.0.1:servidor.port
await servidor.close();
```

Os dois caminhos rodam a mesma suíte de knex (`lib/test/knex-suite.mjs`), então o comportamento é o mesmo.

## Limitações

O mirage implementa um subconjunto do PostgreSQL. Estes casos dão erro, com o SQLSTATE indicado:

| Caso | Código | Observação |
|---|---|---|
| `SAVEPOINT`, `ROLLBACK TO`, `BEGIN` com modo de isolamento, `AND CHAIN` | `0A000` | Só `BEGIN`, `COMMIT` e `ROLLBACK` simples |
| Transação concorrente | `40001` | `COMMIT` falha se outra sessão escreveu desde o `BEGIN`; a transação é desfeita e deve ser refeita |
| Escritas de outras sessões | — | Uma transação vê um snapshot do banco tirado no `BEGIN`; só ela vê as próprias escritas até o `COMMIT` |
| `SET search_path` dentro de transação | — | Não é desfeito pelo `ROLLBACK` (o Postgres desfaz) |
| `stream()` do knex | `0A000` | Só `createKnex` (no protocolo, o `pg` de verdade decide) |
| `.timeout(ms, { cancel: true })` | erro do knex | O mirage não cancela consultas em andamento |
| `sum` de `bigint` | — | Dá `numeric` exato (inteiro), que volta como string, como no Postgres. Sem casas decimais |
| `SELECT ... FOR UPDATE` / `FOR SHARE` | `0A000` com `OF`, `NOWAIT`, `SKIP LOCKED`, ou com agregado, `GROUP BY`, `HAVING` e `DISTINCT` | Aceito, mas sem travas: não serializa. A transação que comita depois de outra alteração falha com `40001` em vez de esperar como no Postgres. Ver `docs/PLANO-FOR-UPDATE.md` |
| `CASE WHEN` (pesquisada e simples) | — | Aceito, com `ELSE` opcional (sem ele, NULL), em SELECT, WHERE, ORDER BY e agregação. Ramificações de tipos incompatíveis dão `42804`, e texto literal numa ramificação numérica não vira número como no Postgres |
| `UPDATE ... FROM` | `0A000` para mais de uma fonte, `JOIN` dentro da fonte, `FROM` antes do `SET` e `RETURNING` | Aceito com tabela ou subconsulta (`UNION ALL` dentro), com parâmetros. Cada linha alvo casa com a primeira linha da fonte. Ver `docs/PLANO-UPDATE-FROM.md` |
| Casts `::tipo` e `CAST(... AS tipo)` | `0A000` para tipos fora de `uuid`, inteiros, `text`, `boolean`, `float8`, `jsonb`, `timestamp` e `timestamptz` | Com parâmetros: `$1::uuid` declara o tipo |
| `float()` / tipo `real` | `0A000` | Use `double` |
| Parâmetros `Buffer` ou arrays | `0A000` (só `createKnex`) | O `pg` converte arrays em texto antes de enviar, então pelo protocolo não dão erro |
| `timestamp(p)`, `interval`, `date`, `time` | `0A000` | Só `timestamp`, `timestamptz` e `uuid`, sem precisão informada. Texto de `timestamptz` sai em UTC, e entrada sem offset também é lida em UTC |
| `gen_random_uuid()` | `42883` | Função inexistente. Gere o uuid na aplicação |
| Operadores de `jsonb` (`->`, `@>`) e o tipo `json` | `0A000` | Ainda não suportados. `jsonb` como coluna já é aceito |
| `CREATE INDEX` com método, `INCLUDE` ou opções avançadas | `0A000` | Aceito: `WHERE` (índice parcial, `UNIQUE` vale só dentro do predicado), colunas simples em `btree` |
| `ON CONFLICT ON CONSTRAINT`, `WHERE` no alvo ou no `DO UPDATE` | `0A000` | `ON CONFLICT (colunas)` com `DO NOTHING` ou `DO UPDATE SET` funciona, e o alvo precisa casar com uma chave única |
| Chave estrangeira com `ON UPDATE` diferente de `NO ACTION`, `ON DELETE SET DEFAULT`, `DEFERRABLE` ou `MATCH FULL` | `0A000` | `ON DELETE` aceita `NO ACTION`, `RESTRICT`, `CASCADE` e `SET NULL`. Sem deferrable: a conferência é imediata, não ao fim da transação |
| `information_schema` | `42P01` | Só `information_schema.tables` e `information_schema.columns`, somente leitura (o que o `hasTable` e o `hasColumn` do knex consultam) |
| Funções de data (`extract`, somas com intervalo, `week` em `date_part`) | `42883` ou `0A000` | `now()`, `CURRENT_TIMESTAMP`, `date_part(campo, data)` e `date_trunc(campo, data)` com os campos usuais |
| `IN (SELECT ...)` com subconsulta não correlacionada | `0A000` para `EXISTS`, `ANY`, `ALL`. Subconsulta correlacionada (referência a tabela de fora) dá `42P01`, e o Postgres aceita | Com parâmetros, JOIN e aninhamento. A subconsulta roda uma vez e vira uma lista de valores |
| Subconsulta no FROM e `UNION` | `0A000` para `UNION` sem `ALL`, `UNION` no topo, `ORDER BY`/`LIMIT` dentro do `UNION`, `LATERAL` | Aceito: `FROM (SELECT ...) AS x`, JOIN com derivada, `UNION ALL` dentro da derivada, com parâmetros e aninhamento. Derivada sem alias não tem nome para qualificar (`42P01`). Nomes de coluna duplicados na derivada não dão `42702` |
| `GROUP BY` com expressões, `HAVING`, `DISTINCT` e `DISTINCT ON` | `0A000` para `ROLLUP`, `CUBE`, `GROUPING SETS`, `GROUP BY ALL`, `GROUP BY` por posição ou por alias | Colunas fora de agregado e fora do `GROUP BY` dão `42803`. Com `GROUP BY` da chave primária, as outras colunas da tabela valem (como no Postgres). Dentro de JOIN, a dependência pela chave não vale ainda |
| `JOIN ... ON` (INNER, LEFT) e `CROSS JOIN` | `0A000` para `USING`, `NATURAL`, `RIGHT`, `FULL`, FROM com vírgula e JOIN com subquery | Aceito com colunas qualificadas (`alias.coluna`) e `alias.*`. Erros de nome: `42702`, `42P01`, `42703`, `42712` |
| `CREATE INDEX` não único | — | Catalogado, mas não acelera consultas ainda. `UNIQUE` é imposto |
| `ALTER TABLE` além de `ADD COLUMN`, `ADD CONSTRAINT UNIQUE`/`FOREIGN KEY` e `DROP COLUMN` | `0A000` | Sem `RENAME` ou `ALTER COLUMN`. `DROP COLUMN` derruba índices, chaves e predicados que usam a coluna; chave de outra tabela exige `CASCADE` (`2BP01` sem ele) |
| `DEFAULT` com `now()` numa coluna que não é de data | `42804` | Igual ao Postgres |
| `submit` e `rowMode: 'array'` do `pg` | `0A000` (só `createKnex`) | Pelo protocolo, o `pg` de verdade é quem trata |
| Texto inválido em coluna int4 (`'abc'`, `1.5`) | `22P02` | Igual ao Postgres |
| Erro interno sem SQLSTATE | `XX000` | |

Diferenças conhecidas em relação ao Postgres estão registradas no [ADR 0003](../../docs/adr/0003-driver-em-memoria-para-knex.md) e em [docs/PLANO-PGWIRE.md](../../docs/PLANO-PGWIRE.md).

## Desenvolvimento

```sh
npm run build        # compila o binding (gera lib/binding.js)
npm test             # suíte em memória
npm run test:wire    # suíte pelo protocolo (pg real)
```

## Distribuição

O pacote ainda não tem publicação: o `files` do `package.json` lista só os arquivos JS, e o binário `mirage.<plataforma>.node` fica de fora do tarball. Para publicar, falta gerar um pacote por plataforma (padrão do napi-rs) e uma etapa de release. Até lá, use o caminho local descrito acima.

## Benchmark: mirage x pg-mem

`bench/` compara o mirage com o pg-mem no caminho knex em processo, o mesmo uso de `createKnex`. Não roda em `npm test` nem no CI: número de benchmark em máquina compartilhada é barulhento. O plano e as decisões estão em [docs/PLANO-BENCH.md](../../docs/PLANO-BENCH.md).

```sh
npm run bench                   # run completo: portão, medição, memória e relatório
npm run bench -- --rapido       # validação do fluxo, com poucas rodadas: não é número final
npm run bench -- --repeticoes 3 --saida bench/resultados/minha-maquina.md
```

O que sai, em `bench/resultados/` (ignorado pelo git):
- `<nome>.md`: relatório com máquina, versões, tabela de tempo, GC, memória e os cenários fora da comparação;
- `<nome>.json`: dados brutos, para gerar outro relatório depois.

### Como ler

- **Razão** = mediana do pg-mem / mediana do mirage. Acima de 1, o mirage é mais rápido naquele cenário.
- **`n`** é o número de rodadas medidas. Com menos de 20, o p95 é quase o máximo: trate-o como indicação, não como garantia.
- **Rodada fria** é a primeira do processo e não entra na mediana.
- **Fora da comparação** lista o que não roda nas duas bibliotecas, com o erro de cada lado. Um número de um lado só não se compara com o outro.

### Recomendações de máquina

- Notebook na tomada, sem outras cargas pesadas, e com o governor de CPU em `performance` quando possível (o relatório mostra o governor usado).
- Compare só execuções na mesma máquina, com o mesmo commit.
- Se a carga inicial passar de metade dos núcleos, o relatório avisa: repita a execução.

### Limitações

- Mede o caminho em processo (knex), não o protocolo, nem o PostgreSQL real.
- Não mede concorrência nem volumes acima de 10.000 linhas.
- Só o subconjunto comum às duas bibliotecas. O C5-S (schema por teste) fica de fora porque o pg-mem não aceita `drop schema ... cascade`. Quando uma das duas ganhar o comando, basta rodar de novo.
