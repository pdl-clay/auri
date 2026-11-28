<!-- prowl-agent -->
## Prowl project context

This repo has a Prowl index of its files, symbols, and how they connect. For any
semantic or structural question -- where code is, what it does, who calls it, or
what a change touches -- **run the read-only prowl CLI first**; do not grep or
read whole files just to locate things. Prowl reindexes what changed before each
query, so answers stay current and are cited to file:line, returned in one call
instead of a grep hit list you then open files to disambiguate.

| Question | First command |
|---|---|
| Map the repository | `prowl overview` |
| Locate a feature or concept | `prowl search "<question>"` |
| Locate a named symbol | `prowl find <name>` |
| Read one symbol's source | `prowl def <name-or-id>` |
| Inspect a file's structure | `prowl outline <path>` |
| Trace who uses a symbol | `prowl references <name-or-id>` |
| Size a change's blast radius | `prowl impact <path>` |
| Inspect uncommitted work | `prowl wip` / `prowl changed` |
| Read a located line range | `prowl peek <file:start-end>` |

Keep grep for exact literal or regex text and glob for filename patterns. CLI
output is token-lean TOON by default; add --format human|toon|json|markdown. If
your harness also wires Prowl as an MCP server, the same index is reachable
there; the CLI needs no server and is the first choice.
<!-- /prowl-agent -->

<!-- prowl-agent:map -->
## Prowl project map

Auto-generated from the Prowl index, refreshed on each `overview`/`init`. Prefer retrieving from Prowl (and reading the cited files) over grepping or relying on training memory; this is the current shape of the repo.

- size: 31 files, 470 symbols, 11 edges (resolved 0, external deps 0, unresolved 11)
- languages: json:11 markdown:10 toml:8 bash:1 yaml:1
- read these guides first: docs/superpowers/specs/2026-11-21-canvas-terminals-design.md

Depth on demand: `prowl find|def|outline|references <name>`, `search <text>`, `context search "<question>"`, `sketch <ui>`.
<!-- /prowl-agent:map -->

# Worktrees

- Nunca crie worktrees (`git worktree add` ou ferramentas nativas do harness) sem permissão explícita do usuário. Se precisar de isolamento, trabalhe na árvore atual e pergunte primeiro.
- A única árvore de trabalho canônica é a raiz deste repositório, na branch `main`; não crie checkouts paralelos.

# Tokens visuais

- Todos os tokens visuais (cores, raios, espaçamento, tamanhos de fonte e dimensões de componentes) existem **apenas** em `canvas/ui/src/theme.rs`, o CSS global do projeto.
- Nenhum componente deve conter cores hexadecimais ou números mágicos de estilo; importe os tokens de `crate::theme`.
- Ao adicionar ou alterar um estilo, edite `theme.rs` e atualize os usos — nunca crie constantes locais.

# Regressões: todo bug corrigido ganha um teste

- Nenhum bug é considerado corrigido sem um teste de regressão que **falha no código anterior à correção** e passa depois.
- Bug de estado, dados ou geometria pura: teste em `canvas/ui/src/regressions.rs`, exercitando o caminho real (não uma reimplementação da lógica).
- Bug de UI, evento de ponteiro, layout ou pixel: adicione um estado em `tests/visual/golden/` que reproduza o gesto exato do usuário, via `scripts/visual-regression.sh --record`. Teste unitário não substitui isso, porque o defeito está na fiação dos eventos.
- Bug que já voltou uma vez: primeiro estenda o teste existente com o caso que faltava, confirme que ele falha, e só então conserte o código.
- Nunca apague, relaxe ou re-grave um golden para "fazer passar" sem antes explicar a mudança visual pretendida.
