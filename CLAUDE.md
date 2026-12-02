# entmoot

Aplicativo Windows e Linux (Tauri 2) que transcreve reuniões do Google Meet e do Microsoft Teams (web) localmente, alimentado por uma extensão de Firefox. Visão geral e instruções de uso estão no README.md.

## Mapa

- `app/core/`: crate Rust `transcritor-core` (lib `transcritor_core`, binário `transcritor`). O nome antigo do projeto ficou no crate; o produto se chama entmoot.
  - `server.rs`: WebSocket em `127.0.0.1:17865`, uma conexão por vez, e a thread de transcrição, que carrega o modelo quando a extensão conecta e o descarrega depois de 5 minutos sem reunião. Emite `Event` para quem mostra a reunião.
  - `session.rs`: estado de uma reunião (participantes, faixas, falas abertas, legendas). Síncrono e sem I/O; o servidor e o `replay` o conduzem do mesmo jeito.
  - `protocol.rs`: formato das mensagens da extensão. `vad.rs`, `attribution.rs`, `echo.rs`: corte em falas, quem falou, eco.
  - `asr/`: Parakeet sobre ONNX Runtime (`ort` fixado em `=2.0.0-rc.15`). `models.rs`: modelos e download.
  - `db.rs`: SQLite, com migrações em ordem. `export.rs`: Markdown.
  - `mcp.rs`: servidor MCP por stdio (JSON-RPC escrito à mão, uma mensagem por linha), só leitura. Abre o banco com `Db::open_read_only` e não roda migrações. Quem o inicia é `transcritor mcp` e, no app, `entmoot mcp` (`run_mcp` em `main.rs` do desktop).
  - `webhook.rs`: avisos `meeting.started`, `meeting.ended` e `webhook.test` a URLs do usuário (corpo JSON assinado com HMAC-SHA256: o `X-Entmoot-Signature` é fixo e a assinatura do destino é configurável por webhook, com cabeçalho, texto assinado por modelo com variáveis `{timestamp}`/`{delivery_id}`/`{event}`/`{body}`, prefixo e codificação, e variáveis nos valores dos cabeçalhos extras; `{{` e `}}` são chaves literais). O remetente não conhece nenhum serviço: Hermes, GitHub e OpenBot são só modelos da interface (`WEBHOOK_PRESETS` em `App.tsx`), e um webhook salvo sem `signature_header` é migrado para o modelo Hermes ao carregar. O `Dispatcher` tem thread própria e fila, abre o banco por conta própria (somente leitura) e repete o envio em 5 s e 30 s; `Prefs.webhooks` chega a ele por `set_webhooks`, sem reiniciar o motor. Cada webhook tem sua fila e thread. O `revision` de um `meeting.ended` é uma contagem em memória por reunião. `Event::MeetingSaved.ending` diz como a reunião fechou: `interrupted` (app fechando, `close_unfinished`, ou `Db::close_orphans` na subida) só chega a webhooks com `interrupted` ligado; `restarted` (o motor reiniciou por configurações, sabido pelo `Config.restarting`, que é o `restart_engine` do desktop) nunca vira webhook.
  - `recorder.rs`: modo de desenvolvedor. Uma pasta por reunião em `recordings/` (dentro da pasta de dados do app, ao lado do banco) com `events.jsonl`, `stream-N.wav`, `audio-index.csv` `meeting.json`, `transcript.jsonl` (com o chat, marcado `chat`) e `captions.jsonl`; estes três vão sendo escritos durante a reunião (um trecho ou uma mensagem por vez, as legendas a cada 5 s) e são refeitos do banco no fim. O áudio gravado pula silêncios longos (o microfone manda zeros sem parar; sobram 700 ms de cada lado de um som), então todas as faixas têm intervalos, e `audio-index.csv` e `runs` dizem onde. `speakers.json` (refeito a cada 5 s) diz quem esteve na chamada, quanto cada um falou e em quais faixas, e onde o áudio de cada `stream-N.wav` é contínuo (`runs`); cada linha do `transcript.jsonl` tem `stream` e `others` (quem mais estava audível na faixa durante a fala; `null` quando não se sabe). O formato é o que `replay` e `tools/replay/` leem, o mesmo do antigo `tools/spike-receiver`.
  - `mic.rs`, `dictation.rs`: o ditado. `mic.rs` abre o microfone do sistema (`cpal`: WASAPI no Windows, ALSA no Linux) e entrega quadros de 20 ms em 16 kHz mono; `dictation.rs` os corta em falas com o `vad::Segmenter`. A thread de transcrição de `server.rs` é a mesma das reuniões (`Job::DictationBegin`/`Dictated`/`DictationEnd`) e o app comanda tudo por `server::Control`.
  - `gpu.rs`, `memory.rs`: placa de vídeo e memória do processo; no Windows pela DXGI e pelos contadores de desempenho, no Linux por `/sys/class/drm`, pelo `nvidia-smi` e pelo `/proc`. A GPU é DirectML no Windows e WebGPU sobre Vulkan (qualquer fabricante) no Linux (`asr/parakeet_model.rs`). O `ort` com WebGPU põe `libwebgpu_dawn.so` ao lado do executável (o `build.rs` de `app/core` e do desktop põe `$ORIGIN` no rpath para achá-la), e `tauri.linux.conf.json` a leva para os pacotes; o `libvulkan.so.1` é do sistema (o `.deb` depende de `libvulkan1`).
