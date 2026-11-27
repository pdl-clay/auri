# Roadmap

Este é um plano de intenção, não uma promessa. Auri é uma ferramenta pessoal;
itens só entram quando eu preciso deles ou quando alguém contribui.

## v0.1.0 — entregue

- Canvas com cartões de agente, terminal e nota; drag, resize, zoom e
  persistência.
- Conexões desenhadas pelo usuário com linha tracejada, bidirecionais e
  persistidas por workspace.
- Papéis normal/administrador com toggle no diálogo de edição.
- CLI `auri` sobre socket Unix local com token por PTY: `list`, `ask`,
  `check`, notas, criação/remoção de cartões (admin) e `skill`.
- Skill distribuído no XDG cache com padrão de ask-back.
- Renderer de terminal com cache por linha e damage tracking.
- Suítes de regressão de código e visual (goldens).

## v0.1.1 — entregue

- Conexões entre workspaces com proxy na ponta remota, endereços `id@workspace`
  no CLI e carregamento do workspace remoto sob demanda.
- Popover da aresta, scrollback nos terminais e skill instalada automaticamente.
- Atualização automática via GitHub Releases com manifesto assinado e canal
  apenas de releases estáveis.
- Instalador de AppImage com verificação de assinatura e SHA-256.

## v0.1.6 — não lançado

- Cartões de navegador no canvas e no menu de criação: um Chromium headless por
  cartão, frame ao vivo, clique e scroll humanos e barra de endereço navegável.
- CLI `auri browser` com `new`, `remove`, `clients`, `doctor`, `goto`, `client`,
  `click`, `scroll`, `type`, `key`, `screenshot`, `state`, `back` e `reload`.
  Controle exige aresta desenhada ou admin; criar e remover são só de admin.
- Seis perfis de viewport (`desktop`, `notebook`, `iphone-15`, `iphone-se`,
  `pixel-8`, `ipad-mini`), com user agent, locale e touch coerentes.
- Persistência do cartão, da URL e do perfil; fechar o workspace ou remover o
  cartão encerra o Chromium e descarta o perfil temporário.
- Limitação: a emulação usa apenas o Chromium instalado, não o motor real de
  cada plataforma. Páginas que dependem de WebKit/Firefox ou de diferenças de
  engine podem renderizar ou se comportar diferente do aparelho emulado.

## Em consideração (sem prazo)

- Nome persistido para notas e endereçamento mais estável no CLI.
- Polir papercuts do CLI: validar flags por verbo, `--` para argumentos que
  começam com `-`, timeout de leitura e erros mais específicos.
- Honrar ou rejeitar `--name` em `terminal new` / `note create`.
- Rollback de notas quando o efeito ao vivo falha.
- Fechar menus/dialogs ao entrar no modo conexão e tratar botão direito.
- Suportar nomes/caminhos com caracteres de controle em todos os pontos de
  entrada.
- Trocar a emulação do Chromium por Playwright ou múltiplos motores, para
  capturar e testar páginas no WebKit/Firefox reais mantendo o mesmo CLI.
- Adaptador MCP opcional sobre o mesmo CLI (não é prioridade).
- Alcance transitório entre workspaces (não planejado para já).
- Suporte explícito a macOS/Windows (o transporte hoje é Unix socket).

## Fora de escopo por decisão

- Chat, histórico de mensagens ou balões no canvas.
- A2A/HTTP, service discovery, push notification.
- Auto-conexão entre agentes — só o usuário conecta.
- Ser um substituto ou produto oficial do Maestri.
