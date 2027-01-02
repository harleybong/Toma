//! Captura de áudio Windows do Toma, WASAPI em thread própria.
//!
//! Papel de cada fonte, conforme o desenho do app:
//! - Tank-G: modo exclusivo na taxa e nos bits pedidos (44,1 kHz e
//!   24 bits no uso normal), sem reamostragem e sem passar pelo
//!   NVIDIA Broadcast. O loopback do pedal fica desligado no
//!   próprio Tank-G, então aqui não há nada a fazer sobre isso.
//! - fifine AM8 e Microphone (NVIDIA Broadcast): detectados pelo
//!   nome amigável do endpoint, escolha por trecho do nome.
//!
//! Se o modo exclusivo falhar em todas as variantes de formato, a
//! captura cai para o modo compartilhado no formato de mixagem do
//! Windows e `exclusive_active()` devolve `false`, para a interface
//! nunca anunciar exclusivo sem ser verdade. No compartilhado, taxa
//! e bits pedidos são ignorados: vale o formato de mixagem, e os
//! valores reais ficam em `sample_rate()`, `channels()` e
//! `bits_per_sample()`.
//!
//! O medidor é de pico ao vivo com decaimento de cerca de 24 dB por
//! segundo, calculado na thread de captura. O clipping acende e
//! fica aceso até a próxima gravação começar, igual ao PeakMeter do
//! toma-core. A gravação em WAV PCM (ou float, se o formato de
//! mixagem compartilhado for float) escreve o cabeçalho provisório
//! ao abrir e corrige os tamanhos ao fechar, inclusive quando
//! `set_recording(None)` chega no meio da captura. Pacote silencioso
//! do WASAPI vira silêncio de verdade no arquivo, para a duração da
//! faixa não encolher.
//!
//! Em sistema que não é Windows, tudo compila como stub:
//! `list_capture_devices()` devolve None e `start_capture()`
//! devolve erro. Nada aqui foi provado em PC real ainda: formato
//! exclusivo aceito pelo Tank-G, nome amigável exato de cada
//! endpoint e comportamento do Broadcast só o teste no Windows
//! confirma.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Um endpoint de captura ativo, pelo nome amigável do Windows.
/// Exemplos esperados: algo com "Tank-G", "fifine AM8" e
/// "Microphone (NVIDIA Broadcast)".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub name: String,
    pub active: bool,
    pub state_label: String,
}

/// Milissegundos desde o início do processo, para batimento
/// da captura e idade da última amostra sem depender de
/// relógio de parede.
fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// Estado compartilhado entre a interface e a thread de captura.
struct Shared {
    /// Pico linear atual (0.0 a 1.0 ou mais), bits de f32.
    peak_linear_bits: AtomicU32,
    /// Clipping aceso e latched até a próxima gravação.
    clipped: AtomicBool,
    stop: AtomicBool,
    /// Caminho desejado de gravação; a thread abre e fecha o WAV
    /// conforme isto muda.
    desired_recording: Mutex<Option<PathBuf>>,
    /// Último erro da thread depois da inicialização, se houve.
    error: Mutex<Option<String>>,
    /// Retorno ligado nesta faixa, só escuta.
    monitor_enabled: AtomicBool,
    /// Volume do retorno, bits de f32. Nunca altera gravação.
    monitor_volume_bits: AtomicU32,
    /// Faixa do retorno: 0 Tank-G, 1 voz, 2 nenhuma.
    monitor_slot: AtomicU32,
    /// Clareza de voz na cópia de escuta. Só vale no slot da
    /// voz e só quando a voz do retorno é o microfone cru;
    /// quem decide isso é a interface, que nunca liga isto
    /// na captura do Tank-G nem na do Broadcast.
    clarity_enabled: AtomicBool,
    /// Intensidade da clareza, bits de f32 entre 0 e 1.
    clarity_amount_bits: AtomicU32,
    /// Modelo da clareza: 0 RNNoise Rust, 1 RNNoise original.
    clarity_model: AtomicU32,
    /// Compensação de afinação na cópia de escuta do
    /// Tank-G: semitons em bits de f32 e cents. Só vale no
    /// slot 0; a interface nunca liga isto na voz e a faixa
    /// gravada nunca passa por aqui.
    pitch_semitones_bits: AtomicU32,
    pitch_cents: AtomicI32,
    /// Afinador ligado nesta captura, só na do Tank-G e só
    /// com o painel aberto. Cópia mono das amostras para o
    /// anel abaixo; gravação, medidor e retorno não mudam.
    tuner_enabled: AtomicBool,
    tuner_ring: Mutex<VecDeque<f32>>,
    tuner_rate: AtomicU32,
    /// Falhas de continuidade detectadas pela posição do
    /// dispositivo, saltos de amostra na gravação.
    discontinuities: AtomicU32,
    /// Ganho da faixa em dB, bits de f32. Zero é fiel.
    gain_db_bits: AtomicU32,
    /// Ruído de fundo medido em pacotes quietos, RMS linear
    /// antes do ganho do app. É o número que separa chiado da
    /// fonte de chiado amplificado aqui.
    noise_floor_bits: AtomicU32,
    /// Maior pico desde a abertura, antes do ganho.
    session_peak_bits: AtomicU32,
    /// Mudo da faixa: grava silêncio e não retorna.
    muted: AtomicBool,
    /// Última volta completa do laço de captura, em ms do
    /// processo. Parou de andar, a thread morreu ou travou.
    last_loop_ms: AtomicU64,
    /// Último pacote com amostras, em ms do processo. Silêncio
    /// de verdade também chega em pacote e renova isto.
    last_packet_ms: AtomicU64,
    /// Thread de captura terminou, por erro, pânico ou ordem
    /// de parar. Quem segura a captura confere isto em vez de
    /// mostrar o último pico para sempre.
    finished: AtomicBool,
    /// Modo e formato da sessão atual. Mudam quando a vigia
    /// reconecta em compartilhado ou volta ao exclusivo, por
    /// isso moram no estado compartilhado e não em cópia fixa.
    exclusive_active: AtomicBool,
    sample_rate: AtomicU32,
    channels: AtomicU32,
    bits_per_sample: AtomicU32,
    container_bits: AtomicU32,
    endpoint_volume_bits: AtomicU32,
    device_name: Mutex<String>,
    fallback_reason: Mutex<Option<String>>,
    /// Reconectando agora, depois de uma parada detectada.
    reconnecting: AtomicBool,
    /// Reconexões concluídas desde a abertura.
    reconnects: AtomicU32,
    /// Paradas detectadas desde a abertura, para a tela avisar
    /// uma vez por parada e não a cada tique.
    stops: AtomicU32,
    last_stop_reason: Mutex<Option<String>>,
    /// Idade da última parada e da última reconexão, em ms do
    /// processo. Zero é nunca.
    last_stop_ms: AtomicU64,
    last_reconnect_ms: AtomicU64,
    /// Arquivo WAV aberto agora, para quem para a gravação
    /// esperar o fechamento antes do mux.
    recording_open: AtomicBool,
    /// HANDLE do evento WASAPI, para acordar a thread ao parar ou
    /// ao trocar a gravação. Zero quando ainda não existe.
    #[cfg(windows)]
    event: AtomicUsize,
}

impl Shared {
    #[cfg(windows)]
    fn new() -> Self {
        Self {
            peak_linear_bits: AtomicU32::new(0),
            clipped: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            desired_recording: Mutex::new(None),
            error: Mutex::new(None),
            monitor_enabled: AtomicBool::new(false),
            monitor_volume_bits: AtomicU32::new(toma_core::MONITOR_DEFAULT_VOLUME.to_bits()),
            monitor_slot: AtomicU32::new(2),
            clarity_enabled: AtomicBool::new(false),
            clarity_amount_bits: AtomicU32::new(toma_core::VOICE_CLARITY_DEFAULT_AMOUNT.to_bits()),
            clarity_model: AtomicU32::new(0),
            pitch_semitones_bits: AtomicU32::new(0f32.to_bits()),
            pitch_cents: AtomicI32::new(0),
            tuner_enabled: AtomicBool::new(false),
            tuner_ring: Mutex::new(VecDeque::new()),
            tuner_rate: AtomicU32::new(0),
            discontinuities: AtomicU32::new(0),
            gain_db_bits: AtomicU32::new(0f32.to_bits()),
            noise_floor_bits: AtomicU32::new(0),
            session_peak_bits: AtomicU32::new(0),
            muted: AtomicBool::new(false),
            last_loop_ms: AtomicU64::new(now_ms()),
            last_packet_ms: AtomicU64::new(now_ms()),
            finished: AtomicBool::new(false),
            exclusive_active: AtomicBool::new(false),
            sample_rate: AtomicU32::new(0),
            channels: AtomicU32::new(0),
            bits_per_sample: AtomicU32::new(0),
            container_bits: AtomicU32::new(0),
            endpoint_volume_bits: AtomicU32::new(u32::MAX),
            device_name: Mutex::new(String::new()),
            fallback_reason: Mutex::new(None),
            reconnecting: AtomicBool::new(false),
            reconnects: AtomicU32::new(0),
            stops: AtomicU32::new(0),
            last_stop_reason: Mutex::new(None),
            last_stop_ms: AtomicU64::new(0),
            last_reconnect_ms: AtomicU64::new(0),
            recording_open: AtomicBool::new(false),
            #[cfg(windows)]
            event: AtomicUsize::new(0),
        }
    }

    /// Acorda a thread de captura, se o evento já existir.
    fn wake(&self) {
        #[cfg(windows)]
        {
            let handle = self.event.load(Ordering::SeqCst);
            if handle != 0 {
                unsafe {
                    let _ = windows::Win32::System::Threading::SetEvent(
                        windows::Win32::Foundation::HANDLE(handle as *mut core::ffi::c_void),
                    );
                }
            }
        }
    }
}

/// Captura ao vivo de um endpoint. A thread de captura roda até
/// `stop()` ou até o valor ser descartado, o que vier primeiro.
pub struct LiveCapture {
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
    initial_device_name: String,
}

/// Leitura de pico para o medidor, sem segurar a captura. O
/// medidor redesenha sozinho na sua entidade, sem roubar quadro
/// da prévia nem redesenhar a tela inteira.
#[derive(Clone)]
pub struct PeakHandle {
    shared: Arc<Shared>,
}

impl PeakHandle {
    /// Pico atual em dB, ou menos infinito quando não há
    /// amostra nova: thread terminada ou sem batimento e sem
    /// pacote há tempo demais devolve silêncio, nunca o
    /// último valor congelado na tela.
    pub fn peak_db(&self) -> f32 {
        if self.shared.finished.load(Ordering::Relaxed) {
            return f32::NEG_INFINITY;
        }
        let now = now_ms();
        let loop_age = now.saturating_sub(self.shared.last_loop_ms.load(Ordering::Relaxed));
        let packet_age = now.saturating_sub(self.shared.last_packet_ms.load(Ordering::Relaxed));
        if loop_age > toma_core::METER_STALE_MS && packet_age > toma_core::METER_STALE_MS {
            return f32::NEG_INFINITY;
        }
        let linear = f32::from_bits(self.shared.peak_linear_bits.load(Ordering::Relaxed));
        if !linear.is_finite() || linear <= 0.0 {
            f32::NEG_INFINITY
        } else {
            20.0 * linear.log10()
        }
    }
    pub fn clipped(&self) -> bool {
        self.shared.clipped.load(Ordering::Relaxed)
    }
}

/// Leitura das amostras do afinador, sem segurar a captura.
/// A thread do afinador copia a janela mais recente daqui.
#[derive(Clone)]
pub struct TunerHandle {
    shared: Arc<Shared>,
}

impl TunerHandle {
    /// Janela mono mais recente e a taxa dela. Vazia quando a
    /// captura caiu ou o afinador acabou de ligar.
    pub fn snapshot(&self, max_samples: usize) -> (Vec<f32>, u32) {
        let rate = self.shared.tuner_rate.load(Ordering::Relaxed);
        let samples = self
            .shared
            .tuner_ring
            .lock()
            .map(|ring| {
                let skip = ring.len().saturating_sub(max_samples);
                ring.iter().skip(skip).copied().collect()
            })
            .unwrap_or_default();
        (samples, rate)
    }
}

