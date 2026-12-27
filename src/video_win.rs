//! Vídeo de câmera no Windows via Media Foundation.
//!
//! A câmera do celular entra como câmera comum do Windows, pela
//! Câmera Virtual do Windows, igual ao Meld: sem ADB e sem conexão
//! direta com o aparelho. O mesmo caminho serve para a câmera
//! virtual Camera (NVIDIA Broadcast) e para qualquer webcam,
//! porque todas aparecem como dispositivo de captura de vídeo.
//!
//! Fluxo: enumerar os dispositivos de captura de vídeo com nome
//! amigável, escolher pelo trecho do nome, abrir com SourceReader
//! em thread própria, preferir 1920x1080 a 30 fps entre os tipos
//! nativos oferecidos, pedir saída RGB32 e guardar sempre o
//! quadro mais recente em BGRA8, de cima para baixo, com
//! número de sequência para contar quadros únicos de verdade.
//!
//! Fora do Windows ficam só os stubs: lista vazia e erro ao abrir.
//!
//! O que só o PC real prova: os nomes exatos que a Câmera Virtual
//! do Windows e o NVIDIA Broadcast expõem, se o SourceReader
//! aceita converter o formato nativo delas para RGB32, a
//! orientação final do quadro e o comportamento ao desconectar.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Uma câmera de captura de vídeo vista pelo Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    pub name: String,
}

/// Quadro entregue pela câmera. Os pixels vão em Arc: prévia e
/// gravação leem o mesmo quadro sem copiar a imagem inteira a
/// cada leitura, que era parte do gargalo. A sequência separa
/// quadro único de repetição do anterior.
#[derive(Clone)]
pub struct FrameData {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>,
}

struct SlotInner {
    frame: Option<FrameData>,
    delivered: u64,
}

/// Quadro mais recente com aviso de quadro novo. Quem consome
/// devagar pula quadros em vez de acumular atraso, e a contagem
/// de entregues mede a taxa real da câmera.
pub struct FrameSlot {
    inner: Mutex<SlotInner>,
    ready: Condvar,
}

impl FrameSlot {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SlotInner {
                frame: None,
                delivered: 0,
            }),
            ready: Condvar::new(),
        }
    }

    /// Publica quadro novo e devolve o buffer antigo quando
    /// ninguém mais o usa, para a thread de captura reaproveitar
    /// a alocação em vez de zerar imagem nova a cada quadro.
    pub fn publish(&self, width: u32, height: u32, pixels: Vec<u8>) -> Option<Vec<u8>> {
        let mut guard = self.inner.lock().ok()?;
        guard.delivered += 1;
        let seq = guard.delivered;
        let old = guard.frame.replace(FrameData {
            seq,
            width,
            height,
            pixels: Arc::new(pixels),
        });
        drop(guard);
        self.ready.notify_all();
        old.and_then(|f| Arc::try_unwrap(f.pixels).ok())
    }

    pub fn latest(&self) -> Option<FrameData> {
        self.inner.lock().ok()?.frame.clone()
    }

    /// Espera quadro com sequência maior que a dada, até o teto
    /// de tempo. A prévia dorme aqui em vez de acordar a
    /// interface num relógio fixo.
    pub fn wait_next(&self, after_seq: u64, timeout: Duration) -> Option<FrameData> {
        let guard = self.inner.lock().ok()?;
        let (guard, _) = self
            .ready
            .wait_timeout_while(guard, timeout, |g| {
                g.frame.as_ref().map(|f| f.seq <= after_seq).unwrap_or(true)
            })
            .ok()?;
        guard.frame.clone().filter(|f| f.seq > after_seq)
    }
}

impl Default for FrameSlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Câmera aberta capturando em thread própria.
pub struct LiveCamera {
    /// Nome real da câmera aberta, como o Windows enumera.
    /// É contra ele que a varredura confere se ela ainda está
    /// conectada, para a fonte sumir sozinha ao desconectar.
    name: String,
    slot: Arc<FrameSlot>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    negotiated: (u32, u32),
    native_fps: f64,
}

impl LiveCamera {
    pub fn device_name(&self) -> &str {
        &self.name
    }

    pub fn frame_slot(&self) -> Arc<FrameSlot> {
        Arc::clone(&self.slot)
    }

