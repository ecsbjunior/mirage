// Portão de equivalência: roda cada cenário em cada biblioteca, num processo filho, e diz
// se o resultado bate com o esperado. Só cenários `ok` nas duas entram na medição.
// Uso: node bench/verificar.mjs [--cenarios C0,C1] [--json <arquivo>]
// Ver docs/PLANO-BENCH.md, etapa 1.
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { cenarios } from './cenarios.mjs';

const execFileAsync = promisify(execFile);
const PROCESSO = fileURLToPath(new URL('./processo.mjs', import.meta.url));
export const LIBS = ['mirage', 'pg-mem'];

/** Roda um cenário numa biblioteca em processo filho e devolve o JSON impresso. */
export async function rodarFilho(lib, cenarioId, { modo = 'conferir', n, extra = [] } = {}) {
  const args = [PROCESSO, '--lib', lib, '--cenario', cenarioId, '--modo', modo];
  if (n !== undefined) args.push('--n', String(n));
  args.push(...extra);
  // --expose-gc: o modo medir chama gc() entre as janelas de tempo.
  const { stdout } = await execFileAsync(process.execPath, ['--expose-gc', ...args], {
    maxBuffer: 256 * 1024 * 1024,
    timeout: 15 * 60 * 1000,
  });
  const ultima = stdout.trim().split('\n').pop();
  return JSON.parse(ultima);
}

/** Roda o portão para a lista de cenários. Devolve { [cenario]: { [lib]: resultado } }. */
export async function verificar(ids = cenarios.map((c) => c.id), { progresso = () => {} } = {}) {
  const out = {};
  for (const id of ids) {
    out[id] = {};
    for (const lib of LIBS) {
      progresso(`${id} / ${lib}`);
      out[id][lib] = await rodarFilho(lib, id);
    }
  }
  return out;
}

/** Cenários que entram na medição: `ok` nas duas bibliotecas. */
export function comparaveis(resultado) {
  return Object.keys(resultado).filter((id) => LIBS.every((l) => resultado[id][l].status === 'ok'));
}

function linhaTabela(id, lib, r) {
  const detalhe = r.status === 'ok' ? '' : ` (${r.erro?.codigo ?? '-'}: ${r.erro?.mensagem ?? 'divergência'})`;
  return `| ${id} | ${lib} | ${r.status}${detalhe} |`;
}

export function tabela(resultado) {
  const linhas = ['| cenário | biblioteca | situação |', '|---|---|---|'];
  for (const id of Object.keys(resultado)) {
    for (const lib of LIBS) linhas.push(linhaTabela(id, lib, resultado[id][lib]));
  }
  return linhas.join('\n');
}

async function principal() {
  const { values } = parseArgs({
    options: { cenarios: { type: 'string' }, json: { type: 'string' } },
  });
  const ids = values.cenarios ? values.cenarios.split(',') : undefined;
  const resultado = await verificar(ids, {
    progresso: (msg) => process.stderr.write(msg + '\n'),
  });
  console.log(tabela(resultado));
  console.log(`\ncomparáveis: ${comparaveis(resultado).join(', ') || 'nenhum'}`);
  if (values.json) {
    const { writeFile, mkdir } = await import('node:fs/promises');
    const { dirname } = await import('node:path');
    await mkdir(dirname(values.json), { recursive: true });
    await writeFile(values.json, JSON.stringify(resultado, null, 2));
  }
}

if (import.meta.url === `file://${process.argv[1]}`) {
  principal().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
