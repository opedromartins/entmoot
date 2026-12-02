# entmoot

Transcrição de reuniões do Google Meet e do Microsoft Teams feita no seu computador.

O entmoot é um aplicativo para Windows e Linux (Ubuntu) que acompanha uma extensão de navegador (Zen ou Firefox). A extensão captura o áudio direto da chamada; o aplicativo transcreve com um modelo de fala local (Parakeet v3) e guarda tudo num banco SQLite. Nenhum áudio ou texto sai da máquina.

![Tela de uma reunião, com quem falou e a transcrição](docs/screenshots/reuniao.png)

## O que ele faz

- **Transcreve enquanto a reunião acontece.** O texto aparece na tela poucos segundos depois de cada fala, sem robô entrando na chamada e sem que os outros participantes vejam nada.
- **Roda no seu computador.** O modelo de fala usa a GPU, se houver uma, ou a CPU. Não precisa de conta em serviço nenhum.
- **Guarda as legendas da plataforma.** As legendas do Meet e do Teams ficam salvas ao lado da transcrição. Num computador modesto, dá para dispensar o modelo e ficar só com elas.
- **Dita pelo microfone.** A tela **Ditado** ouve o microfone do computador e transcreve o que você diz com o mesmo modelo local, sem precisar de reunião nem de extensão. Cada ditado fica salvo, pode ser buscado e exportado como as reuniões, e o microfone usado é escolhido em **Configurações**. Precisa do modelo local (não funciona no modo só com legendas).
- **Busca em todas as reuniões.** Uma palavra ou frase encontra o trecho, quem disse e em qual reunião.
- **Fica fora do caminho.** Pode iniciar com o sistema e ficar na bandeja; a reunião começa a ser gravada sozinha quando você entra na chamada e você pode consultar depois.


## Telas

| | |
|---|---|
| ![Início](docs/screenshots/inicio.png) **Início**: o que está acontecendo e os números do mês. | ![Reunião ao vivo](docs/screenshots/ao-vivo.png) **Ao vivo**: quem está falando, o relógio e a velocidade da transcrição. |
| ![Busca](docs/screenshots/busca.png) **Busca** em todas as reuniões. | ![Configurações](docs/screenshots/configuracoes.png) **Configurações**: modelo, onde rodar e desempenho. |

## Instalação

Você precisa de:

- Windows 10 ou 11, ou Ubuntu 24.04 ou mais novo
- Um navegador baseado no Firefox (o próprio Firefox, Zen ou outro)

### 1. Extensão

1. Baixe `entmoot.xpi` na mesma [página de versões](../../releases/latest).
2. Abra a extensão com o navegador ou arraste o arquivo para dentro dele. Confirme a instalação e as permissões solicitadas.
3. O botão do entmoot na barra do navegador abre um menu com algumas escolhas para cada plataforma: se as reuniões dali são transcritas e se a extensão liga as legendas sozinha. Depois de mudar algo, recarregue a aba da reunião.

### 2. Aplicativo

Baixe o instalador na [página de versões](../../releases/latest) e execute.

No Ubuntu, baixe o `.deb` e instale com `sudo apt install ./entmoot_*.deb`, ou use o `.AppImage` (`chmod +x` e abra). Algumas observações:

- **Placa de vídeo**: no Linux o modelo roda na placa pelo Vulkan (WebGPU do ONNX Runtime), em qualquer fabricante: NVIDIA, AMD ou Intel. Precisa do carregador `libvulkan1` (o `.deb` o pede) e de um driver com suporte a Vulkan: o da NVIDIA já traz; para AMD e Intel, `sudo apt install mesa-vulkan-drivers`. Sem isso, o entmoot roda no processador.
- **Bandeja**: no GNOME, o ícone aparece pela extensão AppIndicator, que o Ubuntu já traz ligada. Clicar no ícone abre o menu, com "Abrir o entmoot".
- **Firefox**: o Firefox que vem no Ubuntu é um Snap e conecta ao app sem nenhum ajuste.

### 3. Configuração inicial

Ao abrir pela primeira vez, o entmoot faz três perguntas antes de baixar qualquer coisa:

**Transcrição**: Você pode escolher se quer usar um modelo neste computador, ou só guardando as legendas da própria reunião. Para o modelo local, você pode escolher se quer rodar na GPU (caso disponível) ou na CPU e o modelo que deseja usar.

