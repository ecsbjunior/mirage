# Plano: benchmark mirage x pg-mem (knex em processo)

Status: aprovado pelo usuário em 2026-12-15 ("monta o plano com o opus e depois pode já implementar"). Planejado com o Opus; a sondagem de viabilidade foi feita antes de gravar este arquivo e as correções já estão aplicadas.

## 1. Objetivo

Comparar o mirage (`m.createKnex()`) com o pg-mem (`newDb().adapters.createKnex()`) no uso para o qual os dois existem: testes que usam knex dentro do processo, sem socket.

**O bench responde**
- Custo de subir um banco e criar a primeira tabela.
- Custo de inserir 1.000 e 10.000 linhas, em lote e uma a uma.
- Custo de `select` com `where`, `orderBy` e `limit` sobre 10.000 linhas, com 10 e com 1.000 linhas devolvidas.
- Custo de uma série de testes, cada um com banco ou schema próprio.
- Memória retida em cada cenário.
- Onde está o custo do mirage: custo fixo por consulta, custo por linha devolvida, chave primária sem índice.

**O bench não responde**
- Desempenho do PostgreSQL real.
- Desempenho pelo protocolo (`listen`).
- Concorrência.
- Fidelidade fora do subconjunto medido.
- Volumes acima de 10.000 linhas.
- Outros ORMs.
- Tempo de `require` do módulo.
- Comportamento em outra máquina ou outra versão do Node.

## 2. Metodologia

**Isolamento**
- Cada medição roda num processo filho próprio: `node --expose-gc bench/processo.mjs --lib <mirage|pg-mem> --cenario <id> --n N --modo <conferir|medir|memoria>`.
- O filho imprime uma linha JSON.
- O orquestrador alterna a ordem a cada cenário (mirage primeiro, depois pg-mem) para espalhar efeitos de temperatura e frequência.
- `--repeticoes R` repete o par de processos e junta as amostras.

**Rodada**
1. `preparar()` fora do tempo: banco novo, knex novo, tabela e carga quando o cenário pede.
2. `gc()` fora do tempo.
3. `t0 = process.hrtime.bigint()`, `executar()`, `t1`.
4. `limpar()` fora do tempo: `knex.destroy()` e descarte das referências.

Cenários que alteram o estado usam banco novo em cada rodada. A leitura só consulta e reaproveita a carga.

**Aquecimento e rodadas**
- Padrão: 5 de aquecimento e 30 medidas.
- Cenários com N=10.000: 2 de aquecimento e 20 medidas.
- `--tempo-max <s>` por cenário e biblioteca: ao estourar, para e registra quantas rodadas fez.
- A primeira rodada do processo (a fria) é separada da estatística e aparece numa coluna informativa.

**Estatística**
- Mediana, p95 (nearest-rank), mínimo, máximo e `n`.
- Com menos de 20 rodadas, o p95 é quase o máximo; o relatório mostra `n` ao lado.
- Razão = mediana do pg-mem / mediana do mirage.
- Tempo de GC dentro da janela via `PerformanceObserver` (`entryTypes: ['gc']`), como coluna informativa. GC dentro da janela é custo legítimo e não é removido.

**Ruído da máquina**
- Registrar: modelo da CPU, núcleos, RAM, kernel, versão do Node, governor (se existir) e `os.loadavg()` no início.
- Avisar no relatório se a carga inicial estiver alta.
- Comparar só execuções da mesma máquina.

**Memória** (modo `memoria`, um processo por biblioteca e cenário, execução única)
1. Carregar módulos, `gc(); gc()`, ler `rssBase`.
2. Executar o cenário uma vez, manter o banco vivo.
3. `gc(); gc()`, ler `rssFim`, `heapUsed`, `external`.
4. Pico em `process.resourceUsage().maxRSS` (KiB).
5. Reportar ΔRSS = `rssFim - rssBase` e o pico. `heapUsed` é complemento: os dados do mirage ficam no heap do Rust.
6. Processo separado do modo `medir`, porque o malloc nem sempre devolve memória e várias rodadas inflariam o RSS.

**Build**
- `npm run bench` executa `npm run build` (release) antes de `node bench/run.mjs`.
- O relatório registra o horário de modificação do `.node`.

## 3. Cenários

**Dados determinísticos** (`bench/dados.mjs`): `linha(i) = { id: i, nome: 'nome-' + i, grupo: i % 10, ativo: i % 2 === 0, nota: (i % 100) / 4 }`, i de 1 a N.
- Sem `Math.random`.
- Nota múltipla de 0,25 (exata em binário).
- Sem `bigInteger` (int8 volta como string no mirage).
- Sem `increments` e sem `float`/`real` (0A000 no mirage). Sem Date.

**DDL comum** (`definirTabela(t)`): `t.integer('id').primary(); t.text('nome'); t.integer('grupo'); t.boolean('ativo'); t.double('nota');`. Variante sem PK omite `.primary()`.

**Configuração do knex nas duas:** `{ pool: { min: 0, max: 1 } }`, mais `searchPath` quando o cenário pede. Mesmo knex 3.3.0 (`npm ls knex` confirma uma cópia só, verificado).

