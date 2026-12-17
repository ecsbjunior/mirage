// Relatório Markdown a partir do resultado do bench (JSON gerado por run.mjs).
// Ver docs/PLANO-BENCH.md, etapa 5. Razão = mediana do pg-mem / mediana do mirage: acima de 1, o mirage é mais rápido.
import { readFile, writeFile } from 'node:fs/promises';
import { parseArgs } from 'node:util';
import { summarize } from './statistics.mjs';

const fmt = (x) => (x === null || x === undefined ? '-' : x.toFixed(2));

/** Junta as amostras de todas as repetições de um (cenário, biblioteca). */
function join(list) {
  const samples = [];
  const cold = [];
  const gc = [];
  let stoppedByTime = false;
  for (const r of list ?? []) {
    samples.push(...(r.samples_ms ?? []));
    if (r.cold_ms !== undefined) cold.push(r.cold_ms);
    gc.push(...(r.gc_ms ?? []));
    stoppedByTime ||= Boolean(r.stopped_by_time);
  }
  return { samples, cold, gc, stoppedByTime };
}

function header(summary) {
  const m = summary.machineInfo;
  const rows = [
    '# Bench: mirage x pg-mem (knex em processo)',
    '',
    `- Data: ${m.date}`,
    `- Máquina: ${m.cpu}, ${m.cores} núcleos, ${m.ram_total_mb} MB de RAM, ${m.platform_name}, kernel ${m.kernel}`,
    `- Node: ${m.node}; governor de CPU: ${m.governor ?? 'não informado'}`,
    `- Versões: mirage ${m.versions.mirage} (commit ${m.commit ?? 'não informado'}), pg-mem ${m.versions['pg-mem']}, knex ${m.versions.knex}`,
    `- Binding de ${m.binding_modified_at ?? 'data desconhecida'}`,
    `- Flags: ${m.flags.join(' ')}`,
    `- Carga inicial (1/5/15 min): ${m.initial_load.join(' / ')}`,
    `- Repetições: ${summary.parameters.repetitions}${summary.parameters.fast ? ' (modo rápido: poucas rodadas, não serve como número final)' : ''}`,
  ];
  const highLoad = m.initial_load[0] > m.cores / 2;
  if (highLoad) rows.push('', '> Aviso: a carga inicial passa de metade dos núcleos. Os números podem estar inflados por ruído.');
  return rows.join('\n');
}

function tableTemp(summary) {
  const rows = [
    '## Tempo',
    '',
    'Mediana e p95 em milissegundos. Razão = mediana pg-mem / mediana mirage (acima de 1: o mirage é mais rápido). `n` é o número de rodadas medidas; com menos de 20, o p95 é quase o máximo.',
    '',
    '| cenário | mirage mediana | mirage p95 | pg-mem mediana | pg-mem p95 | razão | n (mirage / pg-mem) | rodada fria (mirage / pg-mem) |',
    '|---|---|---|---|---|---|---|---|',
  ];
  for (const id of summary.comparable) {
    const a = join(summary.time[id]?.mirage);
    const b = join(summary.time[id]?.['pg-mem']);
    const sa = summarize(a.samples);
    const sb = summarize(b.samples);
    const ratio = sb.median / sa.median;
    const warning = a.stoppedByTime || b.stoppedByTime ? ' (parou por tempo)' : '';
    rows.push(
      `| ${id}${warning} | ${fmt(sa.median)} | ${fmt(sa.p95)} | ${fmt(sb.median)} | ${fmt(sb.p95)} | ${ratio.toFixed(2)} | ${sa.n} / ${sb.n} | ${fmt(a.cold[0])} / ${fmt(b.cold[0])} |`,
    );
  }
  return rows.join('\n');
}

