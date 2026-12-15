// Sobe o servidor do protocolo do PostgreSQL pelo binding, com `listen()` numa porta livre.
// Assim o teste usa o mesmo caminho do binding. O binário mirage-server é testado em Rust.
import { Mirage } from '../../index.js';

export async function iniciarServidor() {
  const m = new Mirage();
  const servidor = await m.listen({ port: 0 });
  return {
    porta: servidor.port,
    parar: () => servidor.close(),
  };
}
