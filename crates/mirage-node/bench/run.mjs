// Orquestrador do bench: roda o portão de equivalência, mede só os cenários `ok` nas duas bibliotecas,
// alterna a ordem em cada repetição e grava tudo em JSON.
// Uso: node bench/run.mjs [--repeticoes R] [--cenarios C0,C1] [--rapido] [--saida <arquivo>]
// Ver docs/PLANO-BENCH.md, etapa 4.
import { parseArgs } from 'node:util';
import { mkdir, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { verificar, comparaveis, rodarFilho, LIBS, tabela } from './verificar.mjs';
import { maquina } from './maquina.mjs';
import { cenarios } from './cenarios.mjs';
import { gerar } from './relatorio.mjs';

const RAIZ = fileURLToPath(new URL('..', import.meta.url));

/** Modo rápido: poucos ciclos e só os cenários de até 1000 linhas, para validar o fluxo. */
const RAPIDO = { aquecimento: 1, rodadas: 3, tempoMaxS: 30 };

/** Ordem de cada repetição: alterna qual biblioteca roda primeiro. */
export function ordemDaRepeticao(r) {
  return r % 2 === 0 ? [...LIBS] : [...LIBS].reverse();
}

export async function executar({ repeticoes = 1, ids, rapido = false, progresso = () => {} } = {}) {
  const alvo = ids ?? cenarios.map((c) => c.id);
  const gate = await verificar(alvo, { progresso });
  const comparaveisIds = comparaveis(gate);
  const fora = [];
  for (const id of Object.keys(gate)) {
    if (comparaveisIds.includes(id)) continue;
    // Cenário fora da comparação: mostra o resultado de cada lado, inclusive o que funcionou.
    for (const lib of LIBS) fora.push({ cenario: id, biblioteca: lib, ...gate[id][lib] });
  }
  const usar = rapido
    ? comparaveisIds.filter((id) => ['C0', 'C1'].includes(id) || (cenarios.find((c) => c.id === id)?.n ?? 0) <= 1000)
    : comparaveisIds;
  // Modo completo: limite de 240 s por cenário e biblioteca, para o C2 unitário em pg-mem não travar a execução.
  const parametros = rapido ? RAPIDO : { tempoMaxS: 240 };

  const tempo = {};
  for (const id of usar) {
    tempo[id] = Object.fromEntries(LIBS.map((l) => [l, []]));
    for (let r = 0; r < repeticoes; r++) {
      for (const lib of ordemDaRepeticao(r)) {
        progresso(`tempo ${id} / ${lib} / rep ${r + 1}`);
        const n = cenarios.find((c) => c.id === id)?.n;
        const extra = [];
        if (parametros.aquecimento !== undefined) extra.push('--aquecimento', String(parametros.aquecimento));
        if (parametros.rodadas !== undefined) extra.push('--rodadas', String(parametros.rodadas));
        if (parametros.tempoMaxS !== undefined) extra.push('--tempo-max', String(parametros.tempoMaxS));
        tempo[id][lib].push(await rodarFilho(lib, id, { modo: 'medir', n, extra }));
      }
    }
  }

  const memoria = {};
  for (const id of usar) {
    memoria[id] = {};
    for (const lib of LIBS) {
      progresso(`memória ${id} / ${lib}`);
      const n = cenarios.find((c) => c.id === id)?.n;
      memoria[id][lib] = await rodarFilho(lib, id, { modo: 'memoria', n });
    }
  }

  return {
    maquina: maquina(),
    parametros: { repeticoes, rapido },
    gate,
    comparaveis: usar,
    fora,
    tempo,
    memoria,
  };
}

async function principal() {
  const { values } = parseArgs({
    options: {
      repeticoes: { type: 'string', default: '1' },
      cenarios: { type: 'string' },
      rapido: { type: 'boolean', default: false },
      saida: { type: 'string' },
    },
  });
  const ids = values.cenarios ? values.cenarios.split(',') : undefined;
  const resultado = await executar({
    repeticoes: Number(values.repeticoes),
    ids,
    rapido: values.rapido,
    progresso: (m) => process.stderr.write(m + '\n'),
  });
  // --saida é o relatório Markdown; o JSON com os dados brutos fica ao lado, com extensão .json.
  const md = resolve(RAIZ, values.saida ?? 'bench/resultados/ultimo.md');
  const json = md.replace(/\.md$/, '') + '.json';
  await mkdir(dirname(md), { recursive: true });
  await writeFile(json, JSON.stringify(resultado, null, 2));
  await writeFile(md, gerar(resultado));
  console.log(tabela(resultado.gate));
  console.log(`\ncomparáveis medidos: ${resultado.comparaveis.join(', ') || 'nenhum'}`);
  console.log(`relatório: ${md}`);
  console.log(`dados brutos: ${json}`);
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
