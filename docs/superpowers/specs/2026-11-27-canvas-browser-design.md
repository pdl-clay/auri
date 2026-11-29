# Navegador no canvas — desenho

Data: 2026-11-27
Status: aprovado em 2026-11-27

## Intenção

Um cartão de navegador no canvas do Auri, ao lado dos terminais, que um agente
possa dirigir pelo mesmo CLI `auri` que já usa para falar com outros cartões:
abrir uma URL, clicar na página, rolar e tirar prints. O humano vê a página ao
vivo no cartão e pode clicar/rolar também. O navegador pode se apresentar como
computador ou celular, e o perfil de cliente (viewport, DPR, touch e user
agent) é selecionável por cartão.

O pedido literal: *"adicionar um navegador em nosso canvas para o agente usar,
dar cliques na tela e bater print, rolar a tela. Tendo opção de ter para
navegador de celular e de computador e poder selecionar os clientes."*

## O que o usuário pediu

- Um navegador dentro do canvas, não uma janela externa.
- O agente controla: clique, rolagem e screenshot.
- Duas apresentações: computador e celular.
- Poder selecionar os clientes.

## Goals

1. Criar um cartão de navegador pelo menu "Adicionar" e pelo CLI; remover
   encerra o processo do navegador.
2. O cartão mostra a página real, ao vivo, enquanto o agente age.
3. O agente abre URLs, clica (por coordenada ou seletor CSS), rola, digita,
   tecla e salva screenshots em arquivo; o caminho volta no CLI.
4. Perfis de cliente: desktop, notebook, iPhone, Pixel, iPad e iPhone SE.
   O perfil é escolhido no cabeçalho do cartão e por `auri browser client`.
5. O humano também clica e rola o cartão; uma barra de endereço permite navegar
   sem o agente.
6. O cartão persiste URL, cliente e geometria; reabrir o workspace reabre o
   navegador.
7. Permissão pelo grafo do canvas: criar/remover é de administrador; dirigir
   exige aresta desenhada pelo usuário ou papel de administrador.
8. Nenhum processo de navegador fica solto ao apagar o cartão, descarregar o
   workspace ou fechar o app.

## Non-goals (primeiro corte)

- Motores reais Safari/WebKit e Firefox. O primeiro corte é Chromium com
  emulação de cliente; os perfis mudam viewport/DPR/UA/touch, não o motor.
- Múltiplas abas por cartão, downloads, permissões de câmera/microfone,
  DevTools embutido ou passthrough de CDP para o agente.
- Áudio/vídeo com som; o card mostra frames, não reproduz mídia.
- Digitação do humano pelo teclado do cartão (o agente digita pelo CLI).
- Controle de navegador entre workspaces; o cartão é local ao workspace.
- Persistir cookies/sessão de login entre execuções.
- Extração de texto/acessibilidade da página para o agente.
- Empacotar um Chromium dentro do AppImage.

## Anti-goals

- Mostrar um navegador falso (iframe remoto, screenshot de serviço externo, ou
  placeholder no lugar da página real).
- Reintroduzir webview/HTML/CSS/JS na UI do Auri. A página roda em um processo
  Chromium separado; a UI do app continua 100% GPUI.
- Travar a thread da UI por segundos em navegação ou screenshot.
- Usar o perfil pessoal do Chrome do usuário como diretório de dados.
- Deixar o agente dirigir um navegador sem aresta desenhada nem papel de
  administrador.
- Deixar processo Chromium órfão depois de apagar o cartão.

## Restrições descobertas na pesquisa

### Webview embutida (descartada)

- `gpui-component` 0.5.1 tem um `webview` opcional baseado em `wry`
  (`canvas/vendor/gpui-component/src/webview.rs`), marcado `[experimental]`.
  No Linux, wry usa WebKitGTK/GTK e exige X11 ou XWayland para hospedar a
  janela; a superfície nativa fica acima da cena GPUI, então overlays do
  canvas (seleção, menus, conexões) não pintam por cima. O próprio guia do
  projeto irmão gpui-kit descreve o caminho GTK como inacabado no Linux.
- A sessão do usuário é Wayland (`XDG_SESSION_TYPE=wayland`), então ancorar uma
  janela GTK em coordenadas do canvas não é confiável.
- Consequência: webview embutida não é o caminho do primeiro corte.

### Chromium headless + CDP (verificado nesta máquina)

Spike local com Chrome for Testing 158.0.8127.18, headless, sobre CDP:

