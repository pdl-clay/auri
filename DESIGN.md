# AURI — sistema visual

O AURI é um canvas espacial escuro onde cada cartão é uma unidade de trabalho.
O sistema tem duas camadas: **o canvas do Auri** (espaço, seleção, conexões,
tipografia de instrumento) e **os mundos embutidos** (o terminal, a nota, o
navegador). Um mundo embutido pode ter a própria linguagem, mas nunca reescreve
o canvas.

## O navegador embutido — Chrome escuro

O cartão de navegador é uma janela do Chrome no tema escuro. A familiaridade é
funcional, não decorativa: o usuário já sabe onde ficam aba, endereço, voltar e
recarregar. A borda tracejada de seleção do Auri fica por fora da janela; a
brass pertence ao canvas, não ao Chrome.

### Tokens (`canvas/ui/src/theme.rs`)

| Papel | Token | Valor |
|---|---|---|
| Faixa de abas | `CHROME_TAB_STRIP_BG` | `#202124` |
| Aba ativa | `CHROME_TAB_ACTIVE_BG` | `#35363a` |
| Aba inativa | `CHROME_TAB_INACTIVE_BG` | `#292a2d` |
| Hover de aba/controle | `CHROME_TAB_HOVER_BG` | `#3c4043` |
| Barra de ferramentas | `CHROME_TOOLBAR_BG` | `#35363a` |
| Omnibox | `CHROME_OMNIBOX_BG` | `#202124` |
| Borda do omnibox | `CHROME_OMNIBOX_BORDER` | `#5f6368` |
| Texto no chrome | `CHROME_TEXT` | `#f1f3f4` |
| Texto secundário | `CHROME_TEXT_MUTED` | `#9aa0a6` |
| Foco/loading | `CHROME_BLUE` | `#8ab4f8` |
| Página | `CHROME_PAGE_BG` | `#ffffff` |
| Texto da página de erro | `CHROME_PAGE_TEXT` | `#202124` |

Dimensões: faixa 36, aba 30 (raio 8 no topo), barra 44, omnibox 32 (pílula),
ícones 16, fechar 18, chip do cliente 28. Nomes e valores vivem em `theme.rs`;
nenhuma cor de Chrome deve ser escrita no componente.

### Tipografia e densidade

- Título de aba 11.5 px; endereço 11 px; corpo da página é a própria página.
- Uma linha por aba; ellipsis; nunca quebrar o título para caber.
- O chrome é denso como uma ferramenta, não como uma landing page. Sem
  gradientes, vidro, sombras decorativas ou cards dentro do cartão.

### A jogada-assinatura

Aba ativa e barra de ferramentas compartilham o mesmo `#35363a`: a aba ativa
"derrete" na barra, como no Chrome. A pílula do omnibox é o único campo de
entrada; quando o usuário digita algo que não é URL, ela vira uma pesquisa do
Google. O estado de carregamento é uma linha azul de 2 px sob a barra, e o
botão de recarregar vira parar no mesmo lugar.

### Regras de interação

- **O rótulo é o gatilho.** O chip "Computador" abre o menu pelo chip inteiro.
  Nunca use um split button em que só o caret invisível abre o menu; o clique
  no rótulo parece morto.
- Em cartões estreitos (menos de ~430 px) o chip esconde o rótulo e mantém o
  ícone do dispositivo + caret; tooltip e menu preservam o nome do perfil.
- Abas mudam no mouse down; fechar é um alvo de 18 px dentro da aba; a última
  aba fecha a janela. O `×` do canto fecha o cartão e tem tooltip com o nome.
- O `+` fica fora da faixa recortada de abas: continua alcançável no mínimo de
  240 px e com muitas abas.
- A nova aba carrega o Google, mas o campo abre **vazio** e focado; digitar ali
  vira pesquisa, não um caminho colado na URL do Google.
- Voltar/avançar/recarregar são botões de 28 px com tooltip; o botão de
  recarregar também é parar enquanto a página carrega.
- Hover é um passo de fundo; nunca troca o texto para outra cor. O tema do
  componente usava vermelho de erro no hover; o patch local corrige isso.
- A faixa vazia arrasta a janela; as bordas redimensionam. O corpo da página
  mapeia clique e roda para o Chromium; a barra e as abas não. O mapeamento usa
  o retângulo da página **em coordenadas de janela** (`Canvas::stage_left` +
  `body_rect`), nunca o retângulo local do frame: o drawer desloca o palco e
  mandaria o clique ~224 px para o lado.
- O agente usa o mesmo worker de clique/roda pelo CLI `auri browser click` e
  `auri browser scroll`; o binário `auri` no PATH precisa ser da mesma build do
  app.
- O menu de cliente troca o perfil (desktop/notebook/iPhone/Pixel/iPad/iPhone
  SE), recarrega a aba ativa e persiste a escolha.
- O médio prazo: uma aba inativa guarda URL/título, não um renderer vivo. O
  custo de N Chromiums não está neste corte; a aba ativa é a única página viva.

### Estados

- **Carregando:** página branca com "Carregando…" e a linha azul; a última
  página continua visível durante uma navegação quando há frame.
- **Erro:** página branca, ícone de globo, "Não foi possível abrir o
  navegador" e a instrução acionável (Chromium ausente, perfil, etc.).
- **Endereço inválido:** a pílula mantém o texto e a mensagem em português
  aparece ao lado; digitar de novo limpa.
- **Sem cliente/indisponível:** o cartão continua selecionável, arrastável e
  fechável; a faixa e o endereço não somem.
- **Foco:** borda azul na pílula; o texto do usuário nunca é sobrescrito por
  um snapshot enquanto o campo está focado.

### Página e performance

- **A viewport é o cartão.** A página é leiauteada na área útil do cartão, como
  uma janela real do Chrome; um cartão de 620 px vê a página a 620 px, não um
  1440 px encolhido. O perfil (Computador/iPhone/...) fornece UA, touch e DPR;
  a captura JPEG usa o tamanho físico do cartão.
- **O clique não espera navegação.** O antigo poll de 250 ms por clique/Enter
  foi removido; `browser state` é o verbo de prontidão. O screencast usa ack de
  16 ms sem pular frames e o Chromium roda com GPU.
- **Teto atual:** o screencast JPEG do Chromium headless entrega ~9 fps em uma
  página continuamente animada. Isso é o limite desta arquitetura; 60 fps exige
  Chrome headful/offscreen, janela real do navegador ou webview nativa. A UI
  GPUI, as abas e o terminal continuam a 60 fps.

### Acessibilidade e limites

- Alvos de 16 a 28 px; tooltips nos controles sem rótulo visível; foco visível.
- Contraste: texto `#f1f3f4` sobre `#202124/#35363a`; texto de página
  `#202124` sobre branco.
- O cartão mínimo é 240×200; com muitas abas a faixa recorta, nunca sobrepõe
  os botões de fechar/nova. O cliente pode encolher; o menu continua acessível
  pelo chip.
- A página é conteúdo não confiável; nenhum script da página vira UI do Auri.
