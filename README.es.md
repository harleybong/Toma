# Toma

[Português](README.md) · [English](README.en.md) · [Español](README.es.md)

Grabadora de video y audio para Windows, escrita en Rust con interfaz GPUI. El nombre viene de la toma de cine: cada grabación es una toma, con video y sonido en pistas separadas para editar después sin perder nada.

Versión actual: **1.6.0**

![Pantalla de grabación de Toma](https://github.com/harleybong/toma/releases/latest/download/toma-gravar.png)

*Imagen de la vista previa de interfaz aprobada del proyecto, en la misma dirección visual de la aplicación.*

## Qué hace

- Graba video de cualquier cámara de Windows, incluido un teléfono conectado por la Cámara Virtual de Windows (por ejemplo un Galaxy S25+), una webcam común y la cámara virtual de NVIDIA Broadcast. También recibe la cámara directa del celular por la red local en H.265 o H.264, con emparejamiento por QR o código de 6 dígitos y opción de mantener el emparejamiento para reconectar sin código nuevo, sin depender de la Cámara Virtual de Windows.
- Graba cada fuente de audio en su propia pista FLAC sin pérdida dentro de un archivo MKV: pista de mezcla lista para ver, pista de guitarra, pista de voz cruda y, cuando se usa, pista de voz procesada por NVIDIA Broadcast.
- Codifica el vídeo por hardware con NVIDIA NVENC, AMD AMF o Intel Quick Sync, H.264 y H.265 donde la computadora lo soporte, probando cada uno de verdad al abrir y eligiendo solo el mejor disponible. La elección manual guardada se respeta cuando todavía funciona; sin hardware, reserva x264 o x265 por programa con aviso.
- Muestra vista previa en vivo y un mezclador vertical con faders, medidores de pico con aviso de clipping y silencio por pista.
- Retorno de audio por pista, apagado por defecto, con volumen propio, para escucharte mientras grabas.
- Claridad de voz con aislamiento por IA en la mezcla y el retorno, intensidad ajustable, pista cruda intacta y guitarra fuera del procesamiento.
- Biblioteca de grabaciones con búsqueda, ordenación, detalles de pistas, abrir, mostrar en carpeta, renombrar y eliminar.
- Pregunta el nombre de la grabación al detener, si quieres, o usa un nombre automático con fecha y hora.
- Solo muestra dispositivos realmente conectados. Conectas uno y aparece sin reiniciar. Lo desconectas y desaparece del mezclador, del panel de fuentes y de los Ajustes, con su nombre en la barra de estado. El botón Actualizar fuentes, en el panel de fuentes y en el mezclador, vuelve a enumerar guitarra, voz, salida y cámara al instante y muestra lo que encontró.
- Afinador en pestaña propia, cromático o por afinación: acústica estándar, medio tono abajo, un tono abajo, Drop D, DADGAD, Open G y eléctrica estándar. Cuerda objetivo tocándola o automática, desvío en cents contra la cuerda objetivo, aguja con zona verde, referencia A4 ajustable, leyendo la entrada del Tank-G sin tocar las pistas, grabando o sin grabar.
- Estudio de tomas: cuenta regresiva y metrónomo solo en el retorno, tomas numeradas con marcar buena, marcadores que se vuelven capítulos en el MKV, exportar MP4 listo para publicar con corte de silencio y vertical, calibración guiada de ganancia, atajo global y pedal, guías de encuadre y espejo solo en la vista previa y copia de seguridad comprobada con SHA-256.
- Ventana libre, con maximizar y pantalla completa.
- Tres idiomas: portugués, inglés y español, siguiendo el sistema con opción manual en Ajustes.
- Instalador propio, en los tres idiomas, que pregunta si la instalación es solo para el usuario actual o para todos los usuarios del computador.
- Actualización desde GitHub con descarga dentro de la propia aplicación.

## Tank-G fiel a la señal

Toma trata el pedal M-VAVE Tank-G como una interfaz de guitarra de verdad:

- Captura nativa en 44,1 kHz y 24 bits, del pedal al archivo, sin remuestreo de Windows.
- WASAPI exclusivo cuando Windows lo acepta, con aviso en pantalla cuando cae al modo compartido. Nunca silencio sin explicación.
- Loopback apagado al grabar, para que el retorno del computador no se cuele en la pista de guitarra.
- Ninguna mejora de voz y ningún EQ de corrección en el camino de la guitarra. El objetivo es que el sonido por USB quede lo más cerca posible de la salida analógica del pedal.
- Medidor de pico con zona objetivo entre -12 y -6 dB y aviso de clipping en rojo.
- Reconoce el pedal por el nombre que le da Windows, incluido USB-Audio, con selector manual en los ajustes de audio si el reconocimiento automático no acierta.

## Claridad de voz con aislamiento por IA

La claridad de voz tiene dos modelos del mismo algoritmo RNNoise para comparar en tu voz: RNNoise Rust, puerto `nnnoiseless`, y RNNoise original, código C de FiltroVoz con sus pesos. Los dos con licencia BSD-3-Clause, modelo integrado y funcionando local sin cuenta y sin red para aislar la voz del ruido de la habitación, con presencia y compresor leve después de la supresión. Actúa solo en la voz de la mezcla y del retorno, con intensidad ajustable en el mezclador y en los ajustes de audio. La pista cruda del micrófono sigue intacta para editar después y el Tank-G nunca pasa por ella. Cuando la voz viene de NVIDIA Broadcast, que ya la procesa y aísla, la claridad se pausa sola para no acumular dos aislamientos. La latencia del algoritmo es de 10 ms en el modelo Rust y 20 ms en el original: en el retorno se suma al camino de escucha y, en la mezcla del archivo, se compensa para que la voz no se retrase contra la guitarra.

## NVIDIA Broadcast solo en la voz

Si usas NVIDIA Broadcast, Toma detecta sus dispositivos virtuales oficiales por el nombre y ofrece la voz procesada y la cámara de Broadcast como fuentes. Solo la voz pasa por Broadcast, la guitarra nunca, para que la inteligencia artificial no intente limpiar el pedal. La voz cruda y la procesada quedan en pistas separadas, y la mezcla usa la procesada. Encender y apagar los efectos sigue dentro de la aplicación de NVIDIA.

## Cómo descargar

En la página de releases de este repositorio, descarga la versión 1.6.0:

- `Toma-1.6.0.zip`: paquete completo, con el instalador, la aplicación y FFmpeg. Extrae el zip entero en una carpeta y abre `Toma-Instalador.exe`.
- `Toma-1.6.0-instalador.exe`: el instalador solo. Busca `Toma.exe` y `ffmpeg.exe` a su lado, así que para la mayoría de la gente el zip completo es el camino correcto.

![Instalador de Toma](https://github.com/harleybong/toma/releases/latest/download/toma-instalador.png)

*Imagen de la vista previa aprobada del instalador.*

Requisitos: Windows 10 u 11 de 64 bits. Una tarjeta NVIDIA con NVENC es opcional y recomendada para codificar sin cargar el procesador.

## Cómo usar

1. Conecta la cámara o el teléfono, el Tank-G y el micrófono. Aparecen solos en las listas de fuentes.
2. En la pantalla Grabar, elige la fuente de video a la izquierda y revisa los medidores en el mezclador a la derecha. Toca un acorde y habla al micrófono: el pico de la guitarra queda bien entre -12 y -6 dB.
3. Si el reconocimiento automático intercambia los papeles, usa los botones Definir como entrada de guitarra y Definir como entrada de voz en los ajustes de audio.
4. Pulsa Grabar, o Ctrl+R. Pulsa de nuevo para detener. El archivo MKV va a la carpeta de grabaciones, con nombre de fecha y hora o con el nombre que escribas.
5. En la Biblioteca, abre la grabación en tu reproductor o editor. Las pistas separadas están dentro del MKV: mezcla, guitarra y voz, cada una con el nombre real del dispositivo.

Consejos rápidos:

- Para retorno sin atraso, conecta los auriculares directo al Tank-G. El retorno por Toma sirve para escuchar la mezcla, pero pasa por el computador y tiene un pequeño atraso.
- Si la vista previa se ve oscura, revisa que la cámara del teléfono esté transmitiendo. Toma graba los cuadros que la cámara entregue, incluso con poca luz, y solo avisa cuando la imagen queda prácticamente negra por varios segundos.
- El interruptor de loopback en Toma es preferencia de grabación y no cambia el estado guardado dentro del pedal. Quien enciende y apaga el loopback del Tank-G de verdad es el pedal o su propia aplicación.

## Privacidad

Sin cuenta, sin telemetría, sin rastreo. Toma no envía tus grabaciones ni datos de uso a ningún lugar. La única red que usa es la verificación de actualización en GitHub, cuando tú la pides. Todo lo demás pasa en tu computador.

## Compilación

Necesitas Rust estable y Windows para compilar la aplicación completa. El núcleo comprobable compila en cualquier sistema.

```powershell
cargo test -p toma-core
cargo build --release
```

Los ejecutables salen en `target\release`: `Toma.exe` y `Toma-Instalador.exe`. Para grabar, `ffmpeg.exe` debe estar al lado de `Toma.exe`. Descarga una compilación oficial de FFmpeg para Windows en https://www.gyan.dev/ffmpeg/builds/ y copia `ffmpeg.exe` junto a la aplicación. El instalador espera la misma estructura: `Toma.exe`, `ffmpeg.exe` y `LEIA-ME.txt` a su lado, y copia todo a la carpeta del alcance elegido.

FFmpeg es un proyecto separado, con licencia propia. Este repositorio no redistribuye su código; los paquetes de release incluyen el ejecutable oficial sin modificación.

## Apoyo

Si Toma te resulta útil, puedes apoyar el proyecto en Ko-fi: https://ko-fi.com/harleynascimento

## Licencia

MIT. Mira el archivo [LICENSE](LICENSE).
