# ADR 0001: Escopo e arquitetura inicial

- **Status:** aceito
- **Data:** 2026-12-15

## Contexto

O mirage é um banco de dados em memória, escrito em Rust, que imita o comportamento de bancos reais. O primeiro alvo é o PostgreSQL. O uso principal é em testes automatizados, e o consumo inicial é feito a partir do Node.js.

Já existem alternativas como o pg-mem (Postgres simulado em JavaScript, voltado a testes) e o PGlite (Postgres real compilado para WASM). O mirage precisa se diferenciar delas. Os diferenciais escolhidos são desempenho e suporte a schemas, que o pg-mem não oferece.

O repositório estava vazio (`cargo new`), sem código além de um `main.rs` de exemplo.

## Decisões

1. **Organização em workspace Cargo com crates separados por responsabilidade.** Planejado: `mirage-core` (tipos, catálogo, armazenamento e executor), `mirage-sql` (parsing de SQL) e um crate de binding para Node. O core não depende de protocolo de rede nem de Node.

2. **Primeiro caminho de consumo: binding para Node com napi-rs.** O servidor com o wire protocol do Postgres fica adiado.

3. **Motor de execução próprio.** Não será usado DataFusion ou outro motor pronto, para manter a fidelidade à semântica do Postgres.

4. **Escopo de SQL do MVP: `CREATE`, `INSERT` e `SELECT`.** Outros comandos ficam fora do MVP.

5. **Transações adiadas.** `BEGIN`, `COMMIT` e `ROLLBACK`, e o nível de isolamento correspondente, não fazem parte do MVP.

6. **Schemas como namespaces.** Suporte a `schema.tabela`, `search_path`, criação e remoção de schemas, e isolamento por schema (por exemplo, um schema por teste).

7. **Armazenamento somente em memória.** Persistência em disco (snapshot) fica para uma etapa futura, a ser avaliada depois que o MVP estiver funcionando.

8. **Diferenciais: desempenho e schemas.** Compatibilidade com o pg-mem não é objetivo.

## Consequências

- O core precisa ser projetado desde o início com catálogo de schemas, não apenas de tabelas, porque o `search_path` e o isolamento dependem disso.
- Como não há transações no MVP, o armazenamento não precisa de controle de concorrência multiversão (MVCC) nesta etapa. Isso deve ser revisto quando as transações forem planejadas.
- Como o executor é próprio, a semântica de NULL, tipos e erros precisará ser definida e testada caso a caso.
- O binding com napi-rs exige publicar binários nativos por plataforma. Isso fica para a etapa de distribuição.

## Itens em aberto

- Protocolo de rede compatível com Postgres (`pgwire`): adiado, provavelmente necessário no futuro.
- Transações e níveis de isolamento: adiados.
- Snapshot em disco: adiado.
- Lista detalhada de tipos de dado suportados no MVP.