Ao concluir, o modelo escolhido começa a ser baixado e o andamento aparece na barra lateral. Quando ela mostrar "Pronto", está tudo certo: o modelo só é carregado na memória quando você abre uma reunião no navegador, e sai dela 5 minutos depois que a reunião termina. Todas essas escolhas podem ser mudadas depois em **Configurações**.

![Configuração inicial, no passo da transcrição](docs/screenshots/primeira-execucao.png)

### 4. Primeira reunião

Com o entmoot aberto (ele pode ficar na bandeja), entre numa reunião do Meet ou do Teams pelo navegador. A reunião aparece na lista assim que a chamada começa e o texto vai surgindo enquanto as pessoas falam. Enquanto a barra lateral mostrar "Aguardando a extensão", o navegador ainda não se conectou ao app.

No Meet, a extensão pede as legendas ao entrar, sem que nada apareça na tela. No Teams, as legendas só existem se alguém na reunião as ligar. A extensão pode fazer isso clicando no botão de legendas da página (o painel de legendas aparece na tela), mas essa opção vem desligada e ainda é experimental.

## Modelos

| Nome | O que é | Tamanho | Onde roda |
|---|---|---|---|
| `parakeet-v3-ptbr` | Parakeet TDT 0.6B v3 ajustado para o português do Brasil (padrão) | 2,6 GB | GPU/CPU |
| `parakeet-v3-ptbr-int8` | O ajuste para o português quantizado em 8 bits | 670 MB | CPU |
| `parakeet-v3` | O original multilíngue, 25 idiomas | 2,6 GB | GPU/CPU |
| `parakeet-v3-int8` | O multilíngue quantizado em 8 bits | 670 MB | CPU |

GPU quer dizer qualquer placa com DirectX 12 no Windows e qualquer placa com Vulkan no Linux.

Os arquivos vêm de revisões fixas no Hugging Face, listadas em `app/core/src/models.rs`.

## Onde ficam os dados

O aplicativo instalado guarda tudo em `%APPDATA%\entmoot` no Windows e em `~/.local/share/entmoot` no Linux:

| Item | Conteúdo |
|---|---|
| `entmoot.db` | Reuniões, transcrições e legendas |
| `settings.json` | Preferências |
| `models\` | Modelos baixados |
| `diagnostics\` | O que a extensão enviou nas últimas conexões, sem o áudio |
| `recordings\` | Só no modo de desenvolvedor: uma pasta por reunião com as mensagens da extensão, o áudio e a transcrição |

### Modo de desenvolvedor

Para investigar um problema ou gravar uma reunião para os testes, aperte **F12** dentro do app e confirme. Aparece uma seção "Desenvolvedor" nas configurações, onde você escolhe o que guardar: o dump completo das mensagens da extensão, o áudio e as transcrições. Cada reunião vira uma pasta em `recordings\`, no formato que `transcritor replay` e `tools/replay/` leem. Não precisa instalar outra extensão nem rodar nada à parte.

## Agentes de IA (MCP)

O entmoot pode servir as reuniões guardadas a um agente de IA (Claude Desktop, Claude Code, Cursor e outros clientes do protocolo MCP), que então procura, lê e resume o que foi dito. O agente só lê: nada é alterado nem apagado.

Vem desligado, porque o texto que o agente lê vai para o serviço de IA que você usa com ele. Para ligar, abra **Configurações > Agentes de IA** e ative a opção. As configurações mostram, prontos para copiar, o comando do Claude Code e o trecho JSON dos demais clientes. Por exemplo, no Claude Code:

```
claude mcp add entmoot -- "C:\caminho\do\entmoot.exe" mcp
```

O cliente inicia `entmoot mcp`, um processo à parte que lê o banco em modo somente leitura. O app não precisa estar aberto, e nenhuma porta nova é aberta. Uma reunião em andamento já aparece para o agente, com alguns segundos de atraso.

| Ferramenta | O que faz |
|---|---|
| `list_meetings` | Lista reuniões, da mais nova para a mais antiga, por plataforma, período, título ou participante (`participant`, parte do nome, sem distinguir maiúsculas nem acentos). Cada reunião já vem com quem participou e as falas de cada um. Uma reunião que ficou sem fim registrado aparece com o fim da última fala, marcado como estimado. Os ditados ficam de fora, a menos que se peçam. |
| `get_meeting` | Detalhes de uma reunião e quem participou, com as falas e o tempo de fala de cada um. |
| `get_transcript` | O texto de uma reunião, paginado, com filtro por pessoa e por trecho (`from_ms`/`to_ms`, ou `last_minutes` para os últimos minutos). Vem da transcrição do modelo ou das legendas da plataforma. |
| `search` | Busca palavras em todas as reuniões ou em uma, por período, por participante (`participant`) ou por quem falou (`speaker`). Cada resultado traz a reunião, quem falou e o minuto. |
| `get_context_around` | As falas antes e depois de um resultado da busca (ou de um instante). |
| `get_live_meeting` | A reunião em andamento: participantes e as últimas falas, ou as dos últimos minutos (`last_minutes`). |
| `export_meeting` | A reunião inteira em Markdown. |

Para testar sem um cliente, `npx @modelcontextprotocol/inspector entmoot mcp` abre o inspetor do protocolo. Quem compila a partir do código também tem `transcritor mcp --data DIR`, que não pede a opção ligada.

## Webhooks

O entmoot pode avisar outro programa (um agente de IA, o n8n, o Zapier, um script seu) quando uma reunião começa ou termina. É o lado inverso do MCP: o agente não precisa perguntar, e depois do aviso busca o resto pelo MCP, se quiser. Só funciona com o aplicativo aberto.

Cadastre em **Configurações > Webhooks**: o endereço (`http://` ou `https://`; `http://127.0.0.1` serve para um programa na sua máquina), os eventos, o segredo (o app gera um, com botão para copiar e trocar), cabeçalhos extras (por exemplo `Authorization: Bearer ...`) e se a transcrição vai no corpo. O botão **Testar** manda um `webhook.test` e mostra a resposta. Os dados da reunião saem do computador para o endereço informado; use só destinos em que você confia.

