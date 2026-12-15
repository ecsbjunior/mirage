import type { Knex } from 'knex';

export * from './binding';

declare module './binding' {
  interface Mirage {
    /** knex ligado a este banco em memória. Chame `knex.destroy()` ao final. */
    createKnex(config?: Omit<Knex.Config, 'client' | 'connection'>): Knex;
  }
}