**Conferência:** cada cenário gera um valor canônico (JSON com chaves ordenadas). O portão compara o observado de cada biblioteca com o esperado, e as duas entre si. Retorno do `insert` não é comparado (objetos de driver diferentes); compara-se o estado final.

| id | Cenário | Parte medida | Resultado esperado |
|---|---|---|---|
| C0 | custo fixo por consulta | `knex.raw('select 1 as n')` | `[{ n: 1 }]` |
| C1 | subida | criar banco, `createKnex(config)`, `schema.createTable('itens', definirTabela)` | `knex('itens')` = `[]` |
| C2 | escrita (N=1000 e 10000; com PK, e sem PK como variante) | lote: `insert(linhas(N))` num comando. Unitária: `for i: insert(linha(i))` | `orderBy('id')` = `linhas(N)` |
| C3-L10 | leitura, 10 linhas devolvidas | carga de 10.000 fora do tempo; `where('grupo',3).andWhere('id','>',5000).orderBy('id','desc').limit(10)` | ids 9993, 9983, …, 9903; primeira = `{ id: 9993, nome: 'nome-9993', grupo: 3, ativo: false, nota: 23.25 }` |
| C3-L1000 | leitura, 1000 linhas devolvidas | `where('grupo',3).orderBy('id','desc').limit(1000)` | 1000 linhas, cada uma = `linha(id)` |
| C4-U | update por chave | 1000 `where('id', 10k).update({ nome, nota: 0.5 })` | cada chamada devolve `1`; estado conferido |
| C4-D | delete por chave | 1000 `where('id', 10k).del()` | cada chamada devolve `1`; 9000 linhas |
| C5-B | testes em série, banco por teste (T=100) | por teste: `new` banco, criar tabela, inserir 10, `where('grupo','>',4).orderBy('id')` | ids 5, 6, 7, 8, 9 |
| C5-S | testes em série, schema por teste (T=100) | `createSchema`, `createKnex({searchPath})`, tabela, inserir, consultar, `dropSchema(..., cascade)` | ids 5 a 9 |

**Achados da sondagem (2026-12-15), que mudam o plano:**
- C4 (update/delete): mirage dava `0A000` ("comando SQL") até os commits `0ea9ae4`…`84bab6f`. Desde então roda e é comparado (medição em `bench/resultados/dml.md`): C4-U ~70 ms e C4-D ~86 ms no mirage, contra ~770 e ~560 ms no pg-mem.
- `count(*)`: mirage `0A000`; pg-mem funciona. Por isso a contagem é `.length` em JS.
- `drop schema ... cascade`: pg-mem **não faz parse**. Então C5-S fica fora da comparação até o pg-mem aceitar; C5-B é a versão comparável.
- O mirage aceita `create table` com PK, `set search_path`, `create schema`, `drop schema cascade` e lote de 2000 linhas (testado).

**C5, detalhe.** Os dois testes de C5 medem a duração de cada teste e o total da série. A conferência é a mesma do C5-B/C5-S.

**Fora da comparação** (listados, sem medição comparada):
- mirage `m.query` e `m.session().query` direto (linha opcional para separar knex de napi);
- mirage `listen` (protocolo);
- pg-mem `db.backup()`/`restore()` e `db.public.many()`;
- qualquer cenário que o portão reprove, com biblioteca, código e mensagem.

## 4. Riscos de comparação injusta

1. **Fronteira napi/JSON no mirage.** Cada resposta passa por `serde_json` e pela conversão do napi. Mitigação: é o caminho real do `createKnex`; C0 isola o custo fixo e C3-L10 contra C3-L1000 mostra o custo por linha.
2. **Agendamento por consulta.** O driver do mirage usa `setImmediate`; o pg-mem usa `timeoutOrImmediate(handler, queryLatency ?? 0)`. Mitigação: passar `queryLatency = 0` explicitamente ao pg-mem e registrar na saída.
3. **Tipos de retorno.** int8 vira string no mirage. Mitigação: dados só com `integer`, `text`, `boolean` e `double` exato; comparação canônica.
4. **Chave primária sem índice no mirage (resolvido).** Até o commit `9ca54aa`, `check_primary_keys` varria a tabela e inserir com PK era quadrático. Com o índice hash (`crates/mirage-core/src/index.rs`), o lote de 10.000 com PK ficou perto do lote sem PK (medição em `bench/resultados/pk-indice.md`, razão 1,02 contra 2,33 antes). A variante sem PK em C2 continua no bench como referência.
5. **Consulta sem suporte numa das duas.** Mitigação: o portão roda antes de medir; reprovado vai para "fora da comparação".
6. **Configuração diferente do knex.** Mitigação: o mesmo knex 3.3.0, o mesmo `pool`, o mesmo `searchPath`.
7. **Cache de parse.** O pg-mem pode guardar AST; o mirage interpreta a cada chamada. Mitigação: fica registrado, sem compensação.
8. **Build debug.** Mitigação: `npm run bench` compila em release antes de medir.
9. **GC, ordem e temperatura.** Mitigação: processos separados, `gc()` fora da janela, ordem alternada, metadados da máquina.
10. **RSS inflado por memória não devolvida.** Mitigação: modo `memoria` com uma execução e pico reportado à parte.
11. **p95 com poucas rodadas.** Mitigação: `n` aparece na tabela.