- `Emulation.setDeviceMetricsOverride` 390×844, DPR 3, `mobile: true`,
  touch habilitado → `innerWidth=390`, `devicePixelRatio=3`,
  `pointer: coarse` verdadeiro (com `<meta name="viewport">`).
- Clique real via `Input.dispatchMouseEvent` (`mousePressed`/`mouseReleased`)
  disparou o handler `onclick` da página.
- Rolagem via `Input.dispatchMouseEvent` com `type: "mouseWheel"` moveu
  `scrollY` para 600. **Não existe** `Input.dispatchMouseWheelEvent`; a
  tentativa falhou com `-32601`.
- `Page.captureScreenshot` devolveu JPEG de 19.200 bytes.
- `Page.startScreencast` entregou 3 frames em 1,2 s, com metadata de
  `scrollOffsetY`, `deviceWidth`/`deviceHeight` e `sessionId` para ack.

### Crates

- `headless_chrome` 1.0.22 expõe exatamente o necessário:
  `LaunchOptions { path, user_data_dir, args, sandbox, ... }`,
  `Tab::navigate_to`, `Tab::capture_screenshot`, `Tab::click_point`,
  `Tab::press_key`, `Tab::call_method`, `Tab::add_event_listener`,
  `Tab::start_screencast`, `Tab::stop_screencast` e `Tab::ack_screencast`.
  Não é preciso escrever cliente WebSocket/CDP próprio.
- `image` 0.25 e `base64` 0.22 já estão no `Cargo.lock` por dependências
  transitivas; entram como dependências diretas.
- A máquina não tem Chrome/Chromium no `PATH`; tem um Chromium do Playwright em
  `~/.cache/ms-playwright/chromium-1254/chrome-linux64/chrome`. O app precisa
  descobrir o binário e explicar quando não achar.

### GPUI

- `gpui::ImageSource::Render(Arc<RenderImage>)` permite pintar um frame já
  decodificado sem passar pelo cache de assets.
- `App::drop_image`/`Window::drop_image` removem a textura do atlas. Sem isso,
  cada frame novo vira uma textura nova e o atlas cresce sem limite.
- Decodificar JPEG e trocar RGBA→BGRA deve rodar fora da thread da UI.

### Conflito com o desenho original

O desenho de 2026-11-21 tinha como anti-goal "usar webview, HTML, CSS ou
JavaScript no runtime". Este desenho mantém o anti-goal para a UI do Auri e o
emenda para o conteúdo de terceiros: a página roda em Chromium separado, e o
app não renderiza nem executa HTML próprio.

## Decisões tomadas

1. **[seu]** O navegador é um cartão do canvas, dirigível pelo agente e visível
   para o humano.
2. **[seu]** Precisa de clique, print e rolagem pelo agente.
3. **[seu]** Precisa de modo celular e computador, com seleção de cliente.
4. **[minha]** Motor: Chromium headless dirigido por CDP via `headless_chrome`,
   um processo por cartão. Sem webview embutida, sem Node, sem Playwright.
5. **[minha]** "Cliente" = perfil de dispositivo (viewport, DPR, mobile, touch,
   user agent e locale), aplicado por `Emulation.*`/`Network.*`. O motor é
   sempre Chromium no primeiro corte; o UA pode dizer Safari/iPhone, mas não é
   o motor WebKit.
6. **[minha]** Viewport do cliente é fixa e independente do tamanho do cartão.
   O cartão escala o frame com `ObjectFit::Contain`; assim o print do agente e
   as coordenadas de clique falam sempre o mesmo sistema (CSS px do viewport).
7. **[minha]** Screencast JPEG (~3–5 fps efetivos, `quality 55`,
   `every_nth_frame 2`) alimenta o cartão; `browser screenshot` gera PNG
   separado para o agente. O ack do screencast é a válvula de backpressure:
   o frame só é reconhecido depois de decodificado, e frames velhos são
   descartados.
8. **[minha]** Cada cartão tem seu próprio processo e `user_data_dir` temporário
   (0700, removido ao apagar). Sem cookies persistentes no primeiro corte.
9. **[minha]** Um Chromium por cartão é mais memória (~150–300 MB cada) e muito
   menos código que um browser compartilhado com contexts. O uso típico é 1–3
   cartões; a consolidação fica para depois.
10. **[minha]** Comandos do agente entram pelo mesmo socket/CLI `auri`. Verbos
    novos, com a mesma resolução de endereço e o mesmo `--json`.