impl LiveCapture {
    pub fn tuner_handle(&self) -> TunerHandle {
        TunerHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Liga ou desliga a cópia de amostras do afinador nesta
    /// captura. A interface só chama isto no Tank-G, com o
    /// painel aberto. Desligar limpa o anel.
    pub fn set_tuner(&self, enabled: bool) {
        self.shared.tuner_enabled.store(enabled, Ordering::Relaxed);
        if !enabled {
            if let Ok(mut ring) = self.shared.tuner_ring.lock() {
                ring.clear();
            }
        }
    }

    pub fn peak_handle(&self) -> PeakHandle {
        PeakHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Verdadeiro só se o modo exclusivo foi aceito de verdade.
    /// Falso quando a captura caiu para o compartilhado, mesmo que
    /// o exclusivo tenha sido pedido.
    pub fn exclusive_active(&self) -> bool {
        self.shared.exclusive_active.load(Ordering::Relaxed)
    }

    pub fn fallback_reason(&self) -> Option<String> {
        self.shared
            .fallback_reason
            .lock()
            .ok()
            .and_then(|r| r.clone())
    }

    /// Taxa real da sessão atual, em Hz. Muda se a reconexão
    /// cair para o compartilhado, que pode reamostrar.
    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate.load(Ordering::Relaxed)
    }

    /// Canais reais da sessão atual.
    pub fn channels(&self) -> u16 {
        self.shared.channels.load(Ordering::Relaxed) as u16
    }

    /// Bits válidos por amostra na sessão atual.
    pub fn bits_per_sample(&self) -> u16 {
        self.shared.bits_per_sample.load(Ordering::Relaxed) as u16
    }

    /// Nome amigável do endpoint aberto na sessão atual.
    pub fn device_name(&self) -> String {
        self.shared
            .device_name
            .lock()
            .ok()
            .map(|n| n.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.initial_device_name.clone())
    }

    /// Reconectando depois de uma parada, sem derrubar a
    /// captura nem as outras faixas.
    pub fn reconnecting(&self) -> bool {
        self.shared.reconnecting.load(Ordering::Relaxed)
    }

    pub fn reconnects(&self) -> u32 {
        self.shared.reconnects.load(Ordering::Relaxed)
    }

    pub fn stops(&self) -> u32 {
        self.shared.stops.load(Ordering::Relaxed)
    }

    pub fn last_stop_reason(&self) -> Option<String> {
        self.shared
            .last_stop_reason
            .lock()
            .ok()
            .and_then(|r| r.clone())
    }

    /// Segundos desde a última parada, para o diagnóstico.
    pub fn last_stop_age_secs(&self) -> Option<u64> {
        let at = self.shared.last_stop_ms.load(Ordering::Relaxed);
        if at == 0 {
            None
        } else {
            Some(now_ms().saturating_sub(at) / 1_000)
        }
    }

    /// Espera o WAV fechar depois de set_recording(None),
    /// para o mux nunca ler cabeçalho provisório. Devolve
    /// falso se passar do prazo, e quem chama avisa.
    pub fn wait_recording_closed(&self, timeout: Duration) -> bool {
        let started = std::time::Instant::now();
        while self.shared.recording_open.load(Ordering::Relaxed) {
            if started.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Último erro da thread de captura depois da abertura, por
    /// exemplo aparelho removido no meio ou falha ao escrever o
    /// WAV. `None` enquanto está tudo bem.
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().ok().and_then(|e| e.clone())
    }

    /// Captura parada: thread terminada, travada ou sem
    /// entregar amostra. None enquanto está viva, inclusive
    /// em silêncio de verdade, que chega em pacote. O motivo
    /// junta o erro guardado quando existe.
    pub fn stall_reason(&self) -> Option<String> {
        let now = now_ms();
        let loop_age = now.saturating_sub(self.shared.last_loop_ms.load(Ordering::Relaxed));
        let packet_age = now.saturating_sub(self.shared.last_packet_ms.load(Ordering::Relaxed));
        if self.reconnecting() {
            return Some(
                self.last_stop_reason()
                    .unwrap_or_else(|| "a captura parou e está reconectando".to_string()),
            );
        }
        let reason = toma_core::capture_stall_reason(
            self.shared.finished.load(Ordering::Relaxed),
            loop_age,
            packet_age,
        )?;
        Some(match self.error() {
            Some(error) => format!("{reason}: {error}"),
            None => reason.to_string(),
        })
    }

    /// Começa ou encerra a gravação em WAV. Com caminho, a thread
    /// abre o arquivo e limpa o clipping; com `None`, fecha o
    /// arquivo corrigindo o cabeçalho. Trocar de um caminho para
    /// outro fecha o anterior e abre o novo.
    pub fn set_recording(&self, path: Option<PathBuf>) {
        if path.is_some() {
            self.shared.clipped.store(false, Ordering::Relaxed);
        }
        if let Ok(mut desired) = self.shared.desired_recording.lock() {
            *desired = path;
        }
        self.shared.wake();
    }

    /// Liga ou desliga o retorno desta faixa, só escuta.
    /// slot 0 é Tank-G, 1 é voz. O volume nunca altera a
    /// gravação nem o medidor.
    pub fn set_monitor(&self, slot: u32, enabled: bool, volume: f32) {
        self.shared.monitor_slot.store(slot, Ordering::Relaxed);
        self.shared.monitor_volume_bits.store(
            toma_core::clamp_monitor_volume(volume).to_bits(),
            Ordering::Relaxed,
        );
        self.shared
            .monitor_enabled
            .store(enabled, Ordering::Relaxed);
        if !enabled {
            clear_monitor_slot(slot);
        }
    }

    /// Liga ou desliga a clareza de voz na cópia de escuta
    /// desta captura, com a intensidade. A interface só chama
    /// isto na captura do microfone cru: Tank-G nunca e
    /// Broadcast, que já vem processado, nunca empilha.
    pub fn set_clarity(&self, enabled: bool, amount: f32, model: usize) {
        self.shared.clarity_amount_bits.store(
            toma_core::clamp_voice_clarity_amount(amount).to_bits(),
            Ordering::Relaxed,
        );
        self.shared
            .clarity_model
            .store(model as u32, Ordering::Relaxed);
        self.shared
            .clarity_enabled
            .store(enabled, Ordering::Relaxed);
    }

    /// Compensação de afinação na cópia de escuta desta
    /// captura. A interface só chama isto no Tank-G, com o
    /// valor guardado; voz e Broadcast recebem zero. A
    /// faixa gravada continua fiel, sem deslocamento.
    pub fn set_pitch(&self, semitones: f32, cents: i32) {
        self.shared.pitch_semitones_bits.store(
            toma_core::clamp_pitch_semitones(semitones).to_bits(),
            Ordering::Relaxed,
        );
        self.shared
            .pitch_cents
            .store(toma_core::clamp_pitch_cents(cents), Ordering::Relaxed);
    }

    /// Quantas descontinuidades de buffer foram detectadas e
    /// preenchidas com silêncio para manter a sincronia.
    pub fn discontinuities(&self) -> u32 {
        self.shared.discontinuities.load(Ordering::Relaxed)
    }

    /// Ruído de fundo em dBFS, RMS medido em pacotes quietos
    /// antes do ganho do app. None até medir silêncio de verdade.
    pub fn noise_floor_db(&self) -> Option<f32> {
        let linear = f32::from_bits(self.shared.noise_floor_bits.load(Ordering::Relaxed));
        if linear > 0.0 {
            Some(20.0 * linear.log10())
        } else {
            None
        }
    }

    pub fn session_peak_db(&self) -> Option<f32> {
        let linear = f32::from_bits(self.shared.session_peak_bits.load(Ordering::Relaxed));
        if linear > 0.0 {
            Some(20.0 * linear.log10())
        } else {
            None
        }
    }

    pub fn container_bits(&self) -> u16 {
        self.shared.container_bits.load(Ordering::Relaxed) as u16
    }

    /// Volume de entrada do Windows, 0 a 1, só leitura. Baixo
    /// aqui e ganho alto no app é receita de chiado.
    pub fn endpoint_volume(&self) -> Option<f32> {
        let bits = self.shared.endpoint_volume_bits.load(Ordering::Relaxed);
        if bits == u32::MAX {
            None
        } else {
            Some(f32::from_bits(bits))
        }
    }

    /// Ganho e mudo da faixa, vindos do fader e do botão Mudo
    /// do mixer. Ganho zero e sem mudo gravam os bytes
    /// originais, fiéis. Fora disso a faixa é reescalada.
    pub fn set_gain(&self, gain_db: f32, muted: bool) {
        self.shared
            .gain_db_bits
            .store(gain_db.clamp(-24.0, 12.0).to_bits(), Ordering::Relaxed);
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake();
        // Sem join em quem descartou: thread travada não pode
        // congelar a interface ao desligar ou reconectar.
        // Quem espera o fim é a thread de fechamento.
        if let Some(handle) = self.handle.take() {
            detach_join(handle);
        }
    }
}

impl Drop for LiveCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Lista os endpoints de captura pelo nome amigável.
/// `None` é falha de COM, enumeração inconclusiva: quem chama
/// mantém o que estava e não derruba captura viva por isso.
/// `Some` vazio é nenhum dispositivo de verdade, e aí a fonte
/// desconectada some. Fora do Windows, lista vazia conclusiva.
pub fn list_capture_devices() -> Option<Vec<AudioDevice>> {
    #[cfg(windows)]
    {
        win::list_capture_devices()
    }
    #[cfg(not(windows))]
    {
        Some(Vec::new())
    }
}

/// Abre a captura do primeiro endpoint ativo cujo nome contém
/// `name_contains`, sem diferenciar caixa. Entre vários nomes que
/// casam, vence o nome mais curto, que tende a ser o mais
/// específico. Se o trecho pedido menciona "tank", endpoints com
/// "broadcast" no nome são ignorados sempre: o Tank-G nunca passa
/// pelo NVIDIA Broadcast.
///
/// Com `exclusive` verdadeiro, tenta o formato pedido em modo
/// exclusivo (variantes: empacotado, contêiner maior com bits
/// válidos e PCM puro) e, se nenhuma variante for aceita, cai para
/// o compartilhado no formato de mixagem, com
/// `exclusive_active()` falso. A abertura tem prazo: quando esta
/// função devolve `Ok`, a captura já está rodando e o medidor já
/// responde; se a thread não confirmar em poucos segundos,
/// devolve erro e manda parar. Quem chama roda fora da thread
/// da interface. `log` recebe o pânico da thread, se houver.
pub fn start_capture(
    name_contains: &str,
    exclusive: bool,
    sample_rate: u32,
    bits: u16,
    log: fn(&str),
) -> Result<LiveCapture, String> {
    #[cfg(windows)]
    {
        win::start_capture_mode(name_contains, false, exclusive, sample_rate, bits, log)
    }
    #[cfg(not(windows))]
    {
        let _ = (name_contains, exclusive, sample_rate, bits, log);
        Err("captura de áudio só existe no Windows".to_string())
    }
}

/// Abre a captura do endpoint com nome exatamente igual,
/// para o seletor manual dos Ajustes não depender de casamento.
pub fn start_capture_exact(
    exact_name: &str,
    exclusive: bool,
    sample_rate: u32,
    bits: u16,
    log: fn(&str),
) -> Result<LiveCapture, String> {
    #[cfg(windows)]
    {
        win::start_capture_mode(exact_name, true, exclusive, sample_rate, bits, log)
    }
    #[cfg(not(windows))]
    {
        let _ = (exact_name, exclusive, sample_rate, bits, log);
        Err("captura de áudio só existe no Windows".to_string())
    }
}

/// Anéis do retorno, um por faixa, amostras estéreo já na taxa
/// da saída escolhida. Só escuta, a gravação não passa por aqui.
fn monitor_rings() -> &'static Mutex<[VecDeque<f32>; 2]> {
    static RINGS: OnceLock<Mutex<[VecDeque<f32>; 2]>> = OnceLock::new();
    RINGS.get_or_init(|| Mutex::new([VecDeque::new(), VecDeque::new()]))
}

/// Taxa atual da saída do retorno. A cópia de escuta converte
/// para esta taxa, a gravação continua na taxa nativa.
static MONITOR_RATE: AtomicU32 = AtomicU32::new(48_000);

/// Geração da abertura mais nova do retorno. Desligar e ligar
/// rápido, ou trocar de saída, não pode deixar a thread antiga
/// consumindo os anéis nem mudando a taxa da nova: só a
/// geração atual escreve na saída e limpa os anéis.
static MONITOR_GENERATION: AtomicU64 = AtomicU64::new(0);

fn next_monitor_generation() -> u64 {
    MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst) + 1
}

fn monitor_generation_is_current(generation: u64) -> bool {
    MONITOR_GENERATION.load(Ordering::SeqCst) == generation
}

pub fn monitor_target_rate() -> u32 {
    MONITOR_RATE.load(Ordering::Relaxed)
}

fn clear_monitor_slot(slot: u32) {
    if slot < 2 {
        if let Ok(mut rings) = monitor_rings().lock() {
            rings[slot as usize].clear();
        }
    }
}

fn push_monitor(slot: u32, samples: &[f32]) {
    if slot >= 2 || samples.is_empty() {
        return;
    }
    if let Ok(mut rings) = monitor_rings().lock() {
        let ring = &mut rings[slot as usize];
        ring.extend(samples.iter().copied());
        // Teto de cerca de um segundo: retorno atrasado demais
        // perde o começo em vez de crescer sem limite.
        let cap = (monitor_target_rate() as usize)
            .saturating_mul(2)
            .max(9_600);
        while ring.len() > cap {
            ring.pop_front();
        }
    }
}

/// Clique do metrônomo e da contagem, só no retorno: entra
/// no anel de escuta como estéreo e nunca passa pela
/// captura nem pela escrita das faixas. Sem saída aberta o
/// anel tem teto de um segundo e o clique some sem crescer.
pub fn play_monitor_click(accent: bool) {
    let rate = monitor_target_rate();
    let mono = toma_core::studio::generate_click_samples(rate, accent);
    let mut stereo = Vec::with_capacity(mono.len() * 2);
    for sample in mono {
        stereo.push(sample);
        stereo.push(sample);
    }
    push_monitor(0, &stereo);
}