## 5. Etapas

1. **Portão de equivalência**
   - Entregável: pg-mem como devDependency exata (feito: 3.0.14); `bench/dados.mjs`; `bench/adaptadores/{mirage,pg-mem}.mjs` com `criarBanco(config) -> { knex, fechar }`; `bench/cenarios.mjs` (`preparar`, `executar`, `observar`, `esperado`); `bench/verificar.mjs` que imprime, por cenário e biblioteca, `ok`, `diverge` (com diff) ou `sem suporte` (código e mensagem).
   - Aceite: `node bench/verificar.mjs` termina; C0, C1, C2, C3-L10, C3-L1000 e C5-B dão `ok` nas duas; C4 dá `sem suporte` no mirage; C5-S dá `sem suporte` no pg-mem; `npm test` continua passando.
   - Commit: `feat(bench): add pg-mem equivalence gate for knex scenarios`
2. **Tempo num processo**
   - Entregável: `bench/medir.mjs` (aquecimento, rodadas, `gc`, `hrtime`, `--tempo-max`, rodada fria separada); `bench/estatistica.mjs` (mediana, p95, mínimo, máximo); `bench/processo.mjs --modo medir` que reconfere ao final.
   - Aceite: `processo.mjs` imprime uma linha JSON com amostras e estatísticas; `bench/estatistica.check.mjs` com vetores conhecidos passa.
   - Commit: `feat(bench): measure scenario timings in a child process`
3. **Memória**
   - Entregável: `processo.mjs --modo memoria` com `rssBase`, `rssFim`, ΔRSS, `maxRSS`, `heapUsed`, `external`.
   - Aceite: nas duas, ΔRSS de C3 (10.000 linhas) > ΔRSS de C1. Sanidade, sem meta numérica.
   - Commit: `feat(bench): report memory usage per scenario`
4. **Orquestrador**
   - Entregável: `bench/run.mjs` (portão, medição só dos `ok`, um processo por biblioteca com ordem alternada, `--repeticoes`, `--cenarios`, `--rapido`); `bench/maquina.mjs`.
   - Aceite: `node bench/run.mjs --rapido` completa; cenário reprovado aparece em "fora da comparação".
   - Commit: `feat(bench): orchestrate per-library runs behind the equivalence gate`
5. **Relatório e script**
   - Entregável: `bench/relatorio.mjs` (Markdown: cabeçalho com versões, máquina, data, flags; tabela de tempo com mediana/p95, razão e `n`; tabela de memória; seção "fora da comparação"; notas fixas sobre PK sem índice e napi); script `"bench"` no `package.json`; `--saida <arquivo>`; `bench/resultados/` no `.gitignore`.
   - Aceite: `npm run bench -- --rapido` gera o arquivo; o glob de `npm test` não pega `bench/`; `ci.yml` sem alteração.
   - Commit: `feat(bench): render markdown report and add npm run bench`
6. **Documentação**
   - Entregável: seção no `crates/mirage-node/README.md` sobre como rodar, recomendações de máquina e como ler razão e `n`. Sem números de desempenho.
   - Commit: `docs(mirage-node): document the pg-mem benchmark`

## 6. Estrutura de arquivos

```
crates/mirage-node/bench/
  run.mjs                orquestrador
  verificar.mjs          portão de equivalência
  processo.mjs           processo filho (--lib, --cenario, --n, --modo)
  cenarios.mjs           C0..C5
  dados.mjs              linha(i), linhas(N), definirTabela
  medir.mjs              aquecimento, rodadas, gc, hrtime
  estatistica.mjs        mediana, p95, min, max
  estatistica.check.mjs  asserts (fora do glob de npm test)
  maquina.mjs            metadados
  relatorio.mjs          Markdown
  adaptadores/
    mirage.mjs
    pg-mem.mjs
  resultados/            saídas (no .gitignore)
```

## 7. Pontos verificados e pendentes

Verificados (2026-12-15):
- pg-mem 3.0.14 instalado com versão exata; usa o knex 3.3.0 do projeto (`npm ls knex` mostra uma cópia).
- Assinatura `db.adapters.createKnex(queryLatency, knexConfig)`; `pool` e `searchPath` passam pelo spread; `client: 'pg'` e `connection: {}` são definidos pelo próprio pg-mem.
- Sondagem de SQL (seção 3): ver achados.

Pendentes de verificação na implementação:
- Tipos devolvidos pelo pg-mem via knex para `integer`, `double` e `boolean`, e o código de erro de tabela inexistente após o drop.
- Se `PerformanceObserver` com `'gc'` é estável no Node do CI (22).
- Versão do pg-mem lida em tempo de execução (o `exports` pode bloquear `require('pg-mem/package.json')`); alternativa: ler pelo caminho resolvido.
