// Metadados da máquina e das versões, gravados junto com cada resultado.
// Ver docs/PLANO-BENCH.md, seção 2 (ruído da máquina).
import os from 'node:os';
import fs from 'node:fs';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const require = createRequire(import.meta.url);
const ROOT = fileURLToPath(new URL('..', import.meta.url));

function readOptional(path) {
  try {
    return fs.readFileSync(path, 'utf8').trim();
  } catch {
    return null;
  }
}

function commitGit() {
  try {
    return execFileSync('git', ['rev-parse', '--short', 'HEAD'], { cwd: ROOT, encoding: 'utf8' }).trim();
  } catch {
    return null;
  }
}

function binding_modified() {
  try {
    const found = fs.readdirSync(new URL('../lib', import.meta.url)).find((f) => f.endsWith('.node'));
    if (!found) return null;
    return fs.statSync(new URL(`../lib/${found}`, import.meta.url)).mtime.toISOString();
  } catch {
    return null;
  }
}

export function machine() {
  const cpus = os.cpus();
  return {
    date: new Date().toISOString(),
    cpu: cpus[0]?.model ?? null,
    cores: cpus.length,
    ram_total_mb: Math.round(os.totalmem() / 1024 / 1024),
    kernel: os.release(),
    platform_name: `${os.platform()} ${os.arch()}`,
    node: process.version,
    governor: readOptional('/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor'),
    initial_load: os.loadavg().map((x) => Math.round(x * 100) / 100),
    commit: commitGit(),
    binding_modified_at: binding_modified(),
    versions: {
      mirage: require('../package.json').version,
      'pg-mem': require('pg-mem/package.json').version,
      knex: require('knex/package.json').version,
    },
    flags: ['--expose-gc'],
  };
}