/// Texto de um pânico capturado, para erro visível e log em
/// vez de thread morta em silêncio.
pub(crate) fn panic_text(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "pânico sem mensagem".to_string()
    }
}

/// Espera uma thread terminar fora de quem chamou. Desligar o
/// retorno nunca segura a interface nem a gravação esperando
/// join: quem espera é uma thread curta de fechamento, e se
/// nem ela nascer, a thread do retorno fica solta com a ordem
/// de parar já dada.
fn detach_join(handle: JoinHandle<()>) {
    let spawned = std::thread::Builder::new()
        .name("toma-retorno-fechamento".to_string())
        .spawn(move || {
            let _ = handle.join();
        });
    if spawned.is_err() {
        // Sem thread de fechamento, soltar o handle é o
        // desligamento: a ordem de parar já foi dada.
    }
}

/// Lista os dispositivos de saída conectados pelo nome.
/// Só conectados aparecem, regra do app. `None` é falha de
/// COM, enumeração inconclusiva, igual à lista de captura.
pub fn list_render_devices() -> Option<Vec<AudioDevice>> {
    #[cfg(windows)]
    {
        win::list_render_devices()
    }
    #[cfg(not(windows))]
    {
        Some(Vec::new())
    }
}

/// Saída do retorno aberta. Descartar para parar, sem esperar
/// a thread terminar em quem descartou.
pub struct MonitorOutput {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    device_name: String,
    sample_rate: u32,
    channels: u16,
    error: Arc<Mutex<Option<String>>>,
    generation: u64,
    /// HANDLE do evento WASAPI da thread, para acordar o
    /// desligamento na hora. Zero quando ainda não existe.
    event: Arc<AtomicUsize>,
}

impl MonitorOutput {
    pub fn device_name(&self) -> &str {
        &self.device_name
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn channels(&self) -> u16 {
        self.channels
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|e| e.clone())
    }
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        {
            let handle = self.event.swap(0, Ordering::SeqCst);
            if handle != 0 {
                unsafe {
                    let _ = windows::Win32::System::Threading::SetEvent(
                        windows::Win32::Foundation::HANDLE(handle as *mut core::ffi::c_void),
                    );
                }
            }
        }
        if let Some(handle) = self.handle.take() {
            detach_join(handle);
        }
        // Só a geração atual limpa os anéis: fechar uma saída
        // antiga depois de abrir a nova não apaga o que a nova
        // já recebeu.
        if monitor_generation_is_current(self.generation) {
            // try_lock: desligar nunca espera trava nenhuma.
            // Se estiver ocupada, os interruptores já foram
            // desligados antes e os anéis param de receber.
            if let Ok(mut rings) = monitor_rings().try_lock() {
                rings[0].clear();
                rings[1].clear();
            }
        }
    }
}

impl Drop for MonitorOutput {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Abre a saída do retorno pelo nome exato, ou a saída padrão
/// do Windows quando o nome é None. A abertura tem prazo: se
/// a thread não confirmar em poucos segundos, devolve erro e
/// manda parar, nunca espera sem prazo. Quem chama roda fora
/// da thread da interface, então nem o prazo segura a tela.
/// `log` recebe o pânico da thread, se houver, para o log do
/// app contar o que houve mesmo se ninguém mais estiver
/// olhando para esta abertura.
pub fn start_monitor_output(
    exact_name: Option<&str>,
    log: fn(&str),
) -> Result<MonitorOutput, String> {
    #[cfg(windows)]
    {
        win::start_monitor_output(exact_name, log)
    }
    #[cfg(not(windows))]
    {
        let _ = (exact_name, log);
        Err("retorno de áudio só existe no Windows".to_string())
    }
}

#[cfg(windows)]
mod win {
    use super::{
        clear_monitor_slot, detach_join, monitor_generation_is_current, monitor_rings,
        monitor_target_rate, next_monitor_generation, now_ms, panic_text, push_monitor,
        AudioDevice, LiveCapture, MonitorOutput, Shared, MONITOR_RATE,
    };
    use std::ffi::c_void;
    use std::fs::File;
    use std::io::{Seek, SeekFrom, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    use windows::core::{GUID, HRESULT, PCWSTR};
    use windows::Win32::Devices::FunctionDiscovery::{
        PKEY_DeviceInterface_FriendlyName, PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
    };
    use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY};
    use windows::Win32::Media::Audio::{
        eAll, eCapture, eConsole, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient,
        IMMDevice, IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator,
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE, DEVICE_STATE_ACTIVE,
        DEVICE_STATE_DISABLED, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
    };
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentThread, SetEvent, SetThreadPriority, WaitForSingleObject,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;

    // Valores conferidos na fonte da crate windows 0.61.3, nos
    // módulos KernelStreaming e Multimedia. Ficam locais para não
    // puxar essas duas features só por três constantes.
    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 65534;
    const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    /// AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED.
    const E_BUFFER_SIZE_NOT_ALIGNED: u32 = 0x8889_0019;
    /// RPC_E_CHANGED_MODE: COM já inicializado em outro modo nesta
    /// thread. Nesse caso seguimos sem inicializar de novo e sem
    /// desinicializar no fim.
    const RPC_E_CHANGED_MODE: u32 = 0x8001_0106;

    /// Inicializa o COM da thread atual e desinicializa ao sair,
    /// só se foi esta chamada que inicializou.
    struct ComGuard(bool);

