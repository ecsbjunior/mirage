// Orquestrador do bench: roda o portão de equivalência, mede só os cenários `ok` nas duas bibliotecas,
// alterna a ordem em cada repetição e grava tudo em JSON.
// Uso: node bench/run.mjs [--repetitions R] [--scenarios C0,C1] [--fast] [--output <arquivo>]
// Ver docs/PLANO-BENCH.md, etapa 4.
import { parseArgs } from 'node:util';
import { mkdir, writeFile } from 'node:fs/promises';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { check, comparable, runChild, LIBS, table } from './verify.mjs';
import { machine } from './machine.mjs';
import { scenarios } from './scenarios.mjs';
import { generate } from './report.mjs';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

/** Modo rápido: poucos ciclos e só os cenários de até 1000 linhas, para validar o fluxo. */
const FAST = { warmup: 1, rounds: 3, timeMaxS: 30 };

/** Ordem de cada repetição: alterna qual biblioteca roda primeiro. */
export function orderOfRepetition(r) {
  return r % 2 === 0 ? [...LIBS] : [...LIBS].reverse();
}

export async function execute({ repetitions = 1, ids, fast = false, progress = () => {} } = {}) {
  const target = ids ?? scenarios.map((c) => c.id);
  const gate = await check(target, { progress });
  const comparableIds = comparable(gate);
  const outside = [];
  for (const id of Object.keys(gate)) {
    if (comparableIds.includes(id)) continue;
    // Cenário fora da comparação: mostra o resultado de cada lado, inclusive o que funcionou.
    for (const lib of LIBS) outside.push({ scenario: id, library: lib, ...gate[id][lib] });
  }
  const use = fast
    ? comparableIds.filter((id) => ['C0', 'C1'].includes(id) || (scenarios.find((c) => c.id === id)?.n ?? 0) <= 1000)
    : comparableIds;
  // Modo completo: limite de 240 s por cenário e biblioteca, para o C2 unitário em pg-mem não travar a execução.
  const params = fast ? FAST : { timeMaxS: 240 };

  const time = {};
  for (const id of use) {
    time[id] = Object.fromEntries(LIBS.map((l) => [l, []]));
    for (let r = 0; r < repetitions; r++) {
      for (const lib of orderOfRepetition(r)) {
        progress(`tempo ${id} / ${lib} / rep ${r + 1}`);
        const n = scenarios.find((c) => c.id === id)?.n;
        const extra = [];
        if (params.warmup !== undefined) extra.push('--warmup', String(params.warmup));
        if (params.rounds !== undefined) extra.push('--rounds', String(params.rounds));
        if (params.timeMaxS !== undefined) extra.push('--time-max', String(params.timeMaxS));
        time[id][lib].push(await runChild(lib, id, { mode: 'measure', n, extra }));
      }
    }
  }

  const memory = {};
  for (const id of use) {
    memory[id] = {};
    for (const lib of LIBS) {
      progress(`memória ${id} / ${lib}`);
      const n = scenarios.find((c) => c.id === id)?.n;
      memory[id][lib] = await runChild(lib, id, { mode: 'memory', n });
    }
  }

  return {
    machineInfo: machine(),
    parameters: { repetitions, fast },
    gate,
    comparable: use,
    outside,
    time,
    memory,
  };
}

async function principal() {
  const { values } = parseArgs({
    options: {
      repetitions: { type: 'string', default: '1' },
      scenarios: { type: 'string' },
      fast: { type: 'boolean', default: false },
      output: { type: 'string' },
    },
  });
  const ids = values.scenarios ? values.scenarios.split(',') : undefined;
  const result = await execute({
    repetitions: Number(values.repetitions),
    ids,
    fast: values.fast,
    progress: (m) => process.stderr.write(m + '\n'),
  });
  // --output é o relatório Markdown; o JSON com os dados brutos fica ao lado, com extensão .json.
  const md = resolve(ROOT, values.output ?? 'bench/results/ultimo.md');
  const json = md.replace(/\.md$/, '') + '.json';
  await mkdir(dirname(md), { recursive: true });
  await writeFile(json, JSON.stringify(result, null, 2));
  await writeFile(md, generate(result));
  console.log(table(result.gate));
  console.log(`\ncomparáveis medidos: ${result.comparable.join(', ') || 'nenhum'}`);
  console.log(`relatório: ${md}`);
  console.log(`dados brutos: ${json}`);
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