11. **[minha]** Criar/remover cartão é admin. Dirigir/alterar cliente é admin
    ou agente com aresta para o cartão. `browser clients` é leitura livre.
12. **[minha]** Navegação (`goto`, `reload`, `back`) retorna no início da
    navegação, sem esperar o load. Print/clique/rolagem têm timeout curto de
    CDP (3 s). `state` é o ponto de polling do agente.
13. **[minha]** O cartão inicia junto com o workspace carregado, como os PTYs
    dos terminais; descarregar o workspace ou apagar o cartão mata o Chromium.
14. **[minha]** URL persistida é a última endereçada por `goto` ou pela barra
    de endereço; cliques em links atualizam o título/URL ao vivo no cartão, mas
    não reescrevem o estado persistido no primeiro corte.
15. **[minha]** O CLI passa a honrar `--json` para os verbos de navegador
    (hoje o campo `json` chega ao host e é ignorado). Verbos antigos ficam como
    estão.

## Forma do primeiro corte

### UI

- Menu "Adicionar" ganha `Navegador`, com ícone `globe.svg` já embutido.
- Cartão com:
  - cabeçalho: nome, seletor de cliente, voltar, recarregar, parar, ×;
  - barra de endereço editável (Enter navega);
  - corpo: frame da página, com clique e roda mapeados para o viewport;
  - estados: iniciando, binário ausente, erro de navegação, página encerrada.
- Cliente padrão ao criar: `desktop`. Tamanho inicial: 960×640 para desktop,
  380×720 para celular/tablet; trocar de cliente não redimensiona o cartão.
- Seleção, arrastar, redimensionar e zoom são os mesmos do `TerminalCard`;
  o corpo do navegador consome clique/roda antes do canvas.
- Ao trocar de cliente: reaplica emulação, recarrega a URL e mantém o cartão.

### CLI

```sh
auri browser new [--client ID] [--url URL] [--name N]   # admin
auri browser remove <address>                           # admin
auri browser clients                                    # lista perfis
auri browser doctor                                     # binário/versão
auri browser goto <address> <url>
auri browser client <address> <id>
auri browser click <address> (--x N --y N | --selector CSS)
auri browser scroll <address> [--x N] [--y N] --dy N [--dx N]
auri browser type <address> <texto>
auri browser key <address> <key>                        # Enter, Tab, Escape...
auri browser screenshot <address> [--path P] [--full-page]
auri browser state <address>
auri browser back <address>
auri browser reload <address>
```

- Coordenadas e rolagem são CSS px do viewport do cliente, o mesmo espaço do
  PNG do print.
- `screenshot` grava PNG em
  `$XDG_RUNTIME_DIR/auri/browser/<workspace>-<card>/shot-<epoch>.png` (0600),
  ou em `--path`. `--full-page` usa o `contentSize` com teto de 8000 px de
  altura. Com `--json` devolve caminho, URL, título e dimensões.
- `state --json` devolve URL, título, cliente, viewport, DPR, posição de
  rolagem e se a página está carregando.
- `auri list` passa a imprimir `browser <id> <nome>` para cartões visíveis ao
  chamador, como faz com terminais e agentes.

### Perfis de cliente

| id | rótulo | viewport | DPR | mobile/touch | UA |
|---|---|---|---|---|---|
| `desktop` | Computador | 1440×900 | 1 | não | Chrome Linux |
| `notebook` | Notebook | 1280×800 | 1 | não | Chrome Linux |
| `iphone-15` | iPhone 15 | 393×852 | 3 | sim | Safari iOS |
| `iphone-se` | iPhone SE | 375×667 | 2 | sim | Safari iOS |
| `pixel-8` | Pixel 8 | 412×915 | 2.625 | sim | Chrome Android |
| `ipad-mini` | iPad mini | 744×1133 | 2 | sim | Safari iPad |

O UA de desktop é derivado do UA real do Chromium, trocando `HeadlessChrome`
por `Chrome`; nunca expõe "Headless" para a página. `accept-language` e locale
padrão: `pt-BR`.

### Modelo e persistência

- `canvas-types`: `BrowserState { id, name, bounds, url, client }` e
  `CanvasState.browsers: Vec<BrowserState>` com `#[serde(default)]`.
- Métodos espelhando `AgentState`: `add_browser`, `remove_browser`,
  `set_browser_bounds`, `set_browser_url`, `set_browser_client`, `browsers`.
