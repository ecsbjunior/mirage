// Relatório Markdown a partir do resultado do bench (JSON gerado por run.mjs).
// Ver docs/PLANO-BENCH.md, etapa 5. Razão = mediana do pg-mem / mediana do mirage: acima de 1, o mirage é mais rápido.
import { readFile, writeFile } from 'node:fs/promises';
import { parseArgs } from 'node:util';
import { resumir } from './estatistica.mjs';

const fmt = (x) => (x === null || x === undefined ? '-' : x.toFixed(2));

/** Junta as amostras de todas as repetições de um (cenário, biblioteca). */
function juntar(lista) {
  const amostras = [];
  const fria = [];
  const gc = [];
  let parouPorTempo = false;
  for (const r of lista ?? []) {
    amostras.push(...(r.amostras_ms ?? []));
    if (r.fria_ms !== undefined) fria.push(r.fria_ms);
    gc.push(...(r.gc_ms ?? []));
    parouPorTempo ||= Boolean(r.parou_por_tempo);
  }
  return { amostras, fria, gc, parouPorTempo };
}

function cabecalho(res) {
  const m = res.maquina;
  const linhas = [
    '# Bench: mirage x pg-mem (knex em processo)',
    '',
    `- Data: ${m.data}`,
    `- Máquina: ${m.cpu}, ${m.nucleos} núcleos, ${m.ram_total_mb} MB de RAM, ${m.plataforma}, kernel ${m.kernel}`,
    `- Node: ${m.node}; governor de CPU: ${m.governor ?? 'não informado'}`,
    `- Versões: mirage ${m.versoes.mirage} (commit ${m.commit ?? 'não informado'}), pg-mem ${m.versoes['pg-mem']}, knex ${m.versoes.knex}`,
    `- Binding de ${m.binding_modificado_em ?? 'data desconhecida'}`,
    `- Flags: ${m.flags.join(' ')}`,
    `- Carga inicial (1/5/15 min): ${m.carga_inicial.join(' / ')}`,
    `- Repetições: ${res.parametros.repeticoes}${res.parametros.rapido ? ' (modo rápido: poucas rodadas, não serve como número final)' : ''}`,
  ];
  const cargaAlta = m.carga_inicial[0] > m.nucleos / 2;
  if (cargaAlta) linhas.push('', '> Aviso: a carga inicial passa de metade dos núcleos. Os números podem estar inflados por ruído.');
  return linhas.join('\n');
}

function tabelaTempo(res) {
  const linhas = [
    '## Tempo',
    '',
    'Mediana e p95 em milissegundos. Razão = mediana pg-mem / mediana mirage (acima de 1: o mirage é mais rápido). `n` é o número de rodadas medidas; com menos de 20, o p95 é quase o máximo.',
    '',
    '| cenário | mirage mediana | mirage p95 | pg-mem mediana | pg-mem p95 | razão | n (mirage / pg-mem) | rodada fria (mirage / pg-mem) |',
    '|---|---|---|---|---|---|---|---|',
  ];
  for (const id of res.comparaveis) {
    const a = juntar(res.tempo[id]?.mirage);
    const b = juntar(res.tempo[id]?.['pg-mem']);
    const sa = resumir(a.amostras);
    const sb = resumir(b.amostras);
    const razao = sb.mediana / sa.mediana;
    const aviso = a.parouPorTempo || b.parouPorTempo ? ' (parou por tempo)' : '';
    linhas.push(
      `| ${id}${aviso} | ${fmt(sa.mediana)} | ${fmt(sa.p95)} | ${fmt(sb.mediana)} | ${fmt(sb.p95)} | ${razao.toFixed(2)} | ${sa.n} / ${sb.n} | ${fmt(a.fria[0])} / ${fmt(b.fria[0])} |`,
    );
  }
  return linhas.join('\n');
}

