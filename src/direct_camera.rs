//! Receptor da câmera direta do celular pela rede local.
//!
//! O Toma escuta na rede local, o companheiro do celular
//! conecta com o código de pareamento da tela e manda
//! quadros do protocolo do núcleo. TOMA-CAM/2, o caminho
//! principal, é H.265 ou H.264 Annex B decodificado pelo ffmpeg que
//! já acompanha o app; TOMA-CAM/1, reserva, é JPEG
//! decodificado pela crate image. Nos dois, o quadro vira
//! BGRA e passa pelo buffer de jitter do núcleo, que
//! publica no mesmo FrameSlot da câmera do Windows pelo
//! carimbo de captura, com atraso alvo de cerca de 2 a 3
//! quadros: prévia, selo de fps, contagem de únicos e
//! bomba de gravação funcionam sem caminho paralelo e sem
//! herdar a chegada irregular da rede. Access unit nunca é
//! descartada antes do decodificador, isso quebraria a
//! cadeia H.265 e H.264; quem descarta quadro velho é a
//! publicação, depois de decodificado, contando o descarte.
//!
//! Só fonte conectada aparece: o estado só vira conectado
//! com a apresentação, desconectou volta para esperando com
//! o motivo e o receptor segue escutando para reconectar
//! com o mesmo código, sem reiniciar o Toma. O PC pode
//! desligar a câmera do celular sem desparear, stop_stream,
//! e religar depois, start_stream, com tamanho e rotação
//! novos se o celular virou.

use crate::video_win::FrameSlot;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use toma_core::direct_camera::{
    decode_header, display_filter, parse_control, AdaptiveRate, BitrateMode, DirectCodec,
    DirectControl, DirectHello, DirectStats, JitterPlayout, VideoAdaptiveRate,
    DIRECT_CAMERA_HEADER, DIRECT_CAMERA_PORT,
};

#[derive(Clone, Debug, PartialEq)]
pub enum DirectStatus {
    /// Escutando, nenhum celular conectado. A fonte não
    /// aparece na lista neste estado.
    Waiting,
    Connected {
        name: String,
        width: u32,
        height: u32,
        declared_fps: f64,
        stats: DirectStats,
        /// Rede fraca: nível adaptativo caiu ou nenhum quadro
        /// recente. A tela avisa em vez de 0 fps calado.
        weak: bool,
        level: usize,
        bytes_received: u64,
        /// Taxa entregue medida na última janela, fps e Mbps
        /// reais, para o diagnóstico mostrar o que a rede
        /// sustenta em vez de só o nível pedido.
        delivered_fps: f64,
        delivered_mbps: f64,
        decode_errors: u64,
        frame_age_ms: Option<u64>,
        /// Codec da sessão em uso: H.265, H.264 ou JPEG.
        codec: DirectCodec,
        /// O celular caiu para H.264 porque o H.265 não
        /// passou no teste do aparelho. A tela avisa.
        codec_fallback: bool,
        /// Bitrate que vale agora na v2, kbps: o do nível
        /// da escada no adaptativo, o escolhido no celular
        /// no fixo. Na reserva JPEG é zero, lá o nível pede
        /// fps e tamanho.
        bitrate_kbps: u32,
        /// Modo de bitrate da v2, adaptativo ou fixo com o
        /// valor. Na reserva JPEG é sempre adaptativo.
        bitrate_mode: BitrateMode,
        /// Fixo alto que pode não caber na rede: fps bem
        /// abaixo de 30 sustentado em modo fixo. A tela
        /// avisa, o receptor não troca sozinho.
        fixed_bitrate_warning: bool,
        /// Quadros que o decodificador já publicou na sessão.
        decoded_frames: u64,
        /// Quadros decodificados descartados como velhos
        /// pelo buffer de jitter da publicação. Contam como
        /// descartados na tela, separados dos perdidos na
        /// rede e dos substituídos antes de decodificar.
        jitter_dropped: u64,
        /// Imagem travada em recuperação automática:
        /// decodificador reiniciado, KEYFRAME pedido ao
        /// celular e taxa baixada, sem derrubar a sessão
        /// nem a gravação. A tela avisa enquanto durar;
        /// some quando quadro novo volta a publicar.
        recovering: bool,
        /// Recuperações executadas na sessão.
        recoveries: u64,
    },
    /// Câmera desligada pelo PC com stop_stream: o celular
    /// liberou a câmera, respondeu IDLE e a sessão segue
    /// pareada e ociosa esperando start_stream. A fonte some
    /// da lista neste estado, como se não estivesse conectada.
    Stopped { name: String },
    /// Caiu e está escutando de novo. O motivo vai para a tela
    /// e para o log, reconexões contam quantas vezes voltou.
    Disconnected {
        name: String,
        reason: String,
        reconnects: u64,
    },
}

/// Escritor da sessão atual, compartilhado com a API de
/// stop_stream e start_stream. Toda linha para o celular,
/// RATE, STOP e START, sai por este cadeado, então duas
/// threads nunca intercalam bytes na mesma linha.
type SharedWriter = Arc<Mutex<Option<TcpStream>>>;

pub struct DirectCameraReceiver {
    slot: Arc<FrameSlot>,
    status: Arc<Mutex<DirectStatus>>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    local_addr: SocketAddr,
    /// Código de pareamento vigente, compartilhado com a
    /// thread que escuta: girar o código vale para a próxima
    /// conexão sem derrubar a sessão já pareada.
    code: Arc<Mutex<String>>,
    writer: SharedWriter,
}

impl DirectCameraReceiver {
    /// Começa a escutar. Endereço com porta zero escolhe porta
    /// livre, usado nos testes. Na tela, a porta é a padrão do
    /// protocolo e o endereço é o da rede local.
    pub fn start(bind: &str, code: &str) -> Result<Self, String> {
        let listener =
            TcpListener::bind(bind).map_err(|e| format!("escutar a câmera direta: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("preparar a escuta da câmera direta: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("endereço da câmera direta: {e}"))?;
        let slot = Arc::new(FrameSlot::new());
        let status = Arc::new(Mutex::new(DirectStatus::Waiting));
        let stop = Arc::new(AtomicBool::new(false));
        let writer: SharedWriter = Arc::new(Mutex::new(None));
        let code = Arc::new(Mutex::new(code.to_string()));
        let join = {
            let slot = Arc::clone(&slot);
            let status = Arc::clone(&status);
            let stop = Arc::clone(&stop);
            let writer = Arc::clone(&writer);
            let serve_code = Arc::clone(&code);
            std::thread::Builder::new()
                .name("toma-camera-direta".to_string())
                .spawn(move || serve(listener, serve_code, slot, status, stop, writer))
                .map_err(|e| format!("criar a thread da câmera direta: {e}"))?
        };
        Ok(Self {
            slot,
            status,
            stop,
            join: Some(join),
            local_addr,
            code,
            writer,
        })
    }

    pub fn frame_slot(&self) -> Arc<FrameSlot> {
        Arc::clone(&self.slot)
    }

    pub fn status(&self) -> DirectStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or(DirectStatus::Waiting)
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn code(&self) -> String {
        self.code
            .lock()
            .map(|code| code.clone())
            .unwrap_or_default()
    }

    /// Gira o código de pareamento: a próxima conexão só
    /// entra com o novo, a sessão já pareada continua. Quem
    /// quer derrubar a sessão junto chama drop_session.
    pub fn set_code(&self, code: &str) {
        if let Ok(mut guard) = self.code.lock() {
            *guard = code.to_string();
        }
    }

    /// Derruba a sessão pareada agora, sem parar de escutar:
    /// o celular lê o fim da conexão, libera a câmera e só
    /// volta com o código vigente. Esquecer o aparelho usa
    /// isto junto do código novo.
    pub fn drop_session(&self) -> bool {
        let Ok(mut guard) = self.writer.lock() else {
            return false;
        };
        match guard.take() {
            Some(stream) => {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                true
            }
            None => false,
        }
    }

    /// Endereço para o QR e para digitar no celular, com o IP
    /// da rede local que quem chama descobriu.
    pub fn pairing_payload(&self, lan_ip: &str) -> Option<String> {
        toma_core::direct_camera::pairing_payload(lan_ip, self.local_addr.port(), &self.code())
    }

    /// Manda o celular desligar a câmera sem desparear:
    /// linha STOP, ele libera a câmera e responde o controle
    /// IDLE, a sessão entra em ocioso, o estado vira Stopped
    /// e a fonte some da lista. Devolve se havia sessão
    /// pareada para receber a linha. Seguro chamar de
    /// qualquer thread, e chamar de novo sem sessão ou já
    /// parado não faz mal.
    pub fn stop_stream(&self) -> bool {
        send_line(&self.writer, "STOP\n")
    }

    /// Religa a câmera do celular pareado: linha START, ele
    /// reabre a câmera e responde o controle HELLO com
    /// tamanho de exibição e rotação atuais, e o receptor
    /// reinicia o decodificador com eles, sem reparear.
    /// Devolve se havia sessão pareada para receber a linha.
    pub fn start_stream(&self) -> bool {
        send_line(&self.writer, "START\n")
    }
}

impl Drop for DirectCameraReceiver {
    fn drop(&mut self) {
        // Libera a câmera do celular ao fechar o Toma, sem
        // esperar a resposta: o celular lê o STOP antes do
        // fim da conexão e desliga a câmera dele.
        self.stop_stream();
        // Fecha o socket junto: STOP sozinho depende de o
        // celular ler a linha; o fim da conexão é a segunda
        // garantia de que a câmera dele libera ao fechar.
        self.drop_session();
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn send_line(writer: &SharedWriter, line: &str) -> bool {
    let Ok(mut guard) = writer.lock() else {
        return false;
    };
    match guard.as_mut() {
        Some(stream) => stream.write_all(line.as_bytes()).is_ok() && stream.flush().is_ok(),
        None => false,
    }
}

fn set_status(status: &Arc<Mutex<DirectStatus>>, next: DirectStatus) {
    if let Ok(mut guard) = status.lock() {
        *guard = next;
    }
}

fn serve(
    listener: TcpListener,
    code: Arc<Mutex<String>>,
    slot: Arc<FrameSlot>,
    status: Arc<Mutex<DirectStatus>>,
    stop: Arc<AtomicBool>,
    writer: SharedWriter,
) {
    let mut stats = DirectStats::default();
    let mut reconnects: u64 = 0;
    let mut last_name = String::new();
    while !stop.load(Ordering::SeqCst) {
        let (stream, _peer) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let current_code = code.lock().map(|c| c.clone()).unwrap_or_default();
        // Troca de qualidade no celular fecha a sessão e
        // reconecta com tamanho novo: pânico no teardown ou
        // no decodificador novo vira queda avisada e o
        // receptor segue escutando, nunca derruba o Toma.
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_client(
                stream,
                &current_code,
                &slot,
                &status,
                &stop,
                &writer,
                &mut stats,
            )
        })) {
            Ok(result) => result,
            Err(_) => Ok((
                last_name.clone(),
                "sessão da câmera direta falhou e foi reiniciada".to_string(),
            )),
        };
        // Sessão acabou: STOP e START não têm mais para onde ir.
        if let Ok(mut guard) = writer.lock() {
            *guard = None;
        }
        match result {
            Ok((name, reason)) => {
                // Sessão que pareou e caiu: avisa e volta a
                // escutar para o mesmo celular voltar com o
                // mesmo código.
                reconnects += 1;
                last_name = name;
                stats.reset_sequence();
                set_status(
                    &status,
                    DirectStatus::Disconnected {
                        name: last_name.clone(),
                        reason,
                        reconnects,
                    },
                );
            }
            Err(reason) => {
                if last_name.is_empty() {
                    set_status(&status, DirectStatus::Waiting);
                } else {
                    set_status(
                        &status,
                        DirectStatus::Disconnected {
                            name: last_name.clone(),
                            reason,
                            reconnects,
                        },
                    );
                }
            }
        }
    }
}

/// Controlador de taxa da sessão, conforme o codec: JPEG
/// pede fps e tamanho por nível, H.265 e H.264 pedem o
/// mesmo bitrate na mesma escada.
enum RateCtl {
    Jpeg(AdaptiveRate),
    Video(VideoAdaptiveRate),
}

