// Sobe o mirage-server numa porta livre, para os testes pelo protocolo.
// O binário vem de MIRAGE_SERVER_BIN ou de target/debug/mirage-server.
import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const aqui = path.dirname(fileURLToPath(import.meta.url));
const padrao = path.resolve(aqui, '../../../../../target/debug/mirage-server');

export async function iniciarServidor() {
  const bin = process.env.MIRAGE_SERVER_BIN || padrao;
  const proc = spawn(bin, ['--port', '0'], { stdio: ['ignore', 'pipe', 'pipe'] });

  const porta = await new Promise((resolve, reject) => {
    let saida = '';
    proc.stdout.on('data', (chunk) => {
      saida += chunk;
      const casou = saida.match(/escutando em \S+:(\d+)/);
      if (casou) resolve(Number(casou[1]));
    });
    proc.stderr.on('data', (chunk) => {
      saida += chunk;
    });
    proc.once('error', reject);
    proc.once('exit', (code) => reject(new Error(`mirage-server saiu com ${code}: ${saida}`)));
  });

  return {
    porta,
    parar: () => proc.kill(),
  };
}
