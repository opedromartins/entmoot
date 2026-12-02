# entmoot → Hermes Agent: como montar a ponta que recebe os webhooks

Este documento é para o agente do Hermes. Ele descreve o que o entmoot envia e o que se espera do lado do Hermes: uma rota de webhook que, quando uma reunião termina, faz o agente ler a transcrição e escrever um resumo.

O entmoot é um aplicativo de desktop que transcreve reuniões do Google Meet e do Microsoft Teams localmente. Ele guarda tudo num banco SQLite e avisa outros programas por webhook. O texto da reunião **não precisa** ir no aviso: o agente pode buscá-lo pelo servidor MCP do entmoot.

## O que você deve entregar

1. Uma **rota de webhook** no Hermes (`/webhooks/entmoot`, porta padrão 8644) que valida a assinatura do entmoot e aceita `meeting.ended`.
2. O **servidor MCP do entmoot** registrado no Hermes, para o agente poder ler a reunião.
3. Um **prompt** que, a cada `meeting.ended`, manda o agente ler a reunião e escrever o resumo (decisões, pendências com responsável, pontos em aberto).
4. Um teste de ponta a ponta (seção "Como conferir").

**No entmoot, o usuário precisa escolher o modelo "Hermes"** no bloco **Assinatura** do webhook (Configurações > Webhooks). É ele que preenche o cabeçalho `X-Webhook-Signature-V2`, o texto assinado `{timestamp}.{body}` e o cabeçalho extra `X-Webhook-Timestamp: {timestamp}`. Com o modelo padrão, esses dois cabeçalhos não são enviados e a rota recusa tudo. Avise o usuário disso.

Se alguma chave de configuração ou cabeçalho citado aqui for diferente na versão do Hermes instalada, a documentação da sua versão vale mais que este texto. Anote o que mudou e diga ao usuário.

## O que o entmoot envia

Um `POST` com corpo JSON para o endereço cadastrado em **Configurações > Webhooks**, com o tipo do evento no corpo e em um cabeçalho. Eventos:

| Evento | Quando |
|---|---|
| `meeting.ended` | A reunião terminou e foi salva. É o que interessa para o resumo. |
| `meeting.started` | A reunião começou (a primeira fala ou legenda). |
| `webhook.test` | O usuário apertou **Testar** nas configurações. Não representa reunião real. |

Ditados não geram eventos.

Quem sai da chamada e volta em até 5 minutos continua a **mesma** reunião: o `meeting.ended` sai de novo, com o mesmo `data.meeting.id` e `revision` maior. Trate `(meeting.id, revision)` como a chave: um `revision` maior **substitui** o resumo anterior da mesma reunião. `meeting.started` também pode se repetir para o mesmo id.

Se o app fecha ou cai durante a chamada, o `meeting.ended` só sai para quem ligou **Enviar também reuniões interrompidas**, e vem com `data.meeting.interrupted: true`. Nesse caso a chamada pode não ter terminado; avise isso no resumo.

### Corpo

Os dados abaixo são fictícios.

```json
{
  "id": "evt_6f1c2a90-0000-4000-8000-000000000001",
  "event": "meeting.ended",
  "type": "meeting.ended",
  "created_at": "2026-11-27T14:00:00Z",
  "data": {
    "meeting": {
      "id": "0b9f2d4e-0000-4000-8000-000000000002",
      "title": "Semanal",
      "platform": "meet",
      "code": "abc-defg-hij",
      "started_at": "2026-11-27T13:00:00Z",
      "ended_at": "2026-11-27T14:00:00Z",
      "duration_s": 3600,
      "participants": [
        {"name": "Ana", "speaker_key": "spaces/x/devices/1", "talk_s": 1200}
      ],
      "segments": 212,
      "revision": 1,
      "interrupted": false
    },
    "transcript_text": "# Semanal\n..."
  }
}
```

- `data.meeting.id` é o argumento `meeting_id` das ferramentas do MCP.
- `platform` é `meet` ou `teams`. `ended_at` pode ser `null` numa reunião interrompida.
- `participants[].talk_s` é o tempo de fala em segundos. O usuário local aparece com `speaker_key` igual a `me`.
- `transcript_text` (a transcrição em Markdown) **só vem se o usuário ligou "Incluir transcrição"**. Não conte com ele: se faltar, leia pelo MCP.
- `webhook.test` traz uma reunião de mentira com id `00000000-0000-0000-0000-000000000000`. Responda 2xx e **não** gere resumo.

### Cabeçalhos

