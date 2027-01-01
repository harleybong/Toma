# Câmera direta do celular, protocolo TOMA-CAM/1

Fase 1 em 2026-12-26, tela da fase 2 na 1.3.0 depois da prévia aprovada por ele no mesmo dia. Objetivo: usar o S25+ como câmera do Toma
num notebook onde o celular não está conectado ao Windows,
sem depender da Câmera Virtual do Windows, sem conta e sem
nuvem. Só a rede local.

## Como funciona

1. No Toma, Parear celular abre o painel com QR e código de
   6 dígitos. O código gira a cada pareamento.
2. No celular, o app companheiro do Toma lê o QR ou a pessoa
   digita endereço e código. É isso que ele precisa instalar
   no celular: o companheiro do Toma. Nenhum outro app,
   nenhuma conta.
3. O companheiro conecta por TCP na porta 47821 da rede
   local, apresenta nome, tamanho e taxa, e manda quadros
   JPEG com número de sequência.
4. O Toma decodifica cada quadro novo para BGRA e publica no
   mesmo quadro da prévia e da gravação da câmera do Windows:
   selo de fps, quadros únicos, duplicados e descartados e
   bomba de gravação funcionam sem caminho paralelo.
5. Caiu a conexão, a fonte some da lista, a barra de estado
   avisa e o receptor segue escutando. O celular volta com o
   mesmo código e a imagem retorna sem reiniciar o Toma.

Carga do QR: `toma-cam://pair?v=1&host=<ip>&port=47821&code=<6 dígitos>`

Apresentação, uma linha:
`TOMA-CAM/1 <código> <largura> <altura> <fps_milli> MJPEG <nome do aparelho>`

Resposta: `OK TOMA-CAM/1` ou `ERR pairing`.

Quadro: cabeçalho de 24 bytes, sequência u64, instante de
captura u64 em microssegundos e tamanho u32, tudo big-endian,
seguido do JPEG de até 2 MiB. Sequência repetida ou atrasada
não entra; buraco de sequência conta descartado.

## Por que JPEG na fase 1

Qualquer celular codifica JPEG sem codec de vídeo e o Toma já
decodifica. 720p30 e 1080p30 cabem na rede local de casa.
H.264 por MediaCodec no companheiro entra na fase 2 se
qualidade, bateria ou taxa pedirem, com o mesmo pareamento e
o mesmo receptor publicando no mesmo quadro.

Alternativa avaliada: Larix Broadcaster empurrando SRT ou
RTSP, protocolo aberto existente e o ffmpeg já recebe. Não
virou o caminho principal porque a versão gratuita tem limite
de tempo e marca, e depender de app de terceiros com
assinatura não combina com o Toma. Fica como reserva possível
se o companheiro atrasar.

## Companheiro do celular, fase 2

App Android mínimo, nome de trabalho Toma Câmera, três
idiomas, sem conta e sem telemetria:

- Lê o QR da tela do Toma ou aceita código digitado.
- CameraX com lente traseira, 720p30 padrão e 1080p30 opção,
  foco e exposição automáticos, lanterna opcional.
- Codifica JPEG por quadro na fase 1 do protocolo, H.264 por
  MediaCodec na fase 2.
- Serviço em primeiro plano com notificação enquanto
  transmite, tela pode apagar sem cair, reconecta sozinho com
  espera crescente quando a rede oscila.
- Mostra estado, taxa e botão parar. Nada de gravar no
  celular, quem grava é o Toma.
- Permissões: câmera e rede local. Microfone não, a voz
  continua no AM8 e a guitarra no Tank-G.

## Segurança honesta

Código de 6 dígitos vale só para a sessão de pareamento e só
na rede local. Quem estiver na mesma rede e adivinhar o
código durante o pareamento pode mandar imagem para o Toma,
não recebe nada do computador. Código novo a cada pareamento
e receptor desligado fora do pareamento e da fonte ligada
fecham a janela. Criptografia na rede local entra com o
H.264 da fase 2 se a medição mostrar custo aceitável.

## O que a fase 1 prova e o que não prova

Provado nesta máquina: protocolo no núcleo com testes,
receptor recebendo quadros, publicando no quadro da prévia,
código errado recusado, queda com aviso e reconexão com o
mesmo código, emissor de prova mandando padrão em movimento.

Não provado: celular real mandando imagem para o notebook,
taxa única real no Wi-Fi dele e firewall do Windows pedindo
permissão na primeira escuta no notebook. Só o teste real
dele confirma.

## Companheiro entregue, 2026-12-26

Pedido novo dele no mesmo dia, depois da tela da 1.3.0. App
Android em `android/`, nome Toma Câmera, pacote
`app.toma.camera`, versão 1.0.0: CameraX com lente traseira
padrão e frontal opção, 720p30 padrão e 1080p30 opção, lê o
QR `toma-cam://pair` com ZXing puro sem Play Services ou
aceita endereço e código digitados, transmite TOMA-CAM/1 na
porta 47821, serviço em primeiro plano com notificação e
parar, tela pode apagar, reconecta sozinho com espera
crescente e o mesmo código, código recusado para e avisa,
lanterna e virar câmera durante a transmissão, três idiomas,
borda a borda sem barra preta, voltar navega dentro.
Permissões: câmera, rede local e notificação. Microfone não.

