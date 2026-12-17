# Plano: fuso da sessão (TimeZone)

## Problema

O Nimbus roda os testes de hora (`sumByPeriod`, `sumByYearAndPeriod`, horas de vendas) esperando
a hora local de `America/Sao_Paulo`. O mirage usava sempre UTC, e o `set_config('TimeZone', $1,
false)` do pool do Nimbus dava erro.

## Decisão

Opção 1 do levantamento: suporte a fuso de sessão com a crate `chrono-tz` (banco IANA embutido).
Aprovada pelo usuário em 2026-12-17.

## O que foi feito

- `Cargo.toml` raiz: `chrono = { version = "0.4", default-features = false, features = ["clock"] }`
  e `chrono-tz = "0.10"`, usadas por `mirage-core`.
- `SET TimeZone = 'nome'` e `set_config('TimeZone', valor, false)` validam o nome. Nome inválido
  dá `22023`. O valor é guardado na forma canônica do banco (`america/sao_paulo` vira
  `America/Sao_Paulo`), como no PostgreSQL.
- `SELECT set_config(nome, valor, local)` vira `Statement::SetConfig`, com expressões nos
  argumentos. Assim `set_config('TimeZone', $1, false)` funciona com parâmetro ligado, que é a
  forma usada pelo Nimbus.
- `date_part` e `date_trunc` sobre `timestamptz` calculam no horário local do fuso da sessão. O
  fuso entra no plano como terceiro argumento (`aplicar_fuso` em `exec.rs`), porque a avaliação
  de expressão não enxerga a sessão.
- `date_trunc` de `timestamptz` converte o início do dia local de volta para instante UTC
  (`datetime::de_local`).
- No Nimbus, o `KnexInMemoryService` passou a fazer o mesmo `afterCreate` do pool real, com o
  fuso do processo.

## Testes

- Corpus `corpus/cases/46-timezone.slt`, conferido contra o PostgreSQL 17.
- `crates/mirage-core/tests/timezone.rs`: `set_config` com parâmetro, válido e inválido.
- `crates/mirage-node/lib/test/fluxo.test.mjs`: `set_config` com `$1` e efeito em `date_part`.
- Suíte do Nimbus: `sales` 69 de 69. Suíte completa: 1701 de 1702.

## Revisão (advisor, 2026-12-17)

Conferido contra o PG17:

- `epoch` de `timestamptz` não depende do fuso (corrigido: usa o instante UTC).
- Dia com início de horário de verão inexistente (2018-11-04 em São Paulo): o início do dia
  local é 03:00 UTC, como no PG (corrigido: usa o deslocamento de antes do salto).
- Subconsulta no FROM com `date_part` respeita o fuso.
- `SET TIME ZONE 'x'` vira `SET TimeZone` (antes dava `0A000`).

Corpus `46-timezone.slt` cobre esses casos; o runner de fidelidade confere cada um no PG17.

## Limites conhecidos

- O texto de `timestamptz` (SELECT direto, binding) ainda sai em UTC. Só o cálculo de
  `date_part`/`date_trunc` respeita o fuso. Mudar isso exige passar o fuso pela camada de texto.
- Entrada de `timestamptz` sem offset (`'2026-12-15 20:00:00'::timestamptz`) é lida em UTC. O PG
  lê no fuso da sessão (com São Paulo: 20 no PG, 17 no mirage). Corrigir exige levar o fuso até
  `coerce_to`/`cast_to`, que roda na tradução e no INSERT, sem sessão. Não está no corpus, porque
  o corpus precisa bater com o PG.
- Horário repetido (fim do horário de verão): vale o primeiro instante. Não conferido no PG.
- `set_config(..., true)` (local) é aceito, mas não é desfeito no fim da transação: vale para a
  sessão inteira.
- Os nomes de fuso são os do banco IANA embutido na `chrono-tz` 0.10 (não as versões de tzdata do
  sistema).
- Não há `AT TIME ZONE` nem `EXTRACT(... FROM ...)`.