- `app/desktop/src-tauri/src/main.rs`: comandos Tauri, bandeja, preferências, laço que reinicia o motor quando as configurações mudam.
- `app/desktop/src/`: React 18 e TypeScript, sem biblioteca de componentes nem roteador. `App.tsx` concentra as telas; `api.ts` espelha os comandos e tipos do Rust; `styles.css` é o único CSS.
- `extension/src/`: `page-hook.js` (mundo da página, embrulha o WebRTC; comum às plataformas), `page-meet.js` e `page-teams.js` (o que é de cada plataforma; carregam antes do `page-hook.js`, que os chama), `content.js` (retransmite, lembra o estado da chamada e aplica as configurações), `settings.js` e `popup.html`/`popup.js` (configurações e o menu do botão da extensão), `background.js` (WebSocket), `meet-decode.js` (protobuf do Meet sem esquema), `teams-decode.js` (JSON do Teams), `tap-worklet.js` (cópia do AudioWorklet para o Teams, que recusa o feito de blob).
- `tools/`: reprodução de sessões gravadas e testes da extensão.
- `.github/workflows/release.yml`: ao receber uma etiqueta `v*`, compila o instalador do Windows e o `.deb`/`.AppImage` do Linux (no Ubuntu 24.04: o ONNX Runtime pede glibc 2.38), assina a extensão na Mozilla e publica a versão.

## Comandos

```powershell
cargo test --manifest-path app/core/Cargo.toml       # testes do núcleo
cd app\desktop; npm run build                        # tsc --noEmit e build do Vite
cd app\desktop; npm run tauri dev                    # app em desenvolvimento
cd app\desktop; npm run tauri build                  # instalador NSIS; no Linux, .deb e .AppImage
powershell -ExecutionPolicy Bypass -File extension\build.ps1   # extension\dist\entmoot.xpi
node tools/replay/extension-test.js recordings/<sessão>        # precisa de uma gravação local
node tools/replay/captions-test.js recordings/<sessão>
node tools/replay/teams-test.js recordings/<sessão do Teams>
```

Não há linter nem formatador configurado. `npm run build` é a checagem de tipos da interface.

## Convenções

