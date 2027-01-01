//! Emissor de prova da câmera direta.
//!
//! Manda quadros para o receptor do Toma do mesmo jeito que
//! o companheiro do celular: TOMA-CAM/2 H.264 por padrão,
//! H.265 com --codec hevc e H.264 com fallback anunciado
//! com --codec-fallback=hevc, gerado pelo ffmpeg do sistema
//! com padrão em movimento e ruído, para o bitrate ser
//! realista e a escada adaptativa ter o que medir, e
//! TOMA-CAM/1 JPEG com --jpeg, a reserva. Serve para provar
//! recepção, prévia, contagem de únicos, adaptação de taxa
//! e reconexão sem depender do celular nem da Câmera
//! Virtual do Windows.
//!
//! Uso: toma-cam-sender <ip> <porta> <código> [segundos]
//!      [throttle_kbps] [--codec hevc|h264|jpeg]
//!      [--codec-fallback=hevc] [--jpeg] [--rotation=90]
//!      [--jitter-ms=55] [--capture-jump-ms=500]
//!      [--capture-jump-at=8]
//! Exemplo sem limite, sobe a 8 Mbps:
//!   toma-cam-sender 127.0.0.1 47821 234567 20 0
//! Exemplo H.265:
//!   toma-cam-sender 127.0.0.1 47821 234567 20 0 --codec hevc
//! Exemplo Wi-Fi fraco de 2,5 Mbps, desce a escada:
//!   toma-cam-sender 127.0.0.1 47821 234567 20 2500
//! Exemplo chegada irregular para o buffer de jitter, o
//! carimbo segue a captura a 30 fps e a escrita atrasa de
//! 0 ao teto dado, determinístico:
//!   toma-cam-sender 127.0.0.1 47821 234567 20 0 --codec hevc --jitter-ms=55
//!
//! O throttle segura a escrita no teto de banda simulado,
//! igual ao Wi-Fi que não acompanha: o receptor mede o fps
//! entregue cair e pede RATE menor, e o emissor reinicia o
//! codificador no bitrate novo, como o celular ajustaria o
//! dele. KEYFRAME do receptor, recuperação de imagem
//! travada, reinicia o codificador e o próximo quadro é
//! keyframe com configuração, como o pedido de quadro de
//! sincronização no celular. Com --capture-jump-ms o
//! carimbo de captura salta para a frente no segundo
//! --capture-jump-at, deriva de relógio simulada para
//! provar que a publicação reancora sem congelar nem
//! descartar em massa. STOP e START do receptor são
//! obedecidos: STOP
//! responde o controle IDLE e para de mandar vídeo, START
//! responde o controle HELLO e volta.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use toma_core::direct_camera::{
    control_hello_payload_codec, control_idle_payload, encode_header, flags_for_au, hello_line,
    hello_line_v2_codec, AnnexBAuSplitter, BitrateMode, DirectCodec, DirectFrameHeader,
    FLAG_CONFIG, FLAG_CONTROL, FLAG_KEYFRAME, RATE_LEVELS, VIDEO_RATE_KBPS,
};

fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    // --codec hevc, --codec=hevc, --hevc e --jpeg valem o
    // mesmo; --codec-fallback=hevc anuncia a queda do HEVC
    // para o H.264 na apresentação.
    let mut codec = DirectCodec::H264;
    let mut codec_fallback = false;
    let mut rotation: u16 = 0;
    let mut jitter_ms: u64 = 0;
    let mut capture_jump_ms: u64 = 0;
    let mut capture_jump_at: u64 = 8;
    let mut args: Vec<String> = Vec::new();
    let mut iter = raw_args.into_iter().peekable();
    if let Some(program) = iter.next() {
        args.push(program);
    }
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--jpeg" => codec = DirectCodec::Mjpeg,
            "--hevc" | "--h265" => codec = DirectCodec::H265,
            "--h264" => codec = DirectCodec::H264,
            "--codec" => match iter.next().as_deref() {
                Some("hevc" | "h265" | "H265" | "HEVC") => codec = DirectCodec::H265,
                Some("h264" | "H264") => codec = DirectCodec::H264,
                Some("jpeg" | "mjpeg" | "JPEG" | "MJPEG") => codec = DirectCodec::Mjpeg,
                other => {
                    eprintln!("codec desconhecido: {}", other.unwrap_or("(faltando)"));
                    std::process::exit(2);
                }
            },
            "--codec-fallback=hevc" | "--fallback-hevc" => codec_fallback = true,
            _ if arg.starts_with("--codec=") => {
                match arg.strip_prefix("--codec=").unwrap() {
                    "hevc" | "h265" | "H265" | "HEVC" => codec = DirectCodec::H265,
                    "h264" | "H264" => codec = DirectCodec::H264,
                    "jpeg" | "mjpeg" | "JPEG" | "MJPEG" => codec = DirectCodec::Mjpeg,
                    other => {
                        eprintln!("codec desconhecido: {other}");
                        std::process::exit(2);
                    }
                }
            }
            _ if arg.starts_with("--jitter-ms=") => {
                jitter_ms = arg
                    .strip_prefix("--jitter-ms=")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            }
            _ if arg.starts_with("--capture-jump-ms=") => {
                capture_jump_ms = arg
                    .strip_prefix("--capture-jump-ms=")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            }
            _ if arg.starts_with("--capture-jump-at=") => {
                capture_jump_at = arg
                    .strip_prefix("--capture-jump-at=")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(8);
            }
            _ if arg.starts_with("--rotation=") => {
                rotation = arg
                    .strip_prefix("--rotation=")
                    .and_then(|v| v.parse().ok())
                    .filter(|r| [0, 90, 180, 270].contains(r))
                    .unwrap_or(0);
            }
            _ => args.push(arg),
        }
    }
    if codec_fallback {
        codec = DirectCodec::H264;
    }
    let jpeg = codec == DirectCodec::Mjpeg;
    if args.len() < 4 {
        eprintln!(
            "uso: toma-cam-sender <ip> <porta> <código> [segundos] [throttle_kbps] [--codec hevc|h264|jpeg] [--codec-fallback=hevc] [--rotation=90] [--jitter-ms=55] [--capture-jump-ms=500] [--capture-jump-at=8]"
        );
        std::process::exit(2);
    }
    let host = args[1].clone();
    let port: u16 = args[2].parse().expect("porta inválida");
    let code = args[3].clone();
    let seconds: u64 = args.get(4).and_then(|v| v.parse().ok()).unwrap_or(10);
    let throttle_kbps: u64 = args.get(5).and_then(|v| v.parse().ok()).unwrap_or(0);

    let mut stream = TcpStream::connect((host.as_str(), port))
        .unwrap_or_else(|e| panic!("conectar em {host}:{port}: {e}"));
    let _ = stream.set_nodelay(true);

    // Codificado sempre 1280x720; a exibição gira conforme a
    // rotação pedida, como celular deitado exibindo em pé.
    let (display_w, display_h) = if rotation == 90 || rotation == 270 {
        (720, 1280)
    } else {
        (1280, 720)
    };
    let hello = if jpeg {
        hello_line(&code, 1280, 720, 15000, "Emissor de prova")
    } else {
        hello_line_v2_codec(
            &code,
            display_w,
            display_h,
            30000,
            codec,
            rotation,
            BitrateMode::Adaptive,
            codec_fallback,
            "Emissor de prova",
        )
    };
    stream
        .write_all(hello.as_bytes())
        .expect("mandar a apresentação");

    let level = Arc::new(AtomicUsize::new(1));
    let stopped = Arc::new(AtomicBool::new(false));
    let start_requested = Arc::new(AtomicBool::new(false));
    let keyframe_requested = Arc::new(AtomicBool::new(false));
    {
        let mut reader = BufReader::new(stream.try_clone().expect("clonar a conexão"));
        let mut reply = String::new();
        reader.read_line(&mut reply).expect("ler a confirmação");
        let expected = if jpeg { "OK TOMA-CAM/1" } else { "OK TOMA-CAM/2" };
        if !reply.starts_with(expected) {
            eprintln!("pareamento recusado: {}", reply.trim());
            std::process::exit(1);
        }
        if let Some(n) = reply
            .split("RATE ")
            .nth(1)
            .and_then(|v| v.trim().parse().ok())
        {
            level.store(n, Ordering::Relaxed);
        }
        let level = Arc::clone(&level);
        let stopped = Arc::clone(&stopped);
        let start_requested = Arc::clone(&start_requested);
        let keyframe_requested = Arc::clone(&keyframe_requested);
        let max_level = if jpeg {
            RATE_LEVELS.len() - 1
        } else {
            VIDEO_RATE_KBPS.len() - 1
        };
        std::thread::spawn(move || loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => match line.trim() {
                    "STOP" => {
                        stopped.store(true, Ordering::SeqCst);
                        println!("receptor mandou STOP, câmera liberada");
                    }
                    "START" => {
                        start_requested.store(true, Ordering::SeqCst);
                        println!("receptor mandou START");
                    }
                    "KEYFRAME" => {
                        keyframe_requested.store(true, Ordering::SeqCst);
                        println!("receptor mandou KEYFRAME, recuperação de imagem travada");
                    }
                    other => {
                        if let Some(n) = other
                            .strip_prefix("RATE ")
                            .and_then(|v| v.parse::<usize>().ok())
                        {
                            level.store(n.min(max_level), Ordering::Relaxed);
                            println!("receptor pediu nível {n}");
                        }
                    }
                },
            }
        });
    }
    println!(
        "pareado {} v{}{}, {seconds} s, banda simulada {throttle_kbps} kbps",
        codec.label(),
        if jpeg { 1 } else { 2 },
        if codec_fallback {
            " com fallback do HEVC"
        } else {
            ""
        }
    );

    let mut sender = Sender {
        stream,
        throttle_kbps,
        jitter_ms,
        capture_jump_ms,
        capture_jump_at,
        capture_jump_done: false,
        capture_offset_us: 0,
        jitter_state: 0x2545_f491,
        capture_frames: 0,
        started: Instant::now(),
        seq: 0,
        sent_bytes: 0,
        last_report: Instant::now(),
        report_bytes: 0,
        report_frames: 0,
    };
    if jpeg {
        sender.run_jpeg(
            seconds,
            &level,
            &stopped,
            &start_requested,
            display_w,
            display_h,
            rotation,
            codec,
            codec_fallback,
        );
    } else {
        sender.run_video(
            seconds,
            &level,
            &stopped,
            &start_requested,
            &keyframe_requested,
            display_w,
            display_h,
            rotation,
            codec,
            codec_fallback,
        );
    }
    let elapsed = sender.started.elapsed().as_secs_f64();
    println!(
        "{} quadros mandados, {} KB, média {:.0} kbps em {elapsed:.1} s",
        sender.seq,
        sender.sent_bytes / 1024,
        sender.sent_bytes as f64 * 8.0 / elapsed / 1000.0,
    );
}

