// Processo filho do bench: roda UM cenário numa biblioteca e imprime uma linha JSON.
// Uso: node bench/processo.mjs --lib <mirage|pg-mem> --cenario <id> [--n N] --modo conferir
// Ver docs/PLANO-BENCH.md, seções 2 e 5.
import { parseArgs } from 'node:util';
import { canonico } from './dados.mjs';
import { porId, fechar } from './cenarios.mjs';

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

async function principal() {
  const { values } = parseArgs({
    options: {
      lib: { type: 'string' },
      cenario: { type: 'string' },
      n: { type: 'string' },
      modo: { type: 'string', default: 'conferir' },
    },
  });
  if (!values.lib || !values.cenario) throw new Error('uso: --lib <mirage|pg-mem> --cenario <id>');
  if (values.modo !== 'conferir') throw new Error(`modo ainda não implementado: ${values.modo}`);
  const resultado = await conferir(values.lib, values.cenario, values.n ? Number(values.n) : undefined);
  // Espera o stdout (pipe é assíncrono) antes de sair, para não truncar a linha JSON.
  process.stdout.write(JSON.stringify(resultado) + '\n', () => process.exit(0));
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    process.stderr.write(String(err?.stack ?? err) + '\n');
    process.exit(1);
  });
}
