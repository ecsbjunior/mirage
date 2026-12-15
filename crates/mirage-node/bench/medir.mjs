// Medição de um cenário dentro de um processo: aquecimento, rodadas, gc() fora da janela,
// tempo de GC dentro da janela e limite de tempo. Ver docs/PLANO-BENCH.md, seção 2.
import { PerformanceObserver } from 'node:perf_hooks';
import { fechar } from './cenarios.mjs';

/** Padrão do plano: 5 de aquecimento e 30 medidas; com N=10.000, 2 e 20. */
export function parametrosPadrao(n) {
  return n >= 10000 ? { aquecimento: 2, rodadas: 20 } : { aquecimento: 5, rodadas: 30 };
}

/**
 * Coleta as pausas de GC em `gcs` (início e duração em ms). O observador fica conectado
 * durante todo o processo: `flush()` só puxa os eventos pendentes, e `parar()` desconecta
 * no fim. Desconectar a cada rodada fazia o GC das rodadas seguintes não ser contado.
 */
export function observarGc() {
  const gcs = [];
  const acumular = (lista) => {
    for (const e of lista) gcs.push({ inicio: e.startTime, duracao: e.duration });
  };
  const obs = new PerformanceObserver((lista) => acumular(lista.getEntries()));
  obs.observe({ entryTypes: ['gc'] });
  return {
    gcs,
    flush() {
      acumular(obs.takeRecords());
    },
    parar() {
      acumular(obs.takeRecords());
      obs.disconnect();
    },
  };
}

/** Soma o GC que caiu dentro da janela [t0, t1]. */
export function gcNaJanela(gcs, t0, t1) {
  let total = 0;
  for (const g of gcs) if (g.inicio >= t0 && g.inicio <= t1) total += g.duracao;
  return total;
}

/**
 * Uma rodada: banco novo, preparar fora do tempo, gc() fora do tempo, executar medido, fechar.
 * Devolve { ms, gcMs }.
 */
async function rodada(cen, adapter, n, observador) {
  const ctx = { adapter, bancos: [], knexes: [] };
  try {
    await cen.preparar(ctx, n);
    global.gc();
    global.gc();
    const t0 = performance.now();
    await cen.executar(ctx, n);
    const t1 = performance.now();
    observador.flush();
    const gcMs = gcNaJanela(observador.gcs, t0, t1);
    observador.gcs.length = 0;
    return { ms: t1 - t0, gcMs };
  } finally {
    await fechar(ctx);
  }
}

/**
 * Mede o cenário. A primeira rodada do processo (fria) e as de aquecimento não entram na estatística.
 * Para ao estourar `tempoMaxMs` (só depois de ter pelo menos uma rodada medida).
 */
export async function medir(cen, adapter, n, { aquecimento, rodadas, tempoMaxMs = 0 }) {
  if (typeof global.gc !== 'function') throw new Error('rode com --expose-gc');
  const inicio = performance.now();
  const observador = observarGc();
  const fria = await rodada(cen, adapter, n, observador);
  const amostras = [];
  const gcs = [];
  let pararPorTempo = false;
  const total = aquecimento + rodadas;
  for (let i = 0; i < total; i++) {
    if (tempoMaxMs > 0 && performance.now() - inicio > tempoMaxMs && amostras.length > 0) {
      pararPorTempo = true;
      break;
    }
    const r = await rodada(cen, adapter, n, observador);
    if (i >= aquecimento) {
      amostras.push(r.ms);
      gcs.push(r.gcMs);
    }
  }
  observador.parar();
  return {
    fria_ms: fria.ms,
    amostras_ms: amostras,
    gc_ms: gcs,
    parou_por_tempo: pararPorTempo,
  };
}