function tableGc(summary) {
  const rows = [
    '## GC dentro da janela de medição',
    '',
    'Mediana em milissegundos. Informativo: GC dentro da janela é custo da biblioteca e não foi removido.',
    '',
    '| cenário | mirage | pg-mem |',
    '|---|---|---|',
  ];
  for (const id of summary.comparable) {
    const a = join(summary.time[id]?.mirage).gc;
    const b = join(summary.time[id]?.['pg-mem']).gc;
    rows.push(`| ${id} | ${fmt(a.length ? summarize(a).median : null)} | ${fmt(b.length ? summarize(b).median : null)} |`);
  }
  return rows.join('\n');
}

function tableMemory(summary) {
  const rows = [
    '## Memória (um processo por cenário, execução única)',
    '',
    'MB. ΔRSS é o RSS depois do cenário menos o RSS com os módulos carregados. Os dados do mirage ficam no heap do Rust, então o `heap usado` do Node não os mostra.',
    '',
    '| cenário | mirage ΔRSS | mirage pico | pg-mem ΔRSS | pg-mem pico | mirage heap JS | pg-mem heap JS |',
    '|---|---|---|---|---|---|---|',
  ];
  for (const id of summary.comparable) {
    const a = summary.memory[id]?.mirage ?? {};
    const b = summary.memory[id]?.['pg-mem'] ?? {};
    rows.push(
      `| ${id} | ${fmt(a.delta_rss_mb)} | ${fmt(a.peak_rss_mb)} | ${fmt(b.delta_rss_mb)} | ${fmt(b.peak_rss_mb)} | ${fmt(a.heap_used_mb)} | ${fmt(b.heap_used_mb)} |`,
    );
  }
  return rows.join('\n');
}

function outsideSection(summary) {
  const rows = ['## Fora da comparação', '', 'Cenários que não rodam nas duas bibliotecas. Cada lado é mostrado com o próprio resultado.', '', '| cenário | biblioteca | situação |', '|---|---|---|'];
  for (const f of summary.outside) {
    const detailText = f.status === 'ok' ? '' : ` (${f.failure?.code ?? '-'}: ${f.failure?.message_text ?? 'divergência'})`;
    rows.push(`| ${f.scenario} | ${f.library} | ${f.status}${detailText} |`);
  }
  return rows.join('\n');
}

const NOTAS = [
  '## Notas de leitura',
  '',
  '- **A chave primária do mirage tem índice hash** (`crates/mirage-core/src/index.rs`), e a verificação de chave não varre a tabela. Num lote, a escrita com chave fica perto da escrita sem chave. Medições antigas (antes do índice) mostravam o custo quadrático, e não valem mais.',
  '- **O mirage passa pela fronteira napi.** Cada resposta é serializada para JSON e convertida para JavaScript. C0 mostra o custo fixo por consulta; a diferença entre C3-L10 e C3-L1000 mostra o custo por linha devolvida.',
  '- **Latência do pg-mem em zero.** `queryLatency` vai explícito como 0, sem atraso artificial.',
  '- **Rodada fria** não entra na estatística; aparece na tabela de tempo.',
  '- **Só o subconjunto comum.** Cenários que falham numa biblioteca ficam em "Fora da comparação". Um número de um lado não compara com o outro.',
  '- Este relatório não mede PostgreSQL real, o protocolo (`listen`), concorrência nem volumes acima de 10.000 linhas.',
];

/** Gera o Markdown completo. */
export function generate(summary) {
  return [header(summary), '', tableTemp(summary), '', tableGc(summary), '', tableMemory(summary), '', outsideSection(summary), '', NOTAS.join('\n'), ''].join('\n');
}

async function principal() {
  const { values } = parseArgs({ options: { input: { type: 'string' }, output: { type: 'string' } } });
  const inputPath = values.input ?? 'bench/results/ultimo.json';
  const summary = JSON.parse(await readFile(inputPath, 'utf8'));
  const md = generate(summary);
  if (values.output) await writeFile(values.output, md);
  else process.stdout.write(md);
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