struct Sender {
    stream: TcpStream,
    throttle_kbps: u64,
    jitter_ms: u64,
    capture_jump_ms: u64,
    capture_jump_at: u64,
    capture_jump_done: bool,
    capture_offset_us: u64,
    jitter_state: u64,
    capture_frames: u64,
    started: Instant,
    seq: u64,
    sent_bytes: u64,
    last_report: Instant,
    report_bytes: u64,
    report_frames: u64,
}

impl Sender {
    /// Manda um quadro do protocolo, segurando a escrita no
    /// teto de banda simulado quando há throttle.
    fn send_frame(&mut self, payload: &[u8], flags: u32) {
        self.seq += 1;
        // Carimbo de captura a 30 fps pelo contador de
        // quadros, como o celular: com --jitter-ms a escrita
        // atrasa mas o carimbo não, que é o que o buffer de
        // jitter do receptor usa para publicar espaçado.
        let is_frame = flags & FLAG_CONTROL == 0
            && !(flags & FLAG_CONFIG != 0 && flags & FLAG_KEYFRAME == 0);
        if is_frame {
            self.capture_frames += 1;
            if self.capture_jump_ms > 0
                && !self.capture_jump_done
                && self.started.elapsed() >= Duration::from_secs(self.capture_jump_at)
            {
                self.capture_jump_done = true;
                self.capture_offset_us += self.capture_jump_ms * 1000;
                println!(
                    "carimbo de captura saltou {} ms para a frente",
                    self.capture_jump_ms
                );
            }
        }
        let header = encode_header(DirectFrameHeader {
            seq: self.seq,
            timestamp_us: self.capture_frames * 33_333 + self.capture_offset_us,
            len: payload.len() as u32,
            flags,
        });
        if is_frame && self.jitter_ms > 0 {
            self.jitter_state = self
                .jitter_state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let delay = (self.jitter_state >> 33) % (self.jitter_ms + 1);
            std::thread::sleep(Duration::from_millis(delay));
        }
        for chunk in header.chunks(16 * 1024).chain(payload.chunks(16 * 1024)) {
            self.stream.write_all(chunk).expect("mandar o quadro");
            self.sent_bytes += chunk.len() as u64;
            self.report_bytes += chunk.len() as u64;
            if self.throttle_kbps > 0 {
                let target = Duration::from_micros(
                    self.sent_bytes * 8 * 1_000_000 / (self.throttle_kbps * 1000),
                );
                let elapsed = self.started.elapsed();
                if target > elapsed {
                    std::thread::sleep(target - elapsed);
                }
            }
        }
        if flags & FLAG_CONTROL == 0 {
            self.report_frames += 1;
        }
    }