    impl ComGuard {
        fn init() -> Result<Self, String> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_ok() {
                Ok(Self(true))
            } else if hr.0 as u32 == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                Err(format!("CoInitializeEx falhou: {hr:?}"))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() }
            }
        }
    }

    fn enumerator() -> Result<IMMDeviceEnumerator, String> {
        unsafe {
            CoCreateInstance::<_, IMMDeviceEnumerator>(
                &MMDeviceEnumerator,
                None::<&windows::core::IUnknown>,
                CLSCTX_ALL,
            )
        }
        .map_err(|e| format!("MMDeviceEnumerator: {e}"))
    }

    fn property_text(device: &IMMDevice, key: PROPERTYKEY) -> Option<String> {
        unsafe {
            let store = device.OpenPropertyStore(STGM_READ).ok()?;
            let mut value: PROPVARIANT = store.GetValue(&key).ok()?;
            let inner = &*value.Anonymous.Anonymous;
            let name = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                let mut len = 0usize;
                while *inner.Anonymous.pwszVal.0.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(inner.Anonymous.pwszVal.0, len);
                let text = String::from_utf16_lossy(slice);
                if text.trim().is_empty() {
                    None
                } else {
                    Some(text)
                }
            } else {
                None
            };
            let _ = PropVariantClear(&mut value);
            name
        }
    }

    /// Nome do endpoint com reservas. Nunca descartar um
    /// endpoint conectado só porque o nome amigável falhou:
    /// era assim que o Tank-G sumia da lista.
    fn friendly_name(device: &IMMDevice) -> String {
        property_text(device, PKEY_Device_FriendlyName)
            .or_else(|| property_text(device, PKEY_DeviceInterface_FriendlyName))
            .or_else(|| property_text(device, PKEY_Device_DeviceDesc))
            .unwrap_or_else(|| {
                let id = unsafe { device.GetId() }
                    .map(|pw| unsafe { pw.to_string() }.unwrap_or_default())
                    .unwrap_or_default();
                if id.is_empty() {
                    "Dispositivo de áudio sem nome".to_string()
                } else {
                    format!("Dispositivo de áudio {id}")
                }
            })
    }

    /// Todos os endpoints de captura conectados, ativos e
    /// desativados no Windows, enumerando eAll e filtrando o
    /// fluxo de captura. Desconectado e ausente ficam fora,
    /// pela regra de só mostrar o que está conectado.
    fn endpoints(
        want_flow: windows::Win32::Media::Audio::EDataFlow,
    ) -> Result<Vec<(String, bool, String, IMMDevice)>, String> {
        let enumerator = enumerator()?;
        let mask = DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0);
        let collection = unsafe { enumerator.EnumAudioEndpoints(eAll, mask) }
            .map_err(|e| format!("EnumAudioEndpoints: {e}"))?;
        let count = unsafe { collection.GetCount() }
            .map_err(|e| format!("IMMDeviceCollection::GetCount: {e}"))?;
        let mut out: Vec<(String, bool, String, IMMDevice)> = Vec::new();
        let mut seen_ids: Vec<String> = Vec::new();
        for i in 0..count {
            let Ok(device) = (unsafe { collection.Item(i) }) else {
                continue;
            };
            let flow = windows::core::Interface::cast::<IMMEndpoint>(&device)
                .and_then(|endpoint| unsafe { endpoint.GetDataFlow() });
            if flow != Ok(want_flow) {
                continue;
            }
            let id = unsafe { device.GetId() }
                .map(|pw| unsafe { pw.to_string() }.unwrap_or_default())
                .unwrap_or_default();
            if !id.is_empty() && seen_ids.contains(&id) {
                continue;
            }
            seen_ids.push(id);
            let state = unsafe { device.GetState() }.unwrap_or(DEVICE_STATE_ACTIVE);
            let active = state == DEVICE_STATE_ACTIVE;
            let state_label = if active {
                "ativo".to_string()
            } else {
                "desativado no Windows".to_string()
            };
            out.push((friendly_name(&device), active, state_label, device));
        }
        Ok(out)
    }

    pub fn list_capture_devices() -> Option<Vec<AudioDevice>> {
        let _com = ComGuard::init().ok()?;
        endpoints(eCapture).ok().map(|endpoints| {
            endpoints
                .into_iter()
                .map(|(name, active, state_label, _)| AudioDevice {
                    name,
                    active,
                    state_label,
                })
                .collect()
        })
    }

    pub fn list_render_devices() -> Option<Vec<AudioDevice>> {
        let _com = ComGuard::init().ok()?;
        endpoints(eRender).ok().map(|list| {
            list.into_iter()
                .map(|(name, active, state_label, _)| AudioDevice {
                    name,
                    active,
                    state_label,
                })
                .collect()
        })
    }

    /// Formato real de uma captura aberta.
    #[derive(Clone)]
    struct FormatInfo {
        sample_rate: u32,
        channels: u16,
        /// Bits do contêiner de cada amostra no fluxo.
        container_bits: u16,
        /// Bits válidos, quando o contêiner é maior (24 em 32).
        valid_bits: u16,
        float: bool,
        block_align: u16,
        /// wFormatTag original, para a saída do retorno só
        /// aceitar PCM, float ou extensível conhecido.
        format_tag: u16,
        /// Máscara de canais e subtipo, quando extensível.
        extensible: Option<(u32, GUID)>,
    }

    impl FormatInfo {
        fn bytes_per_sample(&self) -> usize {
            (self.container_bits / 8) as usize
        }
    }

    /// Lê um WAVEFORMATEX (ou extensível) apontado pelo WASAPI.
    unsafe fn parse_format(ptr: *const WAVEFORMATEX) -> FormatInfo {
        let base = &*ptr;
        let mut info = FormatInfo {
            sample_rate: base.nSamplesPerSec,
            channels: base.nChannels,
            container_bits: base.wBitsPerSample,
            valid_bits: base.wBitsPerSample,
            float: base.wFormatTag == WAVE_FORMAT_IEEE_FLOAT,
            block_align: base.nBlockAlign,
            format_tag: base.wFormatTag,
            extensible: None,
        };
        if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
            // WAVEFORMATEXTENSIBLE é empacotada: ler campo a campo
            // sem criar referência desalinhada.
            let ext = ptr as *const WAVEFORMATEXTENSIBLE;
            info.valid_bits =
                std::ptr::addr_of!((*ext).Samples.wValidBitsPerSample).read_unaligned();
            if info.valid_bits == 0 {
                info.valid_bits = info.container_bits;
            }
            let subtype = std::ptr::addr_of!((*ext).SubFormat).read_unaligned();
            let mask = std::ptr::addr_of!((*ext).dwChannelMask).read_unaligned();
            info.float = subtype == SUBTYPE_IEEE_FLOAT;
            info.extensible = Some((mask, subtype));
        }
        info
    }

    /// Candidato de formato para o modo exclusivo.
    struct Candidate {
        format: WAVEFORMATEXTENSIBLE,
        info: FormatInfo,
    }

    fn channel_mask(channels: u16) -> u32 {
        match channels {
            1 => 0x4, // SPEAKER_FRONT_CENTER
            2 => 0x3, // SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT
            _ => 0,
        }
    }

    fn make_candidate(
        sample_rate: u32,
        channels: u16,
        container_bits: u16,
        valid_bits: u16,
        extensible: bool,
    ) -> Candidate {
        let block_align = channels * (container_bits / 8);
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: if extensible {
                    WAVE_FORMAT_EXTENSIBLE
                } else {
                    WAVE_FORMAT_PCM
                },
                nChannels: channels,
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: sample_rate * block_align as u32,
                nBlockAlign: block_align,
                wBitsPerSample: container_bits,
                cbSize: if extensible { 22 } else { 0 },
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: valid_bits,
            },
            dwChannelMask: channel_mask(channels),
            SubFormat: SUBTYPE_PCM,
        };
        Candidate {
            format,
            info: FormatInfo {
                sample_rate,
                channels,
                container_bits,
                valid_bits,
                float: false,
                block_align,
                format_tag: if extensible {
                    WAVE_FORMAT_EXTENSIBLE
                } else {
                    WAVE_FORMAT_PCM
                },
                extensible: if extensible {
                    Some((channel_mask(channels), SUBTYPE_PCM))
                } else {
                    None
                },
            },
        }
    }

    /// Variantes do formato pedido, da mais provável para a menos.
    /// Para 24 bits: empacotado extensível, contêiner de 32 com 24
    /// válidos e PCM puro empacotado. Canais: os do formato de
    /// mixagem primeiro, depois estéreo e mono.
    fn exclusive_candidates(sample_rate: u32, bits: u16, mix_channels: u16) -> Vec<Candidate> {
        let mut channel_options: Vec<u16> = Vec::new();
        for ch in [mix_channels, 2, 1] {
            if ch > 0 && !channel_options.contains(&ch) {
                channel_options.push(ch);
            }
        }
        let mut out = Vec::new();
        for channels in channel_options {
            if bits == 24 {
                out.push(make_candidate(sample_rate, channels, 24, 24, true));
                out.push(make_candidate(sample_rate, channels, 32, 24, true));
                out.push(make_candidate(sample_rate, channels, 24, 24, false));
            } else {
                out.push(make_candidate(sample_rate, channels, bits, bits, true));
                out.push(make_candidate(sample_rate, channels, bits, bits, false));
            }
        }
        out
    }

    fn activate_client(device: &IMMDevice) -> Result<IAudioClient, String> {
        unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }
            .map_err(|e| describe_error("IMMDevice::Activate", e))
    }

    /// Tenta inicializar um cliente novo no modo e formato dados.
    /// Cada tentativa ativa um cliente fresco, porque cliente que
    /// falhou no Initialize não deve ser reaproveitado. No
    /// exclusivo, trata o erro de buffer não alinhado recalculando
    /// a duração a partir do tamanho de buffer que o aparelho
    /// aceitou, como manda a documentação da Microsoft.
    fn try_initialize(
        device: &IMMDevice,
        exclusive: bool,
        format_ptr: *const WAVEFORMATEX,
        sample_rate: u32,
    ) -> Result<IAudioClient, String> {
        let share = if exclusive {
            AUDCLNT_SHAREMODE_EXCLUSIVE
        } else {
            AUDCLNT_SHAREMODE_SHARED
        };
        if !exclusive {
            let client = activate_client(device)?;
            unsafe {
                client.Initialize(
                    share,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    0,
                    0,
                    format_ptr,
                    None,
                )
            }
            .map_err(|e| describe_error("IAudioClient::Initialize compartilhado", e))?;
            return Ok(client);
        }

        // Períodos do aparelho, lidos num cliente de sondagem.
        let probe = activate_client(device)?;
        let (mut default_period, mut min_period) = (0i64, 0i64);
        unsafe { probe.GetDevicePeriod(Some(&mut default_period), Some(&mut min_period)) }
            .map_err(|e| describe_error("IAudioClient::GetDevicePeriod", e))?;
        drop(probe);

        let mut last_error = String::new();
        for period in [default_period, min_period] {
            if period <= 0 {
                continue;
            }
            let client = activate_client(device)?;
            // Buffer quatro períodos, evento a cada período:
            // buffer igual ao período não tinha folga e
            // qualquer soluço da máquina invalidava a sessão
            // exclusiva do Tank-G, 0x88890026 no meio da
            // gravação. Latência maior não importa gravando.
            let result = unsafe {
                client.Initialize(
                    share,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    period * 4,
                    period,
                    format_ptr,
                    None,
                )
            };
            match result {
                Ok(()) => return Ok(client),
                Err(e) if e.code().0 as u32 == E_BUFFER_SIZE_NOT_ALIGNED => {
                    let frames = unsafe { client.GetBufferSize() }
                        .map_err(|e| describe_error("IAudioClient::GetBufferSize", e))?;
                    drop(client);
                    // Duração alinhada, em unidades de 100 ns.
                    let aligned =
                        (10_000.0 * 1000.0 / sample_rate as f64 * frames as f64 + 0.5) as i64;
                    let client = activate_client(device)?;
                    unsafe {
                        client.Initialize(
                            share,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            aligned * 4,
                            aligned,
                            format_ptr,
                            None,
                        )
                    }
                    .map_err(|e| {
                        describe_error("IAudioClient::Initialize exclusivo alinhado", e)
                    })?;
                    return Ok(client);
                }
                Err(e) => {
                    last_error = describe_error("IAudioClient::Initialize exclusivo", e);
                }
            }
        }
        Err(last_error)
    }

    /// Escritor de WAV com cabeçalho provisório corrigido ao fechar.
    /// Arquivo acima de 4 GB estoura o formato clássico; nas taxas
    /// do Toma isso é mais de quatro horas de faixa, e o tamanho no
    /// cabeçalho satura em vez de quebrar a escrita.
    struct WavWriter {
        file: File,
        header_len: u64,
        data_bytes: u64,
        block_align: u16,
    }

    impl WavWriter {
        fn open(path: &PathBuf, format: &FormatInfo) -> Result<Self, String> {
            let mut file =
                File::create(path).map_err(|e| format!("criar {}: {e}", path.display()))?;
            let header = wav_header(format);
            file.write_all(&header)
                .map_err(|e| format!("escrever cabeçalho de {}: {e}", path.display()))?;
            Ok(Self {
                file,
                header_len: header.len() as u64,
                data_bytes: 0,
                block_align: format.block_align,
            })
        }

        fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.file
                .write_all(bytes)
                .map_err(|e| format!("escrever WAV: {e}"))?;
            self.data_bytes += bytes.len() as u64;
            Ok(())
        }

        fn write_silence(&mut self, frames: u32) -> Result<(), String> {
            let total = frames as usize * self.block_align as usize;
            let zeros = [0u8; 4096];
            let mut left = total;
            while left > 0 {
                let chunk = left.min(zeros.len());
                self.write(&zeros[..chunk])?;
                left -= chunk;
            }
            Ok(())
        }

        fn finalize(mut self) -> Result<(), String> {
            let data_size = self.data_bytes.min(u32::MAX as u64) as u32;
            let riff_size = (self.header_len - 8 + self.data_bytes).min(u32::MAX as u64) as u32;
            self.file
                .seek(SeekFrom::Start(4))
                .and_then(|_| self.file.write_all(&riff_size.to_le_bytes()))
                .map_err(|e| format!("fechar WAV: {e}"))?;
            self.file
                .seek(SeekFrom::Start(self.header_len - 4))
                .and_then(|_| self.file.write_all(&data_size.to_le_bytes()))
                .map_err(|e| format!("fechar WAV: {e}"))?;
            self.file.flush().map_err(|e| format!("fechar WAV: {e}"))?;
            Ok(())
        }
    }

    impl Drop for WavWriter {
        fn drop(&mut self) {
            // Pânico ou parada brusca não deixa cabeçalho
            // provisório: corrige os tamanhos do que já foi
            // escrito, sem depender de quem chamou.
            let data_size = self.data_bytes.min(u32::MAX as u64) as u32;
            let riff_size = (self.header_len - 8 + self.data_bytes).min(u32::MAX as u64) as u32;
            let _ = self.file.seek(SeekFrom::Start(4));
            let _ = self.file.write_all(&riff_size.to_le_bytes());
            let _ = self.file.seek(SeekFrom::Start(self.header_len - 4));
            let _ = self.file.write_all(&data_size.to_le_bytes());
            let _ = self.file.flush();
        }
    }

    fn wav_header(format: &FormatInfo) -> Vec<u8> {
        let mut out = Vec::with_capacity(68);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        match format.extensible {
            Some((mask, subtype)) => {
                out.extend_from_slice(&40u32.to_le_bytes());
                out.extend_from_slice(&WAVE_FORMAT_EXTENSIBLE.to_le_bytes());
                out.extend_from_slice(&format.channels.to_le_bytes());
                out.extend_from_slice(&format.sample_rate.to_le_bytes());
                out.extend_from_slice(
                    &(format.sample_rate * format.block_align as u32).to_le_bytes(),
                );
                out.extend_from_slice(&format.block_align.to_le_bytes());
                out.extend_from_slice(&format.container_bits.to_le_bytes());
                out.extend_from_slice(&22u16.to_le_bytes());
                out.extend_from_slice(&format.valid_bits.to_le_bytes());
                out.extend_from_slice(&mask.to_le_bytes());
                out.extend_from_slice(&subtype.data1.to_le_bytes());
                out.extend_from_slice(&subtype.data2.to_le_bytes());
                out.extend_from_slice(&subtype.data3.to_le_bytes());
                out.extend_from_slice(&subtype.data4);
            }
            None => {
                out.extend_from_slice(&16u32.to_le_bytes());
                let tag = if format.float {
                    WAVE_FORMAT_IEEE_FLOAT
                } else {
                    WAVE_FORMAT_PCM
                };
                out.extend_from_slice(&tag.to_le_bytes());
                out.extend_from_slice(&format.channels.to_le_bytes());
                out.extend_from_slice(&format.sample_rate.to_le_bytes());
                out.extend_from_slice(
                    &(format.sample_rate * format.block_align as u32).to_le_bytes(),
                );
                out.extend_from_slice(&format.block_align.to_le_bytes());
                out.extend_from_slice(&format.container_bits.to_le_bytes());
            }
        }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    /// Uma amostra decodificada para f32 entre -1 e 1.
    /// Amostra em contêiner maior que os bits válidos é tratada
    /// como justificada à esquerda, padrão do extensível.
    fn sample_value(sample: &[u8], format: &FormatInfo) -> f32 {
        let step = format.bytes_per_sample();
        if format.float {
            return match step {
                4 => f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]),
                8 => f64::from_le_bytes([
                    sample[0], sample[1], sample[2], sample[3], sample[4], sample[5], sample[6],
                    sample[7],
                ]) as f32,
                _ => 0.0,
            };
        }
        match step {
            1 => (sample[0] as f32 - 128.0) / 128.0,
            2 => i16::from_le_bytes([sample[0], sample[1]]) as f32 / 32768.0,
            3 => {
                let raw =
                    (sample[0] as i32) | ((sample[1] as i32) << 8) | ((sample[2] as i32) << 16);
                let signed = if raw & 0x80_0000 != 0 {
                    raw - 0x100_0000
                } else {
                    raw
                };
                signed as f32 / 8_388_608.0
            }
            4 => {
                i32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]) as f32
                    / 2_147_483_648.0
            }
            _ => 0.0,
        }
    }

    /// Pico e RMS do pacote numa passada só, antes de qualquer
    /// ganho. RMS de pacote quieto alimenta o ruído de fundo.
    fn packet_stats(bytes: &[u8], format: &FormatInfo) -> (f32, f32) {
        let step = format.bytes_per_sample();
        if step == 0 {
            return (0.0, 0.0);
        }
        let mut peak = 0.0f32;
        let mut sum_sq = 0.0f64;
        let mut count = 0u64;
        for sample in bytes.chunks_exact(step) {
            let value = sample_value(sample, format);
            peak = peak.max(value.abs());
            sum_sq += (value as f64) * (value as f64);
            count += 1;
        }
        let rms = if count > 0 {
            (sum_sq / count as f64).sqrt() as f32
        } else {
            0.0
        };
        (peak, rms)
    }

    /// Cópia estéreo do pacote para o retorno, só escuta.
    /// Mono duplica, mais canais usa os dois primeiros.
    fn decode_stereo(bytes: &[u8], format: &FormatInfo, frames: u32) -> Vec<f32> {
        let step = format.bytes_per_sample();
        let channels = format.channels.max(1) as usize;
        let mut out = Vec::with_capacity(frames as usize * 2);
        for f in 0..frames as usize {
            let base = f * channels * step;
            let left = bytes
                .get(base..base + step)
                .map(|s| sample_value(s, format))
                .unwrap_or(0.0);
            let right = if channels > 1 {
                bytes
                    .get(base + step..base + 2 * step)
                    .map(|s| sample_value(s, format))
                    .unwrap_or(left)
            } else {
                left
            };
            out.push(left);
            out.push(right);
        }
        out
    }

    /// Reescala o pacote pelo ganho, no mesmo formato. Só é
    /// chamado com ganho diferente de zero ou mudo ligado, o
    /// caminho fiel grava os bytes originais sem tocar.
    fn apply_gain(bytes: &[u8], format: &FormatInfo, linear: f32) -> Vec<u8> {
        let step = format.bytes_per_sample();
        if step == 0 {
            return bytes.to_vec();
        }
        let mut out = Vec::with_capacity(bytes.len());
        for sample in bytes.chunks_exact(step) {
            let value = (sample_value(sample, format) * linear).clamp(-1.0, 1.0);
            let mut slot = vec![0u8; step];
            let mono = FormatInfo {
                channels: 1,
                ..format.clone()
            };
            encode_frame(&mut slot, &mono, value, value);
            out.extend_from_slice(&slot);
        }
        out
    }

    /// Escreve um quadro estéreo no formato da saída escolhida.
    /// Só escreve dentro do limite conferido: quadro menor que
    /// canais vezes bytes por amostra não recebe nada, e valor
    /// não finito vira silêncio em vez de NaN na saída.
    fn encode_frame(out: &mut [u8], format: &FormatInfo, left: f32, right: f32) {
        let step = format.bytes_per_sample();
        if step == 0 || format.channels == 0 {
            return;
        }
        let needed = match (format.channels as usize).checked_mul(step) {
            Some(n) => n,
            None => return,
        };
        if out.len() < needed {
            return;
        }
        let clean = |v: f32| {
            if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        for ch in 0..format.channels as usize {
            let value = clean(match ch {
                0 => left,
                1 => right,
                _ => 0.0,
            });
            let start = ch * step;
            let Some(slot) = out.get_mut(start..start + step) else {
                return;
            };
            if format.float {
                if step == 4 {
                    slot.copy_from_slice(&value.to_le_bytes());
                } else if step == 8 {
                    slot.copy_from_slice(&(value as f64).to_le_bytes());
                }
            } else {
                match step {
                    1 => slot[0] = ((value * 127.0) + 128.0) as u8,
                    2 => slot.copy_from_slice(&((value * 32767.0) as i16).to_le_bytes()),
                    3 => {
                        let raw = (value * 8_388_607.0) as i32;
                        slot[0] = raw as u8;
                        slot[1] = (raw >> 8) as u8;
                        slot[2] = (raw >> 16) as u8;
                    }
                    4 => slot.copy_from_slice(&((value * 2_147_483_647.0) as i32).to_le_bytes()),
                    _ => {}
                }
            }
        }
    }

    struct InitInfo {
        device_name: String,
    }

    /// Prazo da abertura de uma captura, igual ao do retorno.
    const CAPTURE_OPEN_TIMEOUT: Duration = Duration::from_secs(5);

    pub fn start_capture_mode(
        name_contains: &str,
        exact: bool,
        exclusive: bool,
        sample_rate: u32,
        bits: u16,
        log: fn(&str),
    ) -> Result<LiveCapture, String> {
        if sample_rate == 0 || bits == 0 || bits & 7 != 0 {
            return Err(format!(
                "formato pedido inválido: {sample_rate} Hz e {bits} bits"
            ));
        }
        let shared = Arc::new(Shared::new());
        let (init_tx, init_rx) = mpsc::channel::<Result<InitInfo, String>>();
        let thread_shared = Arc::clone(&shared);
        let needle = name_contains.to_string();
        let handle = std::thread::Builder::new()
            .name("toma-audio".to_string())
            .spawn(move || {
                capture_thread(
                    needle,
                    exact,
                    exclusive,
                    sample_rate,
                    bits,
                    thread_shared,
                    init_tx,
                    log,
                )
            })
            .map_err(|e| format!("criar thread de captura: {e}"))?;
        match init_rx.recv_timeout(CAPTURE_OPEN_TIMEOUT) {
            Ok(Ok(info)) => Ok(LiveCapture {
                shared,
                handle: Some(handle),
                initial_device_name: info.device_name,
            }),
            Ok(Err(message)) => {
                detach_join(handle);
                Err(message)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Abertura travada não segura a varredura para
                // sempre: manda parar e devolve erro visível.
                shared.stop.store(true, Ordering::SeqCst);
                shared.wake();
                detach_join(handle);
                Err(format!(
                    "a abertura da captura de \"{name_contains}\" passou de 5 segundos e foi cancelada"
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                detach_join(handle);
                Err("thread de captura morreu na abertura".to_string())
            }
        }
    }

    fn capture_thread(
        name_contains: String,
        exact: bool,
        exclusive: bool,
        sample_rate: u32,
        bits: u16,
        shared: Arc<Shared>,
        init_tx: mpsc::Sender<Result<InitInfo, String>>,
        log: fn(&str),
    ) {
        // Pânico na thread de captura vira erro, log e medidor
        // em silêncio, nunca último pico congelado nem app
        // fechado. Era o mesmo buraco da thread do retorno.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_capture(
                &name_contains,
                exact,
                exclusive,
                sample_rate,
                bits,
                &shared,
                &init_tx,
                log,
            )
        }));
        // Terminou de qualquer jeito: pico zerado e marca de
        // fim para a vigia reconectar em vez de confiar numa
        // captura morta.
        shared.peak_linear_bits.store(0, Ordering::Relaxed);
        shared.finished.store(true, Ordering::SeqCst);
        let message = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(message)) => Some(message),
            Err(payload) => {
                let message = format!(
                    "pânico na thread de captura de \"{name_contains}\", captura desligada: {}",
                    panic_text(&payload)
                );
                log(&message);
                Some(message)
            }
        };
        if let Some(message) = message {
            // Se a abertura já tinha sido confirmada, o erro
            // fica visível em LiveCapture::error e a vigia
            // reconecta. Se não, quem chamou recebe o erro.
            if init_tx.send(Err(message.clone())).is_err() {
                if let Ok(mut slot) = shared.error.lock() {
                    *slot = Some(message);
                }
            }
        }
    }

    /// Erro WASAPI com explicação simples e código, para tela
    /// e log contarem a mesma história.
    fn describe_error(context: &str, error: windows::core::Error) -> String {
        let code = error.code().0 as u32;
        format!(
            "{context}: {} (código 0x{code:08X}, {error})",
            toma_core::wasapi_error_explanation(code)
        )
    }

    struct OpenedCapture {
        client: IAudioClient,
        event: HANDLE,
        format: FormatInfo,
        exclusive_active: bool,
        fallback_reason: Option<String>,
        endpoint_volume: Option<f32>,
        device_name: String,
    }

    /// Estado que sobrevive a uma reconexão: o WAV continua
    /// aberto na mesma faixa, com o formato do arquivo, mesmo
    /// se a sessão nova voltar em compartilhado noutra taxa.
    /// As outras faixas nem percebem.
    struct RecordingState {
        writer: Option<WavWriter>,
        open_path: Option<PathBuf>,
        writer_format: Option<FormatInfo>,
        clarity: Option<toma_core::VoiceClarity>,
        pitch: Option<toma_core::PitchShifter>,
        noise_floor: f32,
        session_peak: f32,
        peak_linear: f32,
        writer_started: Option<Instant>,
        drift_drop_frames: u64,
    }

    impl RecordingState {
        fn new() -> Self {
            Self {
                writer: None,
                open_path: None,
                writer_format: None,
                clarity: None,
                pitch: None,
                noise_floor: 0.0,
                session_peak: 0.0,
                peak_linear: 0.0,
                writer_started: None,
                drift_drop_frames: 0,
            }
        }

        fn sync_recording_open(&self, shared: &Arc<Shared>) {
            shared
                .recording_open
                .store(self.writer.is_some(), Ordering::Relaxed);
        }

        fn finalize_writer(&mut self, shared: &Arc<Shared>) {
            if let Some(open) = self.writer.take() {
                if let Err(message) = open.finalize() {
                    set_error(shared, message);
                }
            }
            self.open_path = None;
            self.writer_format = None;
            self.writer_started = None;
            self.drift_drop_frames = 0;
            self.sync_recording_open(shared);
        }
    }

    fn sync_shared_session(shared: &Arc<Shared>, opened: &OpenedCapture) {
        shared
            .exclusive_active
            .store(opened.exclusive_active, Ordering::Relaxed);
        shared
            .sample_rate
            .store(opened.format.sample_rate, Ordering::Relaxed);
        shared
            .channels
            .store(opened.format.channels as u32, Ordering::Relaxed);
        shared
            .bits_per_sample
            .store(opened.format.valid_bits as u32, Ordering::Relaxed);
        shared
            .container_bits
            .store(opened.format.container_bits as u32, Ordering::Relaxed);
        shared.endpoint_volume_bits.store(
            opened
                .endpoint_volume
                .map(|v| v.to_bits())
                .unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        if let Ok(mut name) = shared.device_name.lock() {
            *name = opened.device_name.clone();
        }
        if let Ok(mut reason) = shared.fallback_reason.lock() {
            *reason = opened.fallback_reason.clone();
        }
    }

    /// Supervisor da captura. A primeira abertura confirma para
    /// quem chamou; depois disso, parada por dispositivo
    /// invalidado, exclusivo roubado, formato renegociado ou
    /// falta de amostras não mata a captura: marca o motivo,
    /// avisa, reabre sozinho com espera curta e preenche o
    /// buraco da faixa com silêncio. Durante a gravação o WAV
    /// fica aberto e as outras faixas seguem intactas.
    fn run_capture(
        name_contains: &str,
        exact: bool,
        exclusive: bool,
        sample_rate: u32,
        bits: u16,
        shared: &Arc<Shared>,
        init_tx: &mpsc::Sender<Result<InitInfo, String>>,
        log: fn(&str),
    ) -> Result<(), String> {
        // Captura não pode esperar a interface nem a prévia:
        // prioridade máxima de thread, o pacote do Tank-G
        // tem prazo de milissegundos e atraso vira
        // invalidação de recursos no Windows.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        }
        let _com = ComGuard::init()?;
        let mut state = RecordingState::new();
        let mut initialized = false;
        let mut attempt: u32 = 0;
        let mut outage_since: Option<Instant> = None;
        let mut outage_reason: Option<String> = None;
        // Formato exclusivo que já funcionou: reabrir nele
        // direto, sem sondar variantes que renegociam o
        // aparelho e invalidam a sessão de novo.
        let mut preferred: Option<(u16, u16, u16, bool)> = None;
        // 0x88890026 repetido é pingue-pongue exclusivo e
        // compartilhado: três em um minuto, fica no
        // compartilhado estável por um minuto e só então
        // tenta o exclusivo uma vez. A faixa não se perde,
        // o escritor converte para o formato do arquivo.
        let mut invalidated_at: Vec<Instant> = Vec::new();
        let mut shared_until: Option<Instant> = None;

        while !shared.stop.load(Ordering::SeqCst) {
            let exclusive_now = exclusive
                && shared_until
                    .map(|until| Instant::now() >= until)
                    .unwrap_or(true);
            let opened = match open_capture(
                name_contains,
                exact,
                exclusive_now,
                sample_rate,
                bits,
                preferred,
            ) {
                Ok(opened) => opened,
                Err(message) => {
                    if !initialized {
                        return Err(message);
                    }
                    if outage_since.is_none() {
                        outage_since = Some(Instant::now());
                        mark_stop(shared, &message, log);
                    } else {
                        set_error(shared, message.clone());
                        if let Ok(mut slot) = shared.last_stop_reason.lock() {
                            *slot = Some(message.clone());
                        }
                    }
                    outage_reason = Some(message);
                    if !wait_reconnect(shared, &mut state, attempt, &mut outage_since) {
                        break;
                    }
                    attempt = attempt.saturating_add(1);
                    continue;
                }
            };

            if opened.exclusive_active {
                preferred = Some((
                    opened.format.channels,
                    opened.format.container_bits,
                    opened.format.valid_bits,
                    opened.format.extensible.is_some(),
                ));
                shared_until = None;
            }
            sync_shared_session(shared, &opened);
            if exclusive && !opened.exclusive_active && opened.fallback_reason.is_none() {
                if let Some(until) = shared_until {
                    let secs = until
                        .saturating_duration_since(Instant::now())
                        .as_secs()
                        .max(1);
                    if let Ok(mut reason) = shared.fallback_reason.lock() {
                        *reason = Some(format!("compartilhado por estabilização após invalidações repetidas do Windows; tento o exclusivo de novo em {secs} s, ou assim que a gravação parar"));
                    }
                }
            }
            if initialized {
                if let Some(since) = outage_since.take() {
                    // Buraco da parada vira silêncio na faixa,
                    // na taxa do arquivo, para a duração não
                    // encolher nem a sincronia saltar.
                    if state.writer.is_some() {
                        let gap_ms = since.elapsed().as_millis() as u64;
                        let rate = state
                            .writer_format
                            .as_ref()
                            .map(|f| f.sample_rate)
                            .unwrap_or(opened.format.sample_rate);
                        let frames = toma_core::capture_gap_silence_frames(gap_ms, rate);
                        if let Some(writer) = state.writer.as_mut() {
                            if let Err(message) = writer.write_silence(frames) {
                                set_error(shared, message);
                                state.finalize_writer(shared);
                            }
                        }
                        shared.discontinuities.fetch_add(1, Ordering::Relaxed);
                    }
                    attempt = 0;
                    shared.reconnects.fetch_add(1, Ordering::Relaxed);
                    shared.last_reconnect_ms.store(now_ms(), Ordering::Relaxed);
                    let mode = if opened.exclusive_active {
                        "exclusivo"
                    } else if exclusive {
                        "compartilhado, o Windows pode reamostrar"
                    } else {
                        "compartilhado"
                    };
                    log(&format!(
                        "captura de \"{}\" reconectou em modo {mode}, {} Hz, {} bits, depois de: {}",
                        opened.device_name,
                        opened.format.sample_rate,
                        opened.format.valid_bits,
                        outage_reason.take().unwrap_or_default()
                    ));
                } else if exclusive && opened.exclusive_active {
                    log(&format!(
                        "captura de \"{}\" voltou ao modo exclusivo, {} Hz, {} bits",
                        opened.device_name, opened.format.sample_rate, opened.format.valid_bits
                    ));
                }
                shared.reconnecting.store(false, Ordering::Relaxed);
                if let Ok(mut slot) = shared.error.lock() {
                    *slot = None;
                }
            }

            if !initialized {
                let _ = init_tx.send(Ok(InitInfo {
                    device_name: opened.device_name.clone(),
                }));
                initialized = true;
            }
            let event = opened.event;
            let retry_after = shared_until
                .map(|until| until.saturating_duration_since(Instant::now()))
                .unwrap_or(Duration::from_secs(5))
                .clamp(Duration::from_secs(2), Duration::from_secs(15));
            let result = capture_loop(&opened, &mut state, shared, exclusive, retry_after);
            shared.event.store(0, Ordering::SeqCst);
            unsafe {
                let _ = CloseHandle(event);
            }
            match result {
                Ok(LoopExit::Stopped) => break,
                Ok(LoopExit::RetryExclusive) => {
                    attempt = 0;
                    continue;
                }
                Err(message) => {
                    if message.contains("0x88890026") || message.contains("0x88890004") {
                        let now = Instant::now();
                        invalidated_at.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                        invalidated_at.push(now);
                        if invalidated_at.len() >= 3 && exclusive {
                            shared_until = Some(now + Duration::from_secs(15));
                            invalidated_at.clear();
                            log("recursos invalidados três vezes em um minuto: captura estável em compartilhado por 15 segundos, sem perder a faixa, depois tento o exclusivo uma vez");
                        }
                    }
                    outage_since = Some(Instant::now());
                    outage_reason = Some(message.clone());
                    mark_stop(shared, &message, log);
                    if !wait_reconnect(shared, &mut state, attempt, &mut outage_since) {
                        break;
                    }
                    attempt = attempt.saturating_add(1);
                }
            }
        }
        state.finalize_writer(shared);
        shared.reconnecting.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn mark_stop(shared: &Arc<Shared>, reason: &str, log: fn(&str)) {
        shared.stops.fetch_add(1, Ordering::Relaxed);
        shared.last_stop_ms.store(now_ms(), Ordering::Relaxed);
        shared.reconnecting.store(true, Ordering::Relaxed);
        shared.peak_linear_bits.store(0, Ordering::Relaxed);
        clear_monitor_slot(shared.monitor_slot.load(Ordering::Relaxed));
        if let Ok(mut slot) = shared.last_stop_reason.lock() {
            *slot = Some(reason.to_string());
        }
        set_error(shared, reason.to_string());
        log(&format!("captura parou e está reconectando: {reason}"));
    }

    /// Espera a próxima tentativa atendendo parada do app e
    /// fim da gravação: se ele parar de gravar no meio da
    /// reconexão, o WAV fecha com silêncio até esse momento e
    /// o mux não espera a captura voltar. Falso é parar tudo.
    fn wait_reconnect(
        shared: &Arc<Shared>,
        state: &mut RecordingState,
        attempt: u32,
        outage_since: &mut Option<Instant>,
    ) -> bool {
        let wait = Duration::from_millis(toma_core::capture_reconnect_backoff_ms(attempt));
        let started = Instant::now();
        while started.elapsed() < wait {
            if shared.stop.load(Ordering::SeqCst) {
                return false;
            }
            let desired = shared
                .desired_recording
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or(None);
            if desired != state.open_path && state.writer.is_some() {
                if desired.is_none() {
                    if let Some(since) = outage_since.take() {
                        let rate = state
                            .writer_format
                            .as_ref()
                            .map(|f| f.sample_rate)
                            .unwrap_or(48_000);
                        let frames = toma_core::capture_gap_silence_frames(
                            since.elapsed().as_millis() as u64,
                            rate,
                        );
                        if let Some(writer) = state.writer.as_mut() {
                            let _ = writer.write_silence(frames);
                        }
                    }
                } else {
                    *outage_since = None;
                }
                state.finalize_writer(shared);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        !shared.stop.load(Ordering::SeqCst)
    }

    fn open_capture(
        name_contains: &str,
        exact: bool,
        exclusive: bool,
        sample_rate: u32,
        bits: u16,
        preferred: Option<(u16, u16, u16, bool)>,
    ) -> Result<OpenedCapture, String> {
        let endpoints = endpoints(eCapture)?;
        let detected: Vec<String> = endpoints
            .iter()
            .map(|(n, _, st, _)| format!("{n} ({st})"))
            .collect();
        let needle = name_contains.to_lowercase();
        let tank =
            needle.contains("tank") || needle.contains("usb-audio") || needle.contains("usb audio");
        let chosen = endpoints
            .into_iter()
            .filter(|(name, active, _, _)| {
                if !active {
                    return false;
                }
                let lower = name.to_lowercase();
                let matches = if exact {
                    lower == needle
                } else {
                    lower.contains(&needle)
                };
                matches && !(tank && (lower.contains("broadcast") || lower.contains("fifine")))
            })
            .min_by_key(|(name, _, _, _)| name.len());
        let (device_name, _, _, device) = match chosen {
            Some(found) => found,
            None => {
                return Err(format!(
                    "não achei \"{name_contains}\" entre os dispositivos de captura conectados: {}",
                    if detected.is_empty() {
                        "nenhum".to_string()
                    } else {
                        detected.join(", ")
                    }
                ))
            }
        };

        // Formato de mixagem fresco a cada reabertura: se o
        // Windows renegociou o formato, a reserva compartilhada
        // usa o formato novo, nunca o guardado da sessão morta.
        let probe = activate_client(&device)?;
        let mix_ptr = unsafe { probe.GetMixFormat() }
            .map_err(|e| describe_error("IAudioClient::GetMixFormat", e))?;
        let mix_format = unsafe { parse_format(mix_ptr) };
        let mix_raw: Vec<u8> = unsafe {
            let size = std::mem::size_of::<WAVEFORMATEX>() + (*mix_ptr).cbSize as usize;
            std::slice::from_raw_parts(mix_ptr as *const u8, size).to_vec()
        };
        unsafe { CoTaskMemFree(Some(mix_ptr as *const c_void)) };
        drop(probe);

        let mut exclusive_active = false;
        let mut format = mix_format.clone();
        let mut client: Option<IAudioClient> = None;
        let mut exclusive_errors: Vec<String> = Vec::new();

        if exclusive {
            let mut candidates = exclusive_candidates(sample_rate, bits, mix_format.channels);
            if let Some((ch, container, valid, extensible)) = preferred {
                candidates.sort_by_key(|c| {
                    !(c.info.channels == ch
                        && c.info.container_bits == container
                        && c.info.valid_bits == valid
                        && c.info.extensible.is_some() == extensible)
                });
            }
            for candidate in candidates {
                let probe = activate_client(&device)?;
                let supported: HRESULT = unsafe {
                    probe.IsFormatSupported(
                        AUDCLNT_SHAREMODE_EXCLUSIVE,
                        &candidate.format.Format,
                        None,
                    )
                };
                drop(probe);
                if supported.is_err() {
                    let code = supported.0 as u32;
                    exclusive_errors.push(format!(
                        "{} canais, {} bits em contêiner de {}: {} (código 0x{code:08X})",
                        candidate.info.channels,
                        candidate.info.valid_bits,
                        candidate.info.container_bits,
                        toma_core::wasapi_error_explanation(code)
                    ));
                    continue;
                }
                match try_initialize(&device, true, &candidate.format.Format, sample_rate) {
                    Ok(opened) => {
                        client = Some(opened);
                        format = candidate.info.clone();
                        exclusive_active = true;
                        break;
                    }
                    Err(message) => exclusive_errors.push(message),
                }
            }
        }

        let client = match client {
            Some(opened) => opened,
            None => match try_initialize(
                &device,
                false,
                mix_raw.as_ptr() as *const WAVEFORMATEX,
                mix_format.sample_rate,
            ) {
                Ok(opened) => opened,
                Err(shared_error) => {
                    if exclusive {
                        return Err(format!(
                            "exclusivo falhou ({}) e compartilhado também: {shared_error}",
                            exclusive_errors.join("; ")
                        ));
                    }
                    return Err(shared_error);
                }
            },
        };

        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| describe_error("CreateEventW", e))?;
        let fallback_reason = if exclusive && !exclusive_active {
            let stolen = exclusive_errors.iter().any(|e| {
                e.contains("0x8889000A") || e.contains("0x88890004") || e.contains("0x88890026")
            });
            Some(if stolen {
                format!(
                    "outro programa tomou o modo exclusivo, usando compartilhado e o Windows pode reamostrar. Volto ao exclusivo quando liberar. {}",
                    exclusive_errors.join("; ")
                )
            } else {
                format!(
                    "modo exclusivo recusado, usando compartilhado e o Windows pode reamostrar. {}",
                    exclusive_errors.join("; ")
                )
            })
        } else {
            None
        };
        let endpoint_volume = unsafe {
            device
                .Activate::<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume>(
                    CLSCTX_ALL, None,
                )
                .ok()
                .and_then(|volume| volume.GetMasterVolumeLevelScalar().ok())
        };
        Ok(OpenedCapture {
            client,
            event,
            format,
            exclusive_active,
            fallback_reason,
            endpoint_volume,
            device_name,
        })
    }

    enum LoopExit {
        Stopped,
        /// Sessão compartilhada fora de gravação: tentar de
        /// novo o exclusivo, que pode ter liberado.
        RetryExclusive,
    }

    fn capture_loop(
        opened: &OpenedCapture,
        state: &mut RecordingState,
        shared: &Arc<Shared>,
        exclusive_wanted: bool,
        retry_exclusive_after: Duration,
    ) -> Result<LoopExit, String> {
        let client = &opened.client;
        let event = opened.event;
        let format = &opened.format;
        shared.event.store(event.0 as usize, Ordering::SeqCst);
        unsafe { client.SetEventHandle(event) }
            .map_err(|e| describe_error("IAudioClient::SetEventHandle", e))?;
        let capture = unsafe { client.GetService::<IAudioCaptureClient>() }
            .map_err(|e| describe_error("IAudioClient::GetService captura", e))?;
        unsafe { client.Start() }.map_err(|e| describe_error("IAudioClient::Start", e))?;
        let session_started = Instant::now();
        shared.last_loop_ms.store(now_ms(), Ordering::Relaxed);
        shared.last_packet_ms.store(now_ms(), Ordering::Relaxed);

        let mut expected_position: Option<u64> = None;
        let mut last_tick = Instant::now();
        let mut last_packet = Instant::now();
        let mut loop_result: Result<LoopExit, String> = Ok(LoopExit::Stopped);

        while !shared.stop.load(Ordering::SeqCst) {
            unsafe { WaitForSingleObject(event, 200) };
            shared.last_loop_ms.store(now_ms(), Ordering::Relaxed);

            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f32();
            last_tick = now;
            if dt > 0.0 && state.peak_linear > 0.0 {
                state.peak_linear *= 10f32.powf(-24.0 * dt / 20.0);
                if state.peak_linear < 1e-5 {
                    state.peak_linear = 0.0;
                }
            }

            // Abre ou fecha o WAV conforme o pedido. Numa
            // reconexão com o mesmo caminho, o escritor que
            // sobreviveu continua a mesma faixa.
            let desired = shared
                .desired_recording
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or(None);
            if desired != state.open_path {
                state.finalize_writer(shared);
                if let Some(path) = &desired {
                    match WavWriter::open(path, format) {
                        Ok(open) => {
                            state.writer = Some(open);
                            state.writer_started = Some(Instant::now());
                            state.drift_drop_frames = 0;
                            state.open_path = Some(path.clone());
                            state.writer_format = Some(format.clone());
                        }
                        Err(message) => {
                            set_error(shared, message);
                            if let Ok(mut guard) = shared.desired_recording.lock() {
                                *guard = None;
                            }
                        }
                    }
                }
                state.sync_recording_open(shared);
            }

            // Compartilhado por exclusivo roubado, fora de
            // gravação: a cada 5 segundos tenta voltar ao
            // exclusivo. Gravando não troca de modo no meio,
            // a faixa continua convertida para o formato do
            // arquivo até parar.
            if exclusive_wanted
                && !opened.exclusive_active
                && state.writer.is_none()
                && session_started.elapsed() > retry_exclusive_after
            {
                loop_result = Ok(LoopExit::RetryExclusive);
                break;
            }

            loop {
                let packet_frames = match unsafe { capture.GetNextPacketSize() } {
                    Ok(frames) => frames,
                    Err(e) => {
                        loop_result = Err(describe_error("GetNextPacketSize", e));
                        break;
                    }
                };
                if packet_frames == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                let mut position: u64 = 0;
                let mut qpc: u64 = 0;
                let got = unsafe {
                    capture.GetBuffer(
                        &mut data,
                        &mut frames,
                        &mut flags,
                        Some(&mut position),
                        Some(&mut qpc),
                    )
                };
                let _ = qpc;
                if let Err(e) = got {
                    loop_result = Err(describe_error("GetBuffer", e));
                    break;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                if flags & 0x1 != 0 {
                    // AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.
                    shared.discontinuities.fetch_add(1, Ordering::Relaxed);
                }
                if frames > 0 {
                    if let Some(expected) = expected_position {
                        if position > expected {
                            let gap = (position - expected).min(format.sample_rate as u64);
                            shared.discontinuities.fetch_add(1, Ordering::Relaxed);
                            write_writer_silence(state, shared, format, gap as u32);
                        }
                    }
                    expected_position = Some(position + frames as u64);
                    last_packet = Instant::now();
                    shared.last_packet_ms.store(now_ms(), Ordering::Relaxed);

                    let gain_db = f32::from_bits(shared.gain_db_bits.load(Ordering::Relaxed));
                    let muted = shared.muted.load(Ordering::Relaxed);
                    let gain_linear = if muted {
                        0.0
                    } else {
                        10f32.powf(gain_db / 20.0)
                    };
                    // Afinador: cópia mono do canal mais forte
                    // do pacote, só com o painel aberto. Não
                    // passa por ganho, mudo nem retorno, e a
                    // escrita da faixa segue intocada abaixo.
                    if shared.tuner_enabled.load(Ordering::Relaxed) && !silent && !data.is_null() {
                        if let Some(byte_len) =
                            toma_core::monitor_buffer_bytes(frames, format.block_align)
                        {
                            let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
                            let stereo = decode_stereo(bytes, format, frames);
                            let (mut left, mut right) = (0.0f32, 0.0f32);
                            for pair in stereo.chunks_exact(2) {
                                left += pair[0] * pair[0];
                                right += pair[1] * pair[1];
                            }
                            let channel = if right > left { 1 } else { 0 };
                            shared
                                .tuner_rate
                                .store(format.sample_rate, Ordering::Relaxed);
                            if let Ok(mut ring) = shared.tuner_ring.lock() {
                                for pair in stereo.chunks_exact(2) {
                                    ring.push_back(pair[channel]);
                                }
                                let cap = (format.sample_rate as usize).max(8192);
                                while ring.len() > cap {
                                    ring.pop_front();
                                }
                            }
                        }
                    }
                    if !shared.monitor_enabled.load(Ordering::Relaxed) {
                        state.clarity = None;
                        state.pitch = None;
                    }
                    if shared.monitor_enabled.load(Ordering::Relaxed) && !muted {
                        let slot = shared.monitor_slot.load(Ordering::Relaxed);
                        let volume =
                            f32::from_bits(shared.monitor_volume_bits.load(Ordering::Relaxed));
                        let stereo = if silent || data.is_null() {
                            vec![0.0f32; frames as usize * 2]
                        } else {
                            match toma_core::monitor_buffer_bytes(frames, format.block_align) {
                                Some(byte_len) => {
                                    let bytes =
                                        unsafe { std::slice::from_raw_parts(data, byte_len) };
                                    decode_stereo(bytes, format, frames)
                                }
                                None => vec![0.0f32; frames as usize * 2],
                            }
                        };
                        let stereo = if slot == 1 && shared.clarity_enabled.load(Ordering::Relaxed)
                        {
                            let amount =
                                f32::from_bits(shared.clarity_amount_bits.load(Ordering::Relaxed));
                            let dsp = state
                                .clarity
                                .get_or_insert_with(|| toma_core::VoiceClarity::new(amount));
                            dsp.set_amount(amount);
                            dsp.process_stereo(&stereo, format.sample_rate)
                        } else {
                            state.clarity = None;
                            stereo
                        };
                        // Compensação de afinação só na cópia
                        // de escuta do Tank-G, antes da
                        // conversão para a taxa da saída. A
                        // escrita da faixa abaixo segue com os
                        // bytes originais, fiel.
                        let stereo = if slot == 0 {
                            let semitones =
                                f32::from_bits(shared.pitch_semitones_bits.load(Ordering::Relaxed));
                            let cents = shared.pitch_cents.load(Ordering::Relaxed);
                            if toma_core::pitch_is_off(semitones, cents) {
                                state.pitch = None;
                                stereo
                            } else {
                                let dsp = state.pitch.get_or_insert_with(|| {
                                    toma_core::PitchShifter::new(
                                        semitones,
                                        cents,
                                        format.sample_rate,
                                    )
                                });
                                dsp.set(semitones, cents, format.sample_rate);
                                dsp.process_stereo(&stereo)
                            }
                        } else {
                            state.pitch = None;
                            stereo
                        };
                        let converted = toma_core::monitor_resample_stereo(
                            &stereo,
                            format.sample_rate,
                            monitor_target_rate(),
                            volume,
                        );
                        push_monitor(slot, &converted);
                    }

                    if silent || data.is_null() {
                        write_writer_silence(state, shared, format, frames);
                    } else {
                        let byte_len = frames as usize * format.block_align as usize;
                        let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
                        let (raw_peak, raw_rms) = packet_stats(bytes, format);
                        if raw_peak > state.session_peak {
                            state.session_peak = raw_peak;
                            shared
                                .session_peak_bits
                                .store(state.session_peak.to_bits(), Ordering::Relaxed);
                        }
                        if raw_rms > 0.0 && raw_peak < 0.0178 {
                            if state.noise_floor == 0.0 || raw_rms < state.noise_floor {
                                state.noise_floor = if state.noise_floor == 0.0 {
                                    raw_rms
                                } else {
                                    state.noise_floor * 0.7 + raw_rms * 0.3
                                };
                            } else {
                                state.noise_floor *= 1.0005;
                            }
                            shared
                                .noise_floor_bits
                                .store(state.noise_floor.to_bits(), Ordering::Relaxed);
                        }
                        let packet = raw_peak * gain_linear;
                        if packet > state.peak_linear {
                            state.peak_linear = packet;
                        }
                        if packet >= 0.999 {
                            shared.clipped.store(true, Ordering::Relaxed);
                        }
                        write_writer_packet(state, shared, format, bytes, frames, gain_linear);
                    }
                }
                correct_drift(state, shared, format);
                if let Err(e) = unsafe { capture.ReleaseBuffer(frames) } {
                    loop_result = Err(describe_error("ReleaseBuffer", e));
                    break;
                }
            }

            shared
                .peak_linear_bits
                .store(state.peak_linear.to_bits(), Ordering::Relaxed);

            if loop_result.is_err() || matches!(loop_result, Ok(LoopExit::RetryExclusive)) {
                break;
            }

            // Viva mas sem pacote: o WASAPI entrega até
            // silêncio em pacote, então 1,5 segundo sem nada é
            // parada de verdade. Detecta dentro de 2 segundos
            // e o supervisor reabre sem esperar a tela.
            if last_packet.elapsed() > Duration::from_millis(toma_core::CAPTURE_NO_SAMPLE_MS)
                && session_started.elapsed()
                    > Duration::from_millis(toma_core::CAPTURE_NO_SAMPLE_MS)
            {
                loop_result = Err(
                    "a captura parou de entregar amostras por mais de 1,5 segundo, outro programa pode ter tomado o dispositivo ou o formato foi renegociado (sem código do Windows)"
                        .to_string(),
                );
                break;
            }
        }

        shared.peak_linear_bits.store(0, Ordering::Relaxed);
        unsafe {
            let _ = client.Stop();
        }
        loop_result
    }

    fn same_writer_format(a: &FormatInfo, b: &FormatInfo) -> bool {
        a.sample_rate == b.sample_rate
            && a.channels == b.channels
            && a.container_bits == b.container_bits
            && a.valid_bits == b.valid_bits
            && a.float == b.float
            && a.block_align == b.block_align
    }

    /// Deriva de relógio do aparelho contra o relógio de
    /// parede: o Tank-G adiantava e atrasava na faixa
    /// isolada em gravação longa. Compara quadros escritos
    /// com o tempo desde a abertura do WAV e corrige no
    /// máximo 1 ms por pacote, silêncio inserido quando
    /// atrasa e quadros pulados quando adianta, sem mudar
    /// o tom de forma perceptível e sem tocar na mistura
    /// além da mesma faixa corrigida.
    fn correct_drift(state: &mut RecordingState, shared: &Arc<Shared>, format: &FormatInfo) {
        let (Some(started), Some(writer_format)) =
            (state.writer_started, state.writer_format.clone())
        else {
            return;
        };
        if started.elapsed() < Duration::from_secs(5) {
            return;
        }
        let Some(writer) = state.writer.as_ref() else {
            return;
        };
        let written = writer.data_bytes / writer_format.block_align.max(1) as u64;
        let expected = (started.elapsed().as_secs_f64() * writer_format.sample_rate as f64) as u64;
        let diff = expected as i64 - written as i64;
        let threshold = (writer_format.sample_rate / 50) as i64;
        let step = (writer_format.sample_rate / 1000).max(1) as u64;
        if diff > threshold {
            let insert = (diff as u64).min(step) as u32;
            write_writer_silence(state, shared, format, insert);
        } else if diff < -threshold {
            state.drift_drop_frames = state.drift_drop_frames.saturating_add(step);
        }
    }

    fn write_writer_silence(
        state: &mut RecordingState,
        shared: &Arc<Shared>,
        session_format: &FormatInfo,
        frames: u32,
    ) {
        let Some(writer_format) = state.writer_format.clone() else {
            return;
        };
        let out_frames = if writer_format.sample_rate == session_format.sample_rate {
            frames
        } else {
            ((frames as u64 * writer_format.sample_rate as u64)
                / session_format.sample_rate.max(1) as u64) as u32
        };
        if let Some(writer) = state.writer.as_mut() {
            if let Err(message) = writer.write_silence(out_frames) {
                set_error(shared, message);
                state.finalize_writer(shared);
            }
        }
    }

    /// Escreve o pacote na faixa. Mesmo formato do arquivo é o
    /// caminho fiel de sempre. Formato diferente, sessão
    /// compartilhada depois de uma parada, converte só esta
    /// faixa para a taxa e os bits do arquivo já aberto, para
    /// a gravação continuar sem perder as outras faixas.
    fn write_writer_packet(
        state: &mut RecordingState,
        shared: &Arc<Shared>,
        format: &FormatInfo,
        bytes: &[u8],
        frames: u32,
        gain_linear: f32,
    ) {
        let Some(writer_format) = state.writer_format.clone() else {
            return;
        };
        if state.writer.is_none() {
            return;
        }
        // Quadros pulados pela correção de deriva, no máximo
        // o pacote inteiro.
        let mut bytes = bytes;
        let mut frames = frames;
        if state.drift_drop_frames > 0 {
            let drop = state.drift_drop_frames.min(frames as u64) as usize;
            state.drift_drop_frames -= drop as u64;
            bytes = &bytes[drop * format.block_align as usize..];
            frames -= drop as u32;
            if frames == 0 {
                return;
            }
        }
        let result = if same_writer_format(format, &writer_format) {
            let scaled;
            let to_write: &[u8] = if gain_linear == 1.0 {
                bytes
            } else {
                scaled = apply_gain(bytes, format, gain_linear);
                &scaled
            };
            state.writer.as_mut().unwrap().write(to_write)
        } else {
            let stereo = decode_stereo(bytes, format, frames);
            let converted = toma_core::monitor_resample_stereo(
                &stereo,
                format.sample_rate,
                writer_format.sample_rate,
                gain_linear.clamp(0.0, 2.0),
            );
            let step = writer_format.bytes_per_sample();
            let mut out = vec![0u8; (converted.len() / 2) * writer_format.block_align as usize];
            for (i, pair) in converted.chunks_exact(2).enumerate() {
                let start = i * writer_format.block_align as usize;
                if let Some(slot) = out.get_mut(start..start + writer_format.block_align as usize) {
                    let _ = step;
                    encode_frame(slot, &writer_format, pair[0], pair[1]);
                }
            }
            state.writer.as_mut().unwrap().write(&out)
        };
        if let Err(message) = result {
            set_error(shared, message);
            state.finalize_writer(shared);
        }
    }

    /// Prazo da abertura do retorno. Passou disso, erro
    /// visível e ordem de parar, nunca espera sem prazo.
    const MONITOR_OPEN_TIMEOUT: Duration = Duration::from_secs(5);

    pub fn start_monitor_output(
        exact_name: Option<&str>,
        log: fn(&str),
    ) -> Result<MonitorOutput, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let event = Arc::new(AtomicUsize::new(0));
        let generation = next_monitor_generation();
        let (init_tx, init_rx) = mpsc::channel::<Result<(String, FormatInfo), String>>();
        let thread_stop = Arc::clone(&stop);
        let thread_error = Arc::clone(&error);
        let thread_event = Arc::clone(&event);
        let name = exact_name.map(|n| n.to_string());
        let handle = std::thread::Builder::new()
            .name("toma-retorno".to_string())
            .spawn(move || {
                // Pânico na thread do retorno vira erro e log,
                // nunca fecha o app nem some em silêncio. A
                // gravação roda em outras threads e não passa
                // por aqui.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_render(
                        name.as_deref(),
                        &thread_stop,
                        generation,
                        &thread_event,
                        &init_tx,
                    )
                }));
                let message = match outcome {
                    Ok(Ok(())) => None,
                    Ok(Err(message)) => Some(message),
                    Err(payload) => {
                        let message = format!(
                            "pânico na thread do retorno, retorno desligado e gravação intacta: {}",
                            panic_text(&payload)
                        );
                        log(&message);
                        Some(message)
                    }
                };
                if let Some(message) = message {
                    // Se a abertura ainda não foi confirmada,
                    // quem abriu recebe o erro. Se já foi, o
                    // erro fica no MonitorOutput para a tela
                    // mostrar e desligar o retorno.
                    if init_tx.send(Err(message.clone())).is_err() {
                        if let Ok(mut slot) = thread_error.lock() {
                            *slot = Some(message);
                        }
                    }
                }
            })
            .map_err(|e| format!("criar thread do retorno: {e}"))?;
        match init_rx.recv_timeout(MONITOR_OPEN_TIMEOUT) {
            Ok(Ok((device_name, format))) => Ok(MonitorOutput {
                stop,
                handle: Some(handle),
                device_name,
                sample_rate: format.sample_rate,
                channels: format.channels,
                error,
                generation,
                event,
            }),
            Ok(Err(message)) => {
                detach_join(handle);
                Err(message)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                stop.store(true, Ordering::SeqCst);
                let raw = event.swap(0, Ordering::SeqCst);
                if raw != 0 {
                    unsafe {
                        let _ = SetEvent(HANDLE(raw as *mut c_void));
                    }
                }
                detach_join(handle);
                Err(
                    "a abertura do retorno passou de 5 segundos e foi cancelada. A gravação continua, tente ligar o retorno de novo."
                        .to_string(),
                )
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                detach_join(handle);
                Err("thread do retorno morreu na abertura".to_string())
            }
        }
    }

    fn run_render(
        exact_name: Option<&str>,
        stop: &Arc<AtomicBool>,
        generation: u64,
        event_slot: &Arc<AtomicUsize>,
        init_tx: &mpsc::Sender<Result<(String, FormatInfo), String>>,
    ) -> Result<(), String> {
        let _com = ComGuard::init()?;
        let device = match exact_name {
            Some(name) => {
                let list = endpoints(eRender)?;
                let detected: Vec<String> = list
                    .iter()
                    .map(|(n, _, st, _)| format!("{n} ({st})"))
                    .collect();
                list.into_iter()
                    .find(|(n, active, _, _)| *active && n == name)
                    .map(|(_, _, _, d)| d)
                    .ok_or_else(|| {
                        format!(
                            "saída \"{name}\" não está conectada. Saídas conectadas: {}",
                            if detected.is_empty() {
                                "nenhuma".to_string()
                            } else {
                                detected.join(", ")
                            }
                        )
                    })?
            }
            None => {
                let enumerator = enumerator()?;
                unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
                    .map_err(|e| format!("GetDefaultAudioEndpoint: {e}"))?
            }
        };
        let device_name = friendly_name(&device);
        let probe = activate_client(&device)?;
        let mix_ptr = unsafe { probe.GetMixFormat() }
            .map_err(|e| format!("IAudioClient::GetMixFormat saída: {e}"))?;
        if mix_ptr.is_null() {
            drop(probe);
            return Err("IAudioClient::GetMixFormat saída devolveu ponteiro nulo".to_string());
        }
        // cbSize vem do aparelho: conferir antes de copiar,
        // para número absurdo nunca virar leitura fora da
        // alocação do WAVEFORMATEX.
        let cb_size = unsafe { (*mix_ptr).cbSize } as usize;
        let mix_size = std::mem::size_of::<WAVEFORMATEX>()
            .checked_add(cb_size)
            .filter(|size| *size <= 1024);
        let Some(mix_size) = mix_size else {
            unsafe { CoTaskMemFree(Some(mix_ptr as *const c_void)) };
            drop(probe);
            return Err(format!(
                "formato de mixagem da saída com cbSize absurdo: {cb_size}"
            ));
        };
        let format = unsafe { parse_format(mix_ptr) };
        let mix_raw: Vec<u8> =
            unsafe { std::slice::from_raw_parts(mix_ptr as *const u8, mix_size).to_vec() };
        unsafe { CoTaskMemFree(Some(mix_ptr as *const c_void)) };
        drop(probe);

        // Validar o formato inteiro antes de inicializar e de
        // escrever qualquer byte: tipo conhecido, taxa, canais,
        // bits e block_align batendo com canais e bytes por
        // amostra. Formato estranho é erro visível, não crash.
        let subtype_ok = match &format.extensible {
            Some((_, subtype)) => *subtype == SUBTYPE_PCM || *subtype == SUBTYPE_IEEE_FLOAT,
            None => {
                format.format_tag == WAVE_FORMAT_PCM || format.format_tag == WAVE_FORMAT_IEEE_FLOAT
            }
        };
        if !subtype_ok {
            return Err(format!(
                "formato da saída do retorno não suportado: tipo {} em {}",
                format.format_tag, device_name
            ));
        }
        toma_core::validate_monitor_format(
            format.sample_rate,
            format.channels,
            format.container_bits,
            format.valid_bits,
            format.float,
            format.block_align,
        )
        .map_err(|reason| {
            format!(
                "{reason}: {} Hz, {} canais, {} bits em contêiner de {}, block_align {} em {}",
                format.sample_rate,
                format.channels,
                format.valid_bits,
                format.container_bits,
                format.block_align,
                device_name
            )
        })?;

        if stop.load(Ordering::SeqCst) || !monitor_generation_is_current(generation) {
            return Err("abertura do retorno cancelada antes de ligar a saída".to_string());
        }

        // Compartilhado no formato de mixagem da saída. Só a
        // cópia de escuta converte para esta taxa.
        let client = try_initialize(
            &device,
            false,
            mix_raw.as_ptr() as *const WAVEFORMATEX,
            format.sample_rate,
        )?;
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW retorno: {e}"))?;
        event_slot.store(event.0 as usize, Ordering::SeqCst);
        let result = render_loop(
            &client,
            event,
            &format,
            device_name,
            stop,
            generation,
            init_tx,
        );
        event_slot.store(0, Ordering::SeqCst);
        unsafe {
            let _ = CloseHandle(event);
        }
        result
    }

    fn render_loop(
        client: &IAudioClient,
        event: HANDLE,
        format: &FormatInfo,
        device_name: String,
        stop: &Arc<AtomicBool>,
        generation: u64,
        init_tx: &mpsc::Sender<Result<(String, FormatInfo), String>>,
    ) -> Result<(), String> {
        // Pânico aqui dentro também vira erro: para o cliente
        // e devolve o motivo, sem derrubar o app.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            render_loop_inner(
                client,
                event,
                format,
                device_name,
                stop,
                generation,
                init_tx,
            )
        }));
        match outcome {
            Ok(result) => result,
            Err(payload) => {
                unsafe {
                    let _ = client.Stop();
                }
                Err(format!(
                    "pânico no laço do retorno, retorno desligado e gravação intacta: {}",
                    panic_text(&payload)
                ))
            }
        }
    }

    fn render_loop_inner(
        client: &IAudioClient,
        event: HANDLE,
        format: &FormatInfo,
        device_name: String,
        stop: &Arc<AtomicBool>,
        generation: u64,
        init_tx: &mpsc::Sender<Result<(String, FormatInfo), String>>,
    ) -> Result<(), String> {
        unsafe { client.SetEventHandle(event) }
            .map_err(|e| format!("IAudioClient::SetEventHandle retorno: {e}"))?;
        let render = unsafe { client.GetService::<IAudioRenderClient>() }
            .map_err(|e| format!("IAudioClient::GetService retorno: {e}"))?;
        let buffer_frames = unsafe { client.GetBufferSize() }
            .map_err(|e| format!("IAudioClient::GetBufferSize retorno: {e}"))?;
        // Buffer de saída plausível: existe e não passa de
        // dois segundos da taxa. Fora disso é erro visível
        // antes de tocar no ponteiro.
        let max_frames = format.sample_rate.saturating_mul(2);
        if buffer_frames == 0 || buffer_frames > max_frames {
            return Err(format!(
                "tamanho de buffer da saída do retorno fora do limite: {buffer_frames} quadros a {} Hz",
                format.sample_rate
            ));
        }
        let buffer_bytes = toma_core::monitor_buffer_bytes(buffer_frames, format.block_align)
            .ok_or_else(|| {
                format!(
                    "buffer da saída do retorno fora do limite: {buffer_frames} quadros, block_align {}",
                    format.block_align
                )
            })?;
        if stop.load(Ordering::SeqCst) || !monitor_generation_is_current(generation) {
            return Err("abertura do retorno cancelada antes de ligar a saída".to_string());
        }
        MONITOR_RATE.store(format.sample_rate, Ordering::Relaxed);
        // Começa com silêncio, com a flag de silêncio do
        // WASAPI, para a saída não tocar lixo ao ligar.
        // Falha aqui é erro de abertura, não segue ligando.
        let data = unsafe { render.GetBuffer(buffer_frames) }
            .map_err(|e| format!("GetBuffer inicial do retorno: {e}"))?;
        if data.is_null() {
            let _ =
                unsafe { render.ReleaseBuffer(buffer_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) };
            return Err("GetBuffer inicial do retorno devolveu ponteiro nulo".to_string());
        }
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, buffer_bytes) };
        bytes.fill(0);
        unsafe { render.ReleaseBuffer(buffer_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) }
            .map_err(|e| format!("ReleaseBuffer inicial do retorno: {e}"))?;
        unsafe { client.Start() }.map_err(|e| format!("IAudioClient::Start retorno: {e}"))?;
        let _ = init_tx.send(Ok((device_name, format.clone())));

        let mut result: Result<(), String> = Ok(());
        while !stop.load(Ordering::SeqCst) {
            if !monitor_generation_is_current(generation) {
                // Uma abertura mais nova assumiu os anéis e a
                // taxa. Esta thread sai sem consumir amostra
                // da nova e sem erro para a tela.
                break;
            }
            unsafe { WaitForSingleObject(event, 200) };
            if stop.load(Ordering::SeqCst) || !monitor_generation_is_current(generation) {
                break;
            }
            let padding = match unsafe { client.GetCurrentPadding() } {
                Ok(p) => p,
                Err(e) => {
                    result = Err(format!("GetCurrentPadding retorno: {e}"));
                    break;
                }
            };
            if padding > buffer_frames {
                result = Err(format!(
                    "GetCurrentPadding do retorno fora do limite: {padding} de {buffer_frames} quadros"
                ));
                break;
            }
            let available = buffer_frames - padding;
            if available == 0 {
                continue;
            }
            let Some(available_bytes) =
                toma_core::monitor_buffer_bytes(available, format.block_align)
            else {
                result = Err(format!(
                    "buffer do retorno fora do limite: {available} quadros, block_align {}",
                    format.block_align
                ));
                break;
            };
            let data = match unsafe { render.GetBuffer(available) } {
                Ok(d) => d,
                Err(e) => {
                    result = Err(format!("GetBuffer retorno: {e}"));
                    break;
                }
            };
            if data.is_null() {
                let _ =
                    unsafe { render.ReleaseBuffer(available, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) };
                result = Err("GetBuffer do retorno devolveu ponteiro nulo".to_string());
                break;
            }
            // A partir daqui o buffer é sempre devolvido com
            // ReleaseBuffer, dê certo ou errado a escrita.
            let mut any_sample = false;
            let mut write_error: Option<String> = None;
            {
                let bytes = unsafe { std::slice::from_raw_parts_mut(data, available_bytes) };
                bytes.fill(0);
                let mut rings = monitor_rings()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                for f in 0..available as usize {
                    let tank = if rings[0].len() >= 2 {
                        Some((
                            rings[0].pop_front().unwrap_or(0.0),
                            rings[0].pop_front().unwrap_or(0.0),
                        ))
                    } else {
                        None
                    };
                    let voice = if rings[1].len() >= 2 {
                        Some((
                            rings[1].pop_front().unwrap_or(0.0),
                            rings[1].pop_front().unwrap_or(0.0),
                        ))
                    } else {
                        None
                    };
                    if tank.is_some() || voice.is_some() {
                        any_sample = true;
                    }
                    let (left, right) = toma_core::monitor_mix_frame(tank, voice);
                    let Some(range) =
                        toma_core::monitor_frame_range(f, format.block_align, available_bytes)
                    else {
                        write_error = Some(format!(
                            "quadro {f} do retorno fora do buffer de {available_bytes} bytes"
                        ));
                        break;
                    };
                    encode_frame(&mut bytes[range], format, left, right);
                }
            }
            // Sem nenhuma amostra, o buffer inteiro é silêncio
            // e vai com a flag de silêncio do WASAPI. Com
            // amostra, flag zero e os quadros sem amostra já
            // estão zerados.
            let flags = if any_sample {
                0
            } else {
                AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
            };
            if let Err(e) = unsafe { render.ReleaseBuffer(available, flags) } {
                result = Err(format!("ReleaseBuffer retorno: {e}"));
                break;
            }
            if let Some(message) = write_error {
                result = Err(message);
                break;
            }
        }
        unsafe {
            let _ = client.Stop();
        }
        result
    }

    fn set_error(shared: &Arc<Shared>, message: String) {
        if let Ok(mut slot) = shared.error.lock() {
            *slot = Some(message);
        }
    }
}