    /// Tamanho e taxa do tipo negociado com a câmera. A taxa é a
    /// declarada pelo tipo nativo, a entregue de verdade é a
    /// contagem de quadros no diagnóstico.
    pub fn negotiated(&self) -> (u32, u32, f64) {
        (self.negotiated.0, self.negotiated.1, self.native_fps)
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for LiveCamera {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Lista as câmeras de captura de vídeo com o nome amigável que
/// o Windows mostra. `None` é falha de COM ou Media
/// Foundation, enumeração inconclusiva: quem chama mantém o
/// que estava. `Some` vazio é nenhuma câmera de verdade.
/// Fora do Windows, lista vazia conclusiva.
pub fn list_cameras() -> Option<Vec<CameraInfo>> {
    #[cfg(windows)]
    {
        imp::list_cameras()
    }
    #[cfg(not(windows))]
    {
        Some(Vec::new())
    }
}

/// Abre a primeira câmera cujo nome contém o trecho pedido, sem
/// diferenciar maiúsculas. Trecho vazio abre a primeira câmera
/// da lista. Exemplos de trecho: o nome que a Câmera Virtual do
/// Windows der ao celular, ou "NVIDIA Broadcast".
///
/// Só volta depois de a câmera estar aberta e configurada, ou
/// com o erro de abertura. O primeiro quadro pode levar um pouco
/// mais e aparece em `latest_frame`.
pub fn start_camera(name_contains: &str) -> Result<LiveCamera, String> {
    #[cfg(windows)]
    {
        imp::start_camera(name_contains)
    }
    #[cfg(not(windows))]
    {
        let _ = name_contains;
        Err("câmera via Media Foundation só existe no Windows".to_string())
    }
}

#[cfg(windows)]
mod imp {
    use super::{CameraInfo, FrameSlot, LiveCamera};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use windows::core::{Interface, PWSTR};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
    };

    const LARGURA_PREFERIDA: i64 = 1920;
    const ALTURA_PREFERIDA: i64 = 1080;
    const FPS_PREFERIDO: f64 = 30.0;
    /// Teto de tipos nativos examinados, para câmera estranha não
    /// prender a abertura numa lista infinita.
    const MAX_TIPOS_NATIVOS: u32 = 512;
    /// Erros seguidos de leitura antes de desistir, com pausa de
    /// 50 ms entre eles: cerca de 5 segundos de falha contínua.
    const MAX_ERROS_SEGUIDOS: u32 = 100;

    fn erro(contexto: &str, e: windows::core::Error) -> String {
        format!("{contexto}: {e} (0x{:08X})", e.code().0 as u32)
    }

    /// COM e Media Foundation inicializados na thread atual, com
    /// desligamento pareado ao sair do escopo. Se a thread já
    /// tinha COM em outro modo, segue sem tomar posse dele.
    struct GuardaCom {
        com_proprio: bool,
        mf_ligado: bool,
    }

    impl GuardaCom {
        fn ligar() -> Result<Self, String> {
            // 0x80010106 é RPC_E_CHANGED_MODE: COM já inicializado
            // em outro apartamento nesta thread. Enumerar e ler
            // funciona mesmo assim, só não desligamos o que não
            // ligamos.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let com_proprio = if hr.is_ok() {
                true
            } else if hr.0 as u32 == 0x8001_0106 {
                false
            } else {
                return Err(erro("inicializar COM", hr.into()));
            };
            if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
                if com_proprio {
                    unsafe { CoUninitialize() };
                }
                return Err(erro("inicializar Media Foundation", e));
            }
            Ok(Self {
                com_proprio,
                mf_ligado: true,
            })
        }
    }

    impl Drop for GuardaCom {
        fn drop(&mut self) {
            if self.mf_ligado {
                unsafe {
                    let _ = MFShutdown();
                }
            }
            if self.com_proprio {
                unsafe { CoUninitialize() };
            }
        }
    }

    unsafe fn nome_amigavel(activate: &IMFActivate) -> Option<String> {
        let mut texto = PWSTR::null();
        let mut tamanho: u32 = 0;
        activate
            .GetAllocatedString(
                &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
                &mut texto,
                &mut tamanho,
            )
            .ok()?;
        if texto.is_null() {
            return None;
        }
        let fatia = std::slice::from_raw_parts(texto.0, tamanho as usize);
        let nome = String::from_utf16_lossy(fatia)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        CoTaskMemFree(Some(texto.0 as *const c_void));
        if nome.is_empty() {
            None
        } else {
            Some(nome)
        }
    }