    fn report(&mut self, level: usize, bitrate_kbps: u32) {
        if self.last_report.elapsed() >= Duration::from_secs(1) {
            let secs = self.last_report.elapsed().as_secs_f64();
            println!(
                "t={:.0}s nível {level} ({bitrate_kbps} kbps pedidos) \
                 mandando {:.1} fps {:.0} kbps",
                self.started.elapsed().as_secs_f64(),
                self.report_frames as f64 / secs,
                self.report_bytes as f64 * 8.0 / secs / 1000.0,
            );
            self.last_report = Instant::now();
            self.report_bytes = 0;
            self.report_frames = 0;
        }
    }

    /// STOP e START entre quadros. Devolve true se está
    /// parado e quem chama deve esperar sem mandar vídeo.
    fn handle_stop_start(
        &mut self,
        stopped: &AtomicBool,
        start_requested: &AtomicBool,
        display_w: u32,
        display_h: u32,
        rotation: u16,
        codec: DirectCodec,
        codec_fallback: bool,
    ) -> bool {
        if stopped.swap(false, Ordering::SeqCst) {
            self.send_frame(&control_idle_payload(), FLAG_CONTROL);
            println!("controle IDLE mandado, ocioso");
            // Espera o START sem mandar vídeo, como o
            // celular com a câmera liberada.
            while !start_requested.swap(false, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
            }
            self.send_frame(
                &control_hello_payload_codec(
                    display_w,
                    display_h,
                    rotation,
                    codec,
                    codec_fallback,
                ),
                FLAG_CONTROL,
            );
            println!("controle HELLO mandado, voltando a mandar vídeo");
            return true;
        }
        if start_requested.swap(false, Ordering::SeqCst) {
            self.send_frame(
                &control_hello_payload_codec(
                    display_w,
                    display_h,
                    rotation,
                    codec,
                    codec_fallback,
                ),
                FLAG_CONTROL,
            );
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn run_jpeg(
        &mut self,
        seconds: u64,
        level: &AtomicUsize,
        stopped: &AtomicBool,
        start_requested: &AtomicBool,
        display_w: u32,
        display_h: u32,
        rotation: u16,
        codec: DirectCodec,
        codec_fallback: bool,
    ) {
        while self.started.elapsed() < Duration::from_secs(seconds) {
            self.handle_stop_start(
                stopped,
                start_requested,
                display_w,
                display_h,
                rotation,
                codec,
                codec_fallback,
            );
            let rate = RATE_LEVELS[level.load(Ordering::Relaxed)];
            let frame_start = Instant::now();
            let payload = test_frame(rate.width, rate.height, self.seq + 1, rate.quality as u8);
            self.send_frame(&payload, 0);
            self.report(level.load(Ordering::Relaxed), 0);
            let interval = Duration::from_millis(1000 / rate.fps as u64);
            if frame_start.elapsed() < interval {
                std::thread::sleep(interval - frame_start.elapsed());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_video(
        &mut self,
        seconds: u64,
        level: &AtomicUsize,
        stopped: &AtomicBool,
        start_requested: &AtomicBool,
        keyframe_requested: &AtomicBool,
        display_w: u32,
        display_h: u32,
        rotation: u16,
        codec: DirectCodec,
        codec_fallback: bool,
    ) {
        let ffmpeg = find_ffmpeg().unwrap_or_else(|| {
            panic!(
                "ffmpeg não encontrado para gerar {}, aponte TOMA_FFMPEG ou ponha no PATH",
                codec.label()
            )
        });
        let mut current_level = level.load(Ordering::Relaxed);
        let mut encoder = spawn_encoder(&ffmpeg, codec, VIDEO_RATE_KBPS[current_level]);
        let mut splitter = AnnexBAuSplitter::with_codec(codec);
        let mut buffer = [0u8; 64 * 1024];
        while self.started.elapsed() < Duration::from_secs(seconds) {
            if self.handle_stop_start(
                stopped,
                start_requested,
                display_w,
                display_h,
                rotation,
                codec,
                codec_fallback,
            ) {
                // Câmera reaberta: codificador novo, configuração e
                // keyframe novos, como no celular.
                let _ = encoder.kill();
                let _ = encoder.wait();
                current_level = level.load(Ordering::Relaxed);
                encoder = spawn_encoder(&ffmpeg, codec, VIDEO_RATE_KBPS[current_level]);
                splitter = AnnexBAuSplitter::with_codec(codec);
            }
            // KEYFRAME da recuperação reinicia o codificador:
            // o próximo quadro é keyframe com configuração,
            // como o quadro de sincronização do celular.
            if keyframe_requested.swap(false, Ordering::SeqCst) {
                let _ = encoder.kill();
                let _ = encoder.wait();
                current_level = level.load(Ordering::Relaxed);
                encoder = spawn_encoder(&ffmpeg, codec, VIDEO_RATE_KBPS[current_level]);
                splitter = AnnexBAuSplitter::with_codec(codec);
                println!(
                    "codificador {} reiniciado por KEYFRAME a {} kbps",
                    codec.label(),
                    VIDEO_RATE_KBPS[current_level]
                );
            }
            // RATE novo reinicia o codificador no bitrate
            // pedido e descarta o backlog do antigo, como o
            // celular ajustando o codificador dele.
            let wanted = level.load(Ordering::Relaxed);
            if wanted != current_level {
                current_level = wanted;
                let _ = encoder.kill();
                let _ = encoder.wait();
                encoder = spawn_encoder(&ffmpeg, codec, VIDEO_RATE_KBPS[current_level]);
                splitter = AnnexBAuSplitter::with_codec(codec);
                println!(
                    "codificador {} reiniciado a {} kbps",
                    codec.label(),
                    VIDEO_RATE_KBPS[current_level]
                );
            }
            let stdout = encoder.stdout.as_mut().expect("saída do codificador");
            match stdout.read(&mut buffer) {
                Ok(0) => {
                    eprintln!("codificador ffmpeg terminou antes da hora");
                    break;
                }
                Ok(n) => {
                    for au in splitter.feed(&buffer[..n]) {
                        let flags = flags_for_au(codec, &au);
                        self.send_frame(&au, flags);
                        self.report(current_level, VIDEO_RATE_KBPS[current_level]);
                        if self.started.elapsed() >= Duration::from_secs(seconds) {
                            break;
                        }
                    }
                }
                Err(e) => {
                    eprintln!("ler o codificador ffmpeg: {e}");
                    break;
                }
            }
        }
        let _ = encoder.kill();
        let _ = encoder.wait();
    }
}

/// ffmpeg do sistema para gerar o vídeo de prova:
/// TOMA_FFMPEG, ao lado do executável ou no PATH.
fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("TOMA_FFMPEG") {
        let candidate = PathBuf::from(path);
        return if candidate.exists() {
            Some(candidate)
        } else {
            None
        };
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["ffmpeg", "ffmpeg.exe"] {
                let candidate = dir.join(name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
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

/// Codificador de prova: padrão em movimento com ruído
/// temporal, para cena realista em que o codificador de fato
/// gasta o bitrate pedido, 720p30, keyframe a cada 2 s com
/// configuração repetida, latência zero. H.264 usa libx264,
/// H.265 usa libx265, os dois Annex B crus. O -re entrega em
/// tempo real; quem segura além disso é o throttle da escrita.
fn spawn_encoder(ffmpeg: &PathBuf, codec: DirectCodec, bitrate_kbps: u32) -> Child {
    let (encoder, params_key, params) = match codec {
        DirectCodec::H265 => (
            "libx265",
            "-x265-params",
            "repeat-headers=1:keyint=60:min-keyint=60:scenecut=0",
        ),
        _ => ("libx264", "-x264-params", "repeat-headers=1:scenecut=0"),
    };
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-re",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1280x720:rate=30,noise=alls=12:allf=t",
        "-c:v",
        encoder,
        "-preset",
        "superfast",
        "-tune",
        "zerolatency",
        "-b:v",
        &format!("{bitrate_kbps}k"),
        "-maxrate",
        &format!("{bitrate_kbps}k"),
        "-bufsize",
        &format!("{}k", bitrate_kbps / 2),
        "-g",
        "60",
        params_key,
        params,
        "-f",
        codec.ffmpeg_format().unwrap_or("h264"),
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn().expect("abrir o ffmpeg codificador")
}

/// Padrão em movimento da reserva JPEG: fundo grafite,
/// faixa âmbar andando e bloco que muda de lugar a cada
/// quadro, para quadro único e duplicado serem visíveis na
/// prévia, com ruído para o JPEG ter tamanho de cena real.
fn test_frame(width: u32, height: u32, seq: u64, quality: u8) -> Vec<u8> {
    let mut image = image::RgbImage::new(width, height);
    let band_x = ((seq * 17) % width as u64) as u32;
    let block_x = ((seq * 29) % (width as u64 - 160)) as u32;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        *pixel = if (band_x..band_x + 60).contains(&x) {
            image::Rgb([245, 158, 11])
        } else if (block_x..block_x + 160).contains(&x) && (280..440).contains(&y) {
            image::Rgb([231, 229, 228])
        } else {
            let mut h = (x as u64).wrapping_mul(0x9E3779B1)
                ^ (y as u64).wrapping_mul(0x85EBCA6B)
                ^ seq.wrapping_mul(0x27D4EB2F);
            h ^= h >> 13;
            h = h.wrapping_mul(0xC2B2AE35);
            h ^= h >> 16;
            let n = (h % 48) as u8;
            image::Rgb([40 + n, 60 + (x * 120 / width) as u8, 50 + (y * 100 / height) as u8])
        };
    }
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    encoder.encode_image(&image).expect("codificar o quadro");
    out
}
