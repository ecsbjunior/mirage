// Suíte de knex compartilhada entre o caminho pelo protocolo (wire) e o caminho em memória.
// Não casa com *.test.mjs: os arquivos de entrada chamam registrarSuiteKnex com a fábrica.
// Ver ADR 0003, decisão 6, e o plano docs/PLANO-KNEX-EM-MEMORIA.md, etapa 5.
import { describe, test, before, after } from 'node:test';
import assert from 'node:assert/strict';

/**
 * @param {string} caminho  'protocolo' ou 'memoria'; vai só no nome do describe
 * @param {{ criar: (config?: object) => Promise<any>, destruir: (knex: any) => Promise<void> }} fabrica
 */
export function registrarSuiteKnex(caminho, { criar, destruir }) {
  describe(`knex (${caminho})`, () => {
    let knex;

    before(async () => {
      knex = await criar();
    });

    after(async () => {
      await destruir(knex);
    });

    test('create table, insert e select com where, order, limit e offset', async () => {
      await knex.schema.createTable('usuarios', (t) => {
        t.integer('id');
        t.text('nome');
        t.boolean('ativo');
        t.double('nota');
        t.bigInteger('visitas');
      });
      await knex('usuarios').insert([
        { id: 1, nome: 'Ana', ativo: true, nota: 9.5, visitas: 10 },
        { id: 2, nome: 'Bruno', ativo: false, nota: 7, visitas: 3 },
        { id: 3, nome: 'Carla', ativo: true, nota: 8.25, visitas: 0 },
      ]);
      const linhas = await knex('usuarios')
        .where('id', '>', 1)
        .orderBy('id', 'desc')
        .limit(1)
        .offset(1);
      assert.deepEqual(linhas, [{ id: 2, nome: 'Bruno', ativo: false, nota: 7, visitas: '3' }]);
    });

    test('increments, string(n), whereIn e chave repetida com erro 23505', async () => {
      await knex.schema.createTable('contas', (t) => {
        t.increments('id');
        t.string('nome', 20).notNullable();
        t.bigInteger('saldo');
      });
      await knex('contas').insert([
        { nome: 'Ana', saldo: 10 },
        { nome: 'Bruno', saldo: 5 },
        { nome: 'Carla', saldo: 0 },
      ]);
      assert.deepEqual(await knex('contas').whereIn('id', [1, 3]).orderBy('id'), [
        { id: 1, nome: 'Ana', saldo: '10' },
        { id: 3, nome: 'Carla', saldo: '0' },
      ]);
      await assert.rejects(
        knex('contas').insert({ id: 1, nome: 'repetida', saldo: 0 }),
        (err) => err.code === '23505',
      );
      await assert.rejects(
        knex('contas').insert({ nome: 'x'.repeat(21), saldo: 0 }),
        (err) => err.code === '22001',
      );
    });

    test('insert com chaves diferentes: DEFAULT misturado com $n', async () => {
      await knex('contas').insert([{ nome: 'Dani' }, { id: 50, nome: 'Eva', saldo: 7 }]);
      // Os INSERTs que falharam antes gastaram valores do serial (como no Postgres): o id de
      // Dani só precisa ter vindo do serial, depois de 3.
      const [dani] = await knex('contas').where('nome', 'Dani');
      assert.ok(dani.id > 3, `id de Dani veio do serial: ${dani.id}`);
      assert.equal(dani.saldo, null);
      const [eva] = await knex('contas').where('nome', 'Eva');
      assert.deepEqual(eva, { id: 50, nome: 'Eva', saldo: '7' });
    });

    test('float() gera real, ainda sem suporte: erro 0A000 com mensagem clara', async () => {
      await assert.rejects(
        knex.schema.createTable('sem_real', (t) => {
          t.float('nota');
        }),
        (err) => err.code === '0A000' && /real/i.test(err.message),
      );
    });

    test('raw: command e rowCount de SELECT e de INSERT', async () => {
      const sel = await knex.raw('select 1 as n');
      assert.equal(sel.command, 'SELECT');
      assert.equal(sel.rowCount, 1);
      assert.equal(sel.rows[0].n, 1);
      const ins = await knex.raw('insert into usuarios (id, nome) values (9, ?)', ['Zeca']);
      assert.equal(ins.command, 'INSERT');
      assert.equal(ins.rowCount, 1);
    });

    test("'abc' em coluna int4 dá erro 22P02", async () => {
      await assert.rejects(
        knex('usuarios').where('id', 'abc'),
        (err) => err.code === '22P02',
      );
    });

    test('knex.transaction: commit persiste e a linha some depois do teste', async () => {
      await knex.transaction(async (trx) => {
        await trx('usuarios').insert({ id: 10, nome: 'Tx', ativo: true });
        // Dentro da transação a própria escrita é visível.
        assert.equal((await trx('usuarios').where('id', 10)).length, 1);
      });
      assert.equal((await knex('usuarios').where('id', 10)).length, 1);
      // Limpa a linha para não mudar o estado final dos testes seguintes.
      await knex('usuarios').where('id', 10).del();
    });

    test('knex.transaction: erro no callback faz rollback e repassa o erro', async () => {
      await assert.rejects(
        knex.transaction(async (trx) => {
          await trx('usuarios').insert({ id: 11, nome: 'Desfeita', ativo: true });
          throw new Error('cancelar');
        }),
        (err) => err.message === 'cancelar',
      );
      assert.equal((await knex('usuarios').where('id', 11)).length, 0);
    });

    test('knex.transaction: erro SQL dentro da transação aborta e faz rollback', async () => {
      await assert.rejects(
        knex.transaction(async (trx) => {
          await trx('usuarios').insert({ id: 12, nome: 'Aborta', ativo: true });
          // usuarios não tem chave: o erro vem de um valor que não é int4.
          await trx('usuarios').insert({ id: 'abc', nome: 'inválido', ativo: true });
        }),
        (err) => err.code === '22P02',
      );
      assert.equal((await knex('usuarios').where('id', 12)).length, 0);
    });

    test('insert e update com returning devolvem as linhas afetadas', async () => {
      assert.deepEqual(
        await knex('usuarios').insert({ id: 11, nome: 'Ret', ativo: true }).returning('id'),
        [{ id: 11 }],
      );
      assert.deepEqual(
        await knex('usuarios').where('id', 11).update({ nome: 'Ret 2' }, ['id', 'nome']),
        [{ id: 11, nome: 'Ret 2' }],
      );
      await knex('usuarios').where('id', 11).del();
    });

    test('update e del: contagem de linhas afetadas e estado final', async () => {
      assert.equal(await knex('usuarios').where('id', 2).update({ nome: 'Bruno 2' }), 1);
      assert.equal(await knex('usuarios').where('id', 99).update({ nome: 'x' }), 0);
      assert.equal(await knex('usuarios').where('id', 99).del(), 0);
      assert.equal(await knex('usuarios').where('id', 3).del(), 1);
      assert.deepEqual(await knex('usuarios').select('id', 'nome').orderBy('id'), [
        { id: 1, nome: 'Ana' },
        { id: 2, nome: 'Bruno 2' },
        { id: 9, nome: 'Zeca' },
      ]);
    });

    test('count(*) via knex: contagem como texto, como no pg', async () => {
      const [{ n }] = await knex('usuarios').count('* as n');
      assert.equal(n, '3');
    });

    test('schema por instância: searchPath diferente isola as tabelas', async () => {
      await knex.raw('create schema suite_a; create schema suite_b;');
      const a = await criar({ searchPath: ['suite_a'] });
      const b = await criar({ searchPath: ['suite_b'] });
      try {
        await a.schema.createTable('itens', (t) => t.integer('x'));
        await a('itens').insert({ x: 1 });
        assert.equal((await a('itens')).length, 1);
        await assert.rejects(b('itens'), (err) => err.code === '42P01');
      } finally {
        await destruir(a);
        await destruir(b);
      }
    });
  });
}