| Cabeçalho | Valor |
|---|---|
| `Content-Type` | `application/json` |
| `X-Entmoot-Event` | o evento, por exemplo `meeting.ended` |
| `X-Entmoot-Delivery` | o `id` do corpo; o mesmo nas novas tentativas |
| `User-Agent` | `entmoot/<versão>` |
| `X-Entmoot-Timestamp` | segundos Unix do envio |
| `X-Entmoot-Signature` | `sha256=` + HMAC-SHA256 em hexadecimal do corpo cru, com o segredo |

Com o modelo **Hermes** escolhido no entmoot, vêm também:

| Cabeçalho | Valor |
|---|---|
| `X-Webhook-Timestamp` | os mesmos segundos Unix de `X-Entmoot-Timestamp` |
| `X-Webhook-Signature-V2` | HMAC-SHA256 em hexadecimal de `<timestamp>.<corpo>`, sem prefixo; é o que o modo `generic` do Hermes verifica |

O entmoot não conhece o Hermes: esses dois cabeçalhos vêm da configuração do webhook, que o modelo preenche. Sem segredo cadastrado, nenhum cabeçalho de assinatura é enviado. O segredo (`whsec_...`) é gerado pelo entmoot; peça-o ao usuário e **não o grave em arquivo versionado**.

### Entrega

- O entmoot espera até 10 s pela resposta. **Responda rápido** (2xx) e faça o resumo depois, sem prender a resposta HTTP. Confira se a rota do Hermes já responde antes de o agente terminar; se não, o entmoot dará o envio por falho depois de 10 s e repetirá.
- Só 2xx conta como entregue. Falha de rede, 5xx, 408 e 429 são repetidas 5 s e 30 s depois, com o mesmo `X-Entmoot-Delivery`. Outros 4xx e redirecionamentos (não são seguidos) falham sem repetição.
- Portanto o mesmo evento pode chegar mais de uma vez: **ignore um `X-Entmoot-Delivery` já visto**.
- Eventos na fila se perdem se o app fechar. Não há reenvio depois.
- Rejeite assinatura inválida e timestamp com mais de 5 minutos de diferença.

## A rota no Hermes

Rascunho em `~/.hermes/config.yaml`. As chaves vêm da documentação do Hermes e podem diferir na versão instalada; confira em <https://hermes-agent.nousresearch.com/docs/user-guide/messaging/webhooks>.

```yaml
platforms:
  webhook:
    enabled: true
    extra:
      routes:
        entmoot:
          secret: "whsec_..."          # o segredo que o entmoot mostrou
          signature: generic            # confira se a sua versão aceita este valor
          events: ["meeting.ended"]
          prompt: |
            A reunião "{data.meeting.title}" terminou
            (id {data.meeting.id}, revisão {data.meeting.revision},
            {data.meeting.duration_s} s, interrompida: {data.meeting.interrupted}).
            Leia a reunião com as ferramentas do MCP "entmoot" e escreva o resumo.
          deliver: "log"                # troque pelo destino que o usuário quiser
```

No entmoot, o endereço do webhook é `http://127.0.0.1:8644/webhooks/entmoot` (ajuste a porta se a do Hermes for outra).

**Pontos que não foram conferidos e que você precisa verificar na sua versão:**

- Como o filtro `events` do Hermes reconhece o tipo do evento: pelo campo `event` do corpo, por um cabeçalho, ou por outro jeito. Os dois lugares existem aqui (`event` no corpo e `X-Entmoot-Event`). Se o filtro não casar com nenhum, deixe `events` vazio e filtre no prompt: "se o evento não for `meeting.ended`, não faça nada".
- Se o Hermes recusa um `webhook.test` (reunião fictícia) ou se o prompt precisa descartá-lo.
- Se o modo `generic` exige mesmo `X-Webhook-Signature-V2` e `X-Webhook-Timestamp`. O modelo Hermes do entmoot manda os dois; se a sua versão usar outro esquema (por exemplo o do GitHub, `X-Hub-Signature-256`), peça ao usuário que troque o modelo no entmoot (há o do GitHub) e troque `signature` no Hermes.
- Como o Hermes lida com um id de entrega repetido.

## O MCP do entmoot

O entmoot tem um servidor MCP por stdio, só leitura: `entmoot mcp` (no Windows, `C:\caminho\do\entmoot.exe mcp`; num build local, `transcritor mcp`). Ele lê o banco direto, então **funciona sem o app aberto**, e precisa estar ligado em **Configurações > Agentes de IA** (desligado de fábrica). Registre-o no Hermes como um servidor MCP de comando (consulte a documentação do Hermes para o formato), com o comando acima.