Verde local nesta máquina: assembleDebug com Gradle 8.7,
AGP 8.5.2 e Kotlin 2.0.20, dependências oficiais do Maven do
Google e central baixadas por curl para o repositório local,
APK debug assinado com chave de depuração, 4.496.095 bytes,
pacote e permissões conferidos no APK. Zip em
`dist/Toma-Camera-1.0.0.zip` com APK, LEIA-ME de instalação
e licença, SHA-256
fe9fa067c6b624c311a0bd32e0ea1acdcbc61c6466c2f7c0f5dc5ff4988e8bef.

Só o teste real no S25+ dele confirma: instalar, ler o QR da
tela do notebook, imagem na prévia e na gravação, taxa e
latência no Wi-Fi dele, tela apagando sem cair, queda e
reconexão, firewall do Windows na primeira escuta.

## Taxa adaptativa, 1.4.1 e companheiro 1.0.1

Teste real dele: 0 a 1 fps e queda sem entregar. Causa:
JPEG grande a 30 fps em TCP sem retorno de taxa enche a
fila de quadro velho. Agora o receptor responde
`OK TOMA-CAM/1 RATE 1`, mede quadros por segundo e manda
`RATE n` conforme a rede aguenta. Níveis: 720p24 q68,
720p15 q55 começando, 480p15 q60, 480p10 q45, 360p8 q45.
Fila de um quadro só, o mais novo, nos dois lados,
descartando atrasado com contador visível e aviso de rede
fraca. Prova simulada: 15 Mbps entrega 15 fps e sobe a
23 a 25 fps; 4 Mbps cai sozinho e entrega 5 a 8 fps
contínuos sem zerar.

## H.264, lentes, formato e desligar pelo PC, 1.5.0 e companheiro 1.1.0

Teste real na 1.4.3 caiu para 640x360 a 0 fps: JPEG quadro
a quadro não entrega. Protocolo TOMA-CAM/2 com H.264 de
hardware no celular por MediaCodec, 720p30 padrão e
1080p30 opção, bitrate adaptativo de 8 a 1 Mbps por RATE,
access units Annex B com flags de keyframe, config e
controle, decodificação no Toma pelo ffmpeg ao lado do
app para o mesmo quadro da prévia e da gravação. V1 JPEG
fica como reserva no receptor.

Companheiro escolhe lente pelo que o aparelho expõe,
traseira principal, ultra-wide, tele e frontal com focal
real, formato horizontal 16:9 ou vertical 9:16 com
resolução acompanhando, escolha guardada e troca sem
perder o pareamento. Desligar a câmera no Toma manda
STOP, o celular libera a câmera e mostra desligada pelo
computador, ligar manda START e chama de volta sem
reparear. Fechar o Toma também manda STOP.

## Bitrate fixo do companheiro, 1.5.1

A apresentação TOMA-CAM/2 pode trazer `bitrateMode=adaptive`
ou `bitrateMode=fixed` com `bitrateKbps=N`, em qualquer
posição depois da versão; sem os campos vale adaptativo.
No fixo a confirmação é só `OK TOMA-CAM/2`, sem RATE, e o
receptor não manda RATE de adaptação enquanto durar o
fixo. Durante a transmissão o celular troca pelo quadro de
controle com carga `BITRATE adaptive` ou `BITRATE fixed N`,
sem reparear; voltando ao adaptativo o receptor manda o
`RATE n` do nível guardado na hora. Modo e bitrate aparecem
no cartão da fonte e no diagnóstico, nos três idiomas. Fps
entregue bem abaixo de 30, menos de 70 por cento em 3
janelas seguidas depois da carência, liga o aviso de que o
bitrate fixo pode não caber na rede, banner e cartão, sem
trocar sozinho para adaptativo. O modo escolhido sobrevive
ao desligar e religar a câmera pelo PC.

## Imagem travada, recuperação na sessão, 1.5.6 e companheiro 1.1.5

A publicação nunca bloqueia o decodificador: fila de
publicação cheia descarta o quadro já decodificado e
conta o descarte, nos caminhos de vídeo e JPEG. Era o elo
que travava a cadeia inteira, publicação segurando a
saída do ffmpeg, pipe cheio, ffmpeg sem ler a entrada,
receptor parado em send com janela de taxa, PING e status
parados e bitrate preso no topo. O envio de access unit
ao decodificador tem prazo de 750 ms; estourado, ou com
access unit chegando e nenhum quadro publicado há mais de
2,5 s, o receptor reinicia decodificador e publicação,
descarta access unit até keyframe com configuração, manda
a linha `KEYFRAME` ao celular e baixa um nível adaptativo
com `RATE n`, no máximo uma recuperação a cada 5 s e com
registro no log. No bitrate fixo nenhum `RATE` sai. O
companheiro responde a `KEYFRAME` segurando o envio até o
quadro de sincronização com configuração; companheiro
antigo ignora a linha desconhecida e o keyframe periódico
dele destrava do mesmo jeito. Salto ou deriva do carimbo
de captura reancora a publicação para trás em vez de
congelar até um due distante, e descarte de publicação
acima de um décimo dos quadros da janela de 1 s força a
descida de nível e nunca conta como janela boa. Na tela
inicial do companheiro, com pareamento guardado e antes
de conectar, o cartão do computador já pareado mostra
Reconectar sem QR nem código; sem pareamento guardado, o
fluxo de parear é o de sempre.