    /// Enumera os dispositivos de captura de vídeo. Quem chama
    /// precisa da GuardaCom ligada. Cada IMFActivate devolvido é
    /// dono da própria referência e libera ao cair.
    unsafe fn enumerar() -> Result<Vec<(String, IMFActivate)>, String> {
        let mut atributos: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut atributos, 1)
            .map_err(|e| erro("criar atributos de enumeração", e))?;
        let atributos = atributos.ok_or("atributos de enumeração vazios".to_string())?;
        atributos
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .map_err(|e| erro("filtrar só captura de vídeo", e))?;

        let mut lista: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut total: u32 = 0;
        MFEnumDeviceSources(&atributos, &mut lista, &mut total)
            .map_err(|e| erro("enumerar câmeras", e))?;
        if lista.is_null() || total == 0 {
            if !lista.is_null() {
                CoTaskMemFree(Some(lista as *const c_void));
            }
            return Ok(Vec::new());
        }
        let fatia = std::slice::from_raw_parts_mut(lista, total as usize);
        let mut cameras = Vec::with_capacity(total as usize);
        for item in fatia.iter_mut() {
            if let Some(activate) = item.take() {
                let nome =
                    nome_amigavel(&activate).unwrap_or_else(|| "Câmera sem nome".to_string());
                cameras.push((nome, activate));
            }
        }
        CoTaskMemFree(Some(lista as *const c_void));
        Ok(cameras)
    }

    pub fn list_cameras() -> Option<Vec<CameraInfo>> {
        let _guarda = GuardaCom::ligar().ok()?;
        unsafe { enumerar() }.ok().map(|cameras| {
            cameras
                .into_iter()
                .map(|(name, _activate)| CameraInfo { name })
                .collect()
        })
    }

    struct TipoNativo {
        largura: u32,
        altura: u32,
        fps_num: u32,
        fps_den: u32,
    }

    /// Menor é melhor: distância até 1920x1080 manda, depois a
    /// distância até 30 fps. Assim 1080p30 ganha de 4K e de
    /// 720p, e 1080p60 ganha de 1080p15.
    fn pontuar(tipo: &TipoNativo) -> i64 {
        let dist_tamanho = (tipo.largura as i64 - LARGURA_PREFERIDA).abs()
            + (tipo.altura as i64 - ALTURA_PREFERIDA).abs();
        let fps = if tipo.fps_den > 0 {
            tipo.fps_num as f64 / tipo.fps_den as f64
        } else {
            0.0
        };
        // Taxa manda antes do tamanho: 720p30 ganha de 1080p15,
        // porque quadro único a menos é a sensação de travado
        // que ele relatou. Acima de 30, perto de 30 ganha de 60
        // no mesmo tamanho, menos conversão sem ganho visível.
        let penalidade_taxa = if fps > 0.0 && fps < 29.0 {
            ((29.0 - fps) * 100_000.0) as i64
        } else if fps == 0.0 {
            500_000
        } else {
            0
        };
        let dist_fps = if fps > 0.0 {
            (fps - FPS_PREFERIDO).abs()
        } else {
            60.0
        };
        penalidade_taxa + dist_tamanho * 1000 + (dist_fps * 10.0) as i64
    }

    unsafe fn ler_tamanho(tipo: &IMFMediaType) -> Option<(u32, u32)> {
        let valor = tipo.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let largura = (valor >> 32) as u32;
        let altura = (valor & 0xFFFF_FFFF) as u32;
        if largura == 0 || altura == 0 {
            None
        } else {
            Some((largura, altura))
        }
    }

    unsafe fn ler_fps(tipo: &IMFMediaType) -> (u32, u32) {
        match tipo.GetUINT64(&MF_MT_FRAME_RATE) {
            Ok(valor) => ((valor >> 32) as u32, (valor & 0xFFFF_FFFF) as u32),
            Err(_) => (0, 0),
        }
    }

    unsafe fn ler_stride(tipo: &IMFMediaType) -> Option<i32> {
        tipo.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok().map(|v| v as i32)
    }

    /// Escolhe o tipo nativo mais perto de 1920x1080 a 30 fps e
    /// pede ao SourceReader a saída em RGB32 nesse tamanho e
    /// ritmo, com o processador de vídeo convertendo o formato
    /// nativo, seja NV12, YUY2, MJPG ou outro. Se o pedido
    /// completo falhar, afrouxa até aceitar o que a câmera der.
    /// Devolve largura, altura e stride do tipo aceito.
    unsafe fn configurar(reader: &IMFSourceReader) -> Result<(u32, u32, Option<i32>, f64), String> {
        let fluxo = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let _ = reader.SetStreamSelection(fluxo, true);

        let mut melhor: Option<TipoNativo> = None;
        let mut melhor_pontos = i64::MAX;
        for indice in 0..MAX_TIPOS_NATIVOS {
            let nativo = match reader.GetNativeMediaType(fluxo, indice) {
                Ok(t) => t,
                Err(_) => break,
            };
            if let Ok(major) = nativo.GetGUID(&MF_MT_MAJOR_TYPE) {
                if major != MFMediaType_Video {
                    continue;
                }
            }
            let Some((largura, altura)) = ler_tamanho(&nativo) else {
                continue;
            };
            let (fps_num, fps_den) = ler_fps(&nativo);
            let candidato = TipoNativo {
                largura,
                altura,
                fps_num,
                fps_den,
            };
            let pontos = pontuar(&candidato);
            if pontos < melhor_pontos {
                melhor_pontos = pontos;
                melhor = Some(candidato);
            }
        }

        // Tentativas da mais exigente para a mais solta.
        let mut tentativas: Vec<Option<TipoNativo>> = Vec::new();
        if let Some(m) = &melhor {
            tentativas.push(Some(TipoNativo {
                largura: m.largura,
                altura: m.altura,
                fps_num: m.fps_num,
                fps_den: m.fps_den,
            }));
            tentativas.push(Some(TipoNativo {
                largura: m.largura,
                altura: m.altura,
                fps_num: 0,
                fps_den: 0,
            }));
        }
        tentativas.push(None);

        let mut ultimo_erro = String::new();
        for tentativa in tentativas {
            let saida = match MFCreateMediaType() {
                Ok(t) => t,
                Err(e) => {
                    ultimo_erro = erro("criar tipo de saída", e);
                    continue;
                }
            };
            let montar = (|| -> Result<(), windows::core::Error> {
                saida.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                saida.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                if let Some(t) = &tentativa {
                    let tamanho = ((t.largura as u64) << 32) | t.altura as u64;
                    saida.SetUINT64(&MF_MT_FRAME_SIZE, tamanho)?;
                    if t.fps_num > 0 && t.fps_den > 0 {
                        let ritmo = ((t.fps_num as u64) << 32) | t.fps_den as u64;
                        saida.SetUINT64(&MF_MT_FRAME_RATE, ritmo)?;
                    }
                }
                Ok(())
            })();
            if let Err(e) = montar {
                ultimo_erro = erro("montar tipo de saída RGB32", e);
                continue;
            }
            match reader.SetCurrentMediaType(fluxo, None, &saida) {
                Ok(()) => {
                    // Confere o que ficou valendo de verdade: o
                    // tamanho real e o stride, que pode vir
                    // negativo quando o quadro é de baixo para
                    // cima.
                    if let Ok(atual) = reader.GetCurrentMediaType(fluxo) {
                        if let Ok(subtipo) = atual.GetGUID(&MF_MT_SUBTYPE) {
                            if subtipo != MFVideoFormat_RGB32 {
                                ultimo_erro = "a câmera não aceitou saída RGB32".to_string();
                                continue;
                            }
                        }
                        let (largura, altura) = ler_tamanho(&atual)
                            .or_else(|| tentativa.as_ref().map(|t| (t.largura, t.altura)))
                            .ok_or("a câmera não informou o tamanho do quadro".to_string())?;
                        let (fn_, fd) = ler_fps(&atual);
                        let fps = if fd > 0 {
                            fn_ as f64 / fd as f64
                        } else {
                            tentativa
                                .as_ref()
                                .filter(|t| t.fps_den > 0)
                                .map(|t| t.fps_num as f64 / t.fps_den as f64)
                                .unwrap_or(0.0)
                        };
                        return Ok((largura, altura, ler_stride(&atual), fps));
                    }
                    let t =
                        tentativa.ok_or("a câmera não informou o tamanho do quadro".to_string())?;
                    let fps = if t.fps_den > 0 {
                        t.fps_num as f64 / t.fps_den as f64
                    } else {
                        0.0
                    };
                    return Ok((t.largura, t.altura, None, fps));
                }
                Err(e) => {
                    ultimo_erro = erro("pedir saída RGB32 à câmera", e);
                }
            }
        }
        Err(if ultimo_erro.is_empty() {
            "nenhum formato de vídeo aceito pela câmera".to_string()
        } else {
            ultimo_erro
        })
    }

    /// Copia um quadro RGB32 para BGRA8 de cima para baixo.
    /// `base` aponta para a primeira linha do quadro e `pitch`
    /// é o passo assinado até a linha seguinte. Alfa vira 255,
    /// porque no RGB32 esse byte costuma vir zerado ou lixo.
    unsafe fn copiar_quadro(
        base: *const u8,
        pitch: i32,
        largura: u32,
        altura: u32,
        pixels: &mut Vec<u8>,
    ) -> bool {
        let linha_bytes = match (largura as usize).checked_mul(4) {
            Some(v) => v,
            None => return false,
        };
        let total = match linha_bytes.checked_mul(altura as usize) {
            Some(v) => v,
            None => return false,
        };
        // Buffer reaproveitado: resize só zera o que crescer,
        // nada de alocar e zerar a imagem inteira por quadro.
        pixels.resize(total, 0);
        for y in 0..altura as usize {
            let origem = base.offset(y as isize * pitch as isize);
            let destino = &mut pixels[y * linha_bytes..(y + 1) * linha_bytes];
            std::ptr::copy_nonoverlapping(origem, destino.as_mut_ptr(), linha_bytes);
        }
        // Alfa 255: no RGB32 esse byte costuma vir zerado ou
        // lixo e a prévia ficaria transparente.
        for bloco in pixels.chunks_exact_mut(16) {
            bloco[3] = 255;
            bloco[7] = 255;
            bloco[11] = 255;
            bloco[15] = 255;
        }
        true
    }

    unsafe fn extrair_quadro(
        sample: &IMFSample,
        largura: u32,
        altura: u32,
        stride: Option<i32>,
        pixels: &mut Vec<u8>,
    ) -> bool {
        let Some(buffer) = sample.ConvertToContiguousBuffer().ok() else {
            return false;
        };
        // Caminho preferido: buffer 2D sabe o pitch real e a
        // primeira linha é a de cima, com pitch assinado.
        if let Ok(buffer2d) = buffer.cast::<IMF2DBuffer>() {
            let mut base: *mut u8 = std::ptr::null_mut();
            let mut pitch: i32 = 0;
            if buffer2d.Lock2D(&mut base, &mut pitch).is_ok() {
                let ok = !base.is_null()
                    && pitch != 0
                    && copiar_quadro(base, pitch, largura, altura, pixels);
                let _ = buffer2d.Unlock2D();
                if ok {
                    return true;
                }
            }
        }
        // Reserva: buffer comum com o stride do tipo de mídia.
        // Stride negativo aqui significa quadro guardado de
        // baixo para cima a partir do início do buffer, então a
        // linha de cima é a última na memória.
        let mut base: *mut u8 = std::ptr::null_mut();
        let mut tamanho: u32 = 0;
        if buffer.Lock(&mut base, None, Some(&mut tamanho)).is_err() {
            return false;
        }
        let ok = (|| {
            if base.is_null() {
                return false;
            }
            let passo = stride.unwrap_or((largura as i32) * 4);
            if passo == 0 {
                return false;
            }
            let necessario = (passo.unsigned_abs() as u64) * (altura as u64);
            if (tamanho as u64) < necessario {
                return false;
            }
            if passo > 0 {
                copiar_quadro(base, passo, largura, altura, pixels)
            } else {
                let topo = base.offset((altura as isize - 1) * (-passo) as isize);
                copiar_quadro(topo, passo, largura, altura, pixels)
            }
        })();
        let _ = buffer.Unlock();
        ok
    }

    fn thread_camera(
        trecho: String,
        frame: Arc<FrameSlot>,
        stop: Arc<AtomicBool>,
        pronto: mpsc::Sender<Result<(String, u32, u32, f64), String>>,
    ) {
        let resultado = (|| -> Result<(), String> {
            let _guarda = GuardaCom::ligar()?;
            let cameras = unsafe { enumerar() }?;
            let trecho_minusculo = trecho.to_lowercase();
            let nomes: Vec<String> = cameras.iter().map(|(n, _)| n.clone()).collect();
            let escolhida = cameras
                .into_iter()
                .find(|(nome, _)| nome.to_lowercase().contains(&trecho_minusculo));
            let (nome, activate) = match escolhida {
                Some(par) => par,
                None => {
                    return Err(if nomes.is_empty() {
                        "nenhuma câmera de vídeo encontrada".to_string()
                    } else {
                        format!(
                            "nenhuma câmera com \"{trecho}\" no nome. Câmeras vistas: {}",
                            nomes.join(", ")
                        )
                    });
                }
            };

            let fonte: IMFMediaSource =
                unsafe { activate.ActivateObject() }.map_err(|e| erro("abrir a câmera", e))?;

            // Conversão do formato nativo para RGB32: primeiro
            // o processador avançado, que usa a placa de vídeo,
            // e só se ele recusar o processador comum. Conversão
            // por programa a cada quadro era candidata a comer
            // quadros únicos da câmera virtual.
            let abrir =
                |avancado: bool| -> Result<(IMFSourceReader, u32, u32, Option<i32>, f64), String> {
                    let mut atributos: Option<IMFAttributes> = None;
                    unsafe { MFCreateAttributes(&mut atributos, 2) }
                        .map_err(|e| erro("criar atributos do leitor", e))?;
                    let atributos = atributos.ok_or("atributos do leitor vazios".to_string())?;
                    unsafe {
                        if avancado {
                            atributos
                                .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
                                .map_err(|e| erro("ligar o processador avançado de vídeo", e))?;
                        } else {
                            atributos
                                .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
                                .map_err(|e| erro("ligar o processador de vídeo", e))?;
                        }
                        let _ = atributos.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
                    }
                    let reader = unsafe { MFCreateSourceReaderFromMediaSource(&fonte, &atributos) }
                        .map_err(|e| erro("criar o leitor da câmera", e))?;
                    let (l, a, stride, fps) = unsafe { configurar(&reader) }?;
                    Ok((reader, l, a, stride, fps))
                };
            let (reader, mut largura, mut altura, mut stride, fps) = match abrir(true) {
                Ok(v) => v,
                Err(_) => abrir(false)?,
            };

            let _ = pronto.send(Ok((nome, largura, altura, fps)));

            let fluxo = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let mut erros_seguidos: u32 = 0;
            let mut reserva: Vec<u8> = Vec::new();
            while !stop.load(Ordering::SeqCst) {
                let mut flags: u32 = 0;
                let mut sample: Option<IMFSample> = None;
                let leitura = unsafe {
                    reader.ReadSample(fluxo, 0, None, Some(&mut flags), None, Some(&mut sample))
                };
                if let Err(_e) = leitura {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    erros_seguidos += 1;
                    if erros_seguidos >= MAX_ERROS_SEGUIDOS {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                erros_seguidos = 0;
                if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                    break;
                }
                if flags & (MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                    // A câmera trocou de formato no meio, comum
                    // em câmera virtual ao mudar a resolução do
                    // celular. Relê tamanho e stride.
                    if let Ok(atual) = unsafe { reader.GetCurrentMediaType(fluxo) } {
                        if let Some((l, a)) = unsafe { ler_tamanho(&atual) } {
                            largura = l;
                            altura = a;
                        }
                        stride = unsafe { ler_stride(&atual) };
                    }
                }
                let Some(sample) = sample else {
                    continue;
                };
                if unsafe { extrair_quadro(&sample, largura, altura, stride, &mut reserva) } {
                    let cheio = std::mem::take(&mut reserva);
                    if let Some(antigo) = frame.publish(largura, altura, cheio) {
                        reserva = antigo;
                    }
                }
            }

            drop(reader);
            drop(fonte);
            // Desliga o objeto ativado para a câmera apagar a
            // luz e liberar o aparelho para outro app.
            unsafe {
                let _ = activate.ShutdownObject();
            }
            Ok(())
        })();
        if let Err(e) = resultado {
            // Se a abertura já tinha avisado sucesso, este envio
            // falha em silêncio porque ninguém mais escuta.
            let _ = pronto.send(Err(e));
        }
    }

    pub fn start_camera(name_contains: &str) -> Result<LiveCamera, String> {
        let frame = Arc::new(FrameSlot::new());
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<Result<(String, u32, u32, f64), String>>();
        let trecho = name_contains.to_string();
        let join = {
            let frame = Arc::clone(&frame);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("toma-camera".to_string())
                .spawn(move || thread_camera(trecho, frame, stop, tx))
                .map_err(|e| format!("criar a thread da câmera: {e}"))?
        };
        match rx.recv() {
            Ok(Ok((nome, largura, altura, fps))) => Ok(LiveCamera {
                name: nome,
                slot: frame,
                stop,
                join: Some(join),
                negotiated: (largura, altura),
                native_fps: fps,
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err("a thread da câmera encerrou sem responder".to_string())
            }
        }
    }
}
