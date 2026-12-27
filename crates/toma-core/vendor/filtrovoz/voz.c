#include "voz.h"
#include "rn/rnnoise.h"
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
void vc_level(DenoiseState*,int);
#ifdef VOZ_WEBRTC
typedef struct Gain Gain;
Gain *gain_create(void);
int gain_apply(Gain*,float*);
void gain_free(Gain*);
#endif
struct Voz {
    RNNModel *modelo;
    DenoiseState *estado;
    unsigned char *dados;
    int modo;
    float db;
#ifdef VOZ_WEBRTC
    Gain *ganho;
#endif
};
void voz_liberar(Voz *v) {
    if (!v) return;
#ifdef VOZ_WEBRTC
    if (v->ganho) gain_free(v->ganho);
#endif
    if (v->estado) rnnoise_destroy(v->estado);
    if (v->modelo) rnnoise_model_free(v->modelo);
    free(v->dados);
    free(v);
}
void voz_nivel(Voz *v,int nivel) {
    if (v) vc_level(v->estado,nivel);
}
Voz *voz_criar(const char *arquivo,int nivel,int ganho) {
    enum {TAMANHO=1401600};
    if (!arquivo || ganho<0 || ganho>2) return NULL;
#ifndef VOZ_WEBRTC
    if (ganho==VOZ_GANHO_WEBRTC) return NULL;
#endif
    Voz *v=calloc(1,sizeof(*v));
    if (!v) return NULL;
    FILE *f=fopen(arquivo,"rb");
    if (!f) goto erro;
    v->dados=malloc(TAMANHO);
    int ok=v->dados && fread(v->dados,1,TAMANHO,f)==TAMANHO && fgetc(f)==EOF && !ferror(f);
    fclose(f);
    if (!ok) goto erro;
    v->modelo=rnnoise_model_from_buffer(v->dados,TAMANHO);
    if (!v->modelo) goto erro;
    v->estado=rnnoise_create(v->modelo);
    if (!v->estado) goto erro;
    v->modo=ganho;
#ifdef VOZ_WEBRTC
    if (ganho==VOZ_GANHO_WEBRTC && !(v->ganho=gain_create())) goto erro;
#endif
    voz_nivel(v,nivel);
    return v;
erro:
    voz_liberar(v);
    return NULL;
}
int voz_processar(Voz *v,float bloco[480]) {
    if (!v || !bloco) return -1;
    float x[480],y[480];
    for (int i=0;i<480;i++) {
        if (!isfinite(bloco[i])) return -2;
        x[i]=32768.f*fmaxf(-1.f,fminf(1.f,bloco[i]));
    }
    float prob=rnnoise_process_frame(v->estado,y,x);
    for (int i=0;i<480;i++) bloco[i]=y[i]/32768.f;
    if (v->modo==VOZ_GANHO_SIMPLES) {
        double energia=0;
        float pico=1;
        for(int i=0;i<480;i++){
            energia+=(double)y[i]*y[i];
            pico=fmaxf(pico,fabsf(y[i]));
        }
        float rms=(float)sqrt(energia/480);
        if(prob>.6f && rms>104.f){
            float alvo=fmaxf(-12,fminf(30,-18-20*log10f(rms/32768)));
            v->db+=fmaxf(-.18f,fminf(.06f,alvo-v->db));
        }
        float k=fminf(powf(10,v->db/20),32000.f/pico);
        for(int i=0;i<480;i++) bloco[i]*=k;
    }
#ifdef VOZ_WEBRTC
    if (v->ganho && gain_apply(v->ganho,bloco)) return -3;
#endif
    for(int i=0;i<480;i++) bloco[i]=fmaxf(-1,fminf(1,bloco[i]));
    return 0;
}

Voz *voz_criar_memoria(const unsigned char *dados, int tamanho, int nivel, int ganho) {
    enum {TAMANHO=1401600};
    if (!dados || tamanho != TAMANHO || ganho<0 || ganho>2) return NULL;
#ifndef VOZ_WEBRTC
    if (ganho==VOZ_GANHO_WEBRTC) return NULL;
#endif
    Voz *v=calloc(1,sizeof(*v));
    if (!v) return NULL;
    v->modelo=rnnoise_model_from_buffer(dados,tamanho);
    if (!v->modelo) goto erro;
    v->estado=rnnoise_create(v->modelo);
    if (!v->estado) goto erro;
    v->modo=ganho;
#ifdef VOZ_WEBRTC
    if (ganho==VOZ_GANHO_WEBRTC && !(v->ganho=gain_create())) goto erro;
#endif
    voz_nivel(v,nivel);
    return v;
erro:
    voz_liberar(v);
    return NULL;
}
