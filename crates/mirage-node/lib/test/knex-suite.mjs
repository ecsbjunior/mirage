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
    test('dropTable e dropTableIfExists', async () => {
      await knex.schema.createTable('tmp_drop', (t) => t.integer('a'));
      await knex.schema.dropTable('tmp_drop');
      await assert.rejects(knex('tmp_drop'), (err) => err.code === '42P01');
      // Tabela que não existe: dropTableIfExists não dá erro.
      await knex.schema.dropTableIfExists('tmp_drop');
    });

    test('alterTable: duas colunas numa instrução, com default constante', async () => {
      await knex.schema.createTable('tmp_alter', (t) => t.integer('id'));
      await knex('tmp_alter').insert({ id: 1 });
      await knex.schema.alterTable('tmp_alter', (t) => {
        t.text('nome').defaultTo('sem nome');
        t.integer('nota');
      });
      const [linha] = await knex('tmp_alter');
      assert.deepEqual(linha, { id: 1, nome: 'sem nome', nota: null });
      await knex.schema.dropTable('tmp_alter');
    });

    test('unique e index no createTable: unicidade imposta, NULL repete', async () => {
      await knex.schema.createTable('tmp_uni', (t) => {
        t.integer('id');
        t.text('email').unique();
        t.integer('cidade');
        t.index(['cidade']);
      });
      await knex('tmp_uni').insert({ id: 1, email: 'a@x', cidade: 1 });
      await assert.rejects(
        knex('tmp_uni').insert({ id: 2, email: 'a@x', cidade: 2 }),
        (err) => err.code === '23505',
      );
      await knex('tmp_uni').insert([
        { id: 3, email: null, cidade: 1 },
        { id: 4, email: null, cidade: 1 },
      ]);
      await knex.schema.dropTable('tmp_uni');
    });

    test('timestamp: Date vai e volta como o mesmo instante, nas duas variantes', async () => {
      await knex.schema.createTable('tmp_datas', (t) => {
        t.integer('id');
        t.timestamp('quando', { useTz: true });
        t.timestamp('local', { useTz: false });
      });
      const instante = new Date('2026-12-15T10:00:00.250Z');
      await knex('tmp_datas').insert({ id: 1, quando: instante, local: instante });
      const [linha] = await knex('tmp_datas').where('id', 1);
      assert.ok(linha.quando instanceof Date, 'timestamptz volta como Date');
      assert.equal(linha.quando.getTime(), instante.getTime());
      assert.ok(linha.local instanceof Date, 'timestamp volta como Date');
      assert.equal(linha.local.getTime(), instante.getTime());
      // Comparação com Date como parâmetro.
      const depois = await knex('tmp_datas').where('quando', '>', new Date('2026-12-15T09:00:00Z'));
      assert.equal(depois.length, 1);
      await knex.schema.dropTable('tmp_datas');
    });

    test('timestamps(true, true) e knex.fn.now(): o banco preenche as datas', async () => {
      await knex.schema.createTable('tmp_ts', (t) => {
        t.integer('id');
        t.timestamps(true, true);
      });
      const antes = Date.now() - 1000;
      await knex('tmp_ts').insert({ id: 1 });
      const [linha] = await knex('tmp_ts');
      assert.ok(linha.created_at instanceof Date && linha.updated_at instanceof Date);
      assert.ok(linha.created_at.getTime() >= antes, 'created_at é agora');
      await knex('tmp_ts').where('id', 1).update({ updated_at: knex.fn.now() });
      const [depois] = await knex('tmp_ts');
      assert.ok(depois.updated_at.getTime() >= linha.updated_at.getTime());
      await knex.schema.dropTable('tmp_ts');
    });

    test('hasTable e hasColumn (information_schema por baixo)', async () => {
      await knex.schema.createTable('tmp_has', (t) => t.integer('a'));
      assert.equal(await knex.schema.hasTable('tmp_has'), true);
      assert.equal(await knex.schema.hasTable('tmp_nao_existe'), false);
      assert.equal(await knex.schema.hasColumn('tmp_has', 'a'), true);
      assert.equal(await knex.schema.hasColumn('tmp_has', 'b'), false);
      await knex.schema.dropTable('tmp_has');
    });

    test('uuid por parâmetro: maiúsculas entram, saída minúscula, where por texto, erros', async () => {
      await knex.schema.createTable('tmp_uuid', (t) => {
        t.uuid('id').primary();
        t.text('nome');
        t.uuid('codigo').unique();
      });
      const up = 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11';
      await knex('tmp_uuid').insert({ id: up, nome: 'um', codigo: null });
      const [linha] = await knex('tmp_uuid').where('id', up);
      assert.equal(linha.id, up.toLowerCase());
      assert.equal((await knex('tmp_uuid').where('id', up.toLowerCase())).length, 1);
      await assert.rejects(
        knex('tmp_uuid').insert({ id: up, nome: 'dup', codigo: null }),
        (err) => err.code === '23505',
      );
      await assert.rejects(
        knex('tmp_uuid').insert({ id: 'abc', nome: 'x', codigo: null }),
        (err) => err.code === '22P02',
      );
      await knex.schema.dropTable('tmp_uuid');
    });

    test('jsonb: objeto entra e sai como objeto', async () => {
      await knex.schema.createTable('tmp_json', (t) => {
        t.integer('id').primary();
        t.jsonb('doc').nullable();
      });
      await knex('tmp_json').insert({ id: 1, doc: { b: 1, a: [1, 2], nome: 'é' } });
      const [linha] = await knex('tmp_json').where('id', 1);
      assert.deepEqual(linha.doc, { a: [1, 2], b: 1, nome: 'é' });
      await knex.schema.dropTable('tmp_json');
    });

    test('onConflict com merge e ignore pelo knex', async () => {
      await knex.schema.createTable('tmp_upsert', (t) => {
        t.integer('empresa');
        t.integer('produto');
        t.bigInteger('quantidade');
        t.unique(['empresa', 'produto']);
      });
      await knex('tmp_upsert').insert({ empresa: 1, produto: 1, quantidade: 5 });
      await knex('tmp_upsert')
        .insert({ empresa: 1, produto: 1, quantidade: 3 })
        .onConflict(['empresa', 'produto'])
        .merge({ quantidade: knex.raw('?? + ?', ['tmp_upsert.quantidade', 3]) });
      await knex('tmp_upsert')
        .insert({ empresa: 1, produto: 1, quantidade: 1 })
        .onConflict(['empresa', 'produto'])
        .ignore();
      const linhas = await knex('tmp_upsert');
      assert.equal(linhas.length, 1);
      assert.equal(String(linhas[0].quantidade), '8');
      await knex.schema.dropTable('tmp_upsert');
    });

    test('chave estrangeira pelo knex: 23503 e onDelete cascade', async () => {
      await knex.schema.createTable('tmp_pai', (t) => t.integer('id').primary());
      await knex.schema.createTable('tmp_filho', (t) => {
        t.integer('id').primary();
        t.integer('pai_id').references('id').inTable('tmp_pai').onDelete('CASCADE');
      });
      await knex('tmp_pai').insert([{ id: 1 }, { id: 2 }]);
      await knex('tmp_filho').insert([{ id: 10, pai_id: 1 }, { id: 11, pai_id: 2 }]);
      await assert.rejects(
        knex('tmp_filho').insert({ id: 12, pai_id: 99 }),
        (err) => err.code === '23503',
      );
      await knex('tmp_pai').where('id', 1).del();
      assert.deepEqual((await knex('tmp_filho').orderBy('id')).map((r) => r.id), [11]);
      await knex.schema.dropTable('tmp_filho');
      await knex.schema.dropTable('tmp_pai');
    });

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

    test('join pelo knex: inner, left, alias, where com parâmetro e order by qualificado', async () => {
      await knex.schema.createTable('jk_a', (t) => {
        t.integer('id');
        t.text('nome');
      });
      await knex.schema.createTable('jk_b', (t) => {
        t.integer('id');
        t.integer('a_id');
        t.integer('valor');
      });
      await knex('jk_a').insert([
        { id: 1, nome: 'x' },
        { id: 2, nome: 'y' },
      ]);
      await knex('jk_b').insert([
        { id: 1, a_id: 1, valor: 5 },
        { id: 2, a_id: 1, valor: 7 },
      ]);
      const rows = await knex('jk_a as a')
        .join('jk_b as b', 'b.a_id', 'a.id')
        .select('a.nome', 'b.valor')
        .where('b.valor', '>', 5)
        .orderBy('b.id');
      assert.deepEqual(rows, [{ nome: 'x', valor: 7 }]);

      const left = await knex('jk_a as a')
        .leftJoin('jk_b as b', 'b.a_id', 'a.id')
        .select('a.id', 'b.valor')
        .orderBy([{ column: 'a.id' }, { column: 'b.id' }]);
      assert.deepEqual(
        left.map((r) => [r.id, r.valor]),
        [
          [1, 5],
          [1, 7],
          [2, null],
        ],
      );

      // Parâmetro dentro do ON (andOnVal gera $n na condição de junção).
      const comParamNoOn = await knex('jk_a as a')
        .join('jk_b as b', function () {
          this.on('b.a_id', '=', 'a.id').andOnVal('b.valor', '>', 6);
        })
        .select('a.nome', 'b.valor');
      assert.deepEqual(comParamNoOn, [{ nome: 'x', valor: 7 }]);
    });

    test('whereBetween com datas e números pelo knex', async () => {
      await knex.schema.createTable('bw', (t) => {
        t.integer('id');
        t.timestamp('quando');
        t.integer('valor');
      });
      await knex('bw').insert([
        { id: 1, quando: new Date('2026-03-01T10:00:00Z'), valor: 3 },
        { id: 2, quando: new Date('2026-06-01T00:00:00Z'), valor: 8 },
        { id: 3, quando: new Date('2027-01-01T00:00:00Z'), valor: 12 },
      ]);
      const porData = await knex('bw')
        .whereBetween('quando', [new Date('2026-01-01T00:00:00Z'), new Date('2026-12-31T23:59:59Z')])
        .orderBy('id');
      assert.deepEqual(porData.map((r) => r.id), [1, 2]);
      const fora = await knex('bw').whereNotBetween('valor', [4, 10]).orderBy('id');
      assert.deepEqual(fora.map((r) => r.id), [1, 3]);
    });

    test('índice único parcial (WHERE) pelo knex: a unicidade vale só dentro do predicado', async () => {
      await knex.schema.createTable('ip', (t) => {
        t.integer('id').primary();
        t.integer('nfe_id');
        t.integer('kind');
      });
      await knex.raw('create unique index ip_nfe_kind on ip (nfe_id, kind) where kind not in (5, 6, 8)');
      await knex('ip').insert([
        { id: 1, nfe_id: 1, kind: 1 },
        { id: 2, nfe_id: 1, kind: 5 },
        { id: 3, nfe_id: 1, kind: 5 },
      ]);
      await assert.rejects(knex('ip').insert({ id: 4, nfe_id: 1, kind: 1 }), (err) => err.code === '23505');
      assert.equal(await knex('ip').count('* as n').first().then((r) => Number(r.n)), 3);
    });

    test('group by com having e distinct pelo knex', async () => {
      await knex.schema.createTable('kg', (t) => {
        t.integer('id').primary();
        t.text('cat');
        t.integer('valor');
      });
      await knex('kg').insert([
        { id: 1, cat: 'a', valor: 10 },
        { id: 2, cat: 'a', valor: 20 },
        { id: 3, cat: 'b', valor: 5 },
        { id: 4, cat: 'b', valor: 7 },
        { id: 5, cat: 'c', valor: 1 },
      ]);
      const grupos = await knex('kg')
        .select('cat')
        .sum({ total: 'valor' })
        .groupBy('cat')
        .having(knex.raw('count(*) > 1'))
        .orderBy('cat');
      assert.deepEqual(
        grupos.map((r) => [r.cat, Number(r.total)]),
        [['a', 30], ['b', 12]],
      );
      const cats = await knex('kg').distinct('cat').orderBy('cat');
      assert.deepEqual(cats.map((r) => r.cat), ['a', 'b', 'c']);
      const comParametro = await knex('kg')
        .select('cat')
        .sum({ total: 'valor' })
        .groupBy('cat')
        .havingRaw('sum(valor) >= ?', [20])
        .orderBy('cat');
      assert.deepEqual(comParametro.map((r) => [r.cat, Number(r.total)]), [['a', 30]]);
    });

    test('date_part em group by pelo knex', async () => {
      await knex.schema.createTable('kd', (t) => {
        t.integer('id').primary();
        t.timestamp('at');
      });
      await knex('kd').insert([
        { id: 1, at: new Date('2026-12-15T13:45:00Z') },
        { id: 2, at: new Date('2026-12-15T13:10:00Z') },
        { id: 3, at: new Date('2026-12-16T09:00:00Z') },
      ]);
      const porHora = await knex.raw(
        "select date_part('hour', at) as h, count(*) as n from kd group by date_part('hour', at) order by date_part('hour', at)",
      );
      assert.deepEqual(
        porHora.rows.map((r) => [Number(r.h), Number(r.n)]),
        [[9, 1], [13, 2]],
      );
    });

    test('whereIn com subconsulta e parâmetro dentro dela', async () => {
      await knex.schema.createTable('kin_a', (t) => {
        t.integer('id').primary();
      });
      await knex.schema.createTable('kin_b', (t) => {
        t.integer('id').primary();
        t.integer('ref');
        t.integer('tipo');
      });
      await knex('kin_a').insert([{ id: 1 }, { id: 2 }, { id: 3 }]);
      await knex('kin_b').insert([
        { id: 10, ref: 1, tipo: 7 },
        { id: 11, ref: 2, tipo: 8 },
        { id: 12, ref: 3, tipo: 7 },
      ]);
      const linhas = await knex('kin_a')
        .whereIn('id', knex('kin_b').select('ref').where('tipo', 7))
        .orderBy('id');
      assert.deepEqual(linhas.map((r) => r.id), [1, 3]);
      const fora = await knex('kin_a')
        .whereNotIn('id', knex('kin_b').select('ref').where('tipo', 7))
        .orderBy('id');
      assert.deepEqual(fora.map((r) => r.id), [2]);
    });

    test('whereIn com lista grande não estoura a pilha', async () => {
      await knex.schema.createTable('kbig', (t) => {
        t.integer('id').primary();
      });
      const linhas = Array.from({ length: 3000 }, (_, i) => ({ id: i + 1 }));
      await knex.batchInsert('kbig', linhas, 500);
      const ids = linhas.slice(0, 2500).map((r) => r.id);
      const [{ n }] = await knex('kbig').whereIn('id', ids).count('* as n');
      assert.equal(Number(n), 2500);
    });

    test('tabela derivada no FROM, em JOIN e em UNION ALL, com parâmetros', async () => {
      await knex.schema.createTable('kder', (t) => {
        t.integer('id').primary();
        t.integer('valor');
      });
      await knex('kder').insert([
        { id: 1, valor: 5 },
        { id: 2, valor: 7 },
        { id: 3, valor: 9 },
      ]);
      // Parâmetro dentro da derivada e outro sobre a coluna da derivada.
      const do_from = await knex
        .select('s.id')
        .from(knex('kder').select('id', 'valor').where('valor', '>', 5).as('s'))
        .where('s.valor', '<', 9)
        .orderBy('s.id');
      assert.deepEqual(do_from.map((r) => r.id), [2]);

      const em_join = await knex('kder as a')
        .join(knex('kder').select('id').where('id', '>', 1).as('b'), 'a.id', 'b.id')
        .select('a.id')
        .orderBy('a.id');
      assert.deepEqual(em_join.map((r) => r.id), [2, 3]);

      // Parâmetro sobre a coluna de uma derivada que está em JOIN: o tipo vem da derivada.
      const join_com_parametro = await knex('kder as a')
        .join(knex('kder').select('id', 'valor').as('s'), 'a.id', 's.id')
        .where('s.valor', '<', 8)
        .select('a.id')
        .orderBy('a.id');
      assert.deepEqual(join_com_parametro.map((r) => r.id), [1, 2]);


      const uniao = await knex
        .select('*')
        .from(
          knex
            .unionAll([knex.select(knex.raw('1 as v')), knex.select(knex.raw('2 as v'))], true)
            .as('latest'),
        )
        .orderBy('v');
      assert.deepEqual(uniao.map((r) => Number(r.v)), [1, 2]);
    });

    test('updateFrom com subconsulta UNION ALL e parâmetros tipados (forma do Nimbus)', async () => {
      await knex.schema.createTable('kuf', (t) => {
        t.integer('id').primary();
        t.specificType('company_id', 'uuid');
        t.specificType('moved_at', 'timestamptz');
        t.bigInteger('current_quantity');
        t.timestamp('updated_at').nullable();
      });
      const empresa = 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11';
      await knex('kuf').insert([
        { id: 1, company_id: empresa, moved_at: '2026-01-01T00:00:00Z', current_quantity: 10 },
        { id: 2, company_id: empresa, moved_at: '2026-06-01T00:00:00Z', current_quantity: 20 },
      ]);
      const linhas = [
        knex.select({
          company: knex.raw('?::uuid', [empresa]),
          moved: knex.raw('?::timestamptz', ['2026-03-01T00:00:00Z']),
          quantity: knex.raw('?::bigint', [5]),
        }),
      ];
      const afetadas = await knex('kuf')
        .updateFrom(knex.unionAll(linhas).as('increment'))
        .where('company_id', knex.ref('increment.company'))
        .where('moved_at', '>', knex.ref('increment.moved'))
        .update({
          current_quantity: knex.raw('?? + ??', ['current_quantity', 'increment.quantity']),
          updated_at: new Date(),
        });
      assert.equal(afetadas, 1);
      const linhasDepois = await knex('kuf').select('id', 'current_quantity').orderBy('id');
      assert.deepEqual(
        linhasDepois.map((l) => [l.id, String(l.current_quantity)]),
        [[1, '10'], [2, '25']],
      );
    });

    test('forUpdate não serializa: a transação que comita depois da outra falha com 40001', async () => {
      await knex.schema.createTable('kcon', (t) => {
        t.integer('id').primary();
        t.integer('qtd');
      });
      await knex('kcon').insert([{ id: 1, qtd: 10 }]);
      // Com o PostgreSQL, a segunda transação esperaria no FOR UPDATE e o total seria 20, sem erro.
      // No mirage, quem comita depois de outra alteração falha no COMMIT com 40001.
      const pausa = (ms) => new Promise((r) => setTimeout(r, ms));
      const primeira = knex.transaction(async (trx) => {
        const r = await trx('kcon').where('id', 1).forUpdate().first();
        await pausa(200);
        await trx('kcon').where('id', 1).update({ qtd: r.qtd + 5 });
      });
      const segunda = knex.transaction(async (trx) => {
        await pausa(50);
        const r = await trx('kcon').where('id', 1).forUpdate().first();
        await pausa(50);
        await trx('kcon').where('id', 1).update({ qtd: r.qtd + 5 });
      });
      const [a, b] = await Promise.allSettled([primeira, segunda]);
      assert.equal(b.status, 'fulfilled');
      assert.equal(a.status, 'rejected');
      assert.equal(a.reason.code, '40001');
      const [{ qtd }] = await knex('kcon').select('qtd').where('id', 1);
      assert.equal(qtd, 15);
    });

    test('dropColumn do knex tira a coluna e a chave que a usava', async () => {
      await knex.schema.createTable('kdrop', (t) => {
        t.integer('id').primary();
        t.string('name');
        t.integer('qtd');
      });
      await knex('kdrop').insert([{ id: 1, name: 'a', qtd: 7 }]);
      await knex.schema.alterTable('kdrop', (t) => {
        t.dropColumn('name');
      });
      const linhas = await knex('kdrop').select('*');
      assert.deepEqual(linhas, [{ id: 1, qtd: 7 }]);
      await knex('kdrop').insert({ id: 2, qtd: 8 });
      assert.equal(Number((await knex('kdrop').count('* as n'))[0].n), 2);
    });

    test('forUpdate dentro de transação lê a linha e atualiza', async () => {
      await knex.schema.createTable('kfu', (t) => {
        t.integer('id').primary();
        t.integer('qtd');
      });
      await knex('kfu').insert([{ id: 1, qtd: 10 }]);
      await knex.transaction(async (trx) => {
        const atual = await trx('kfu').where('id', 1).forUpdate().first();
        await trx('kfu').where('id', 1).update({ qtd: atual.qtd + 5 });
      });
      const [{ qtd }] = await knex('kfu').select('qtd').where('id', 1);
      assert.equal(qtd, 15);
    });

    test('sum de bigint é exato e volta como texto (numeric)', async () => {
      await knex.schema.createTable('ksum8', (t) => {
        t.integer('id').primary();
        t.bigInteger('v');
      });
      await knex('ksum8').insert([
        { id: 1, v: '3000000000' },
        { id: 2, v: '4000000000' },
        { id: 3, v: null },
      ]);
      const [{ s }] = await knex('ksum8').sum('v as s');
      assert.equal(String(s), '7000000000');
      const grandes = await knex('ksum8').select('id').groupBy('id').havingRaw('sum(v) >= ?', [3000000000]).orderBy('id');
      assert.deepEqual(grandes.map((r) => r.id), [1, 2]);
    });
  });
}
