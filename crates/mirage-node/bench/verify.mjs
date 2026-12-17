// Portão de equivalência: roda cada cenário em cada biblioteca, num processo filho, e diz
// se o resultado bate com o esperado. Só cenários `ok` nas duas entram na medição.
// Uso: node bench/verify.mjs [--scenarios C0,C1] [--json <arquivo>]
// Ver docs/PLANO-BENCH.md, etapa 1.
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { scenarios } from './scenarios.mjs';

const execFileAsync = promisify(execFile);
const PROCESS = fileURLToPath(new URL('./process.mjs', import.meta.url));
export const LIBS = ['mirage', 'pg-mem'];

/** Roda um cenário numa biblioteca em processo filho e devolve o JSON impresso. */
export async function runChild(lib, scenarioId, { mode = 'verify', n, extra = [] } = {}) {
  const args = [PROCESS, '--lib', lib, '--scenario', scenarioId, '--mode', mode];
  if (n !== undefined) args.push('--n', String(n));
  args.push(...extra);
  // --expose-gc: o modo medir chama gc() entre as janelas de tempo.
  const { stdout } = await execFileAsync(process.execPath, ['--expose-gc', ...args], {
    maxBuffer: 256 * 1024 * 1024,
    timeout: 15 * 60 * 1000,
  });
  const last = stdout.trim().split('\n').pop();
  return JSON.parse(last);
}

/** Roda o portão para a lista de cenários. Devolve { [cenario]: { [lib]: resultado } }. */
export async function check(ids = scenarios.map((c) => c.id), { progress = () => {} } = {}) {
  const out = {};
  for (const id of ids) {
    out[id] = {};
    for (const lib of LIBS) {
      progress(`${id} / ${lib}`);
      out[id][lib] = await runChild(lib, id);
    }
  }
  return out;
}

/** Cenários que entram na medição: `ok` nas duas bibliotecas. */
export function comparable(result) {
  return Object.keys(result).filter((id) => LIBS.every((l) => result[id][l].status === 'ok'));
}

function rowTable(id, lib, r) {
  const detail = r.status === 'ok' ? '' : ` (${r.failure?.code ?? '-'}: ${r.failure?.message_text ?? 'divergência'})`;
  return `| ${id} | ${lib} | ${r.status}${detail} |`;
}

export function table(result) {
  const rows = ['| cenário | biblioteca | situação |', '|---|---|---|'];
  for (const id of Object.keys(result)) {
    for (const lib of LIBS) rows.push(rowTable(id, lib, result[id][lib]));
  }
  return rows.join('\n');
}

async function principal() {
  const { values } = parseArgs({
    options: { scenarios: { type: 'string' }, json: { type: 'string' } },
  });
  const ids = values.scenarios ? values.scenarios.split(',') : undefined;
  const result = await check(ids, {
    progress: (msg) => process.stderr.write(msg + '\n'),
  });
  console.log(table(result));
  console.log(`\ncomparáveis: ${comparable(result).join(', ') || 'nenhum'}`);
  if (values.json) {
    const { writeFile, mkdir } = await import('node:fs/promises');
    const { dirname } = await import('node:path');
    await mkdir(dirname(values.json), { recursive: true });
    await writeFile(values.json, JSON.stringify(result, null, 2));
  }
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
