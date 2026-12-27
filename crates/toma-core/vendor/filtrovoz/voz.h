#ifndef VOZ_H
#define VOZ_H
#ifdef __cplusplus
extern "C" {
#endif
typedef struct Voz Voz;
enum {VOZ_LEVE, VOZ_MODERADO, VOZ_ALTO, VOZ_MAXIMO};
enum {VOZ_SEM_GANHO, VOZ_GANHO_SIMPLES, VOZ_GANHO_WEBRTC};
/* Carregue o modelo.bin fornecido uma vez por canal, fora do callback. */
Voz *voz_criar(const char *arquivo, int nivel, int ganho);
/* Adaptacao do Toma: mesmos pesos e mesmo nucleo, carregados
   da memoria embutida no executavel em vez de arquivo solto. */
Voz *voz_criar_memoria(const unsigned char *dados, int tamanho, int nivel, int ganho);
void voz_nivel(Voz *v, int nivel);
/* Mono, 48 kHz. Altera o bloco de 480 floats normalizados em [-1,1].
   Retorna 0 em sucesso. Use uma instância por fluxo e thread. */
int voz_processar(Voz *v, float bloco[480]);
void voz_liberar(Voz *v);
#ifdef __cplusplus
}
#endif
#endif