| Evento | Quando |
|---|---|
| `meeting.started` | A reunião começou (a primeira fala ou legenda). |
| `meeting.ended` | A reunião terminou e foi salva. Quem sai da chamada e volta em até 5 minutos continua a mesma reunião: ela termina de novo, com o mesmo `meeting.id` e `revision` maior, e o destino deve trocar o resumo anterior pelo novo. A contagem da `revision` vale enquanto o app está aberto. `meeting.started` também pode se repetir para o mesmo `meeting.id` quando a pessoa volta à chamada. |
| `webhook.test` | O botão **Testar**. |

Ditados não geram eventos.

**Reuniões interrompidas.** Se o app fecha ou cai durante a chamada, a reunião é salva como está, mas a chamada pode não ter terminado. Por isso, de fábrica o webhook **não** recebe `meeting.ended` nesses casos. Quem liga **Enviar também reuniões interrompidas** em um webhook passa a recebê-los, com `data.meeting.interrupted: true` (`false` nos términos normais). O aviso das reuniões que o app encontra abertas quando inicia, depois de uma queda, sai assim que ele abre de novo; o das que fecham com o app, no melhor esforço, pode se perder se o processo já estiver encerrando. Quando o motor reinicia porque você mudou uma configuração (o modelo, onde ele roda), nenhum webhook recebe `meeting.ended`, qualquer que seja a opção: a chamada continua.

**O que se perde.** Os envios na fila ou esperando uma nova tentativa são descartados se o app fechar. Não há reenvio depois de reabrir o app, a não ser o das reuniões interrompidas acima.

O corpo é JSON:

```json
{
  "id": "evt_6f1c...",
  "event": "meeting.ended",
  "type": "meeting.ended",
  "created_at": "2026-11-27T14:00:00Z",
  "data": {
    "meeting": {
      "id": "0b9f...", "title": "Semanal", "platform": "meet", "code": "abc-defg-hij",
      "started_at": "2026-11-27T13:00:00Z", "ended_at": "2026-11-27T14:00:00Z", "duration_s": 3600,
      "participants": [{"name": "Ana", "speaker_key": "spaces/x/devices/1", "talk_s": 1200}],
      "segments": 212, "revision": 1
    },
    "transcript_text": "# Semanal\n..."
  }
}
```

`interrupted` é `true` só nos términos descritos acima. `transcript_text` (a transcrição em Markdown, a mesma da exportação) só vem com **Incluir transcrição** ligado.

Cabeçalhos de cada envio:

| Cabeçalho | Valor |
|---|---|
| `Content-Type` | `application/json` |
| `X-Entmoot-Event` | o evento, por exemplo `meeting.ended` |
| `X-Entmoot-Delivery` | o `id` do corpo; o mesmo nas novas tentativas |
| `X-Entmoot-Timestamp` | segundos Unix do envio |
| `X-Entmoot-Signature` | `sha256=` e o HMAC-SHA256 em hexadecimal do corpo, com o segredo (sem segredo, nenhum cabeçalho de assinatura é enviado) |

