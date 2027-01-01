//! Prova da câmera direta com rede limitada simulada: sobe o
//! receptor real, imprime estado e contadores a cada
//! segundo, com fps e Mbps entregues medidos na janela,
//! nível e bitrate pedidos e quadros decodificados.
//! Uso: toma-cam-proof [segundos] [porta]
//! Com o emissor de prova do outro lado:
//!   toma-cam-proof 25
//!   toma-cam-sender 127.0.0.1 47821 234567 20 2500
//!   toma-cam-sender 127.0.0.1 47821 234567 20 0 --codec hevc
#[path = "../direct_camera.rs"]
mod direct_camera;
// O receptor usa crate::record::find_ffmpeg, que no app é o
// ffmpeg ao lado do Toma. Na prova não há módulo record:
// este substituto procura TOMA_FFMPEG, ao lado do
// executável e no PATH, com e sem .exe.
mod record {
    use std::path::PathBuf;
    pub fn find_ffmpeg() -> Option<PathBuf> {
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
}
mod windows {
    /// Na prova o log da recuperação vai para a saída, no
    /// app vai para Vídeos/Toma/toma.log.
    pub fn log_janela(mensagem: &str) {
        println!("log: {mensagem}");
    }
}
mod video_win {
    use std::sync::{Arc, Mutex};
    #[derive(Clone)]
    pub struct Frame {
        pub width: u32,
        pub height: u32,
        pub pixels: Vec<u8>,
        pub seq: u64,
    }
    pub struct FrameSlot {
        inner: Mutex<Option<Frame>>,
        seq: Mutex<u64>,
    }
    impl FrameSlot {
        pub fn new() -> Self {
            Self {
                inner: Mutex::new(None),
                seq: Mutex::new(0),
            }
        }
        pub fn publish(&self, width: u32, height: u32, pixels: Vec<u8>) {
            let mut seq = self.seq.lock().unwrap();
            *seq += 1;
            *self.inner.lock().unwrap() = Some(Frame {
                width,
                height,
                pixels,
                seq: *seq,
            });
        }
        pub fn latest(&self) -> Option<Frame> {
            self.inner.lock().unwrap().clone()
        }
    }
    pub type _Unused = Arc<FrameSlot>;
}
use std::time::{Duration, Instant};
fn main() {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let port: u16 = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(47821);
    let receiver =
        direct_camera::DirectCameraReceiver::start(&format!("127.0.0.1:{port}"), "234567")
            .expect("receptor de prova");
    println!("receptor em 127.0.0.1:{port} código 234567");
    let started = Instant::now();
    let mut last_unique = 0u64;
    let mut last_decoded = 0u64;
    while started.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_secs(1));
        match receiver.status() {
            direct_camera::DirectStatus::Connected {
                stats,
                weak,
                level,
                width,
                height,
                codec,
                codec_fallback,
                bitrate_kbps,
                delivered_fps,
                delivered_mbps,
                decoded_frames,
                decode_errors,
                jitter_dropped,
                ..
            } => {
                println!(
                    "t={:.0}s {}{} {}x{} nível {level} ({} kbps) fraco={weak} \
                     entregue {delivered_fps:.1} fps {delivered_mbps:.2} Mbps \
                     recebidos={} (+{}/s) decodificados={} (+{}/s) \
                     descartados={} atrasados={} jitter={} erros={}",
                    started.elapsed().as_secs_f64(),
                    codec.label(),
                    if codec_fallback {
                        " (fallback do HEVC)"
                    } else {
                        ""
                    },
                    width,
                    height,
                    bitrate_kbps,
                    stats.unique,
                    stats.unique - last_unique,
                    decoded_frames,
                    decoded_frames - last_decoded,
                    stats.dropped,
                    stats.stale_dropped,
                    jitter_dropped,
                    decode_errors,
                );
                last_unique = stats.unique;
                last_decoded = decoded_frames;
            }
            other => println!("t={:.0}s {other:?}", started.elapsed().as_secs_f64()),
        }
    }
    if let Some(frame) = receiver.frame_slot().latest() {
        println!(
            "último quadro no slot: {}x{} seq {}",
            frame.width, frame.height, frame.seq
        );
    }
}