impl RateCtl {
    fn new(codec: DirectCodec, bitrate_mode: BitrateMode, fps_milli: u32) -> Self {
        match codec {
            DirectCodec::Mjpeg => RateCtl::Jpeg(AdaptiveRate::new()),
            DirectCodec::H264 | DirectCodec::H265 => RateCtl::Video(
                VideoAdaptiveRate::with_mode_target(bitrate_mode, (fps_milli / 1000).clamp(1, 120)),
            ),
        }
    }
    fn bitrate_mode(&self) -> BitrateMode {
        match self {
            RateCtl::Jpeg(_) => BitrateMode::Adaptive,
            RateCtl::Video(rate) => rate.mode(),
        }
    }
    /// Troca de modo pedida pelo celular no meio da
    /// transmissão. Devolve se vale para esta sessão: na
    /// reserva JPEG não há bitrate de codificador e o
    /// controle é ignorado.
    fn set_bitrate_mode(&mut self, mode: BitrateMode) -> bool {
        match self {
            RateCtl::Jpeg(_) => false,
            RateCtl::Video(rate) => {
                rate.set_mode(mode);
                true
            }
        }
    }
    fn fixed_bitrate_warning(&self) -> bool {
        match self {
            RateCtl::Jpeg(_) => false,
            RateCtl::Video(rate) => rate.fixed_warning(),
        }
    }
    fn level(&self) -> usize {
        match self {
            RateCtl::Jpeg(rate) => rate.level(),
            RateCtl::Video(rate) => rate.level(),
        }
    }
    fn weak(&self) -> bool {
        match self {
            RateCtl::Jpeg(rate) => rate.weak(),
            RateCtl::Video(rate) => rate.weak(),
        }
    }
    fn bitrate_kbps(&self) -> u32 {
        match self {
            RateCtl::Jpeg(_) => 0,
            RateCtl::Video(rate) => rate.bitrate_kbps(),
        }
    }
    /// Janela com o descarte de publicação dela: descarte
    /// alto força a descida e nunca conta como janela boa,
    /// regra do núcleo.
    fn observe_window_with_drops(
        &mut self,
        frames: u32,
        window_ms: u32,
        publication_dropped: u32,
    ) -> Option<usize> {
        match self {
            RateCtl::Jpeg(rate) => {
                rate.observe_window_with_drops(frames, window_ms, publication_dropped)
            }
            RateCtl::Video(rate) => {
                rate.observe_window_with_drops(frames, window_ms, publication_dropped)
            }
        }
    }
    /// Desce um nível na hora, recuperação de imagem
    /// travada. No bitrate fixo devolve None: a escolha é
    /// da pessoa no celular e nenhum RATE sai.
    fn force_down(&mut self) -> Option<usize> {
        match self {
            RateCtl::Jpeg(rate) => rate.force_down(),
            RateCtl::Video(rate) => rate.force_down(),
        }
    }
}

/// Estado que as threads de decodificação compartilham com a
/// sessão: tamanho publicado, quadros decodificados, erros
/// e quando o último quadro saiu, para a idade do quadro.
struct DecodeShared {
    dims: Mutex<(u32, u32)>,
    decoded_frames: AtomicU64,
    decode_errors: AtomicU64,
    jitter_dropped: AtomicU64,
    /// Carimbos de captura das access units a caminho do
    /// ffmpeg, na ordem: a saída passthrough é um quadro
    /// por access unit, então o carimbo que entra é o do
    /// quadro que sai. Configuração sozinha não entra. A
    /// geração separa o decodificador atual do anterior
    /// num reinício: a thread de saída velha não rouba
    /// carimbo do novo.
    capture_ts: Mutex<std::collections::VecDeque<(u64, i64)>>,
    capture_gen: AtomicU64,
    /// Milissegundos desde o começo da sessão, u64::MAX
    /// enquanto nenhum quadro foi publicado.
    last_decoded_ms: AtomicU64,
    session_start: Instant,
    /// Recuperação de imagem travada em andamento, para o
    /// aviso visível na tela mesmo gravando.
    recovering: AtomicBool,
    recoveries: AtomicU64,
}

impl DecodeShared {
    fn new(width: u32, height: u32) -> Self {
        Self {
            dims: Mutex::new((width, height)),
            decoded_frames: AtomicU64::new(0),
            decode_errors: AtomicU64::new(0),
            jitter_dropped: AtomicU64::new(0),
            capture_ts: Mutex::new(std::collections::VecDeque::new()),
            capture_gen: AtomicU64::new(0),
            last_decoded_ms: AtomicU64::new(u64::MAX),
            session_start: Instant::now(),
            recovering: AtomicBool::new(false),
            recoveries: AtomicU64::new(0),
        }
    }
    fn published(&self, width: u32, height: u32) {
        if let Ok(mut dims) = self.dims.lock() {
            *dims = (width, height);
        }
        self.decoded_frames.fetch_add(1, Ordering::Relaxed);
        self.last_decoded_ms.store(
            self.session_start.elapsed().as_millis() as u64,
            Ordering::Relaxed,
        );
    }
    fn push_capture(&self, capture_us: i64) {
        if let Ok(mut queue) = self.capture_ts.lock() {
            // Teto alto, cerca de 8 s a 30 fps: estourar é
            // decodificador muito atrás, e o descarte antigo
            // do carimbo mais velho desalinhava todos os
            // seguintes em silêncio, due no futuro e imagem
            // congelada. Estourou, limpa tudo: os próximos
            // quadros saem sem carimbo, ritmo pelo intervalo
            // na publicação, até a fila realinhar.
            if queue.len() >= 256 {
                queue.clear();
            }
            let gen = self.capture_gen.load(Ordering::Relaxed);
            queue.push_back((gen, capture_us));
        }
    }
    /// Carimbo do próximo quadro do decodificador desta
    /// geração. Frente da fila de outra geração não é
    /// roubada: devolve None e o quadro sai sem carimbo.
    fn pop_capture(&self, gen: u64) -> Option<i64> {
        let mut queue = self.capture_ts.lock().ok()?;
        match queue.front() {
            Some((front_gen, _)) if *front_gen == gen => {
                queue.pop_front().map(|(_, capture_us)| capture_us)
            }
            _ => None,
        }
    }
    fn capture_generation(&self) -> u64 {
        self.capture_gen.load(Ordering::Relaxed)
    }
    /// Reinício do decodificador: carimbos do anterior não
    /// valem para o novo, limpa tudo e gira a geração.
    /// Sem girar, para a recuperação contida pela trava
    /// anti-loop: o decodificador continua o mesmo e a
    /// thread de saída dele segue dona dos carimbos novos.
    fn clear_capture(&self, new_generation: bool) {
        if new_generation {
            self.capture_gen.fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(mut queue) = self.capture_ts.lock() {
            queue.clear();
        }
    }
    fn frame_age_ms(&self) -> Option<u64> {
        let last = self.last_decoded_ms.load(Ordering::Relaxed);
        if last == u64::MAX {
            None
        } else {
            Some((self.session_start.elapsed().as_millis() as u64).saturating_sub(last))
        }
    }
    /// Decodificador reiniciado com tamanho novo: o quadro
    /// antigo não conta como recente.
    fn reset_frame_age(&self) {
        self.last_decoded_ms.store(u64::MAX, Ordering::Relaxed);
    }
}

enum SendOutcome {
    Sent,
    /// JPEG atrasado substituído pelo mais novo na fila de um.
    ReplacedStale,
    /// Decodificador morreu. A sessão não cai por isso:
    /// reinicia o decodificador e pede keyframe ao celular.
    Dead,
    /// Fila do decodificador cheia pelo prazo inteiro: ele
    /// parou de consumir, cadeia de bloqueio. Quem chama
    /// reinicia decodificador e publicação, pede keyframe
    /// e baixa a taxa, sem travar o receptor.
    Timeout,
}

/// Decodificador da sessão. JPEG é thread com fila de um
/// quadro, o mais novo; H.265 e H.264 são o ffmpeg ao lado do app com
/// fila curta de access units, porque access unit não pode
/// ser descartada no meio da cadeia sem quebrar a imagem
/// até o próximo keyframe, então a fila cheia segura a
/// leitura e o TCP segura o celular, que é o sinal que o
/// controlador de taxa mede.

/// Quadro já decodificado a caminho da publicação, com o
/// carimbo de captura do celular quando ele é conhecido.
struct DecodedFrame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    capture_us: Option<i64>,
}

/// Publicação com buffer de jitter: thread própria entre o
/// decodificador e o FrameSlot. O decodificador entrega na
/// chegada irregular da rede; esta thread publica pelo
/// carimbo, espaçado, com o atraso alvo do JitterPlayout
/// do núcleo, descartando quadro velho vencido e contando
/// o descarte em jitter_dropped. É o que estabiliza o fps
/// da prévia e o que a bomba de gravação amostra, sem
/// tocar em access unit antes do decodificador.
struct PlayoutHandle {
    tx: Option<SyncSender<DecodedFrame>>,
    join: Option<JoinHandle<()>>,
    discard_on_close: Arc<AtomicBool>,
}

impl PlayoutHandle {
    fn sender(&self) -> SyncSender<DecodedFrame> {
        self.tx.clone().expect("publicação ativa")
    }

