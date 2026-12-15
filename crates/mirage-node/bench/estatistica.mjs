// Estatística das amostras do bench: mediana, p95 (nearest-rank), mínimo e máximo.
// Ver docs/PLANO-BENCH.md, seção 2.

/** Ordena uma cópia crescente. */
function ordenar(amostras) {
  return [...amostras].sort((a, b) => a - b);
}

export function mediana(amostras) {
  if (amostras.length === 0) throw new Error('sem amostras');
  const s = ordenar(amostras);
  const meio = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[meio] : (s[meio - 1] + s[meio]) / 2;
}

/** p-ésimo percentil pelo método nearest-rank: posição ceil(p/100 * n), 1-based. */
export function percentil(amostras, p) {
  if (amostras.length === 0) throw new Error('sem amostras');
  if (!(p > 0 && p <= 100)) throw new Error('p deve estar em (0, 100]');
  const s = ordenar(amostras);
  const pos = Math.ceil((p / 100) * s.length);
  return s[pos - 1];
}

/** Resumo completo. `n` vai junto porque com poucas rodadas o p95 é quase o máximo. */
export function resumir(amostras) {
  return {
    n: amostras.length,
    mediana: mediana(amostras),
    p95: percentil(amostras, 95),
    minimo: Math.min(...amostras),
    maximo: Math.max(...amostras),
  };
}
