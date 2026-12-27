//! Emissor de prova da câmera direta.
//!
//! Manda quadros para o receptor do Toma do mesmo jeito que
//! o companheiro do celular: TOMA-CAM/2 H.264 por padrão,
//! gerado pelo ffmpeg do sistema com padrão em movimento e
//! ruído, para o bitrate ser realista e a escada adaptativa
//! ter o que medir, e TOMA-CAM/1 JPEG com --jpeg, a
//! reserva. Serve para provar recepção, prévia, contagem de
//! únicos, adaptação de taxa e reconexão sem depender do
//! celular nem da Câmera Virtual do Windows.
//!
//! Uso: toma-cam-sender <ip> <porta> <código> [segundos]
//!      [throttle_kbps] [--jpeg] [--rotation=90]
//! Exemplo sem limite, sobe a 8 Mbps:
//!   toma-cam-sender 127.0.0.1 47821 234567 20 0
//! Exemplo Wi-Fi fraco de 2,5 Mbps, desce a escada:
//!   toma-cam-sender 127.0.0.1 47821 234567 20 2500
//!
//! O throttle segura a escrita no teto de banda simulado,
//! igual ao Wi-Fi que não acompanha: o receptor mede o fps
//! entregue cair e pede RATE menor, e o emissor reinicia o
//! codificador no bitrate novo, como o celular ajustaria o
//! dele. STOP e START do receptor são obedecidos: STOP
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
    control_hello_payload, control_idle_payload, encode_header, h264_flags_for_au, hello_line,
    hello_line_v2, AnnexBAuSplitter, DirectFrameHeader, FLAG_CONTROL, H264_RATE_KBPS,
    RATE_LEVELS,
};

fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    let jpeg = raw_args.iter().any(|a| a == "--jpeg");
    let rotation: u16 = raw_args
        .iter()
        .find_map(|a| a.strip_prefix("--rotation="))
        .and_then(|v| v.parse().ok())
        .filter(|r| [0, 90, 180, 270].contains(r))
        .unwrap_or(0);
    let args: Vec<String> = raw_args
        .into_iter()
        .filter(|a| a != "--jpeg" && !a.starts_with("--rotation="))
        .collect();
    if args.len() < 4 {
        eprintln!(
            "uso: toma-cam-sender <ip> <porta> <código> [segundos] [throttle_kbps] [--jpeg] [--rotation=90]"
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
        hello_line_v2(&code, display_w, display_h, 30000, rotation, "Emissor de prova")
    };
    stream
        .write_all(hello.as_bytes())
        .expect("mandar a apresentação");

    let level = Arc::new(AtomicUsize::new(1));
    let stopped = Arc::new(AtomicBool::new(false));
    let start_requested = Arc::new(AtomicBool::new(false));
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
        let max_level = if jpeg {
            RATE_LEVELS.len() - 1
        } else {
            H264_RATE_KBPS.len() - 1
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
        "pareado {}, {seconds} s, banda simulada {throttle_kbps} kbps",
        if jpeg { "JPEG v1" } else { "H.264 v2" }
    );

    let mut sender = Sender {
        stream,
        throttle_kbps,
        started: Instant::now(),
        seq: 0,
        sent_bytes: 0,
        last_report: Instant::now(),
        report_bytes: 0,
        report_frames: 0,
    };
    if jpeg {
        sender.run_jpeg(seconds, &level, &stopped, &start_requested, display_w, display_h, rotation);
    } else {
        sender.run_h264(seconds, &level, &stopped, &start_requested, display_w, display_h, rotation);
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
        let header = encode_header(DirectFrameHeader {
            seq: self.seq,
            timestamp_us: self.started.elapsed().as_micros() as u64,
            len: payload.len() as u32,
            flags,
        });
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
                &control_hello_payload(display_w, display_h, rotation),
                FLAG_CONTROL,
            );
            println!("controle HELLO mandado, voltando a mandar vídeo");
            return true;
        }
        if start_requested.swap(false, Ordering::SeqCst) {
            self.send_frame(
                &control_hello_payload(display_w, display_h, rotation),
                FLAG_CONTROL,
            );
        }
        false
    }

    fn run_jpeg(
        &mut self,
        seconds: u64,
        level: &AtomicUsize,
        stopped: &AtomicBool,
        start_requested: &AtomicBool,
        display_w: u32,
        display_h: u32,
        rotation: u16,
    ) {
        while self.started.elapsed() < Duration::from_secs(seconds) {
            self.handle_stop_start(stopped, start_requested, display_w, display_h, rotation);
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

    fn run_h264(
        &mut self,
        seconds: u64,
        level: &AtomicUsize,
        stopped: &AtomicBool,
        start_requested: &AtomicBool,
        display_w: u32,
        display_h: u32,
        rotation: u16,
    ) {
        let ffmpeg = find_ffmpeg().expect(
            "ffmpeg não encontrado para gerar H.264, aponte TOMA_FFMPEG ou ponha no PATH",
        );
        let mut current_level = level.load(Ordering::Relaxed);
        let mut encoder = spawn_encoder(&ffmpeg, H264_RATE_KBPS[current_level]);
        let mut splitter = AnnexBAuSplitter::new();
        let mut buffer = [0u8; 64 * 1024];
        while self.started.elapsed() < Duration::from_secs(seconds) {
            if self.handle_stop_start(stopped, start_requested, display_w, display_h, rotation) {
                // Câmera reaberta: codificador novo, SPS e
                // keyframe novos, como no celular.
                let _ = encoder.kill();
                let _ = encoder.wait();
                current_level = level.load(Ordering::Relaxed);
                encoder = spawn_encoder(&ffmpeg, H264_RATE_KBPS[current_level]);
                splitter = AnnexBAuSplitter::new();
            }
            // RATE novo reinicia o codificador no bitrate
            // pedido e descarta o backlog do antigo, como o
            // celular ajustando o codificador dele.
            let wanted = level.load(Ordering::Relaxed);
            if wanted != current_level {
                current_level = wanted;
                let _ = encoder.kill();
                let _ = encoder.wait();
                encoder = spawn_encoder(&ffmpeg, H264_RATE_KBPS[current_level]);
                splitter = AnnexBAuSplitter::new();
                println!(
                    "codificador reiniciado a {} kbps",
                    H264_RATE_KBPS[current_level]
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
                        let flags = h264_flags_for_au(&au);
                        self.send_frame(&au, flags);
                        self.report(current_level, H264_RATE_KBPS[current_level]);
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

/// ffmpeg do sistema para gerar o H.264 de prova:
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
/// temporal, para cena realista em que o x264 de fato gasta
/// o bitrate pedido, 720p30, keyframe a cada 2 s com SPS e
/// PPS repetidos, latência zero. O -re entrega em tempo
/// real; quem segura além disso é o throttle da escrita.
fn spawn_encoder(ffmpeg: &PathBuf, bitrate_kbps: u32) -> Child {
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
        "libx264",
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
        "-x264-params",
        "repeat-headers=1:scenecut=0",
        "-f",
        "h264",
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