Esses são os únicos cabeçalhos que o entmoot define sozinho. Ele não conhece nenhum serviço em particular: se o destino espera a assinatura em outro cabeçalho ou calculada de outro jeito, configure-a no webhook.

#### Assinatura configurável

No bloco **Assinatura** de cada webhook, o segredo é a chave do HMAC-SHA256 e quatro campos dizem o resto. Sem segredo ou com o cabeçalho vazio, nada além do `X-Entmoot-Signature` é enviado.

| Campo | O que é |
|---|---|
| Cabeçalho da assinatura | o nome do cabeçalho que leva a assinatura (vazio: nenhum) |
| O que é assinado | um texto com variáveis; o HMAC é calculado sobre ele |
| Prefixo | escrito antes da assinatura, por exemplo `sha256=` (pode ser vazio) |
| Codificação | hexadecimal ou Base64 |

Variáveis de **O que é assinado**: `{timestamp}` (segundos Unix do envio, o mesmo de `X-Entmoot-Timestamp`), `{delivery_id}`, `{event}` e `{body}` (o corpo JSON cru). Os **cabeçalhos extras** aceitam no valor `{timestamp}`, `{delivery_id}`, `{event}` e `{signature}` (o valor final do cabeçalho da assinatura, com prefixo). Uma chave literal se escreve `{{` ou `}}`. Uma variável que não existe faz o app recusar o envio, dizendo qual.

O seletor no alto do bloco preenche os campos para destinos conhecidos; é só um atalho, e mexer em um campo o muda para **Personalizado**:

| Modelo | Cabeçalho | O que é assinado | Prefixo | Cabeçalhos extras |
|---|---|---|---|---|
| Entmoot (padrão) | nenhum | | | |
| Hermes | `X-Webhook-Signature-V2` | `{timestamp}.{body}` | nenhum | `X-Webhook-Timestamp: {timestamp}` |
| GitHub | `X-Hub-Signature-256` | `{body}` | `sha256=` | |
| OpenBot | `X-OpenBot-Signature` | `{timestamp}.{delivery_id}.{body}` | `sha256=` | `X-OpenBot-Timestamp: {timestamp}`, `X-OpenBot-Delivery-Id: {delivery_id}` |

Exemplo personalizado: um destino que quer `X-Signature: v1,<base64>` sobre `<evento>:<corpo>` e repete o valor em outro cabeçalho. Cabeçalho `X-Signature`, o que é assinado `{event}:{body}`, prefixo `v1,`, codificação Base64 e, nos extras, `X-Auth: Sig {signature}`.

Webhooks cadastrados antes da assinatura ser configurável passam a ter o modelo Hermes preenchido (`X-Webhook-Signature-V2` e `X-Webhook-Timestamp`). O `X-Hub-Signature-256`, que antes ia em todo envio, deixou de ser fixo: quem o confere deve escolher o modelo GitHub.
Para conferir a assinatura, calcule o HMAC-SHA256 do corpo **cru** (os bytes recebidos, antes de interpretar o JSON) com o segredo e compare com `X-Entmoot-Signature`, em tempo constante. Em Python:

```python
import hmac, hashlib
esperado = "sha256=" + hmac.new(segredo.encode(), corpo_cru, hashlib.sha256).hexdigest()
ok = hmac.compare_digest(esperado, cabecalho_x_entmoot_signature)
```

Recuse também timestamps muito antigos (5 minutos, por exemplo) e ignore `X-Entmoot-Delivery` que já viu: pode haver repetição.

O envio espera até 10 segundos pela resposta. Só uma resposta 2xx vale como entregue. Uma falha de rede, uma resposta 5xx, 408 ou 429 é repetida 5 e 30 segundos depois; passadas as duas, o envio é descartado. Os demais 4xx (um 404, por exemplo), os redirecionamentos (não são seguidos) e cabeçalhos inválidos falham na hora, sem nova tentativa. Cada webhook tem sua fila, em ordem: um destino fora do ar atrasa só os envios dele.

Cabeçalhos extras não podem repetir os que o entmoot define (`Content-Type`, `Content-Length`, `Host`, `User-Agent`, `X-Entmoot-*` e afins), nem o da assinatura, nem repetir um ao outro; o app recusa o envio com a explicação. Nos registros e nas mensagens, o endereço aparece sem usuário, senha nem parâmetros de consulta.

