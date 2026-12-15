// Metadados da máquina e das versões, gravados junto com cada resultado.
// Ver docs/PLANO-BENCH.md, seção 2 (ruído da máquina).
import os from 'node:os';
import fs from 'node:fs';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const RAIZ = fileURLToPath(new URL('..', import.meta.url));

function lerOpcional(caminho) {
  try {
    return fs.readFileSync(caminho, 'utf8').trim();
  } catch {
    return null;
  }
}

function commitGit() {
  try {
    return execFileSync('git', ['rev-parse', '--short', 'HEAD'], { cwd: RAIZ, encoding: 'utf8' }).trim();
  } catch {
    return null;
  }
}

function dataModificacaoBinding() {
  try {
    const achado = fs.readdirSync(new URL('../lib', import.meta.url)).find((f) => f.endsWith('.node'));
    if (!achado) return null;
    return fs.statSync(new URL(`../lib/${achado}`, import.meta.url)).mtime.toISOString();
  } catch {
    return null;
  }
}

export function maquina() {
  const cpus = os.cpus();
  return {
    data: new Date().toISOString(),
    cpu: cpus[0]?.model ?? null,
    nucleos: cpus.length,
    ram_total_mb: Math.round(os.totalmem() / 1024 / 1024),
    kernel: os.release(),
    plataforma: `${os.platform()} ${os.arch()}`,
    node: process.version,
    governor: lerOpcional('/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor'),
    carga_inicial: os.loadavg().map((x) => Math.round(x * 100) / 100),
    commit: commitGit(),
    binding_modificado_em: dataModificacaoBinding(),
    versoes: {
      mirage: require('../package.json').version,
      'pg-mem': require('pg-mem/package.json').version,
      knex: require('knex/package.json').version,
    },
    flags: ['--expose-gc'],
  };
}
