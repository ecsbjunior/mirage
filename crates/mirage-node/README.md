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
const { Mirage } = require('mirage');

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
| `knex.transaction` / `BEGIN` | `0A000` | Transações não existem no MVP |
| `returning(...)` | `0A000` | |
| `stream()` do knex | `0A000` | Só `createKnex` (no protocolo, o `pg` de verdade decide) |
| `.timeout(ms, { cancel: true })` | erro do knex | O mirage não cancela consultas em andamento |
| `float()` / tipo `real` | `0A000` | Use `double` |
| Parâmetros `Buffer`, `Date` ou arrays | `0A000` (só `createKnex`) | `Date` e arrays o `pg` converte em texto antes de enviar, então pelo protocolo não dão erro |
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