### Exemplo: Hermes Agent

No entmoot, escolha o modelo de assinatura **Hermes** no webhook: sem ele, o Hermes recusa o envio com 401. No Hermes (`~/.hermes/config.yaml`), uma rota que pede o resumo quando a reunião termina; o segredo é o que o entmoot mostrou:

```yaml
platforms:
  webhook:
    enabled: true
    extra:
      routes:
        entmoot:
          secret: "whsec_..."
          signature: generic
          events: ["meeting.ended"]
          prompt: "A reunião '{data.meeting.title}' terminou (id {data.meeting.id}, {data.meeting.duration_s} s). Leia a transcrição pelo MCP do entmoot e escreva um resumo com decisões e pendências."
          deliver: "log"
```

No entmoot, o endereço é `http://127.0.0.1:8644/webhooks/entmoot`. Os nomes de chaves acima vêm da documentação do Hermes; confira-os na versão que você usa.

## Compilando a partir do código

Esta parte é para quem quer modificar o entmoot. Para só usar, a [instalação](#instalação) acima basta.

Além do sistema e do navegador, você precisa de:

- [Rust](https://rustup.rs) estável
- Node.js 20 ou mais novo
- Para os scripts em `tools/`: [uv](https://docs.astral.sh/uv/)
- No Linux, as bibliotecas do sistema: `sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libasound2-dev libssl-dev patchelf build-essential pkg-config`

### Estrutura

| Pasta | Conteúdo |
|---|---|
| `app/core/` | Núcleo em Rust: servidor WebSocket, VAD, inferência, banco, exportação. Também é um programa de linha de comando. |
| `app/desktop/` | Aplicativo Tauri 2. `src/` é a interface em React e TypeScript; `src-tauri/` é o lado Rust da janela. |
| `extension/` | Extensão Manifest V3 para Zen e Firefox 142 ou mais novo. |
| `tools/replay/` | Reprodução de sessões gravadas e testes da extensão fora do navegador. |
| `tools/spike-receiver/` | Receptor que grava em disco tudo que a extensão envia. |
| `docs/` | Notas de viabilidade e as imagens deste README. |

### Aplicativo

```powershell
cd app\desktop
npm install
npm run tauri dev      # desenvolvimento, com recarga da interface
npm run tauri build    # instalador em src-tauri\target\release\bundle\nsis\
```

No Linux, `npm run tauri build` gera o `.deb` e o `.AppImage` em `src-tauri/target/release/bundle/deb/` e `bundle/appimage/`. Os dois levam a `libwebgpu_dawn.so`, o provedor de GPU do ONNX Runtime, ao lado do executável; o Vulkan vem do sistema.

### Extensão

Durante o desenvolvimento, carregue a pasta direto: abra `about:debugging#/runtime/this-firefox`, clique em **Carregar extensão temporária** e escolha `extension\manifest.json`. Depois de cada mudança, clique em **Recarregar** ali e recarregue a aba da reunião.

Para gerar o pacote `.xpi` que pode ser instalado, rode:

```powershell
powershell -ExecutionPolicy Bypass -File extension\build.ps1   # gera extension\dist\entmoot.xpi
```

## Limitações

- Só o Google Meet e o Microsoft Teams no navegador, só em navegadores baseados no Firefox, e o aplicativo só para Windows e Linux. No Linux, a GPU exige um driver com suporte a Vulkan.
- O Teams não envia as faixas de áudio separadas por falante, como o Meet faz. Por isso, quando duas pessoas falam ao mesmo tempo algumas palavras podem se misturar na transcrição.
- Uma reunião por vez.
- A extensão depende de detalhes internos do Meet e do Teams, que podem mudar a qualquer momento.

## Créditos

- Essa solução foi inspirada em apps como [Granola](https://www.granola.ai/), [Meetily](https://github.com/Zackriya-Solutions/meetily), [Parley](https://github.com/Hankanman/Parley), [Scribbl](https://scribbl.co/) e outros, vale conferir cada um deles.
- Modelos: [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) da NVIDIA, nas conversões para ONNX de [istupakov](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx) e no ajuste para português de [alexandreacff](https://huggingface.co/alexandreacff/parakeet-tdt-tagarela-v2) e [alefiury](https://huggingface.co/alefiury/parakeet-tdt-v3-ptBR-30s-onnx).