- `remove_browser` remove arestas do cartão; ids saem do mesmo `next_id` e o
  `reserve_id_above` do load cobre navegadores.
- Configs antigas abrem sem o campo; o JSONL por workspace continua igual.

### Permissões

- Novas ações no `permissions.rs`: `BrowserNew`, `BrowserRemove { target }`,
  `BrowserControl { target }`.
- Normal só controla cartão com aresta desenhada; admin controla qualquer um.
- `clients` é leitura livre, como `list`; `state` revela URL/título e por isso
  exige o mesmo acesso de `check` (aresta ou admin).

### Ciclo de vida

- Início: carregar workspace → criar estado GPUI do cartão → subir Chromium →
  abrir URL salva (ou `about:blank`) → aplicar cliente → iniciar screencast.
- Fim: apagar cartão, descarregar workspace ou fechar o app → parar screencast,
  encerrar o Chromium (fechamento normal e, se o CDP não responder em 500 ms,
  `SIGKILL` no PID do navegador; o Chromium encerra os próprios filhos),
  remover `user_data_dir` temporário.
- Falha ao achar binário ou subir o Chromium: cartão mostra erro acionável,
  `auri browser state` devolve `browser_unavailable` e o app segue funcionando.
- `auri browser doctor` (admin ou livre) imprime binário encontrado, versão e
  caminhos procurados.

## Riscos a verificar cedo

- **Protocolo do Chrome**: `headless_chrome` fixa uma versão de tipos CDP; um
  Chrome muito novo pode divergir. Rodar o smoke test contra o binário
  encontrado antes de construir o resto.
- **Binário ausente**: sem Chrome/Chromium nem cache do Playwright, o cartão
  não funciona. O desenho não baixa navegador; a mensagem precisa dizer onde
  instalar ou apontar `AURI_CHROME`.
- **Custo da thread da UI**: os verbos do CLI são síncronos no pipeline atual.
  Navegação não espera load, mas print/clique ainda podem bloquear dezenas de
  ms. Se o comportamento incomodar, o próximo passo é um canal de resposta
  assíncrono no listener, fora deste corte.
- **CPU/GPU do screencast**: páginas animadas geram muitos frames. O throttle
  por ack e `every_nth_frame` limita, mas o consumo precisa ser medido.
- **Anti-bot/headless**: alguns sites detectam headless e bloqueiam. UA e
  stealth mode não resolvem todos; documentar como limitação.
- **Sandbox no AppImage**: Chrome pode recusar o sandbox no ambiente do
  AppImage. Preferir sandbox ligado; expor `AURI_CHROME_NO_SANDBOX=1` como
  escape consciente, nunca default.
- **Textura por frame**: sem `drop_image` do frame anterior, o atlas cresce.
  Isso precisa de teste ou inspeção no primeiro corte.

## Camadas seguintes (fora deste desenho)

- Playwright sidecar para WebKit/Firefox reais e device catalog oficial.
- Barra de abas por cartão; múltiplos contextos em um único Chromium.
- Snapshot de texto/DOM e acessibilidade para o agente (além do print).
- Teclado do humano no cartão; colar/arrastar arquivos.
- Downloads, DevTools, permissões de mídia, persistência de cookies.
- Controle entre workspaces e múltiplos agentes no mesmo navegador com fila.
- Gravação de sessão (frames + ações) para reproduzir um bug.

## O que fica para o builder

A arquitetura em Rust (módulos `browser.rs` e `browser_card.rs`, tipos,
threads, canais e máquina de estados), as chamadas CDP exatas, o wiring GPUI de
clique/roda/arraste, o formato dos testes, a descoberta do binário e a ordem de
implementação. Este documento fixa o **quê** e **por quê**, não a API de cada
chamada.

## Perguntas para o dono

1. **Motor.** O caminho recomendado é Chromium headless + CDP, com perfis
   emulados (leve, sem Node). A alternativa é um sidecar Playwright, que dá
   Chromium/Firefox/WebKit reais e o catálogo oficial de devices, ao custo de
   Node + Playwright e um protocolo a mais. Webview embutida foi descartada
   pela pesquisa (Wayland/GTK). Qual você quer?
2. **"Clientes".** Estou lendo como perfis de dispositivo (desktop/celular/
   tablet) selecionáveis por cartão. Se você quis dizer "quais agentes podem
   usar o navegador", isso já é o grafo de conexões + papel de administrador;
   confirmar se basta ou se quer uma lista explícita de clientes autorizados.

