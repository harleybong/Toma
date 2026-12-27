# Filtro de voz para C e C++

O pacote contém o código-fonte e os pesos da rede em modelo.bin. O filtro funciona
offline, sem Python. Use apenas o modelo fornecido. O carregador espera dados
confiáveis e não valida arquivos de terceiros.

## Integração

Copie a pasta FiltroVoz para o projeto e acrescente ao CMakeLists.txt principal

```cmake
add_subdirectory(FiltroVoz)
target_link_libraries(meu_programa PRIVATE voz)
```

Troque meu_programa pelo nome do seu alvo. Distribua modelo.bin junto aos
recursos do programa e informe o caminho correto na inicialização.

```c
#include "voz.h"

// Uma vez por canal, antes de iniciar o áudio
Voz *filtro = voz_criar("modelo.bin", VOZ_MODERADO, VOZ_SEM_GANHO);
if (!filtro) return -1;

// Em cada chamada de áudio, para cada bloco completo de 480 floats
int status = voz_processar(filtro, bloco);

// Ao alterar a intensidade, na mesma thread do processamento
voz_nivel(filtro, VOZ_ALTO);

// Quando encerrar o fluxo
voz_liberar(filtro);
```

A função altera o próprio buffer. Use mono a 48 kHz, valores normalizados
entre -1 e 1, 480 amostras por chamada. Separe os canais de áudio estéreo.
Se o programa entregar outro tamanho, acumule as amostras em uma fila e
preserve a sobra para a próxima chamada. Para PCM16, divida por 32768 na
entrada e multiplique por 32768 na saída, arredondando e limitando o
resultado ao intervalo de -32768 a 32767.

O núcleo introduz dois blocos de atraso. Para arquivos, descarte os primeiros
960 valores da saída e envie dois blocos de zeros no final. Para uso ao vivo,
mantenha o estado entre chamadas. O retorno 0 indica sucesso, -1 indica
ponteiro inválido, -2 indica amostra não finita e -3 indica falha do WebRTC.

## Opções

- VOZ_LEVE, VOZ_MODERADO, VOZ_ALTO e VOZ_MAXIMO usam 0,25, 0,85, 0,95 e 1,00.
- VOZ_SEM_GANHO aplica somente a redução de ruído.
- VOZ_GANHO_SIMPLES usa controle adaptativo próprio.
- VOZ_GANHO_WEBRTC requer -DVOZ_WEBRTC=ON, C++17, pkg-config e a biblioteca
  webrtc-audio-processing-1 versão 1.3. Se não estiver habilitado na compilação,
  voz_criar retorna NULL nesse modo. O ajuste de ganho é aproximado.

Para compilar a biblioteca estática separadamente, na pasta FiltroVoz

```sh
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build --config Release
```

A pasta rn contém uma adaptação do RNNoise da Xiph, com avisos em rn/COPYING.
O arquivo de pesos é separado do código do RNNoise. SHA-256 de modelo.bin

`47edcad7baeffb6442d9bfe8ea3b3ae728b50055c3abca1d69b4e31a806da27d`