Ferramentas úteis para o resumo:

- `get_meeting(meeting_id)`: título, participantes e tempo de fala de cada um, sem o texto.
- `get_transcript(meeting_id, ...)`: o texto, uma linha por fala (`#id [m:ss] Nome: texto`), **paginado** (padrão 400 linhas; `offset` para continuar; a última linha diz de onde seguir). Reuniões longas passam de mil linhas: leia até o fim, página por página. Há filtros `speaker`, `from_ms`, `to_ms` e `last_minutes`.
- `list_meetings`, `search`: para buscar reuniões anteriores com as mesmas pessoas, se o resumo precisar de contexto.

O argumento `source` de `get_transcript` aceita `transcript` (o que o modelo local ouviu; padrão) e `captions` (as legendas da própria plataforma). Se o transcript vier vazio, tente `captions`.

## O que o resumo deve conter

Peça ao usuário o formato que ele prefere. Sem preferência, use: contexto em uma linha, decisões, pendências (quem, o quê, prazo se foi dito), pontos em aberto. Cite os trechos pelo `#id` da fala quando a decisão for importante. Não invente nada que não esteja na transcrição, e diga quando um trecho estiver ininteligível.

## Como conferir

1. **Rota viva.** No entmoot, cadastre o endereço, marque o evento de fim de reunião, copie o segredo para a rota e aperte **Testar**. O entmoot deve mostrar "o destino respondeu 200" (ou outro 2xx). Se mostrar 401 ou 403, a assinatura não bateu.
2. **Assinatura, sem o entmoot.** Para provar que a rota recusa um corpo adulterado, mande um `POST` com assinatura errada e espere um 4xx; mande um com assinatura certa (script abaixo) e espere 2xx.
3. **Ponta a ponta.** Faça uma reunião curta no Meet (basta uma pessoa falando e sair da chamada). O Hermes deve receber o `meeting.ended` e produzir o resumo.
4. **Repetição.** Reenvie o mesmo `X-Entmoot-Delivery` e confirme que o resumo não é gerado duas vezes.
5. **Retomada.** Saia e volte à mesma reunião em até 5 minutos: deve chegar um segundo `meeting.ended` com `revision: 2`, que substitui o resumo.

Script para montar um envio assinado (Python 3, sem dependências):

```python
import hashlib, hmac, json, time, urllib.request, uuid

SEGREDO = "whsec_..."
URL = "http://127.0.0.1:8644/webhooks/entmoot"

corpo = json.dumps({
    "id": f"evt_{uuid.uuid4()}",
    "event": "meeting.ended",
    "created_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    "data": {"meeting": {
        "id": "00000000-0000-0000-0000-000000000000", "title": "Reunião de teste",
        "platform": "meet", "code": "abc-defg-hij",
        "started_at": "2026-11-27T13:00:00Z", "ended_at": "2026-11-27T14:00:00Z",
        "duration_s": 3600, "participants": [], "segments": 0,
        "revision": 1, "interrupted": False,
    }},
}).encode()

ts = str(int(time.time()))
assinatura = "sha256=" + hmac.new(SEGREDO.encode(), corpo, hashlib.sha256).hexdigest()
v2 = hmac.new(SEGREDO.encode(), ts.encode() + b"." + corpo, hashlib.sha256).hexdigest()

req = urllib.request.Request(URL, data=corpo, method="POST", headers={
    "Content-Type": "application/json",
    "X-Entmoot-Event": "meeting.ended",
    "X-Entmoot-Delivery": json.loads(corpo)["id"],
    "X-Entmoot-Timestamp": ts,
    "X-Webhook-Timestamp": ts,
    "X-Entmoot-Signature": assinatura,
    "X-Webhook-Signature-V2": v2,
})
print(urllib.request.urlopen(req).status)
```

Esse envio usa um id de reunião que não existe; serve para testar a rota e a assinatura, e o agente vai falhar ao ler a reunião pelo MCP. Para testar a leitura, use o id de uma reunião real, obtido com `list_meetings`.

## Cuidados

- O conteúdo das reuniões é privado. Não copie transcrições para logs, repositórios ou mensagens além do destino que o usuário escolheu para o resumo.
- Não exponha a porta do webhook fora da máquina sem TLS e sem a verificação da assinatura. O endereço padrão é `127.0.0.1`.
- O entmoot não reenvia eventos perdidos. Se o Hermes estava fora do ar numa reunião, o resumo dela não será gerado sozinho; o agente pode recuperá-la com `list_meetings` e `get_transcript` quando o usuário pedir.