function tabelaGc(res) {
  const linhas = [
    '## GC dentro da janela de medição',
    '',
    'Mediana em milissegundos. Informativo: GC dentro da janela é custo da biblioteca e não foi removido.',
    '',
    '| cenário | mirage | pg-mem |',
    '|---|---|---|',
  ];
  for (const id of res.comparaveis) {
    const a = juntar(res.tempo[id]?.mirage).gc;
    const b = juntar(res.tempo[id]?.['pg-mem']).gc;
    linhas.push(`| ${id} | ${fmt(a.length ? resumir(a).mediana : null)} | ${fmt(b.length ? resumir(b).mediana : null)} |`);
  }
  return linhas.join('\n');
}

function tabelaMemoria(res) {
  const linhas = [
    '## Memória (um processo por cenário, execução única)',
    '',
    'MB. ΔRSS é o RSS depois do cenário menos o RSS com os módulos carregados. Os dados do mirage ficam no heap do Rust, então o `heap usado` do Node não os mostra.',
    '',
    '| cenário | mirage ΔRSS | mirage pico | pg-mem ΔRSS | pg-mem pico | mirage heap JS | pg-mem heap JS |',
    '|---|---|---|---|---|---|---|',
  ];
  for (const id of res.comparaveis) {
    const a = res.memoria[id]?.mirage ?? {};
    const b = res.memoria[id]?.['pg-mem'] ?? {};
    linhas.push(
      `| ${id} | ${fmt(a.delta_rss_mb)} | ${fmt(a.pico_rss_mb)} | ${fmt(b.delta_rss_mb)} | ${fmt(b.pico_rss_mb)} | ${fmt(a.heap_used_mb)} | ${fmt(b.heap_used_mb)} |`,
    );
  }
  return linhas.join('\n');
}

function secaoFora(res) {
  const linhas = ['## Fora da comparação', '', 'Cenários que não rodam nas duas bibliotecas. Cada lado é mostrado com o próprio resultado.', '', '| cenário | biblioteca | situação |', '|---|---|---|'];
  for (const f of res.fora) {
    const det = f.status === 'ok' ? '' : ` (${f.erro?.codigo ?? '-'}: ${f.erro?.mensagem ?? 'divergência'})`;
    linhas.push(`| ${f.cenario} | ${f.biblioteca} | ${f.status}${det} |`);
  }
  return linhas.join('\n');
}

const NOTAS = [
  '## Notas de leitura',
  '',
  '- **Chave primária no mirage não tem índice.** A verificação de chave (`check_primary_keys`, em `crates/mirage-core/src/exec.rs`) varre a tabela. Por isso as escritas com chave primária crescem mais rápido que as sem chave (C2 em lote com e sem PK). O pg-mem indexa a chave. Isso é custo real do mirage, não erro de medição.',
  '- **O mirage passa pela fronteira napi.** Cada resposta é serializada para JSON e convertida para JavaScript. C0 mostra o custo fixo por consulta; a diferença entre C3-L10 e C3-L1000 mostra o custo por linha devolvida.',
  '- **Latência do pg-mem em zero.** `queryLatency` vai explícito como 0, sem atraso artificial.',
  '- **Rodada fria** não entra na estatística; aparece na tabela de tempo.',
  '- **Só o subconjunto comum.** Cenários que falham numa biblioteca ficam em "Fora da comparação". Um número de um lado não compara com o outro.',
  '- Este relatório não mede PostgreSQL real, o protocolo (`listen`), concorrência nem volumes acima de 10.000 linhas.',
];

/** Gera o Markdown completo. */
export function gerar(res) {
  return [cabecalho(res), '', tabelaTempo(res), '', tabelaGc(res), '', tabelaMemoria(res), '', secaoFora(res), '', NOTAS.join('\n'), ''].join('\n');
}

async function principal() {
  const { values } = parseArgs({ options: { entrada: { type: 'string' }, saida: { type: 'string' } } });
  const entrada = values.entrada ?? 'bench/resultados/ultimo.json';
  const res = JSON.parse(await readFile(entrada, 'utf8'));
  const md = gerar(res);
  if (values.saida) await writeFile(values.saida, md);
  else process.stdout.write(md);
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