## Respostas do dono (2026-11-27)

1. **Motor:** Chromium headless + CDP, com perfis emulados. Playwright fica
   para uma camada futura se houver necessidade de WebKit/Firefox reais.
2. **"Clientes":** perfis de dispositivo selecionáveis por cartão, como
   descrito. A autorização de quem dirige continua sendo o grafo de conexões
   + papel de administrador.

## Extensão 2026-11-27: abas e chrome do Chrome (v0.1.6)

Pedido literal: *"quero que fique a forma como nós navegamos na internet bem
parecida com a forma que é o Google Chrome, com o sistema de tabs, com os
botões bem parecidos... E quando eu dou enter em uma pesquisa ele pode usar o
Google."*

Esta extensão substitui os itens de "primeiro corte" que negavam abas e barra
de endereço. O que mudou:

- **Aparência.** O cartão é uma janela do Chrome no tema escuro: faixa de abas
  `#202124`, aba ativa `#35363a`, barra `#35363a`, omnibox `#202124`, página
  branca. A borda tracejada de seleção do Auri fica por fora; o mundo do Chrome
  não invade a linguagem do canvas. Tokens em `ui/src/theme.rs`
  (`CHROME_*`).
- **Abas.** `BrowserTabState { url, title }`, `BrowserState.tabs` e
  `active_tab` são persistidos. A faixa tem abas, fechar por aba, nova aba (que
  já abre o Google e foca a omnibox) e fechar a janela. Fechar a última aba
  fecha o cartão. O título vem do snapshot ao vivo e volta para o host quando a
  página não tem título.
- **Um Chromium, uma aba ativa.** O cartão mantém uma única sessão headless. A
  aba ativa é a página viva; trocar de aba navega para a URL da aba escolhida.
  Isso preserva o custo de um navegador por cartão e mantém o CLI simples: os
  verbos `auri browser ...` sempre agem na aba ativa. Abas inativas guardam
  URL, título e a última página visitada, não um renderer vivo.
- **Omnibox inteligente.** Texto que não é URL/host vai para
  `https://www.google.com/search?q=...` (percent-encoding RFC 3986). Domínios,
  `localhost:porta`, IPs e esquemas permitidos vão direto. Esquemas perigosos
  nunca viram navegação. O botão único de recarregar vira parar durante o load.
- **Voltar/avançar.** `BrowserOp::Forward` foi adicionado ao worker para o
  botão de avançar; o histórico é o da sessão única.
- **Cliente.** O chip do perfil (ex.: "Computador") abre o menu pelo chip
  inteiro, não só pelo caret; trocar o cliente recarrega a aba ativa e persiste
  a escolha.
- **Menções e lista.** O picker `@` do chat agora inclui `MentionKind::Browser`
  para um cartão de navegador conectado; `auri list` já listava o browser, mas
  o teste real com um agente normal conectado confirma a linha e a autorização
  de controle. Um browser só entra se houver aresta local; é local ao
  workspace.
- **Entrada humana.** O clique e o scroll do humano no cartão usam
  `BrowserCard::body_rect`, que agora soma `Canvas::stage_left` (a largura do
  drawer) ao retângulo local do `CardFrame`. Sem isso, o mouse mandava
  coordenadas deslocadas ~224 px e a página não recebia clique nem roda. O
  teste live `browser_live_human_click_and_scroll_reach_the_page` clica um
  botão real e rola uma página alta.
- **CLI do agente.** O agente usa o `auri` do `PATH`; o app de desenvolvimento
  precisa do CLI da mesma build. O CLI antigo respondia "unknown or incomplete
  command" para `browser goto`; o release/debug correspondente foi instalado em
  `/home/pdl/.local/bin/auri`.
- **Reentrância.** `BrowserCard::navigate` não persiste mais o store por conta
  própria: quando o host o chama de dentro de `Canvas::update`, um
  `canvas.update` aninhado panicava ("already being updated"). A navegação do
  CLI persiste via host; a do humano persiste depois, no handler da omnibox.
- **Performance da página.** O estado anterior media 2,0 fps e 599 ms de clique
  em um Chromium headless: o crate injetava `--disable-gpu`, o screencast
  esperava 80 ms por ack e pulava um frame em dois, e cada clique/Enter ainda
  esperava até 250 ms pelo URL. Agora o GPU é habilitado, não há frame skip, a
  captura é feita no retângulo do cartão, e o clique não espera navegação.
