// Estatística das amostras do bench: mediana, p95 (nearest-rank), mínimo e máximo.
// Ver docs/PLANO-BENCH.md, seção 2.

/** Ordena uma cópia crescente. */
function sort(samples) {
  return [...samples].sort((a, b) => a - b);
}

export function median(samples) {
  if (samples.length === 0) throw new Error('sem amostras');
  const s = sort(samples);
  const middle = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[middle] : (s[middle - 1] + s[middle]) / 2;
}

/** p-ésimo percentil pelo método nearest-rank: posição ceil(p/100 * n), 1-based. */
export function percentile(samples, p) {
  if (samples.length === 0) throw new Error('sem amostras');
  if (!(p > 0 && p <= 100)) throw new Error('p deve estar em (0, 100]');
  const s = sort(samples);
  const pos = Math.ceil((p / 100) * s.length);
  return s[pos - 1];
}

/** Resumo completo. `n` vai junto porque com poucas rodadas o p95 é quase o máximo. */
export function summarize(samples) {
  return {
    n: samples.length,
    median: median(samples),
    p95: percentile(samples, 95),
    min_value: Math.min(...samples),
    max_value: Math.max(...samples),
  };
}