    /// Fecha a entrada e espera: a thread publica o quadro
    /// mais novo guardado, conta o resto como descartado e
    /// sai. Nunca pendura o encerramento da sessão.
    fn shutdown(mut self) {
        drop(self.tx.take());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    /// Encerra descartando o guardado, sem publicar quadro
    /// velho: reinício por imagem travada já tem publicação
    /// nova e o quadro do playout velho só mascararia a
    /// idade do quadro para a vigia.
    fn shutdown_discard(mut self) {
        self.discard_on_close.store(true, Ordering::SeqCst);
        drop(self.tx.take());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn spawn_playout(slot: Arc<FrameSlot>, shared: Arc<DecodeShared>, fps_milli: u32) -> PlayoutHandle {
    let (tx, rx) = sync_channel::<DecodedFrame>(8);
    let discard_on_close = Arc::new(AtomicBool::new(false));
    let thread_discard = Arc::clone(&discard_on_close);
    let join = std::thread::Builder::new()
        .name("toma-jitter".to_string())
        .spawn(move || {
            let epoch = Instant::now();
            let now_us = |epoch: Instant| epoch.elapsed().as_micros() as i64;
            let mut playout = JitterPlayout::new(fps_milli);
            let mut pending: std::collections::HashMap<u64, DecodedFrame> =
                std::collections::HashMap::new();
            let mut next_seq: u64 = 0;
            let mut last_capture: Option<i64> = None;
            let mut reported_dropped: u64 = 0;
            let mut report_dropped = |playout: &JitterPlayout, shared: &DecodeShared| {
                if playout.dropped > reported_dropped {
                    shared
                        .jitter_dropped
                        .fetch_add(playout.dropped - reported_dropped, Ordering::Relaxed);
                    reported_dropped = playout.dropped;
                }
            };
            loop {
                let timeout = match playout.next_due_us() {
                    Some(due) => {
                        let wait = due - now_us(epoch);
                        if wait <= 0 {
                            Duration::ZERO
                        } else {
                            Duration::from_micros(wait as u64)
                        }
                    }
                    None => Duration::from_millis(200),
                };
                match rx.recv_timeout(timeout) {
                    Ok(frame) => {
                        let arrival = now_us(epoch);
                        // Sem carimbo conhecido, o quadro
                        // entra um intervalo depois do
                        // anterior: ritmo espaçado mesmo sem
                        // carimbo, nunca rajada.
                        let capture = match frame.capture_us {
                            Some(capture) => capture,
                            None => last_capture
                                .map(|last| last + playout.interval_us())
                                .unwrap_or(arrival),
                        };
                        last_capture = Some(capture);
                        next_seq += 1;
                        playout.push(next_seq, capture, arrival);
                        pending.insert(next_seq, frame);
                        // Quem o buffer descartou sai da
                        // espera junto, sem vazar memória.
                        pending.retain(|seq, _| playout.is_queued(*seq));
                        report_dropped(&playout, &shared);
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        if thread_discard.load(Ordering::SeqCst) {
                            report_dropped(&playout, &shared);
                            return;
                        }
                        if let Some(seq) = playout.flush_newest() {
                            if let Some(frame) = pending.remove(&seq) {
                                slot.publish(frame.width, frame.height, frame.pixels);
                                shared.published(frame.width, frame.height);
                            }
                        }
                        report_dropped(&playout, &shared);
                        return;
                    }
                }
                while let Some(seq) = playout.pop_due(now_us(epoch)) {
                    if let Some(frame) = pending.remove(&seq) {
                        slot.publish(frame.width, frame.height, frame.pixels);
                        shared.published(frame.width, frame.height);
                    }
                }
                report_dropped(&playout, &shared);
            }
        })
        .expect("thread de publicação da câmera direta");
    PlayoutHandle {
        tx: Some(tx),
        join: Some(join),
        discard_on_close,
    }
}

enum DecoderHandle {
    Jpeg {
        pending: Arc<(Mutex<Option<(Vec<u8>, i64)>>, Condvar)>,
        session_done: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    },
    Video {
        tx: Option<SyncSender<Vec<u8>>>,
        dead: Arc<AtomicBool>,
        child: Arc<Mutex<Child>>,
        writer_done: Receiver<()>,
        stdout_join: Option<JoinHandle<()>>,
        stderr_join: Option<JoinHandle<()>>,
    },
}

impl DecoderHandle {
    /// `capture_us` é o carimbo do quadro; configuração
    /// sozinha vai sem carimbo, porque não vira quadro e
    /// não pode consumir o carimbo do próximo.
    fn send(&self, payload: Vec<u8>, capture_us: Option<i64>) -> SendOutcome {
        match self {
            DecoderHandle::Jpeg { pending, .. } => {
                let (lock, cvar) = &**pending;
                let mut guard = lock.lock().unwrap();
                let replaced = guard.is_some();
                *guard = Some((payload, capture_us.unwrap_or(0)));
                cvar.notify_one();
                if replaced {
                    SendOutcome::ReplacedStale
                } else {
                    SendOutcome::Sent
                }
            }
            DecoderHandle::Video { tx, .. } => match tx {
                Some(tx) => match tx.send(payload) {
                    Ok(()) => SendOutcome::Sent,
                    Err(_) => SendOutcome::Dead,
                },
                None => SendOutcome::Dead,
            },
        }
    }

    /// Envio com prazo curto para o decodificador de
    /// vídeo: fila cheia pelo prazo inteiro é Timeout, não
    /// bloqueio indefinido do receptor. Com o receptor
    /// travado em send, janela de taxa, PING e status
    /// paravam juntos e o bitrate ficava no topo com a
    /// imagem congelada. JPEG nunca bloqueia, fila de um
    /// com substituição, e devolve na hora.
    fn send_timeout(
        &self,
        payload: Vec<u8>,
        capture_us: Option<i64>,
        timeout: Duration,
    ) -> SendOutcome {
        match self {
            DecoderHandle::Jpeg { .. } => self.send(payload, capture_us),
            DecoderHandle::Video { tx, dead, .. } => {
                let Some(tx) = tx else {
                    return SendOutcome::Dead;
                };
                use std::sync::mpsc::TrySendError;
                let deadline = Instant::now() + timeout;
                let mut payload = payload;
                loop {
                    match tx.try_send(payload) {
                        Ok(()) => return SendOutcome::Sent,
                        Err(TrySendError::Disconnected(_)) => return SendOutcome::Dead,
                        Err(TrySendError::Full(returned)) => {
                            payload = returned;
                            if dead.load(Ordering::SeqCst) {
                                return SendOutcome::Dead;
                            }
                            if Instant::now() >= deadline {
                                return SendOutcome::Timeout;
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            }
        }
    }

    fn dead(&self) -> bool {
        match self {
            DecoderHandle::Jpeg { .. } => false,
            DecoderHandle::Video { dead, .. } => dead.load(Ordering::SeqCst),
        }
    }

    /// Encerra e espera as threads. No vídeo fecha a entrada
    /// do ffmpeg e dá um prazo para ele entregar os quadros
    /// que já tinha, depois mata se ele travar: encerrar a
    /// sessão nunca pode pendurar o Toma.
    fn shutdown(mut self) {
        match &mut self {
            DecoderHandle::Jpeg {
                pending,
                session_done,
                join,
            } => {
                session_done.store(true, Ordering::SeqCst);
                pending.1.notify_all();
                if let Some(join) = join.take() {
                    let _ = join.join();
                }
            }
            DecoderHandle::Video {
                tx,
                child,
                writer_done,
                stdout_join,
                stderr_join,
                ..
            } => {
                // Sem remetente, a thread escritora drena a
                // fila, fecha a entrada do ffmpeg e avisa.
                drop(tx.take());
                if writer_done
                    .recv_timeout(Duration::from_millis(700))
                    .is_err()
                {
                    if let Ok(mut child) = child.lock() {
                        let _ = child.kill();
                    }
                    let _ = writer_done.recv_timeout(Duration::from_millis(700));
                }
                let deadline = Instant::now() + Duration::from_millis(700);
                loop {
                    let exited = child
                        .lock()
                        .map(|mut child| matches!(child.try_wait(), Ok(Some(_))))
                        .unwrap_or(true);
                    if exited || Instant::now() > deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                if let Ok(mut child) = child.lock() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                if let Some(join) = stdout_join.take() {
                    let _ = join.join();
                }
                if let Some(join) = stderr_join.take() {
                    let _ = join.join();
                }
            }
        }
    }
}

/// Entrega quadro decodificado à publicação sem nunca
/// bloquear quem decodifica. Fila cheia descarta o quadro
/// decodificado e conta em jitter_dropped: descartar
/// depois de decodificar é seguro, não quebra cadeia
/// nenhuma, e é o que quebra a cadeia de bloqueio em que
/// a publicação segurava a thread de saída do ffmpeg, o
/// pipe enchia, o ffmpeg parava de ler a entrada e o
/// receptor inteiro travava com a imagem congelada.
/// Devolve false só quando a publicação acabou, sessão
/// encerrando, e quem chama pode parar de ler.
fn publish_try(
    playout: &SyncSender<DecodedFrame>,
    shared: &DecodeShared,
    frame: DecodedFrame,
) -> bool {
    use std::sync::mpsc::TrySendError;
    match playout.try_send(frame) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            shared.jitter_dropped.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

fn spawn_jpeg_decoder(
    playout: SyncSender<DecodedFrame>,
    shared: Arc<DecodeShared>,
) -> DecoderHandle {
    let pending: Arc<(Mutex<Option<(Vec<u8>, i64)>>, Condvar)> =
        Arc::new((Mutex::new(None), Condvar::new()));
    let session_done = Arc::new(AtomicBool::new(false));
    let join = {
        let pending = Arc::clone(&pending);
        let session_done = Arc::clone(&session_done);
        std::thread::spawn(move || loop {
            let payload = {
                let (lock, cvar) = &*pending;
                let mut guard = lock.lock().unwrap();
                loop {
                    if let Some(p) = guard.take() {
                        break p;
                    }
                    if session_done.load(Ordering::SeqCst) {
                        return;
                    }
                    let (g, _) = cvar
                        .wait_timeout(guard, Duration::from_millis(200))
                        .unwrap();
                    guard = g;
                }
            };
            let (payload, capture_us) = payload;
            match decode_jpeg_bgra(&payload) {
                Some((w, h, bgra)) => {
                    if !publish_try(
                        &playout,
                        &shared,
                        DecodedFrame {
                            width: w,
                            height: h,
                            pixels: bgra,
                            capture_us: Some(capture_us),
                        },
                    ) {
                        return;
                    }
                }
                None => {
                    shared.decode_errors.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    };
    DecoderHandle::Jpeg {
        pending,
        session_done,
        join: Some(join),
    }
}

/// ffmpeg do decodificador H.265 e H.264: o mesmo ao lado do app que
/// a gravação usa. A reserva no PATH com o nome sem .exe é
/// para a prova fora do Windows; no PC dele quem manda é o
/// find_ffmpeg da gravação.
fn find_decoder_ffmpeg() -> Option<PathBuf> {
    if let Some(path) = crate::record::find_ffmpeg() {
        return Some(path);
    }
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        for name in ["ffmpeg", "ffmpeg.exe"] {
            let candidate = dir.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Nenhum processo filho com janela de console, igual à
/// gravação: o ffmpeg decodificando não pode abrir cmd.
fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn spawn_video_decoder(
    ffmpeg: &PathBuf,
    codec: DirectCodec,
    width: u32,
    height: u32,
    rotation: u16,
    playout: SyncSender<DecodedFrame>,
    shared: Arc<DecodeShared>,
) -> Result<DecoderHandle, String> {
    let mut cmd = Command::new(ffmpeg);
    // Sem -fflags nobuffer: provado no ffmpeg 9.1, com ele a
    // sondagem do fluxo cru não acha o vídeo e sai zero
    // quadro. probesize mínimo e low_delay já tiram a espera
    // de sondagem, primeiro quadro em cerca de meio segundo
    // contando a partida do codificador. fps_mode
    // passthrough é um quadro fora para cada access unit
    // dentro, sem duplicar nem descartar por carimbo.
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-flags",
        "low_delay",
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-f",
        codec.ffmpeg_format().unwrap_or("h264"),
        "-i",
        "pipe:0",
        "-an",
        "-vf",
        &display_filter(width, height, rotation),
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bgra",
        "pipe:1",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    no_window(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("abrir o ffmpeg para decodificar {}: {e}", codec.label()))?;
    let mut stdin = child.stdin.take().expect("entrada do ffmpeg");
    let mut stdout = child.stdout.take().expect("saída do ffmpeg");
    let stderr = child.stderr.take().expect("erro do ffmpeg");
    let dead = Arc::new(AtomicBool::new(false));

    // Fila de 8 access units, cerca de 266 ms a 30 fps:
    // absorve a rajada pós-engasgo da rede sem declarar
    // bloqueio, e o prazo de envio declara o resto.
    let (tx, rx) = sync_channel::<Vec<u8>>(8);
    let (done_tx, writer_done) = std::sync::mpsc::channel::<()>();
    {
        let dead = Arc::clone(&dead);
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            while let Ok(au) = rx.recv() {
                if stdin.write_all(&au).is_err() {
                    shared.decode_errors.fetch_add(1, Ordering::Relaxed);
                    dead.store(true, Ordering::SeqCst);
                    break;
                }
            }
            drop(stdin);
            let _ = done_tx.send(());
        });
    }
    let stdout_join = {
        let dead = Arc::clone(&dead);
        let shared = Arc::clone(&shared);
        let capture_gen = shared.capture_generation();
        std::thread::spawn(move || {
            let frame_len = width as usize * height as usize * 4;
            let mut buffer = vec![0u8; frame_len];
            loop {
                match read_exact_or_eof(&mut stdout, &mut buffer) {
                    Ok(true) => {
                        // Alfa forçado: BGRA do ffmpeg pode
                        // vir com alfa zero e a prévia some.
                        for pixel in buffer.chunks_exact_mut(4) {
                            pixel[3] = 255;
                        }
                        let frame = DecodedFrame {
                            width,
                            height,
                            pixels: buffer.clone(),
                            capture_us: shared.pop_capture(capture_gen),
                        };
                        // Nunca bloqueia no playout: fila
                        // cheia descarta o decodificado e
                        // esta thread segue drenando o pipe
                        // do ffmpeg, que segue lendo a
                        // entrada. Era o elo que travava a
                        // cadeia inteira.
                        if !publish_try(&playout, &shared, frame) {
                            break;
                        }
                    }
                    Ok(false) => break,
                    Err(_) => {
                        shared.decode_errors.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                }
            }
            dead.store(true, Ordering::SeqCst);
        })
    };
    let stderr_join = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            // Drena o erro do ffmpeg contando linha de erro
            // de decodificação, sem deixar o pipe encher e
            // travar o decodificador.
            for line in BufReader::new(stderr).lines() {
                match line {
                    Ok(line) if !line.trim().is_empty() => {
                        shared.decode_errors.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        })
    };
    Ok(DecoderHandle::Video {
        tx: Some(tx),
        dead,
        child: Arc::new(Mutex::new(child)),
        writer_done,
        stdout_join: Some(stdout_join),
        stderr_join: Some(stderr_join),
    })
}

/// Decodificador e publicação juntos: toda partida ou
/// reinício, apresentação, HELLO e troca de codec, cria os
/// dois e encerra os dois na ordem decodificador depois
/// publicação, para o quadro mais novo guardado ainda sair.
fn spawn_decoder_and_playout(
    codec: DirectCodec,
    ffmpeg: Option<&PathBuf>,
    width: u32,
    height: u32,
    rotation: u16,
    fps_milli: u32,
    slot: &Arc<FrameSlot>,
    shared: &Arc<DecodeShared>,
) -> Result<(DecoderHandle, PlayoutHandle), String> {
    let playout = spawn_playout(Arc::clone(slot), Arc::clone(shared), fps_milli);
    let decoder = match codec {
        DirectCodec::Mjpeg => spawn_jpeg_decoder(playout.sender(), Arc::clone(shared)),
        DirectCodec::H264 | DirectCodec::H265 => match spawn_video_decoder(
            ffmpeg.expect("ffmpeg conferido para o codec de vídeo"),
            codec,
            width,
            height,
            rotation,
            playout.sender(),
            Arc::clone(shared),
        ) {
            Ok(decoder) => decoder,
            Err(reason) => {
                playout.shutdown();
                return Err(reason);
            }
        },
    };
    Ok((decoder, playout))
}

/// Lê um quadro inteiro do pipe. Fim limpo entre quadros é
/// Ok(false); fim no meio de um quadro é erro.
fn read_exact_or_eof(reader: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<bool> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => {
                return if filled == 0 {
                    Ok(false)
                } else {
                    Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof))
                };
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn publish_connected(
    status: &Arc<Mutex<DirectStatus>>,
    hello: &DirectHello,
    rate: &RateCtl,
    stats: &DirectStats,
    bytes_received: u64,
    delivered_fps: f64,
    delivered_mbps: f64,
    shared: &DecodeShared,
    no_frame: bool,
) {
    let (width, height) = shared
        .dims
        .lock()
        .map(|dims| *dims)
        .unwrap_or((hello.width, hello.height));
    set_status(
        status,
        DirectStatus::Connected {
            name: hello.name.clone(),
            width,
            height,
            declared_fps: hello.fps_milli as f64 / 1000.0,
            stats: *stats,
            weak: rate.weak() || no_frame,
            level: rate.level(),
            bytes_received,
            delivered_fps,
            delivered_mbps,
            decode_errors: shared.decode_errors.load(Ordering::Relaxed),
            frame_age_ms: shared.frame_age_ms(),
            codec: hello.codec,
            codec_fallback: hello.codec_fallback,
            bitrate_kbps: rate.bitrate_kbps(),
            bitrate_mode: rate.bitrate_mode(),
            fixed_bitrate_warning: rate.fixed_bitrate_warning(),
            decoded_frames: shared.decoded_frames.load(Ordering::Relaxed),
            jitter_dropped: shared.jitter_dropped.load(Ordering::Relaxed),
            recovering: shared.recovering.load(Ordering::Relaxed),
            recoveries: shared.recoveries.load(Ordering::Relaxed),
        },
    );
}

/// Recuperação de imagem travada dentro da sessão: estado
/// da trava anti-loop e da espera por keyframe.
#[derive(Default)]
struct Recovery {
    /// Última recuperação executada, para a trava de no
    /// máximo uma a cada 5 s.
    last_at: Option<Instant>,
    /// Descartando access unit até keyframe com config,
    /// depois de reiniciar o decodificador. JPEG nunca
    /// espera: cada quadro decodifica sozinho.
    waiting_keyframe: bool,
    /// Configuração sozinha já entregue ao decodificador
    /// novo desde o reinício: o keyframe seguinte vale
    /// mesmo sem a flag de config nele.
    config_sent: bool,
    /// Reinícios seguidos sem nenhum quadro publicado
    /// depois deles. Três sem voltar encerra a sessão e o
    /// celular reconecta do zero, em vez de reiniciar para
    /// sempre com a imagem congelada.
    restarts_without_frame: u32,
    frames_at_last_restart: u64,
}

/// Prazo do envio ao decodificador antes de declarar a
/// cadeia de bloqueio e recuperar. 750 ms, não 250: na
/// prova de fluxo o prazo curto estourava na partida do
/// ffmpeg, primeiro quadro em cerca de meio segundo, e
/// sob carga de decodificação, e cada recuperação falsa
/// descartava access unit até o keyframe seguinte. O
/// prazo continua curto perto da vigia de 2,5 s e o
/// receptor nunca trava nele além disso.
const DECODER_SEND_TIMEOUT: Duration = Duration::from_millis(750);
/// Imagem travada: access unit chegando e nenhum quadro
/// publicado há mais que isto dispara a recuperação.
const STUCK_FRAME_AGE: Duration = Duration::from_millis(2500);
/// Trava anti-loop da recuperação.
const RECOVERY_MIN_INTERVAL: Duration = Duration::from_secs(5);

/// Recupera a imagem travada sem derrubar a sessão:
/// reinicia decodificador e publicação, descarta access
/// unit até keyframe com config, manda a linha KEYFRAME
/// ao celular, que pede quadro de sincronização ao
/// codificador, e baixa um nível adaptativo com RATE. No
/// bitrate fixo nenhum RATE sai. Companheiro antigo ignora
/// a linha desconhecida e o keyframe periódico dele, a
/// cada 2 s, destrava do mesmo jeito.
///
/// O encerramento do par velho roda em thread separada:
/// decodificador travado pode levar o prazo de drenagem
/// para morrer e o receptor segue lendo, com janela de
/// taxa, PING e status vivos. A geração de carimbos
/// separa a saída velha da nova.
///
/// Devolve Err com o motivo quando a sessão tem que cair:
/// celular fechou ao receber a linha, decodificador novo
/// não abriu, ou três reinícios sem publicar quadro.
#[allow(clippy::too_many_arguments)]
fn recover_decoder(
    reason: &str,
    recovery: &mut Recovery,
    decoder: &mut Option<DecoderHandle>,
    playout: &mut Option<PlayoutHandle>,
    hello: &DirectHello,
    ffmpeg: Option<&PathBuf>,
    slot: &Arc<FrameSlot>,
    shared: &Arc<DecodeShared>,
    rate: &mut RateCtl,
    shared_writer: &SharedWriter,
) -> Result<(), String> {
    recovery.waiting_keyframe = hello.codec.is_video_codec();
    recovery.config_sent = false;
    // Aviso visível desde a detecção, inclusive quando a
    // trava anti-loop segura o reinício: imagem travada
    // nunca é silenciosa, nem gravando.
    shared.recovering.store(true, Ordering::Relaxed);
    if let Some(last) = recovery.last_at {
        if last.elapsed() < RECOVERY_MIN_INTERVAL {
            // Trava anti-loop: access unit segue descartada
            // até keyframe e o receptor segue vivo; o
            // próximo prazo ou janela depois dos 5 s
            // recupera de verdade. Carimbos da leva
            // descartada saem para não desalinhar.
            shared.clear_capture(false);
            crate::windows::log_janela(&format!(
                "câmera direta: recuperação contida pela trava anti-loop ({reason})"
            ));
            return Ok(());
        }
    }
    let decoded = shared.decoded_frames.load(Ordering::Relaxed);
    if recovery.last_at.is_some() && decoded == recovery.frames_at_last_restart {
        recovery.restarts_without_frame += 1;
    } else {
        recovery.restarts_without_frame = 0;
    }
    if recovery.restarts_without_frame >= 3 {
        return Err(format!(
            "decodificador {} não voltou depois de reinícios sem quadro publicado ({reason})",
            hello.codec.label()
        ));
    }
    recovery.last_at = Some(Instant::now());
    recovery.frames_at_last_restart = decoded;
    shared.recoveries.fetch_add(1, Ordering::Relaxed);
    shared.clear_capture(true);
    shared.reset_frame_age();
    let (new_decoder, new_playout) = spawn_decoder_and_playout(
        hello.codec,
        ffmpeg,
        hello.width,
        hello.height,
        hello.rotation,
        hello.fps_milli,
        slot,
        shared,
    )?;
    if let Some(old_decoder) = decoder.replace(new_decoder) {
        let old_playout = playout.replace(new_playout);
        std::thread::spawn(move || {
            old_decoder.shutdown();
            if let Some(old_playout) = old_playout {
                old_playout.shutdown_discard();
            }
        });
    } else {
        *playout = Some(new_playout);
    }
    if !send_line(
        shared_writer,
        "KEYFRAME
",
    ) {
        return Err("celular fechou ao receber KEYFRAME".to_string());
    }
    let level = rate.force_down();
    if let Some(level) = level {
        if !send_line(
            shared_writer,
            &format!(
                "RATE {level}
"
            ),
        ) {
            return Err("celular fechou ao receber RATE".to_string());
        }
    }
    crate::windows::log_janela(&format!(
        "câmera direta: recuperação de imagem travada ({reason}); decodificador reiniciado, KEYFRAME pedido, nível {} ({} kbps), reinícios sem quadro {}",
        rate.level(),
        rate.bitrate_kbps(),
        recovery.restarts_without_frame
    ));
    Ok(())
}

/// Uma sessão do celular. Devolve o nome quando pareou,
/// erro com motivo quando nem pareou.
///
/// Correção do teste real dele, conectado com 0 quadros: o
/// estado vira conectado já na apresentação, com contadores
/// visíveis mesmo em zero; leitura e decodificação são
/// threads separadas; e o receptor mede a taxa que chega e
/// pede nível menor ao celular por `RATE n`. Na v2 o nível
/// é bitrate do codec de vídeo, H.265 ou H.264, na reserva
/// JPEG é fps e tamanho.
///
/// STOP e START desligam e religam a câmera dentro da
/// sessão: IDLE põe a sessão ociosa com o decodificador
/// encerrado, HELLO de controle reinicia o decodificador
/// com tamanho, rotação e codec novos quando o HELLO traz
/// codec, sem reparear e sem os quadros de controle
/// contarem como vídeo.
fn handle_client(
    stream: TcpStream,
    code: &str,
    slot: &Arc<FrameSlot>,
    status: &Arc<Mutex<DirectStatus>>,
    stop: &Arc<AtomicBool>,
    shared_writer: &SharedWriter,
    stats: &mut DirectStats,
) -> Result<(String, String), String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| format!("preparar a conexão: {e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("preparar a conexão: {e}"))?;
    let mut reader = BufReader::with_capacity(64 * 1024, stream);

    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("ler a apresentação do celular: {e}"))?;
    let mut hello = toma_core::direct_camera::parse_hello(&line)
        .ok_or_else(|| "apresentação inválida".to_string())?;
    if hello.code != code {
        let _ = writer.write_all(b"ERR pairing\n");
        return Err("código de pareamento errado".to_string());
    }
    // Sem ffmpeg não há decodificação de vídeo: recusa
    // nomeando o codec, para o celular cair para a reserva
    // JPEG em vez de conectar e mostrar 0 fps calado.
    let mut ffmpeg = if hello.codec.is_video_codec() {
        match find_decoder_ffmpeg() {
            Some(path) => Some(path),
            None => {
                let _ = writer.write_all(b"ERR ffmpeg\n");
                return Err(format!(
                    "ffmpeg não encontrado ao lado do Toma para decodificar {}",
                    hello.codec.label()
                ));
            }
        }
    } else {
        None
    };
    let mut rate = RateCtl::new(hello.codec, hello.bitrate_mode, hello.fps_milli);
    let version = if hello.codec == DirectCodec::Mjpeg {
        1
    } else {
        2
    };
    // No fixo a confirmação vai sem RATE: mandar nível de
    // adaptação atropelaria o bitrate escolhido no celular.
    let ok_line = if rate.bitrate_mode().is_fixed() {
        format!("OK TOMA-CAM/{version}\n")
    } else {
        format!("OK TOMA-CAM/{version} RATE {}\n", rate.level())
    };
    writer
        .write_all(ok_line.as_bytes())
        .map_err(|e| format!("confirmar o pareamento: {e}"))?;
    // Daqui em diante toda linha sai pelo escritor
    // compartilhado, RATE da sessão e STOP e START da API.
    if let Ok(mut guard) = shared_writer.lock() {
        *guard = Some(writer);
    }
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(500)))
        .map_err(|e| format!("preparar a recepção: {e}"))?;

    let shared = Arc::new(DecodeShared::new(hello.width, hello.height));
    let (decoder, playout) = match spawn_decoder_and_playout(
        hello.codec,
        ffmpeg.as_ref(),
        hello.width,
        hello.height,
        hello.rotation,
        hello.fps_milli,
        slot,
        &shared,
    ) {
        Ok(pair) => pair,
        Err(reason) => return Err(reason),
    };
    let mut decoder: Option<DecoderHandle> = Some(decoder);
    let mut playout: Option<PlayoutHandle> = Some(playout);
    // Conectado já na apresentação: 0 quadros aparece com
    // contador e aviso, nunca espera calada.
    publish_connected(status, &hello, &rate, stats, 0, 0.0, 0.0, &shared, false);

    // Leitura retomável: prazo de 500 ms NÃO pode descartar
    // bytes já lidos. O código anterior usava read_exact e,
    // num quadro que levava mais que o prazo para chegar,
    // os bytes parciais sumiam, o fluxo dessincronizava e a
    // sessão caía com 0 fps, igual ao teste real dele mesmo
    // com a câmera do Windows provando rede e celular bons.
    // Aqui cabeçalho e carga guardam o progresso entre prazos.
    let mut idle = false;
    let mut header = [0u8; DIRECT_CAMERA_HEADER];
    let mut header_filled = 0usize;
    let mut frame_header: Option<toma_core::direct_camera::DirectFrameHeader> = None;
    let mut payload: Vec<u8> = Vec::new();
    let mut payload_filled = 0usize;
    let mut bytes_received: u64 = 0;
    let mut window_start = Instant::now();
    let mut window_frames: u32 = 0;
    let mut window_bytes: u64 = 0;
    let mut delivered_fps = 0.0f64;
    let mut delivered_mbps = 0.0f64;
    let mut last_frame_at: Option<Instant> = None;
    let mut active_since = Instant::now();
    let mut last_ping_at = Instant::now();
    // Access units de vídeo recebidas na janela, incluindo
    // as descartadas esperando keyframe: é o sinal de que
    // o celular está mandando para a vigia de imagem
    // travada, separado dos quadros que contaram entrega.
    let mut window_aus: u32 = 0;
    // Descarte de publicação no começo da janela, para a
    // janela medir o descarte dela e forçar descida.
    let mut window_jitter_start = shared.jitter_dropped.load(Ordering::Relaxed);
    let mut recovery = Recovery::default();
    let result = loop {
        if stop.load(Ordering::SeqCst) {
            break Ok((hello.name.clone(), "receptor desligado".to_string()));
        }
        // Batimento para o celular: sem PING por alguns
        // segundos ele sabe que o Toma sumiu e libera a
        // câmera sozinho, mesmo com socket meio aberto.
        if last_ping_at.elapsed() >= Duration::from_secs(2) {
            last_ping_at = Instant::now();
            if !send_line(shared_writer, "PING\n") {
                break Ok((
                    hello.name.clone(),
                    "celular fechou ao receber PING".to_string(),
                ));
            }
        }
        if !idle && window_start.elapsed() >= Duration::from_secs(1) {
            // Janela normalizada pela duração real: a leitura
            // bloqueada estica a janela além de 1 s e a conta
            // antiga comparava quadros crus contra o fps
            // pedido, medindo errado nos dois sentidos.
            let window_ms = window_start.elapsed().as_millis() as u32;
            delivered_fps = window_frames as f64 * 1000.0 / window_ms as f64;
            delivered_mbps = window_bytes as f64 * 8.0 / window_ms as f64 / 1000.0;
            // A janela conta o descarte de publicação dela:
            // rajada pós-bloqueio com descarte alto não é
            // janela boa e força a descida, regra do núcleo.
            let jitter_now = shared.jitter_dropped.load(Ordering::Relaxed);
            let publication_dropped = jitter_now
                .saturating_sub(window_jitter_start)
                .min(u32::MAX as u64) as u32;
            if let Some(level) =
                rate.observe_window_with_drops(window_frames, window_ms, publication_dropped)
            {
                if !send_line(shared_writer, &format!("RATE {level}\n")) {
                    break Ok((
                        hello.name.clone(),
                        "celular fechou ao receber RATE".to_string(),
                    ));
                }
            }
            let aus_arriving = window_aus > 0;
            window_frames = 0;
            window_bytes = 0;
            window_aus = 0;
            window_jitter_start = jitter_now;
            window_start = Instant::now();
            // Quadro novo publicado depois do reinício é a
            // imagem de volta: o aviso de recuperação sai.
            // A bomba de gravação, que duplicava o último
            // quadro no buraco, volta aos únicos sozinha
            // quando a sequência do slot anda, sem a
            // gravação ter parado em nenhum momento.
            if shared.recovering.load(Ordering::Relaxed)
                && recovery.last_at.is_some()
                && shared.decoded_frames.load(Ordering::Relaxed) > recovery.frames_at_last_restart
            {
                shared.recovering.store(false, Ordering::Relaxed);
                crate::windows::log_janela(
                    "câmera direta: imagem voltou depois da recuperação, gravação seguiu sem parar",
                );
            }
            let no_frame = last_frame_at
                .map(|t| t.elapsed() > Duration::from_secs(2))
                .unwrap_or(active_since.elapsed() > Duration::from_secs(2));
            publish_connected(
                status,
                &hello,
                &rate,
                stats,
                bytes_received,
                delivered_fps,
                delivered_mbps,
                &shared,
                no_frame,
            );
            // Vigia de imagem travada: access unit chegando
            // e nenhum quadro publicado há mais de 2,5 s, ou
            // decodificador morto, recupera na sessão em vez
            // de congelar ou derrubar. A base da idade sem
            // quadro nenhum é a partida ou a última
            // recuperação, para o decodificador novo ter o
            // tempo de abrir antes de ser declarado travado.
            let decoder_dead = decoder.as_ref().map(|d| d.dead()).unwrap_or(false);
            let stuck_age_ms = match shared.frame_age_ms() {
                Some(age) => Some(age),
                None => {
                    let basis = recovery.last_at.unwrap_or(active_since);
                    Some(basis.elapsed().as_millis() as u64)
                }
            };
            let stuck = aus_arriving
                && stuck_age_ms
                    .map(|age| age > STUCK_FRAME_AGE.as_millis() as u64)
                    .unwrap_or(false);
            if decoder_dead || stuck {
                let reason = if decoder_dead {
                    format!("decodificador {} parou", hello.codec.label())
                } else {
                    format!(
                        "imagem travada, access unit chegando e quadro publicado há {} ms",
                        stuck_age_ms.unwrap_or(0)
                    )
                };
                if let Err(reason) = recover_decoder(
                    &reason,
                    &mut recovery,
                    &mut decoder,
                    &mut playout,
                    &hello,
                    ffmpeg.as_ref(),
                    slot,
                    &shared,
                    &mut rate,
                    shared_writer,
                ) {
                    break Ok((hello.name.clone(), reason));
                }
                publish_connected(
                    status,
                    &hello,
                    &rate,
                    stats,
                    bytes_received,
                    delivered_fps,
                    delivered_mbps,
                    &shared,
                    true,
                );
            }
        }
        // Um read por volta, no destino certo, preservando parcial.
        let read_result = if frame_header.is_none() {
            reader.read(&mut header[header_filled..])
        } else {
            reader.read(&mut payload[payload_filled..])
        };
        match read_result {
            Ok(0) => {
                let where_ = if frame_header.is_none() {
                    format!(
                        "celular fechou a conexão ({header_filled} de {} bytes do cabeçalho)",
                        DIRECT_CAMERA_HEADER
                    )
                } else {
                    format!(
                        "celular fechou no meio do quadro ({payload_filled} de {} bytes)",
                        payload.len()
                    )
                };
                break Ok((hello.name.clone(), where_));
            }
            Ok(n) => {
                bytes_received += n as u64;
                if frame_header.is_none() {
                    header_filled += n;
                    if header_filled < DIRECT_CAMERA_HEADER {
                        continue;
                    }
                    let Some(frame) = decode_header(&header) else {
                        break Ok((
                            hello.name.clone(),
                            format!(
                                "cabeçalho inválido, fluxo dessincronizado (seq {}, tamanho {})",
                                u64::from_be_bytes(header[0..8].try_into().unwrap()),
                                u32::from_be_bytes(header[16..20].try_into().unwrap())
                            ),
                        ));
                    };
                    payload.resize(frame.len as usize, 0);
                    payload_filled = 0;
                    frame_header = Some(frame);
                    continue;
                }
                payload_filled += n;
                if payload_filled < payload.len() {
                    continue;
                }
                let frame = frame_header.take().unwrap();
                header_filled = 0;
                payload_filled = 0;

                if frame.is_control() {
                    // Controle ocupa sequência, não conta
                    // como quadro de vídeo nem entra na janela.
                    if !stats.observe_nonframe(frame.seq) {
                        continue;
                    }
                    match parse_control(&payload) {
                        Some(DirectControl::Idle) => {
                            idle = true;
                            recovery = Recovery::default();
                            shared.recovering.store(false, Ordering::Relaxed);
                            // Libera o decodificador junto com
                            // a câmera, qualquer codec; a sessão
                            // segue pareada esperando o START.
                            if let Some(decoder) = decoder.take() {
                                decoder.shutdown();
                            }
                            if let Some(playout) = playout.take() {
                                playout.shutdown();
                            }
                            set_status(
                                status,
                                DirectStatus::Stopped {
                                    name: hello.name.clone(),
                                },
                            );
                        }
                        Some(DirectControl::Hello {
                            width,
                            height,
                            rotation,
                            bitrate_mode,
                            codec,
                            codec_fallback,
                            fps_milli,
                        }) => {
                            if let Some(fps_milli) = fps_milli {
                                hello.fps_milli = fps_milli;
                            }
                            hello.width = width;
                            hello.height = height;
                            hello.rotation = rotation;
                            if let Some(mode) = bitrate_mode {
                                hello.bitrate_mode = mode;
                            }
                            // Codec novo no HELLO vale na hora,
                            // com decodificador reiniciado no
                            // formato certo; sem codec no HELLO
                            // fica o da apresentação, como no
                            // companheiro atual. O aviso de
                            // fallback acompanha o campo quando
                            // ele vem, limpa ao trocar de codec
                            // sem o campo e fica se nada mudou.
                            let previous_codec = hello.codec;
                            if let Some(new_codec) = codec {
                                hello.codec = new_codec;
                            }
                            hello.codec_fallback = match codec_fallback {
                                Some(fallback) => fallback,
                                None if codec.is_some() && codec != Some(previous_codec) => false,
                                None if hello.codec != DirectCodec::H264 => false,
                                None => hello.codec_fallback,
                            };
                            if hello.codec != DirectCodec::H264 {
                                hello.codec_fallback = false;
                            }
                            if hello.codec.is_video_codec() && ffmpeg.is_none() {
                                ffmpeg = find_decoder_ffmpeg();
                                if ffmpeg.is_none() {
                                    break Ok((
                                        hello.name.clone(),
                                        format!(
                                            "ffmpeg não encontrado ao lado do Toma para decodificar {}",
                                            hello.codec.label()
                                        ),
                                    ));
                                }
                            }
                            if let Ok(mut dims) = shared.dims.lock() {
                                *dims = (width, height);
                            }
                            shared.reset_frame_age();
                            if let Some(decoder) = decoder.take() {
                                decoder.shutdown();
                            }
                            if let Some(old_playout) = playout.take() {
                                old_playout.shutdown();
                            }
                            match spawn_decoder_and_playout(
                                hello.codec,
                                ffmpeg.as_ref(),
                                width,
                                height,
                                rotation,
                                hello.fps_milli,
                                slot,
                                &shared,
                            ) {
                                Ok((new_decoder, new_playout)) => {
                                    decoder = Some(new_decoder);
                                    playout = Some(new_playout);
                                }
                                Err(reason) => {
                                    break Ok((hello.name.clone(), reason));
                                }
                            }
                            // Câmera reaberta é partida nova:
                            // taxa do nível inicial, sequência
                            // pode recomeçar, contadores da
                            // sessão continuam. O modo de
                            // bitrate escolhido no celular fica,
                            // fixo continua fixo sem RATE.
                            rate = RateCtl::new(hello.codec, hello.bitrate_mode, hello.fps_milli);
                            stats.reset_sequence();
                            recovery = Recovery::default();
                            shared.recovering.store(false, Ordering::Relaxed);
                            window_aus = 0;
                            window_jitter_start = shared.jitter_dropped.load(Ordering::Relaxed);
                            idle = false;
                            active_since = Instant::now();
                            last_frame_at = None;
                            window_frames = 0;
                            window_bytes = 0;
                            window_start = Instant::now();
                            delivered_fps = 0.0;
                            delivered_mbps = 0.0;
                            publish_connected(
                                status,
                                &hello,
                                &rate,
                                stats,
                                bytes_received,
                                delivered_fps,
                                delivered_mbps,
                                &shared,
                                false,
                            );
                        }
                        Some(DirectControl::Bitrate(mode)) => {
                            // Troca de bitrate no meio da
                            // transmissão, sem reparear e sem
                            // reiniciar o decodificador. Janela
                            // recomeça para não medir os dois
                            // modos misturados, e o estado novo
                            // aparece na tela na hora.
                            if rate.set_bitrate_mode(mode) {
                                hello.bitrate_mode = mode;
                                if idle {
                                    // Câmera desligada pelo PC:
                                    // o modo novo fica guardado
                                    // para o START, a fonte
                                    // continua fora da lista.
                                    continue;
                                }
                                window_frames = 0;
                                window_bytes = 0;
                                window_start = Instant::now();
                                if !mode.is_fixed()
                                    && !send_line(
                                        shared_writer,
                                        &format!("RATE {}\n", rate.level()),
                                    )
                                {
                                    break Ok((
                                        hello.name.clone(),
                                        "celular fechou ao receber RATE".to_string(),
                                    ));
                                }
                                publish_connected(
                                    status,
                                    &hello,
                                    &rate,
                                    stats,
                                    bytes_received,
                                    delivered_fps,
                                    delivered_mbps,
                                    &shared,
                                    false,
                                );
                            }
                        }
                        None => {
                            shared.decode_errors.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    continue;
                }

                if frame.is_config_only() {
                    // Configuração sozinha, SPS/PPS ou VPS/SPS/PPS: vai ao decodificador,
                    // não contam quadro nem fps entregue.
                    // Esperando keyframe depois de um reinício,
                    // ela é bem-vinda no decodificador novo e
                    // o keyframe seguinte vale mesmo sem a
                    // flag de config nele.
                    if stats.observe_nonframe(frame.seq) && !idle {
                        let outcome = decoder
                            .as_ref()
                            .map(|d| d.send_timeout(payload.clone(), None, DECODER_SEND_TIMEOUT));
                        match outcome {
                            Some(SendOutcome::Sent) | Some(SendOutcome::ReplacedStale) => {
                                recovery.config_sent = true;
                            }
                            Some(SendOutcome::Dead) | Some(SendOutcome::Timeout) => {
                                let reason = format!(
                                    "decodificador {} não aceitou a configuração",
                                    hello.codec.label()
                                );
                                if let Err(reason) = recover_decoder(
                                    &reason,
                                    &mut recovery,
                                    &mut decoder,
                                    &mut playout,
                                    &hello,
                                    ffmpeg.as_ref(),
                                    slot,
                                    &shared,
                                    &mut rate,
                                    shared_writer,
                                ) {
                                    break Ok((hello.name.clone(), reason));
                                }
                            }
                            None => {}
                        }
                    }
                    continue;
                }

                if !stats.observe(frame.seq) {
                    continue;
                }
                if idle {
                    // Quadro de vídeo com a câmera desligada
                    // pelo PC: conta a sequência e descarta,
                    // a fonte continua fora da lista.
                    stats.stale_dropped += 1;
                    continue;
                }
                last_frame_at = Some(Instant::now());
                window_aus += 1;
                // Depois de um reinício, access unit sem
                // keyframe com config é descartada sem entrar
                // no decodificador novo nem na conta de
                // entrega: cadeia quebrada não decodifica e
                // contar como entregue era o que mantinha a
                // taxa no topo com a imagem travada. O
                // keyframe pedido pela linha KEYFRAME, ou o
                // periódico do celular, destrava.
                if recovery.waiting_keyframe
                    && !(frame.is_keyframe()
                        && (frame.flags & toma_core::direct_camera::FLAG_CONFIG != 0
                            || recovery.config_sent))
                {
                    stats.stale_dropped += 1;
                    continue;
                }
                if frame.is_keyframe() {
                    recovery.waiting_keyframe = false;
                }
                window_frames += 1;
                window_bytes += payload.len() as u64;
                if hello.codec.is_video_codec() {
                    shared.push_capture(frame.timestamp_us as i64);
                }
                // Envio com prazo: fila cheia por 250 ms é a
                // cadeia de bloqueio, recupera reiniciando
                // decodificador e publicação em vez de travar
                // o receptor inteiro neste send.
                match decoder.as_ref().map(|d| {
                    d.send_timeout(
                        payload.clone(),
                        Some(frame.timestamp_us as i64),
                        DECODER_SEND_TIMEOUT,
                    )
                }) {
                    Some(SendOutcome::ReplacedStale) => stats.stale_dropped += 1,
                    Some(SendOutcome::Sent) => {}
                    Some(SendOutcome::Dead) | Some(SendOutcome::Timeout) | None => {
                        // A access unit não entrou: não conta
                        // como entregue na janela.
                        window_frames -= 1;
                        window_bytes -= payload.len() as u64;
                        let reason = format!(
                            "decodificador {} não aceitou access unit no prazo",
                            hello.codec.label()
                        );
                        if let Err(reason) = recover_decoder(
                            &reason,
                            &mut recovery,
                            &mut decoder,
                            &mut playout,
                            &hello,
                            ffmpeg.as_ref(),
                            slot,
                            &shared,
                            &mut rate,
                            shared_writer,
                        ) {
                            break Ok((hello.name.clone(), reason));
                        }
                    }
                }
                // Status publica na janela de 1 s, não a cada quadro.
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // Prazo só acorda a janela de taxa; parcial
                // fica. Ocioso por STOP não tem prazo: a
                // sessão espera o START o tempo que for.
                if !idle
                    && active_since.elapsed() > Duration::from_secs(15)
                    && last_frame_at
                        .map(|t| t.elapsed() > Duration::from_secs(15))
                        .unwrap_or(true)
                {
                    break Ok((
                        hello.name.clone(),
                        format!(
                            "sem quadro completo por 15 s ({} bytes recebidos, nível {})",
                            bytes_received,
                            rate.level()
                        ),
                    ));
                }
                continue;
            }
            // Sinal interrompendo a leitura não é queda de
            // conexão, tenta de novo com o parcial guardado.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => break Ok((hello.name.clone(), format!("erro de leitura: {e}"))),
        }
    };
    // Sessão encerrando por qualquer motivo, sem quadro,
    // erro ou receptor desligado: STOP antes de fechar para
    // o celular liberar a câmera em vez de seguir capturando
    // e reconectando para o vazio.
    // STOP só quando o PC encerra com socket vivo. Celular
    // fechou para trocar qualidade ou leitura caiu: STOP no
    // socket morto só segura o teardown e atrasa a reconexão
    // com o tamanho novo além do prazo do hello.
    let peer_gone = result
        .as_ref()
        .map(|(_, reason)| {
            reason.starts_with("celular fechou")
                || reason.starts_with("erro de leitura")
                || reason.contains("fechou a conexão")
        })
        .unwrap_or(false);
    if !idle && !peer_gone {
        send_line(shared_writer, "STOP\n");
    }
    if let Some(decoder) = decoder.take() {
        decoder.shutdown();
    }
    if let Some(playout) = playout.take() {
        playout.shutdown();
    }
    result
}

/// JPEG do celular para BGRA8 com alfa 255, mesmo formato do
/// quadro da câmera do Windows.
fn decode_jpeg_bgra(payload: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let image = image::load_from_memory(payload).ok()?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    Some((width, height, bgra))
}

/// Endereço padrão de escuta na rede local.
pub fn default_bind() -> String {
    format!("0.0.0.0:{DIRECT_CAMERA_PORT}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use toma_core::direct_camera::{
        control_bitrate_payload, control_hello_payload, control_hello_payload_codec,
        control_idle_payload, encode_header, flags_for_au, h264_flags_for_au, hello_line,
        hello_line_v2, hello_line_v2_bitrate, hello_line_v2_codec, AnnexBAuSplitter, BitrateMode,
        DirectFrameHeader, FLAG_CONTROL, H264_RATE_KBPS,
    };

    fn jpeg_frame(width: u32, height: u32, shade: u8) -> Vec<u8> {
        let image = image::RgbImage::from_pixel(width, height, image::Rgb([shade, 80, 40]));
        let mut out = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
        encoder
            .encode_image(&image)
            .expect("codificar JPEG de teste");
        out
    }

    fn send_session(addr: SocketAddr, code: &str, frames: u64) {
        let mut stream = TcpStream::connect(addr).expect("conectar no receptor");
        stream
            .write_all(hello_line(code, 320, 180, 30000, "Galaxy S25+").as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut reply)
            .unwrap();
        assert!(reply.starts_with("OK TOMA-CAM/1 RATE "), "{reply}");
        for seq in 1..=frames {
            let payload = jpeg_frame(320, 180, (seq * 30) as u8);
            let header = encode_header(DirectFrameHeader {
                seq,
                timestamp_us: seq * 33_333,
                len: payload.len() as u32,
                flags: 0,
            });
            stream.write_all(&header).unwrap();
            stream.write_all(&payload).unwrap();
        }
        // Fecha a sessão como o celular caindo da rede.
        drop(stream);
    }

    fn wait_status(receiver: &DirectCameraReceiver, want: &str) -> DirectStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = receiver.status();
            let matched = match (&status, want) {
                (DirectStatus::Connected { .. }, "connected") => true,
                (DirectStatus::Disconnected { .. }, "disconnected") => true,
                (DirectStatus::Stopped { .. }, "stopped") => true,
                _ => false,
            };
            if matched || Instant::now() > deadline {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn recebe_quadros_e_reconecta_com_o_mesmo_codigo() {
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let addr = receiver.local_addr();

        send_session(addr, "234567", 5);
        let status = wait_status(&receiver, "disconnected");
        match status {
            DirectStatus::Disconnected {
                name, reconnects, ..
            } => {
                assert_eq!(name, "Galaxy S25+");
                assert_eq!(reconnects, 1);
            }
            other => panic!("esperava desconectado com aviso, veio {other:?}"),
        }
        let frame = receiver
            .frame_slot()
            .latest()
            .expect("quadro publicado no FrameSlot");
        assert_eq!((frame.width, frame.height), (320, 180));
        // A fila de um quadro pode substituir atrasado sob
        // carga, então o publicado pode ser menos que os 5
        // recebidos; o que não pode é não publicar nada.
        assert!(frame.seq >= 1);
        let first_seq = frame.seq;
        assert_eq!(frame.pixels.len(), 320 * 180 * 4);
        assert_eq!(frame.pixels[3], 255, "alfa forçado");

        // Reconexão com o mesmo código, sequência recomeçando.
        send_session(addr, "234567", 3);
        let status = wait_status(&receiver, "disconnected");
        match status {
            DirectStatus::Disconnected { reconnects, .. } => assert_eq!(reconnects, 2),
            other => panic!("esperava segunda desconexão, veio {other:?}"),
        }
        assert!(receiver.frame_slot().latest().unwrap().seq > first_seq);
    }

    #[test]
    fn rajada_irregular_descarta_velho_no_jitter_e_publica() {
        // Chegada em rajada com carimbo espaçado a 30 fps:
        // a fila de publicação tem teto, o velho conta
        // descartado por jitter e o resto publica espaçado,
        // sem rajada de quadros atrasados no FrameSlot.
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .write_all(hello_line("234567", 320, 180, 30000, "Galaxy S25+").as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut reply)
            .unwrap();
        assert!(reply.starts_with("OK TOMA-CAM/1 RATE "));
        // Rajada sem pausa e quadro pequeno, decodifica
        // rápido: a chegada fica muito à frente do carimbo
        // espaçado e a fila de publicação tem que descartar
        // o velho contando, nunca acumular atraso. Com a
        // publicação sem bloqueio o descarte pode vir da
        // fila cheia do try_send ou do teto do jitter, os
        // dois contam no mesmo jitter_dropped.
        for seq in 1..=24u64 {
            let payload = jpeg_frame(160, 90, (seq * 10) as u8);
            let header = encode_header(DirectFrameHeader {
                seq,
                timestamp_us: seq * 33_333,
                len: payload.len() as u32,
                flags: 0,
            });
            stream.write_all(&header).unwrap();
            stream.write_all(&payload).unwrap();
        }
        // Espera a publicação drenar pelo carimbo.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut jitter_dropped = 0;
        let mut decoded_frames = 0;
        while Instant::now() < deadline {
            if let DirectStatus::Connected {
                jitter_dropped: dropped,
                decoded_frames: decoded,
                ..
            } = receiver.status()
            {
                jitter_dropped = dropped;
                decoded_frames = decoded;
                if decoded + dropped >= 16 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(decoded_frames >= 4, "publicados: {decoded_frames}");
        assert!(
            jitter_dropped >= 1,
            "descartados por jitter: {jitter_dropped}"
        );
        assert!(receiver.frame_slot().latest().is_some());
        drop(stream);
    }

    #[test]
    fn quadro_fragmentado_lento_nao_dessincroniza() {
        // Regressão do teste real: quadro chegando em pedaços
        // com pausa maior que o prazo de leitura de 500 ms.
        // read_exact perdia o parcial e caía com 0 fps.
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .write_all(hello_line("234567", 320, 180, 30000, "Galaxy S25+").as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut reply)
            .unwrap();
        assert!(reply.starts_with("OK TOMA-CAM/1 RATE "));
        for seq in 1..=3u64 {
            let payload = jpeg_frame(320, 180, (seq * 40) as u8);
            let header = encode_header(DirectFrameHeader {
                seq,
                timestamp_us: seq * 33_333,
                len: payload.len() as u32,
                flags: 0,
            });
            // Cabeçalho em dois pedaços com pausa > prazo.
            stream.write_all(&header[..5]).unwrap();
            std::thread::sleep(Duration::from_millis(700));
            stream.write_all(&header[5..]).unwrap();
            // Carga em pedaços com pausa > prazo no meio.
            let half = payload.len() / 2;
            stream.write_all(&payload[..half]).unwrap();
            std::thread::sleep(Duration::from_millis(700));
            stream.write_all(&payload[half..]).unwrap();
        }
        drop(stream);
        let status = wait_status(&receiver, "disconnected");
        match status {
            DirectStatus::Disconnected { reason, .. } => {
                assert!(reason.contains("fechou"), "{reason}");
            }
            other => panic!("esperava desconectado, veio {other:?}"),
        }
        assert_eq!(receiver.frame_slot().latest().unwrap().seq, 3);
    }

    #[test]
    fn codigo_errado_nao_conecta() {
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .write_all(hello_line("999999", 320, 180, 30000, "Intruso").as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        assert_eq!(reply, "ERR pairing\n");
        assert_eq!(receiver.status(), DirectStatus::Waiting);
        assert!(receiver.frame_slot().latest().is_none());
        assert!(!receiver.stop_stream(), "sem sessão, STOP não tem destino");
        assert!(
            !receiver.start_stream(),
            "sem sessão, START não tem destino"
        );
    }

    /// Access units de verdade geradas pelo ffmpeg do
    /// sistema, como o celular mandaria. Sem ffmpeg ou sem
    /// o codificador, o teste da v2 não tem o que provar e
    /// sai calado.
    fn video_access_units(codec: DirectCodec) -> Option<Vec<Vec<u8>>> {
        let ffmpeg = find_decoder_ffmpeg()?;
        let (encoder, params_key, params) = match codec {
            DirectCodec::H265 => (
                "libx265",
                "-x265-params",
                "repeat-headers=1:keyint=15:min-keyint=15:scenecut=0",
            ),
            _ => ("libx264", "-x264-params", "repeat-headers=1:scenecut=0"),
        };
        let output = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=0.5",
                "-c:v",
                encoder,
                "-preset",
                "veryfast",
                "-tune",
                "zerolatency",
                "-g",
                "15",
                params_key,
                params,
                "-f",
                codec.ffmpeg_format()?,
                "pipe:1",
            ])
            .output()
            .ok()?;
        if !output.status.success() || output.stdout.is_empty() {
            return None;
        }
        let mut splitter = AnnexBAuSplitter::with_codec(codec);
        let mut aus = splitter.feed(&output.stdout);
        aus.extend(splitter.flush());
        if aus.len() < 10 {
            return None;
        }
        Some(aus)
    }

    fn h264_access_units() -> Option<Vec<Vec<u8>>> {
        video_access_units(DirectCodec::H264)
    }

    fn send_au(stream: &mut TcpStream, seq: u64, payload: &[u8], flags: u32) {
        let header = encode_header(DirectFrameHeader {
            seq,
            timestamp_us: seq * 33_333,
            len: payload.len() as u32,
            flags,
        });
        stream.write_all(&header).unwrap();
        stream.write_all(payload).unwrap();
    }

    /// Lê linhas do receptor até a esperada, pulando RATE.
    fn wait_line(reader: &mut BufReader<TcpStream>, want: &str) -> bool {
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return false,
                Ok(_) if line.trim() == want => return true,
                Ok(_) => continue,
            }
        }
    }

    fn wait_decoded(receiver: &DirectCameraReceiver, at_least: u64) -> DirectStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = receiver.status();
            if let DirectStatus::Connected { decoded_frames, .. } = status {
                if decoded_frames >= at_least {
                    return status;
                }
            }
            if Instant::now() > deadline {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn h264_decodifica_para_o_slot_e_stop_start_sem_reparear() {
        let Some(aus) = h264_access_units() else {
            return;
        };
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        stream
            .write_all(hello_line_v2("234567", 320, 180, 30000, 0, "Galaxy S25+").as_bytes())
            .unwrap();
        let mut reply = String::new();
        lines.read_line(&mut reply).unwrap();
        assert_eq!(reply, "OK TOMA-CAM/2 RATE 1\n", "nível inicial 5 Mbps");

        let mut seq = 0u64;
        for au in &aus {
            seq += 1;
            send_au(&mut stream, seq, au, h264_flags_for_au(au));
        }
        let status = wait_decoded(&receiver, aus.len() as u64 - 2);
        match status {
            DirectStatus::Connected {
                codec,
                bitrate_kbps,
                level,
                stats,
                width,
                height,
                ..
            } => {
                assert_eq!(codec, DirectCodec::H264);
                // O nível pode ter descido no silêncio depois
                // dos 15 quadros de uma vez; o bitrate tem que
                // ser o do nível mostrado.
                assert_eq!(bitrate_kbps, H264_RATE_KBPS[level]);
                assert_eq!((width, height), (320, 180));
                assert_eq!(stats.unique, aus.len() as u64);
            }
            other => panic!("esperava conectado H.264, veio {other:?}"),
        }
        let frame = receiver
            .frame_slot()
            .latest()
            .expect("quadro H.264 no slot");
        assert_eq!((frame.width, frame.height), (320, 180));
        assert_eq!(frame.pixels.len(), 320 * 180 * 4);
        assert_eq!(frame.pixels[3], 255, "alfa forçado");

        // STOP pelo PC: celular libera a câmera, responde
        // IDLE e a fonte some, sessão continua pareada.
        assert!(receiver.stop_stream());
        assert!(wait_line(&mut lines, "STOP"), "celular recebeu STOP");
        seq += 1;
        send_au(&mut stream, seq, &control_idle_payload(), FLAG_CONTROL);
        match wait_status(&receiver, "stopped") {
            DirectStatus::Stopped { name } => assert_eq!(name, "Galaxy S25+"),
            other => panic!("esperava parado pelo PC, veio {other:?}"),
        }

        // START com o celular virado: HELLO de controle com
        // exibição em pé e rotação 90, decodificador novo
        // sem reparear, controle não conta como vídeo.
        assert!(receiver.start_stream());
        assert!(wait_line(&mut lines, "START"), "celular recebeu START");
        seq += 1;
        send_au(
            &mut stream,
            seq,
            &control_hello_payload(180, 320, 90),
            FLAG_CONTROL,
        );
        for au in &aus {
            seq += 1;
            send_au(&mut stream, seq, au, h264_flags_for_au(au));
        }
        // Espera a segunda leva inteira entrar: dimensões
        // novas, únicos das duas levas e decodificação.
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            let status = receiver.status();
            let settled = matches!(
                &status,
                DirectStatus::Connected { width: 180, height: 320, stats, decoded_frames, .. }
                    if stats.unique == 2 * aus.len() as u64
                        && *decoded_frames >= 2 * aus.len() as u64 - 2
            );
            if settled || Instant::now() > deadline {
                break status;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        match status {
            DirectStatus::Connected {
                stats,
                width,
                height,
                ..
            } => {
                assert_eq!((width, height), (180, 320), "exibição em pé após o START");
                assert_eq!(
                    stats.unique,
                    2 * aus.len() as u64,
                    "IDLE e HELLO não contam como quadro"
                );
                assert_eq!(stats.dropped, 0);
            }
            other => panic!("esperava conectado após START, veio {other:?}"),
        }
        let frame = receiver
            .frame_slot()
            .latest()
            .expect("quadro girado no slot");
        assert_eq!((frame.width, frame.height), (180, 320));

        // Fechar o receptor manda STOP para liberar a câmera
        // do celular ao fechar o Toma.
        drop(receiver);
        assert!(wait_line(&mut lines, "STOP"), "Drop mandou STOP");
    }

    #[test]
    fn ping_de_batimento_e_fechar_manda_stop_e_fecha_socket() {
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(6)))
            .unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        stream
            .write_all(hello_line("234567", 320, 180, 30000, "Galaxy S25+").as_bytes())
            .unwrap();
        let mut reply = String::new();
        lines.read_line(&mut reply).unwrap();
        assert!(reply.starts_with("OK TOMA-CAM/1"), "{reply}");
        // Batimento chega sem quadro nenhum: é ele que diz ao
        // celular que o Toma ainda está aberto.
        assert!(wait_line(&mut lines, "PING"), "celular recebeu PING");
        // Fechar o receptor: STOP e fim da conexão, para a
        // câmera do celular liberar sem depender de uma
        // linha só.
        drop(receiver);
        assert!(wait_line(&mut lines, "STOP"), "fechar mandou STOP");
        let mut rest = String::new();
        let read = lines.read_line(&mut rest).unwrap_or(0);
        assert_eq!(read, 0, "socket fechou depois do STOP: {rest:?}");
    }

    #[test]
    fn bitrate_fixo_sem_rate_e_troca_no_meio_da_transmissao() {
        let Some(aus) = h264_access_units() else {
            return;
        };
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        // Apresentação em fixo: confirmação sem RATE.
        stream
            .write_all(
                hello_line_v2_bitrate(
                    "234567",
                    320,
                    180,
                    30000,
                    0,
                    BitrateMode::Fixed { kbps: 12000 },
                    "Galaxy S25+",
                )
                .as_bytes(),
            )
            .unwrap();
        let mut reply = String::new();
        lines.read_line(&mut reply).unwrap();
        assert_eq!(
            reply, "OK TOMA-CAM/2\n",
            "fixo não recebe RATE na confirmação"
        );
        let mut seq = 0u64;
        for au in &aus {
            seq += 1;
            send_au(&mut stream, seq, au, h264_flags_for_au(au));
        }
        match wait_decoded(&receiver, 1) {
            DirectStatus::Connected {
                bitrate_mode,
                bitrate_kbps,
                fixed_bitrate_warning,
                ..
            } => {
                assert_eq!(bitrate_mode, BitrateMode::Fixed { kbps: 12000 });
                assert_eq!(bitrate_kbps, 12000);
                assert!(!fixed_bitrate_warning);
            }
            other => panic!("esperava conectado em fixo, veio {other:?}"),
        }
        // Troca para adaptativo sem reparear: o receptor
        // manda o nível da escada na hora.
        seq += 1;
        send_au(
            &mut stream,
            seq,
            &control_bitrate_payload(BitrateMode::Adaptive),
            FLAG_CONTROL,
        );
        let mut line = String::new();
        lines.read_line(&mut line).unwrap();
        assert!(line.starts_with("RATE "), "adaptativo recebe RATE: {line}");
        // Volta para fixo com outro valor: estado atualiza e
        // nenhum RATE sai, nem com as janelas de 1 s passando
        // sem quadro novo.
        seq += 1;
        send_au(
            &mut stream,
            seq,
            &control_bitrate_payload(BitrateMode::Fixed { kbps: 9000 }),
            FLAG_CONTROL,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match receiver.status() {
                DirectStatus::Connected {
                    bitrate_mode: BitrateMode::Fixed { kbps: 9000 },
                    bitrate_kbps: 9000,
                    ..
                } => break,
                _ if Instant::now() > deadline => {
                    panic!("modo fixo novo não apareceu no estado")
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        stream
            .set_read_timeout(Some(Duration::from_millis(1600)))
            .unwrap();
        lines
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(1600)))
            .unwrap();
        // PING de batimento e KEYFRAME de recuperação são
        // linhas legítimas em modo fixo; RATE é que nunca
        // pode sair.
        loop {
            let mut line = String::new();
            match lines.read_line(&mut line) {
                Ok(0) => panic!("conexão fechou em modo fixo"),
                Ok(_) if line.starts_with("RATE ") => {
                    panic!("RATE saiu em modo fixo: {line}")
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        drop(receiver);
    }

    #[test]
    fn h265_decodifica_e_hello_troca_de_codec_sem_reparear() {
        let (Some(h264_aus), Some(h265_aus)) = (
            video_access_units(DirectCodec::H264),
            video_access_units(DirectCodec::H265),
        ) else {
            return;
        };
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        // Começa em H.264 com fallback do HEVC anunciado.
        stream
            .write_all(
                hello_line_v2_codec(
                    "234567",
                    320,
                    180,
                    30000,
                    DirectCodec::H264,
                    0,
                    BitrateMode::Adaptive,
                    true,
                    "Galaxy S25+",
                )
                .as_bytes(),
            )
            .unwrap();
        let mut reply = String::new();
        lines.read_line(&mut reply).unwrap();
        assert_eq!(reply, "OK TOMA-CAM/2 RATE 1\n");
        let mut seq = 0u64;
        for au in &h264_aus {
            seq += 1;
            send_au(&mut stream, seq, au, flags_for_au(DirectCodec::H264, au));
        }
        match wait_decoded(&receiver, h264_aus.len() as u64 - 2) {
            DirectStatus::Connected {
                codec,
                codec_fallback,
                bitrate_kbps,
                level,
                ..
            } => {
                assert_eq!(codec, DirectCodec::H264);
                assert!(codec_fallback, "fallback aparece no estado");
                assert_eq!(bitrate_kbps, H264_RATE_KBPS[level], "mesma escada");
            }
            other => panic!("esperava conectado H.264 com fallback, veio {other:?}"),
        }
        // STOP e START com codec novo no HELLO: decodificador
        // reinicia em H.265, fallback limpa, sem reparear.
        assert!(receiver.stop_stream());
        assert!(wait_line(&mut lines, "STOP"));
        seq += 1;
        send_au(&mut stream, seq, &control_idle_payload(), FLAG_CONTROL);
        assert!(matches!(
            wait_status(&receiver, "stopped"),
            DirectStatus::Stopped { .. }
        ));
        assert!(receiver.start_stream());
        assert!(wait_line(&mut lines, "START"));
        seq += 1;
        send_au(
            &mut stream,
            seq,
            &control_hello_payload_codec(320, 180, 0, DirectCodec::H265, false),
            FLAG_CONTROL,
        );
        for au in &h265_aus {
            seq += 1;
            send_au(&mut stream, seq, au, flags_for_au(DirectCodec::H265, au));
        }
        let total = (h264_aus.len() + h265_aus.len()) as u64;
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            let status = receiver.status();
            let settled = matches!(
                &status,
                DirectStatus::Connected { codec: DirectCodec::H265, codec_fallback: false, stats, decoded_frames, .. }
                    if stats.unique == total && *decoded_frames >= total - 2
            );
            if settled || Instant::now() > deadline {
                break status;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        match status {
            DirectStatus::Connected {
                codec,
                codec_fallback,
                stats,
                width,
                height,
                ..
            } => {
                assert_eq!(codec, DirectCodec::H265);
                assert!(!codec_fallback, "H.265 em uso limpa o aviso");
                assert_eq!(stats.unique, total, "controle não conta como quadro");
                assert_eq!((width, height), (320, 180));
            }
            other => panic!("esperava conectado H.265 após HELLO, veio {other:?}"),
        }
        let frame = receiver
            .frame_slot()
            .latest()
            .expect("quadro H.265 no slot");
        assert_eq!((frame.width, frame.height), (320, 180));
        assert_eq!(frame.pixels[3], 255, "alfa forçado");
        drop(receiver);
    }

    #[test]
    fn publicacao_cheia_descarta_decodificado_sem_bloquear() {
        // Elo central da cadeia de bloqueio: fila de
        // publicação cheia descarta o quadro decodificado e
        // conta, quem decodifica segue drenando o pipe.
        let shared = DecodeShared::new(320, 180);
        let (tx, rx) = sync_channel::<DecodedFrame>(1);
        let frame = |shade: u8| DecodedFrame {
            width: 2,
            height: 2,
            pixels: vec![shade; 16],
            capture_us: None,
        };
        assert!(publish_try(&tx, &shared, frame(1)));
        assert!(
            publish_try(&tx, &shared, frame(2)),
            "fila cheia não bloqueia nem mata quem decodifica"
        );
        assert_eq!(shared.jitter_dropped.load(Ordering::Relaxed), 1);
        assert_eq!(rx.recv().unwrap().pixels[0], 1, "o guardado é o primeiro");
        drop(rx);
        assert!(
            !publish_try(&tx, &shared, frame(3)),
            "publicação encerrada avisa para parar de ler"
        );
    }

    #[test]
    fn carimbos_estourando_limpam_tudo_sem_desalinhar() {
        let shared = DecodeShared::new(320, 180);
        for capture in 0..300i64 {
            shared.push_capture(capture * 33_333);
        }
        // Estourou o teto e limpou tudo: o primeiro carimbo
        // que sai não é o mais velho deslocado em silêncio,
        // a fila recomeçou do estouro.
        let first = shared.pop_capture(0).expect("carimbo depois do estouro");
        assert!(first >= 256 * 33_333, "primeiro depois da limpeza: {first}");
        // Geração errada não rouba carimbo do decodificador
        // novo depois de um reinício.
        shared.clear_capture(true);
        shared.push_capture(9_999);
        assert_eq!(shared.pop_capture(0), None, "geração velha não rouba");
        assert_eq!(shared.pop_capture(1), Some(9_999));
    }

    #[test]
    fn imagem_travada_recupera_com_keyframe_e_taxa_menor() {
        // Access unit chegando sem quadro publicado: a vigia
        // reinicia o decodificador, manda KEYFRAME e baixa
        // a taxa, e o keyframe com config seguinte volta a
        // publicar na mesma sessão, sem reconectar.
        let Some(aus) = h264_access_units() else {
            return;
        };
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let mut stream = TcpStream::connect(receiver.local_addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        stream
            .write_all(hello_line_v2("234567", 320, 180, 30000, 0, "Galaxy S25+").as_bytes())
            .unwrap();
        let mut reply = String::new();
        lines.read_line(&mut reply).unwrap();
        assert_eq!(reply, "OK TOMA-CAM/2 RATE 1\n");
        // Linhas do receptor coletadas em thread separada:
        // PING, RATE e KEYFRAME chegam enquanto mandamos.
        let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || loop {
            let mut line = String::new();
            match lines.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    if line_tx.send(line.trim().to_string()).is_err() {
                        return;
                    }
                }
            }
        });
        let mut seq = 0u64;
        // Primeiros quadros de verdade, keyframe e
        // seguintes: imagem publicada e gravando antes de
        // travar, como no relato dele.
        for au in aus.iter().take(6) {
            seq += 1;
            send_au(&mut stream, seq, au, h264_flags_for_au(au));
            std::thread::sleep(Duration::from_millis(33));
        }
        let decoded_before = match wait_decoded(&receiver, 2) {
            DirectStatus::Connected { decoded_frames, .. } => decoded_frames,
            other => panic!("esperava conectado, veio {other:?}"),
        };
        assert!(
            decoded_before >= 2,
            "imagem publicada antes de travar: {decoded_before}"
        );
        assert!(
            receiver.frame_slot().latest().is_some(),
            "quadro no slot antes de travar"
        );
        // Bomba de gravação simulada, mesma amostragem da
        // bomba real em main.rs: lê o slot a 30 fps,
        // sequência nova conta único, repetida conta
        // duplicado e o último quadro é escrito sempre.
        // Gravando, o travamento não pode parar a escrita
        // nem derrubar o arquivo; a recuperação acontece
        // por baixo e os únicos voltam quando a imagem
        // volta.
        let pump_written = Arc::new(AtomicU64::new(0));
        let pump_unique = Arc::new(AtomicU64::new(0));
        let pump_duplicated = Arc::new(AtomicU64::new(0));
        let pump_stop = Arc::new(AtomicBool::new(false));
        let pump_join = {
            let slot = receiver.frame_slot();
            let written = Arc::clone(&pump_written);
            let unique = Arc::clone(&pump_unique);
            let duplicated = Arc::clone(&pump_duplicated);
            let stop = Arc::clone(&pump_stop);
            std::thread::spawn(move || {
                let mut last_seq = 0u64;
                let mut have_frame = false;
                while !stop.load(Ordering::SeqCst) {
                    if let Some(frame) = slot.latest() {
                        have_frame = true;
                        if frame.seq != last_seq {
                            last_seq = frame.seq;
                            unique.fetch_add(1, Ordering::Relaxed);
                        } else {
                            duplicated.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    if have_frame {
                        written.fetch_add(1, Ordering::Relaxed);
                    }
                    std::thread::sleep(Duration::from_millis(33));
                }
            })
        };
        std::thread::sleep(Duration::from_millis(200));
        let pump_at_stuck = (
            pump_written.load(Ordering::Relaxed),
            pump_unique.load(Ordering::Relaxed),
            pump_duplicated.load(Ordering::Relaxed),
        );
        // Lixo com cara de slice: chega a 30 fps, nunca
        // publica. A imagem trava com AU chegando, igual ao
        // defeito, e a vigia tem que recuperar sozinha.
        let junk = {
            let mut junk = vec![0u8, 0, 0, 1, 0x41];
            junk.extend(std::iter::repeat(0x88).take(200));
            junk
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_keyframe = false;
        let mut saw_rate_down = false;
        while Instant::now() < deadline && !saw_keyframe {
            seq += 1;
            send_au(&mut stream, seq, &junk, 0);
            while let Ok(line) = line_rx.try_recv() {
                if line == "KEYFRAME" {
                    saw_keyframe = true;
                }
                if line.starts_with("RATE ") {
                    saw_rate_down = true;
                }
            }
            std::thread::sleep(Duration::from_millis(33));
        }
        assert!(saw_keyframe, "vigia mandou KEYFRAME ao celular");
        // RATE de descida pode chegar logo depois do
        // KEYFRAME; espera curta por ele.
        let rate_deadline = Instant::now() + Duration::from_secs(2);
        while !saw_rate_down && Instant::now() < rate_deadline {
            if let Ok(line) = line_rx.recv_timeout(Duration::from_millis(200)) {
                if line.starts_with("RATE ") {
                    saw_rate_down = true;
                }
            }
        }
        assert!(saw_rate_down, "recuperação baixou o nível adaptativo");
        // Gravando durante o travamento: a bomba seguiu
        // escrevendo, duplicando o último quadro, e o
        // estado avisa a recuperação em vez de congelar
        // calado.
        let pump_at_keyframe = (
            pump_written.load(Ordering::Relaxed),
            pump_unique.load(Ordering::Relaxed),
            pump_duplicated.load(Ordering::Relaxed),
        );
        eprintln!(
            "bomba gravando no travamento: escritos {} -> {}, únicos {} -> {}, duplicados {} -> {}",
            pump_at_stuck.0,
            pump_at_keyframe.0,
            pump_at_stuck.1,
            pump_at_keyframe.1,
            pump_at_stuck.2,
            pump_at_keyframe.2
        );
        assert!(
            pump_at_keyframe.0 > pump_at_stuck.0 + 30,
            "gravação seguiu escrevendo durante o travamento"
        );
        assert!(
            pump_at_keyframe.2 > pump_at_stuck.2 + 30,
            "bomba duplicou o último quadro no buraco"
        );
        match receiver.status() {
            DirectStatus::Connected {
                recovering,
                recoveries,
                ..
            } => {
                assert!(recovering, "aviso de recuperação visível no estado");
                assert!(recoveries >= 1, "recuperação contada: {recoveries}");
            }
            other => panic!("esperava conectado recuperando, veio {other:?}"),
        }
        // Keyframe com config destrava: volta a publicar na
        // mesma sessão. Access unit sem keyframe antes dele
        // é descartada esperando, não quebra a cadeia nova.
        seq += 1;
        send_au(&mut stream, seq, &junk, 0);
        for au in &aus {
            seq += 1;
            send_au(&mut stream, seq, au, h264_flags_for_au(au));
            std::thread::sleep(Duration::from_millis(33));
        }
        let status = wait_decoded(&receiver, decoded_before + 3);
        match status {
            DirectStatus::Connected {
                decoded_frames,
                level,
                ..
            } => {
                assert!(
                    decoded_frames >= decoded_before + 3,
                    "voltou a publicar depois do KEYFRAME: {decoded_frames}"
                );
                assert!(level >= 1, "nível depois da recuperação: {level}");
            }
            other => panic!("esperava conectado recuperado, veio {other:?}"),
        }
        // Únicos da bomba voltam a subir e o aviso de
        // recuperação sai quando a imagem volta, tudo na
        // mesma gravação simulada, sem parar a bomba.
        let resume_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let unique_now = pump_unique.load(Ordering::Relaxed);
            let recovering_now = matches!(
                receiver.status(),
                DirectStatus::Connected {
                    recovering: true,
                    ..
                }
            );
            if unique_now > pump_at_keyframe.1 + 2 && !recovering_now {
                break;
            }
            assert!(
                Instant::now() < resume_deadline,
                "únicos não voltaram ou aviso não saiu: únicos {unique_now}, recuperando {recovering_now}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        eprintln!(
            "bomba depois da recuperação: escritos {}, únicos {}, duplicados {}",
            pump_written.load(Ordering::Relaxed),
            pump_unique.load(Ordering::Relaxed),
            pump_duplicated.load(Ordering::Relaxed)
        );
        pump_stop.store(true, Ordering::SeqCst);
        let _ = pump_join.join();
        drop(receiver);
    }

    #[test]
    fn girar_codigo_e_derrubar_sessao_para_esquecer_aparelho() {
        let receiver =
            DirectCameraReceiver::start("127.0.0.1:0", "234567").expect("receptor de teste");
        let addr = receiver.local_addr();
        send_session(addr, "234567", 2);
        let _ = wait_status(&receiver, "disconnected");
        // Código novo vale para a próxima conexão e derrubar
        // a sessão não para de escutar.
        receiver.set_code("654321");
        assert_eq!(receiver.code(), "654321");
        assert!(!receiver.drop_session(), "sem sessão viva, nada a derrubar");
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(hello_line("234567", 320, 180, 30000, "Galaxy S25+").as_bytes())
            .unwrap();
        let mut reply = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut reply)
            .unwrap();
        assert_eq!(reply, "ERR pairing\n", "código velho não entra mais");
        drop(stream);
        send_session(addr, "654321", 2);
        match wait_status(&receiver, "disconnected") {
            DirectStatus::Disconnected { reconnects, .. } => assert_eq!(reconnects, 2),
            other => panic!("esperava reconexão com código novo, veio {other:?}"),
        }
    }
}