- Comentários e identificadores em inglês; todo texto que o usuário vê em português do Brasil.
- Comentários dizem o porquê, em frases curtas. Siga o tom dos que já existem.
- Mudou um comando Tauri, `Status`, `Settings` ou `Event`? Atualize `main.rs` do desktop e `api.ts` juntos: os tipos são mantidos à mão dos dois lados.
- Mudou uma mensagem da extensão? Atualize `protocol.rs`, quem a envia em `extension/src/` e os testes em `tools/replay/`.
- Mudança de esquema no banco é uma nova entrada na lista de migrações de `db.rs`, nunca a edição de uma existente.
- O chat do Meet (`kind: "chat"`, decodificado em `meet-decode.js` dos canais `collections` e `meet_messages`) fica em `segments` com `chat = 1` (início e fim são a hora do envio, `stream` não significa nada) e o `message_id` da plataforma, único por reunião: cada mensagem é gravada ao chegar, uma vez só, e sai num `Event::Segment` como a fala. Assim a busca, o MCP e a exportação a veem sem código próprio, e com as legendas ela vem da transcrição (`export::with_chat`). Onde só a fala importa (contagem de falas da reunião, `speaker_stats`, escolher as legendas quando nada foi transcrito: `export::captions_tell_it`), filtre `chat`. A mensagem do próprio aparelho é `Speaker::Me`. Uma reunião só com chat é guardada.
- `meet-decode.js` e `teams-decode.js` devolvem lista vazia quando um quadro não encaixa, em vez de lançar erro: o Meet e o Teams mudam o formato sem aviso. O que se sabe dos formatos está em `docs/spikes.md`.
- O modo de desenvolvedor é do app, não da extensão: o usuário o liga com F12 dentro do app (`Prefs.dev`, que chega ao servidor por um `watch` sem reiniciar o motor). Com "dump completo" ligado, o servidor manda `{"kind":"dev","full":true}` à extensão; o `background.js` repassa ao `content.js`, que avisa o `page-hook.js` (`hook.dump()`), e as plataformas deixam de limitar os quadros brutos. A extensão não tem opção própria para isso. Mexeu em `DevSettings`? Atualize `recorder.rs`, `main.rs` do desktop e `api.ts` juntos.
- Uma plataforma nova é um arquivo `page-<nome>.js` que define `window.__mtPlatform`, um decodificador e as entradas no `manifest.json`. O `page-hook.js` não deve saber de plataforma nenhuma.
- No Teams a extensão só escuta. Ligar as legendas clicando no botão da página (`page-teams.js`) é uma opção do menu, desligada de fábrica porque ainda não foi conferida ao vivo. Não envie pedidos ao Teams nem leia cabeçalhos: eles levam as credenciais do usuário. Da lista de participantes só saem da página nomes e fontes de áudio.
- Uma opção nova da extensão entra em `settings.js` (valor de fábrica) e em `popup.html`. A página lê as configurações uma vez, ao carregar: o `content.js` as repassa ao `page-hook.js`, que não lê o armazenamento. Com a plataforma desligada, o `content.js` não retransmite nada.
- O usuário local tem `speaker_key` igual a `me`; participantes usam o `deviceId` do Meet (um por aparelho) ou o id da pessoa no Teams (um por pessoa, com uma fonte de áudio por aparelho).
- O `ended_ms` de uma reunião só é gravado por `finish_meeting`. Se o motor para com uma reunião aberta (reinício por configurações, app fechado), o worker a fecha ao parar (`close_unfinished` em `server.rs`) e, depois de uma queda, `Db::close_orphans` fecha as que sobraram quando o servidor sobe, com o fim da última fala ou legenda. `MeetingRow.last_activity_ms` é esse mesmo instante, que o MCP usa como fim estimado. A reunião termina na mensagem `meeting_end`, e o servidor a fecha e abre outra na mesma conexão: no Teams a página continua aberta depois da chamada, e no Meet a aba fecha mas a conexão é de todas as abas. Quando uma aba em chamada fecha sem avisar, o `background.js` manda o `meeting_end` por ela; quando a última aba fecha, ele fecha o socket. No Meet, sair da chamada com a aba aberta é o fechamento do canal `collections` (`page-meet.js`). Entrar de novo na mesma reunião (mesma plataforma e mesmo `code`) em até 5 minutos continua a reunião salva em vez de criar outra (`REJOIN_WITHIN` em `server.rs`).
- A versão está em cinco arquivos (`extension/manifest.json`, `tauri.conf.json`, `package.json` do desktop e os dois `Cargo.toml`) e muda em todos juntos: o fluxo de lançamento recusa a etiqueta que não bate com eles. A Mozilla assina cada número uma única vez.
- Um ditado é uma linha de `meetings` com `platform = "dictation"` (`Speaker::Me`, faixa 0), criada com as primeiras palavras: um ditado sem fala não grava nada. A interface o tira da lista de reuniões e dos números do início (`allMeetings` em `App.tsx`), mas busca, exportação e exclusão são as mesmas. Mudou um `Event` do ditado ou `Control`? Atualize `main.rs` do desktop e `api.ts` juntos.
- O que depende do sistema fica em poucos lugares: `open_external` em `main.rs` (abrir pastas e páginas), `SYSTEM` e `isLinux` em `api.ts` (os textos que dizem "Windows" e as dicas da GPU) e os `cfg` de `gpu.rs`, `memory.rs` e `asr/parakeet_model.rs`. As bibliotecas para compilar no Linux estão no README.
- Mudou `WebhookConfig` ou um evento de webhook? Atualize `webhook.rs`, `main.rs` do desktop e `api.ts` (e os modelos de assinatura em `App.tsx`) juntos. A assinatura é configurável e o remetente não conhece provedor nenhum: não ponha cabeçalho de serviço em `post`, crie um modelo na interface. Ditados não geram webhooks.
- O MCP é só leitura: nenhuma ferramenta de `mcp.rs` escreve no banco, e ele abre o arquivo em modo somente leitura. Ferramenta nova entra em `tools()`, em `run_tool` e nos testes de `mcp.rs`, com a descrição em inglês (quem a lê é o agente). O stdout é só do protocolo; log vai para o stderr. `entmoot mcp` roda antes do Tauri (o plugin de instância única o entregaria ao app aberto) e só serve com `Prefs.mcp` ligado, que é desligado de fábrica. Mudou `Prefs.mcp` ou `mcp_setup`? Atualize `main.rs` do desktop e `api.ts` juntos.
- A janela não tem barra de título do sistema (`decorations: false`); os botões estão em `WindowControls.tsx` e as permissões em `capabilities/default.json`.

## Cuidados

- `recordings/`, `data/` e `models/` são locais e ignorados pelo git. As duas primeiras contêm reuniões reais: não copie o conteúdo delas para código, testes, documentação ou imagens.
- As imagens de `docs/screenshots/` usam dados fictícios. Ao refazê-las, use dados fictícios também.
- A porta `17865` e o token `dev` estão fixos no desktop (`main.rs`) e na extensão (`background.js`); mudam juntos.
- O servidor só aceita origens `moz-extension://` e `chrome-extension://`. Não afrouxe isso: qualquer página consegue abrir um socket para localhost.
