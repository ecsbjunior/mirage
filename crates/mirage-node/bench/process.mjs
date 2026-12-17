// Processo filho do bench: roda UM cenário numa biblioteca e imprime uma linha JSON.
// Uso: node bench/process.mjs --lib <mirage|pg-mem> --scenario <id> [--n N] --mode conferir
// Ver docs/PLANO-BENCH.md, seções 2 e 5.
import { parseArgs } from 'node:util';
import { canonical } from './data.mjs';
import { byId, close } from './scenarios.mjs';
import { measure, defaultParams } from './measure.mjs';
import { summarize } from './statistics.mjs';

const ADAPTERS = {
  mirage: () => import('./adapters/mirage.mjs'),
  'pg-mem': () => import('./adapters/pg-mem.mjs'),
};

/** Classifica um erro: `sem suporte` quando a biblioteca não implementa o comando, `failure` nos demais. */
export function classify(err) {
  const msg = String(err?.message ?? err);
  const unsupported =
    err?.code === '0A000' ||
    /feature not supported|not supported|Your query failed to parse/i.test(msg);
  return unsupported ? 'sem suporte' : 'erro';
}

export async function verifyRun(libName, scenarioId, n) {
  const scenarioDef = byId(scenarioId);
  const size = n ?? scenarioDef.n;
  const adapter = await ADAPTERS[libName]();
  const ctx = { adapter: adapter, dbs: [], knexes: [] };
  const base = { lib: libName, version: adapter.version(), scenario: scenarioDef.id, n: size };
  try {
    await scenarioDef.prepare(ctx, size);
    await scenarioDef.execute(ctx, size);
    const observed = await scenarioDef.observe_fn(ctx, size);
    const expectedValue = scenarioDef.expectedValue(size);
    const ok = canonical(observed) === canonical(expectedValue);
    return { ...base, status: ok ? 'ok' : 'diverge', observed, expectedValue };
  } catch (err) {
    return {
      ...base,
      status: classify(err),
      failure: { code: err?.code ?? null, message_text: String(err?.message ?? err).split('\n')[0] },
    };
  } finally {
    await close(ctx);
  }
}

/** Modo medir: mede o cenário e reconfere o resultado no fim. */
export async function measureScenario(libName, scenarioId, n, measureOptions = {}) {
  const scenarioDef = byId(scenarioId);
  const size = n ?? scenarioDef.n;
  const adapter = await ADAPTERS[libName]();
  const defaults = defaultParams(size);
  const warmup = measureOptions.warmup ?? defaults.warmup;
  const rounds = measureOptions.rounds ?? defaults.rounds;
  const base = { lib: libName, version: adapter.version(), scenario: scenarioDef.id, n: size, mode: 'measure' };
  try {
    const m = await measure(scenarioDef, adapter, size, {
      warmup,
      rounds: rounds,
      timeMaxMs: (measureOptions.timeMaxS ?? 0) * 1000,
    });
    // Reconferência depois de medir: o cenário precisa continuar correto sob carga.
    const checkResult = await verifyRun(libName, scenarioId, size);
    return {
      ...base,
      status: checkResult.status,
      warmup,
      rounds_requested: rounds,
      cold_ms: m.cold_ms,
      samples_ms: m.samples_ms,
      gc_ms: m.gc_ms,
      statistics: summarize(m.samples_ms),
      statistics_gc: summarize(m.gc_ms.length ? m.gc_ms : [0]),
      stopped_by_time: m.stopped_by_time,
      ...(checkResult.status === 'ok' ? {} : { failure: checkResult.failure, verified: checkResult.status }),
    };
  } catch (err) {
    return {
      ...base,
      status: classify(err),
      failure: { code: err?.code ?? null, message_text: String(err?.message ?? err).split('\n')[0] },
    };
  }
}

const MB = (bytes) => Math.round((bytes / 1024 / 1024) * 100) / 100;

/**
 * Modo memoria: uma execução só, com o banco mantido vivo, e a memória antes e depois.
 * O RSS é a medida principal: os dados do mirage ficam no heap do Rust, que o heapUsed não vê.
 * Roda num processo próprio para o malloc não somar rodadas.
 */
export async function memoryScenario(libName, scenarioId, n) {
  const scenarioDef = byId(scenarioId);
  const size = n ?? scenarioDef.n;
  const adapter = await ADAPTERS[libName]();
  const base = { lib: libName, version: adapter.version(), scenario: scenarioDef.id, n: size, mode: 'memory' };
  if (typeof global.gc !== 'function') throw new Error('rode com --expose-gc');
  global.gc();
  global.gc();
  const before = process.memoryUsage();
  // Mantido vivo até o fim do processo: sem isso o GC libera o banco antes de medir.
  const ctx = { adapter: adapter, dbs: [], knexes: [] };
  try {
    await scenarioDef.prepare(ctx, size);
    await scenarioDef.execute(ctx, size);
    global.gc();
    global.gc();
    const after = process.memoryUsage();
    const peak = process.resourceUsage().maxRSS; // KiB no Linux
    return {
      ...base,
      status: 'ok',
      rss_base_mb: MB(before.rss),
      rss_end_mb: MB(after.rss),
      delta_rss_mb: MB(after.rss - before.rss),
      peak_rss_mb: MB(peak * 1024),
      heap_used_mb: MB(after.heapUsed),
      external_mb: MB(after.external),
    };
  } catch (err) {
    return {
      ...base,
      status: classify(err),
      failure: { code: err?.code ?? null, message_text: String(err?.message ?? err).split('\n')[0] },
    };
  }
}

async function principal() {
  const { values } = parseArgs({
    options: {
      lib: { type: 'string' },
      scenario: { type: 'string' },
      n: { type: 'string' },
      mode: { type: 'string', default: 'verify' },
      warmup: { type: 'string' },
      rounds: { type: 'string' },
      'time-max': { type: 'string' },
    },
  });
  if (!values.lib || !values.scenario) throw new Error('uso: --lib <mirage|pg-mem> --scenario <id>');
  const n = values.n ? Number(values.n) : undefined;
  let result;
  if (values.mode === 'verify') {
    result = await verifyRun(values.lib, values.scenario, n);
  } else if (values.mode === 'memory') {
    result = await memoryScenario(values.lib, values.scenario, n);
  } else if (values.mode === 'measure') {
    result = await measureScenario(values.lib, values.scenario, n, {
      warmup: values.warmup !== undefined ? Number(values.warmup) : undefined,
      rounds: values.rounds !== undefined ? Number(values.rounds) : undefined,
      timeMaxS: values['time-max'] !== undefined ? Number(values['time-max']) : undefined,
    });
  } else {
    throw new Error(`modo desconhecido: ${values.mode}`);
  }
  // Espera o stdout (pipe é assíncrono) antes de sair, para não truncar a linha JSON.
  process.stdout.write(JSON.stringify(result) + '\n', () => process.exit(0));
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    process.stderr.write(String(err?.stack ?? err) + '\n');
    process.exit(1);
  });
}
