# Toma

[Português](README.md) · [English](README.en.md) · [Español](README.es.md)

Gravador de vídeo e áudio para Windows, feito em Rust com interface GPUI. O nome vem de tomada de cinema: cada gravação é uma tomada, com vídeo e som em faixas separadas para editar depois sem perder nada.

Versão atual: **1.6.0**

![Tela de gravação do Toma](https://github.com/harleybong/toma/releases/latest/download/toma-gravar.png)

*Imagem da prévia de interface aprovada do projeto, na mesma direção visual do aplicativo.*

## O que ele faz

- Grava vídeo de qualquer câmera do Windows, incluindo celular conectado pela Câmera Virtual do Windows (por exemplo um Galaxy S25+), webcam comum e a câmera virtual do NVIDIA Broadcast. Também recebe a câmera direta do celular pela rede local em H.265 ou H.264, com pareamento por QR ou código de 6 dígitos e opção de manter o pareamento para reconectar sem código novo, sem depender da Câmera Virtual do Windows.
- Grava cada fonte de áudio na sua própria faixa, sem perda, em FLAC dentro de um arquivo MKV: faixa de mistura pronta para assistir, faixa da guitarra, faixa da voz crua e, quando usado, faixa da voz processada pelo NVIDIA Broadcast.
- Codifica o vídeo por hardware com NVIDIA NVENC, AMD AMF ou Intel Quick Sync, H.264 e H.265 onde o computador suportar, testando cada um de verdade na abertura e escolhendo sozinho o melhor disponível. Escolha manual guardada é respeitada quando ainda funciona; sem hardware, reserva x264 ou x265 por programa com aviso.
- Mostra prévia ao vivo, mixer vertical com fader, medidor de pico com aviso de clipping e mudo por faixa.
- Retorno de áudio por faixa, desligado por padrão, com volume próprio, para ouvir a si mesmo enquanto grava.
- Clareza de voz com isolamento por IA na mistura e no retorno, intensidade ajustável, faixa crua intacta e guitarra fora do processamento.
- Biblioteca das gravações com busca, ordenação, detalhes das faixas, abrir, mostrar na pasta, renomear e excluir.
- Pergunta o nome da gravação ao parar, se você quiser, ou usa nome automático com data e hora.
- Só mostra dispositivos realmente conectados. Conectou, aparece sem reiniciar. Desconectou, some do mixer, do painel de fontes e dos Ajustes, e a barra de estado avisa com o nome do dispositivo. O botão Atualizar fontes, no painel de fontes e no mixer, reenumera guitarra, voz, saída e câmera na hora e mostra o que achou.
- Afinador em aba própria, cromático ou por afinação: violão padrão, meio tom abaixo, um tom abaixo, Drop D, DADGAD, Open G e guitarra padrão. Corda alvo tocando nela ou automática, desvio em cents contra a corda alvo, agulha com zona verde, referência A4 ajustável, lendo a entrada do Tank-G sem tocar nas faixas, sem gravar e durante a gravação.
- Estúdio de tomadas: contagem regressiva e metrônomo só no retorno, tomadas numeradas com marcar boa, marcadores que viram capítulos no MKV, exportar MP4 pronto para postar com corte de silêncio e vertical, calibração guiada de ganho, atalho global e pedal, guias de enquadramento e espelho só na prévia e cópia de segurança conferida com SHA-256.
- Janela livre, com maximizar e tela cheia.
- Três idiomas: português, inglês e espanhol, seguindo o sistema com opção manual nos Ajustes.
- Instalador próprio, nos três idiomas, que pergunta se a instalação é só para o usuário atual ou para todos os usuários do computador.
- Atualização pelo GitHub com download dentro do próprio aplicativo.

## Tank-G fiel ao sinal

O Toma trata o pedal M-VAVE Tank-G como interface de guitarra de verdade:

- Captura nativa em 44,1 kHz e 24 bits, do pedal ao arquivo, sem reamostragem do Windows.
- WASAPI exclusivo quando o Windows aceita, com reserva compartilhada avisada na tela quando não aceita. Nunca silêncio sem explicação.
- Loopback desligado na gravação, para o retorno do computador não vazar para a faixa da guitarra.
- Nenhuma melhoria de voz e nenhum EQ de correção no caminho da guitarra. O objetivo é o som pelo USB o mais próximo possível da saída analógica do pedal.
- Medidor de pico com zona alvo entre -12 e -6 dB e aviso de clipping em vermelho.
- Reconhece o pedal pelo nome que o Windows usa, incluindo USB-Audio, e tem seletor manual nos Ajustes de áudio se o reconhecimento automático não casar.

## Clareza de voz com isolamento por IA

A clareza de voz tem dois modelos do mesmo algoritmo RNNoise para comparar na sua voz: o RNNoise Rust, porta `nnnoiseless`, e o RNNoise original, código C do FiltroVoz com os pesos dele. Os dois com licença BSD-3-Clause, modelo embutido e rodando local sem conta e sem rede para isolar a voz do ruído do quarto, com presença e compressor leve depois da supressão. Ela atua só na voz da mistura e do retorno, com intensidade ajustável no mixer e nos Ajustes de áudio. A faixa crua do microfone continua intacta para editar depois e o Tank-G nunca passa por ela. Com a voz vindo do NVIDIA Broadcast, que já processa e isola, a clareza pausa sozinha para não empilhar dois isolamentos. A latência do algoritmo é de 10 ms no modelo Rust e 20 ms no original: no retorno ela soma ao caminho de escuta e, na mistura do arquivo, é compensada para a voz não atrasar contra a guitarra.

## NVIDIA Broadcast só na voz

Se você usa o NVIDIA Broadcast, o Toma detecta os dispositivos virtuais oficiais dele pelo nome e oferece a voz processada e a câmera do Broadcast como fontes. Só a voz passa pelo Broadcast, a guitarra nunca, para a inteligência artificial não tentar limpar o som do pedal. A voz crua e a voz processada ficam em faixas separadas, e a mistura usa a processada. Ligar e desligar os efeitos continua dentro do aplicativo da NVIDIA.

## Como baixar

Na página de releases deste repositório, baixe a versão 1.6.0:

- `Toma-1.6.0.zip`: pacote completo, com o instalador, o aplicativo e o FFmpeg. Extraia o zip inteiro numa pasta e abra o `Toma-Instalador.exe`.
- `Toma-1.6.0-instalador.exe`: o instalador sozinho. Ele procura o `Toma.exe` e o `ffmpeg.exe` ao lado dele, então para a maioria das pessoas o zip completo é o caminho certo.

![Instalador do Toma](https://github.com/harleybong/toma/releases/latest/download/toma-instalador.png)

*Imagem da prévia aprovada do instalador.*

Requisitos: Windows 10 ou 11 de 64 bits. Placa NVIDIA com NVENC é opcional e recomendada para codificar sem pesar no processador.

## Como usar

1. Conecte a câmera ou o celular, o Tank-G e o microfone. Eles aparecem sozinhos nas listas de fontes.
2. Na tela Gravar, escolha a fonte de vídeo à esquerda e confira os medidores no mixer à direita. Toque um acorde e fale no microfone: o pico da guitarra fica bem entre -12 e -6 dB.
3. Se o reconhecimento automático trocar os papéis, use os botões Definir como entrada de guitarra e Definir como entrada de voz nos Ajustes de áudio.
4. Aperte Gravar, ou Ctrl+R. Aperte de novo para parar. O arquivo MKV vai para a pasta de gravações, com nome de data e hora ou com o nome que você digitar.
5. Na Biblioteca, abra a gravação no seu player ou editor. As faixas separadas estão dentro do MKV: mistura, guitarra e voz, cada uma com o nome real do dispositivo.

Dicas rápidas:

- Para retorno sem atraso nenhum, ligue o fone direto no Tank-G. O retorno pelo Toma serve para ouvir a mistura, mas passa pelo computador e tem um pequeno atraso.
- Se a prévia ficar escura, confira se a câmera do celular está transmitindo. O Toma grava os quadros que a câmera entregar, mesmo com pouca luz, e só avisa quando a imagem está praticamente preta por vários segundos.
- O interruptor de loopback no Toma é preferência de gravação e não muda o estado guardado dentro do pedal. Quem liga e desliga o loopback do Tank-G de verdade é o pedal ou o aplicativo dele.

## Privacidade

Sem conta, sem telemetria, sem rastreamento. O Toma não envia suas gravações nem dados de uso para lugar nenhum. A única rede que ele usa é a verificação de atualização no GitHub, quando você pede. Tudo o resto acontece no seu computador.

## Compilação

Você precisa do Rust estável e do Windows para compilar o aplicativo completo. O núcleo testável compila em qualquer sistema.

```powershell
cargo test -p toma-core
cargo build --release
```

Os executáveis saem em `target\release`: `Toma.exe` e `Toma-Instalador.exe`. Para gravar, o `ffmpeg.exe` precisa estar ao lado do `Toma.exe`. Baixe uma compilação oficial do FFmpeg para Windows em https://www.gyan.dev/ffmpeg/builds/ e copie o `ffmpeg.exe` para junto do aplicativo. O instalador espera a mesma estrutura: `Toma.exe`, `ffmpeg.exe` e `LEIA-ME.txt` ao lado dele, e copia tudo para a pasta do escopo escolhido.

O FFmpeg é um projeto separado, com licença própria. Este repositório não redistribui o código dele; os pacotes de release incluem o executável oficial sem modificação.

## Apoio

Se o Toma for útil para você, pode apoiar o projeto no Ko-fi: https://ko-fi.com/harleynascimento

## Licença

MIT. Veja o arquivo [LICENSE](LICENSE).
