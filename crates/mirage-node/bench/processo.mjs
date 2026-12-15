// Processo filho do bench: roda UM cenário numa biblioteca e imprime uma linha JSON.
// Uso: node bench/processo.mjs --lib <mirage|pg-mem> --cenario <id> [--n N] --modo conferir
// Ver docs/PLANO-BENCH.md, seções 2 e 5.
import { parseArgs } from 'node:util';
import { canonico } from './dados.mjs';
import { porId, fechar } from './cenarios.mjs';
import { medir, parametrosPadrao } from './medir.mjs';
import { resumir } from './estatistica.mjs';

const ADAPTADORES = {
  mirage: () => import('./adaptadores/mirage.mjs'),
  'pg-mem': () => import('./adaptadores/pg-mem.mjs'),
};

/** Classifica um erro: `sem suporte` quando a biblioteca não implementa o comando, `erro` nos demais. */
export function classificar(err) {
  const msg = String(err?.message ?? err);
  const naoSuportado =
    err?.code === '0A000' ||
    /feature not supported|not supported|Your query failed to parse/i.test(msg);
  return naoSuportado ? 'sem suporte' : 'erro';
}

export async function conferir(libNome, cenarioId, n) {
  const cen = porId(cenarioId);
  const tamanho = n ?? cen.n;
  const adaptador = await ADAPTADORES[libNome]();
  const ctx = { adapter: adaptador, bancos: [], knexes: [] };
  const base = { lib: libNome, versao: adaptador.versao(), cenario: cen.id, n: tamanho };
  try {
    await cen.preparar(ctx, tamanho);
    await cen.executar(ctx, tamanho);
    const observado = await cen.observar(ctx, tamanho);
    const esperado = cen.esperado(tamanho);
    const ok = canonico(observado) === canonico(esperado);
    return { ...base, status: ok ? 'ok' : 'diverge', observado, esperado };
  } catch (err) {
    return {
      ...base,
      status: classificar(err),
      erro: { codigo: err?.code ?? null, mensagem: String(err?.message ?? err).split('\n')[0] },
    };
  } finally {
    await fechar(ctx);
  }
}

/** Modo medir: mede o cenário e reconfere o resultado no fim. */
export async function medirCenario(libNome, cenarioId, n, opcoes = {}) {
  const cen = porId(cenarioId);
  const tamanho = n ?? cen.n;
  const adaptador = await ADAPTADORES[libNome]();
  const padrao = parametrosPadrao(tamanho);
  const aquecimento = opcoes.aquecimento ?? padrao.aquecimento;
  const rodadas = opcoes.rodadas ?? padrao.rodadas;
  const base = { lib: libNome, versao: adaptador.versao(), cenario: cen.id, n: tamanho, modo: 'medir' };
  try {
    const m = await medir(cen, adaptador, tamanho, {
      aquecimento,
      rodadas,
      tempoMaxMs: (opcoes.tempoMaxS ?? 0) * 1000,
    });
    // Reconferência depois de medir: o cenário precisa continuar correto sob carga.
    const conf = await conferir(libNome, cenarioId, tamanho);
    return {
      ...base,
      status: conf.status,
      aquecimento,
      rodadas_pedidas: rodadas,
      fria_ms: m.fria_ms,
      amostras_ms: m.amostras_ms,
      gc_ms: m.gc_ms,
      estatisticas: resumir(m.amostras_ms),
      estatisticas_gc: resumir(m.gc_ms.length ? m.gc_ms : [0]),
      parou_por_tempo: m.parou_por_tempo,
      ...(conf.status === 'ok' ? {} : { erro: conf.erro, confere: conf.status }),
    };
  } catch (err) {
    return {
      ...base,
      status: classificar(err),
      erro: { codigo: err?.code ?? null, mensagem: String(err?.message ?? err).split('\n')[0] },
    };
  }
}

const MB = (bytes) => Math.round((bytes / 1024 / 1024) * 100) / 100;

/**
 * Modo memoria: uma execução só, com o banco mantido vivo, e a memória antes e depois.
 * O RSS é a medida principal: os dados do mirage ficam no heap do Rust, que o heapUsed não vê.
 * Roda num processo próprio para o malloc não somar rodadas.
 */
export async function memoriaCenario(libNome, cenarioId, n) {
  const cen = porId(cenarioId);
  const tamanho = n ?? cen.n;
  const adaptador = await ADAPTADORES[libNome]();
  const base = { lib: libNome, versao: adaptador.versao(), cenario: cen.id, n: tamanho, modo: 'memoria' };
  if (typeof global.gc !== 'function') throw new Error('rode com --expose-gc');
  global.gc();
  global.gc();
  const antes = process.memoryUsage();
  // Mantido vivo até o fim do processo: sem isso o GC libera o banco antes de medir.
  const ctx = { adapter: adaptador, bancos: [], knexes: [] };
  try {
    await cen.preparar(ctx, tamanho);
    await cen.executar(ctx, tamanho);
    global.gc();
    global.gc();
    const depois = process.memoryUsage();
    const pico = process.resourceUsage().maxRSS; // KiB no Linux
    return {
      ...base,
      status: 'ok',
      rss_base_mb: MB(antes.rss),
      rss_fim_mb: MB(depois.rss),
      delta_rss_mb: MB(depois.rss - antes.rss),
      pico_rss_mb: MB(pico * 1024),
      heap_used_mb: MB(depois.heapUsed),
      external_mb: MB(depois.external),
    };
  } catch (err) {
    return {
      ...base,
      status: classificar(err),
      erro: { codigo: err?.code ?? null, mensagem: String(err?.message ?? err).split('\n')[0] },
    };
  }
}

async function principal() {
  const { values } = parseArgs({
    options: {
      lib: { type: 'string' },
      cenario: { type: 'string' },
      n: { type: 'string' },
      modo: { type: 'string', default: 'conferir' },
      aquecimento: { type: 'string' },
      rodadas: { type: 'string' },
      'tempo-max': { type: 'string' },
    },
  });
  if (!values.lib || !values.cenario) throw new Error('uso: --lib <mirage|pg-mem> --cenario <id>');
  const n = values.n ? Number(values.n) : undefined;
  let resultado;
  if (values.modo === 'conferir') {
    resultado = await conferir(values.lib, values.cenario, n);
  } else if (values.modo === 'memoria') {
    resultado = await memoriaCenario(values.lib, values.cenario, n);
  } else if (values.modo === 'medir') {
    resultado = await medirCenario(values.lib, values.cenario, n, {
      aquecimento: values.aquecimento !== undefined ? Number(values.aquecimento) : undefined,
      rodadas: values.rodadas !== undefined ? Number(values.rodadas) : undefined,
      tempoMaxS: values['tempo-max'] !== undefined ? Number(values['tempo-max']) : undefined,
    });
  } else {
    throw new Error(`modo desconhecido: ${values.modo}`);
  }
  // Espera o stdout (pipe é assíncrono) antes de sair, para não truncar a linha JSON.
  process.stdout.write(JSON.stringify(resultado) + '\n', () => process.exit(0));
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    process.stderr.write(String(err?.stack ?? err) + '\n');
    process.exit(1);
  });
}
