import type { Knex } from 'knex';

export * from './binding';

/** Resultado de `query`: linhas, metadados das colunas, contagem e a tag do comando. */
export interface QueryResult {
  rows: Record<string, unknown>[];
  fields: {
    name: string;
    type: string;
    /** OID do tipo, como o `pg` devolve. Só em `MirageSession.query`. */
    dataTypeID?: number;
    dataTypeSize?: number;
  }[];
  rowCount: number;
  command: string;
}

declare module './binding' {
  interface Mirage {
    /** Executa SQL e devolve o último resultado. Lança um Error cuja `code` é o SQLSTATE. */
    query(sql: string, params?: unknown[] | null): QueryResult;
    /** knex ligado a este banco em memória. Chame `knex.destroy()` ao final. */
    createKnex(
      config?: Omit<Knex.Config, 'client' | 'connection' | 'typeParsers'> & {
        /** TypeParsers por OID, como `pg.types.setTypeParser`. Só desta instância. */
        typeParsers?: Record<number, (valor: string) => unknown>;
      },
    ): Knex;
  }
  interface MirageSession {
    query(sql: string, params?: unknown[] | null): QueryResult;
  }
}
