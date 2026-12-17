// Medição de um cenário dentro de um processo: aquecimento, rodadas, gc() fora da janela,
// tempo de GC dentro da janela e limite de tempo. Ver docs/PLANO-BENCH.md, seção 2.
import { PerformanceObserver } from 'node:perf_hooks';
import { close } from './scenarios.mjs';

/** Padrão do plano: 5 de aquecimento e 30 medidas; com N=10.000, 2 e 20. */
export function defaultParams(n) {
  return n >= 10000 ? { warmup: 2, rounds: 20 } : { warmup: 5, rounds: 30 };
}

/**
 * Coleta as pausas de GC em `gcs` (início e duração em ms). O observador fica conectado
 * durante todo o processo: `flush()` só puxa os eventos pendentes, e `stop()` desconecta
 * no fim. Desconectar a cada rodada fazia o GC das rodadas seguintes não ser contado.
 */
export function observeGc() {
  const gcs = [];
  const accumulate = (list) => {
    for (const e of list) gcs.push({ startedAt: e.startTime, duration_ms: e.duration });
  };
  const notes = new PerformanceObserver((list) => accumulate(list.getEntries()));
  notes.observe({ entryTypes: ['gc'] });
  return {
    gcs,
    flush() {
      accumulate(notes.takeRecords());
    },
    stop() {
      accumulate(notes.takeRecords());
      notes.disconnect();
    },
  };
}

/** Soma o GC que caiu dentro da janela [t0, t1]. */
export function gcInWindow(gcs, t0, t1) {
  let total = 0;
  for (const g of gcs) if (g.startedAt >= t0 && g.startedAt <= t1) total += g.duration_ms;
  return total;
}

/**
 * Uma rodada: banco novo, preparar fora do tempo, gc() fora do tempo, executar medido, fechar.
 * Devolve { ms, gcMs }.
 */
async function round(scenarioDef, adapter, n, observer) {
  const ctx = { adapter, dbs: [], knexes: [] };
  try {
    await scenarioDef.prepare(ctx, n);
    global.gc();
    global.gc();
    const t0 = performance.now();
    await scenarioDef.execute(ctx, n);
    const t1 = performance.now();
    observer.flush();
    const gcMs = gcInWindow(observer.gcs, t0, t1);
    observer.gcs.length = 0;
    return { ms: t1 - t0, gcMs };
  } finally {
    await close(ctx);
  }
}

/**
 * Mede o cenário. A primeira rodada do processo (fria) e as de aquecimento não entram na estatística.
 * Para ao estourar `timeMaxMs` (só depois de ter pelo menos uma rodada medida).
 */
export async function measure(scenarioDef, adapter, n, { warmup, rounds: rounds, timeMaxMs = 0 }) {
  if (typeof global.gc !== 'function') throw new Error('rode com --expose-gc');
  const start = performance.now();
  const observer = observeGc();
  const cold = await round(scenarioDef, adapter, n, observer);
  const samples = [];
  const gcs = [];
  let stopByTime = false;
  const total = warmup + rounds;
  for (let i = 0; i < total; i++) {
    if (timeMaxMs > 0 && performance.now() - start > timeMaxMs && samples.length > 0) {
      stopByTime = true;
      break;
    }
    const r = await round(scenarioDef, adapter, n, observer);
    if (i >= warmup) {
      samples.push(r.ms);
      gcs.push(r.gcMs);
    }
  }
  observer.stop();
  return {
    cold_ms: cold.ms,
    samples_ms: samples,
    gc_ms: gcs,
    stopped_by_time: stopByTime,
  };
}