- **O screencast se auto-limitava pelo ack.** A causa dos 2-4 s de atraso e da
  rolagem em tiques era o próprio Chromium: ele mede quanto tempo o cliente
  demora para confirmar (`Page.screencastFrameAck`) cada frame e reduz a taxa
  quando o ack atrasa. Medido com o mesmo Chromium: 0 ms de atraso → 60 fps;
  +20 ms → 9 fps; +250 ms → 3 fps. A implementação antiga decodificava o JPEG
  *antes* de confirmar, além de dormir 16 ms por frame, então cada ack chegava
  tarde e a página caía para ~1 fps justamente quando havia movimento. Agora o
  listener só enfileira o ack numa thread dedicada (que escreve no Chromium
  imediatamente) e devolve; a decodificação corre atrás e pinta apenas o frame
  mais novo, descartando os velhos. O snapshot de endereço também saiu do
  caminho do input: rolagem/clique/tecla marcam o snapshot como pendente e ele
  só é publicado quando a fila de input fica 250 ms ociosa; navegação da própria
  página chega por eventos (`frameNavigated`, `navigatedWithinDocument`,
  `frameStoppedLoading`, `loadEventFired`). Medido no teste live: cartão de
  620x480 foi de 0,7 para ~60 fps, e a pior rolagem caiu para ~35 ms; em
  1440x900 o teto é o encode JPEG do Chromium, 16-27 fps.
- **GPU real, não SwiftShader.** Headless Chrome sem display cai para
  SwiftShader (Vulkan por software) mesmo com `--enable-gpu`. O launch agora
  passa `--use-gl=angle --use-angle=gl` (ANGLE sobre o GL da GPU), com
  `--enable-zero-copy`; se o driver não inicializar, o próprio Chrome volta para
  SwiftShader. Numa página com `filter: blur`, o mesmo Chromium medido por CDP
  deu 4,7 fps e 220 ms de rolagem média em SwiftShader contra 11-25 fps e 87 ms
  com a GPU AMD; sem um display para o ANGLE, a queda é exatamente a do
  sintoma relatado.
- **Viewport = cartão.** A página é leiauteada no tamanho real do corpo do
  cartão (a janela do navegador), não em 1440 px encolhidos. O perfil de cliente
  (`desktop`, `iphone-15`, ...) fornece user agent, touch e DPR; a largura/altura
  do catálogo é só o tamanho default do cartão/emulação inicial. `Viewport` e
  `FrameSize` são ops internos do worker; `browser state` e screenshots usam o
  viewport real. O teste live do host passou a esperar a viewport do cartão.
- **Testes.** `browser::tests::omnibox_*`, round-trip de abas em
  `canvas-types`, `browser_tabs_add_switch_and_close_without_a_live_session`,
  `clicking_the_client_chip_opens_its_menu` (o chip inteiro, não o caret),
  `a_new_tab_focuses_an_empty_omnibox`,
  `a_normal_agent_with_a_browser_edge_lists_and_reaches_it`,
  `input_defers_its_snapshot_and_navigation_is_immediate`,
  `coalescing_sums_adjacent_wheels_and_never_crosses_input`,
  `a_merged_scroll_cannot_fly_past_the_page` e os testes live
  `browser_live_human_click_and_scroll_reach_the_page` (ponteiro humano),
  `browser_live_host_round_trip` (clique/roda pelo caminho do CLI do agente) e
  `live_frame_rate_and_click_latency` (fps/latência, com piso de 10 fps no
  cartão). O teste de render do cartão indisponível continua cobrindo
  `browser-title`, `browser-body` e `browser-unavailable`.
- **Teto conhecido.** O teto em cartão grande (1440x900) é o encode JPEG do
  Chromium: 16-27 fps. Num cartão de 620x480 o screencast entrega ~60 fps. A
  rolagem do humano agora custa uma chamada CDP (~35 ms de pior caso medido),
  sem snapshot no caminho. Se o encode virar o gargalo em cartões grandes, a
  próxima decisão é de arquitetura: capturar num tamanho menor e escalar na
  pintura, ou Chrome headful num display virtual.

Limitação declarada: não há abas em paralelo com renderers independentes. O
custo de memória/CPU de N Chromiums não entra neste corte; se o uso pedir abas
realmente vivas ao mesmo tempo, o próximo passo é um contexto por aba dentro do
mesmo browser ou um pool com orçamento.
