//! Gravação com FFmpeg ao lado do app: vídeo por hardware
//! NVIDIA, AMD ou Intel, ou por programa, a partir
//! dos quadros da câmera e mux MKV com faixas FLAC sem perda.
//!
//! Blindagem depois do crash ao gravar na 0.1.2: escrever
//! quadro nunca bloqueia a interface, o ffmpeg escreve o erro
//! num log em vez de sumir, e falha de mux preserva os
//! temporários e tenta salvar só o áudio.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};

pub fn find_ffmpeg() -> Option<PathBuf> {
    // Sobrescrita para teste e diagnóstico. Apontar para um
    // caminho que não existe simula ffmpeg ausente.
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
            let candidate = dir.join("ffmpeg.exe");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    // Procura no PATH sem inventar que achou.
    if let Ok(paths) = std::env::var("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("ffmpeg.exe");
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Codificadores oferecidos, na ordem guardada na configuração.
/// Os quatro primeiros mantêm os índices antigos, escolha
/// guardada de versão anterior continua valendo o mesmo.
#[derive(Clone, Copy)]
pub struct EncoderInfo {
    pub ffmpeg_name: &'static str,
    pub label: &'static str,
    pub hardware: bool,
    /// Reserva por programa do mesmo codec quando o hardware
    /// escolhido não responde neste computador.
    pub fallback: usize,
}

pub const ENCODERS: [EncoderInfo; 8] = [
    EncoderInfo {
        ffmpeg_name: "h264_nvenc",
        label: "NVENC H.264",
        hardware: true,
        fallback: 2,
    },
    EncoderInfo {
        ffmpeg_name: "hevc_nvenc",
        label: "NVENC H.265",
        hardware: true,
        fallback: 3,
    },
    EncoderInfo {
        ffmpeg_name: "libx264",
        label: "x264",
        hardware: false,
        fallback: 2,
    },
    EncoderInfo {
        ffmpeg_name: "libx265",
        label: "x265",
        hardware: false,
        fallback: 3,
    },
    EncoderInfo {
        ffmpeg_name: "h264_amf",
        label: "AMD AMF H.264",
        hardware: true,
        fallback: 2,
    },
    EncoderInfo {
        ffmpeg_name: "hevc_amf",
        label: "AMD AMF H.265",
        hardware: true,
        fallback: 3,
    },
    EncoderInfo {
        ffmpeg_name: "h264_qsv",
        label: "Intel Quick Sync H.264",
        hardware: true,
        fallback: 2,
    },
    EncoderInfo {
        ffmpeg_name: "hevc_qsv",
        label: "Intel Quick Sync H.265",
        hardware: true,
        fallback: 3,
    },
];

/// Ordem de preferência da seleção automática: H.264 por
/// hardware primeiro, compatibilidade máxima, depois H.265
/// por hardware, e só então por programa.
pub const ENCODER_PREFERENCE: [usize; 8] = [0, 4, 6, 1, 5, 7, 2, 3];

/// Melhor codificador que funciona neste computador, a partir
/// do resultado dos testes reais. None é ainda não testado e
/// não conta como funcionando.
pub fn best_encoder(available: &[Option<bool>; 8]) -> usize {
    ENCODER_PREFERENCE
        .iter()
        .copied()
        .find(|i| available[*i] == Some(true))
        .unwrap_or(2)
}

/// Argumentos de entrada e filtro que cada codificador pede.
/// Quick Sync quer o dispositivo de hardware inicializado e o
/// quadro subido para ele; os outros aceitam o quadro comum.
fn encoder_input_args(encoder: &str) -> Vec<&'static str> {
    if encoder.ends_with("_qsv") {
        vec!["-init_hw_device", "qsv=hw", "-filter_hw_device", "hw"]
    } else {
        Vec::new()
    }
}

fn encoder_filter_args(encoder: &str) -> Vec<&'static str> {
    if encoder.ends_with("_qsv") {
        vec!["-vf", "format=nv12,hwupload"]
    } else {
        Vec::new()
    }
}

/// Nenhum processo filho com janela de console. Era o cmd do
/// ffmpeg aparecendo ao gravar na 0.1.2.
fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn stderr_to(log_path: Option<&Path>) -> Stdio {
    match log_path {
        Some(path) => std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null()),
        None => Stdio::null(),
    }
}

pub struct VideoPipe {
    child: Child,
    frames: Option<SyncSender<Arc<Vec<u8>>>>,
    writer: Option<std::thread::JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
    pub width: u32,
    pub height: u32,
}

impl VideoPipe {
    pub fn start(
        width: u32,
        height: u32,
        fps: u32,
        encoder: &str,
        out: &Path,
        log_path: Option<&Path>,
    ) -> Result<Self, String> {
        let ffmpeg = find_ffmpeg().ok_or(
            "ffmpeg.exe não encontrado ao lado do Toma. Extraia o zip inteiro e abra o Toma de dentro da pasta.",
        )?;
        let mut command = Command::new(&ffmpeg);
        no_window(&mut command);
        command.args(["-hide_banner", "-y"]);
        command.args(encoder_input_args(encoder));
        command.args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            &format!("{width}x{height}"),
            "-r",
            &fps.to_string(),
            "-i",
            "-",
            "-an",
        ]);
        command.args(encoder_filter_args(encoder));
        let mut child = command
            .args(["-c:v", encoder, "-b:v", "16M"])
            .arg(out)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(stderr_to(log_path))
            .spawn()
            .map_err(|e| format!("abrir o ffmpeg ({}): {e}", ffmpeg.display()))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg abriu sem entrada de vídeo".to_string())?;
        // Thread escritora com fila curta: a interface nunca
        // espera o ffmpeg. Quadro atrasado é descartado, a
        // janela nunca congela nem fecha por causa disso.
        let (tx, rx) = sync_channel::<Arc<Vec<u8>>>(4);
        let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let thread_error = Arc::clone(&error);
        let writer = std::thread::Builder::new()
            .name("toma-video".to_string())
            .spawn(move || {
                while let Ok(frame) = rx.recv() {
                    if let Err(e) = stdin.write_all(&frame) {
                        if let Ok(mut slot) = thread_error.lock() {
                            *slot = Some(format!("ffmpeg parou de receber vídeo: {e}"));
                        }
                        break;
                    }
                }
                let _ = stdin.flush();
            })
            .map_err(|e| format!("criar thread de vídeo: {e}"))?;
        Ok(Self {
            child,
            frames: Some(tx),
            writer: Some(writer),
            error,
            width,
            height,
        })
    }

    /// Entrega o quadro sem copiar a imagem: a bomba e a câmera
    /// dividem o mesmo Arc. Fila cheia descarta e avisa pelo
    /// retorno, para a contagem de descartados ser honesta e a
    /// interface nunca esperar o ffmpeg.
    pub fn write_frame(&mut self, bgra: Arc<Vec<u8>>) -> bool {
        if let Some(tx) = &self.frames {
            tx.try_send(bgra).is_ok()
        } else {
            false
        }
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|e| e.clone())
    }

    pub fn finish(mut self) -> Result<(), String> {
        drop(self.frames.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        let status = self.child.wait().map_err(|e| e.to_string())?;
        if let Some(error) = self.error() {
            return Err(error);
        }
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "ffmpeg de vídeo saiu com {status}. Veja o log em Vídeos/Toma/toma.log"
            ))
        }
    }
}

/// Papel de cada faixa de áudio no mux. É isto que decide
/// quem entra na mistura e quem pode receber clareza ou
/// limpeza, só a voz, e compensação de afinação, só o
/// Tank-G e só na cópia da mistura.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AudioRole {
    Tank,
    VoiceRaw,
    VoiceBroadcast,
}

pub struct MuxAudio {
    pub path: PathBuf,
    pub title: String,
    pub role: AudioRole,
}

/// Plano da mistura: quais faixas entram, o filtro do ffmpeg
/// quando precisa e em qual faixa a clareza de voz atua.
/// Regras que não podem regredir:
/// - a mistura usa uma voz só, Broadcast quando existe,
///   senão o microfone cru; nunca as duas somadas;
/// - clareza só na voz crua da mistura, nunca no Tank-G e
///   nunca empilhada sobre o Broadcast já processado;
/// - a limpeza leve antiga só na voz da mistura, nunca na
///   mistura inteira com o Tank-G dentro, e não empilha com
///   a clareza ligada.
#[derive(Debug, PartialEq, Eq)]
pub struct MixPlan {
    pub inputs: Vec<usize>,
    pub filter: Option<String>,
    pub clarity_index: Option<usize>,
    /// Faixa do Tank-G cuja cópia da mistura recebe a
    /// compensação de afinação. A faixa separada continua
    /// sendo o arquivo original, fiel byte a byte.
    pub pitch_index: Option<usize>,
}

pub fn mix_plan(
    roles: &[AudioRole],
    audio_offset: usize,
    mix_cleanup: bool,
    clarity_on: bool,
    pitch_on: bool,
) -> MixPlan {
    let broadcast = roles.iter().position(|r| *r == AudioRole::VoiceBroadcast);
    let raw = roles.iter().position(|r| *r == AudioRole::VoiceRaw);
    let voice = broadcast.or(raw);
    let clarity_index = if clarity_on && broadcast.is_none() {
        raw
    } else {
        None
    };
    let pitch_index = if pitch_on {
        roles.iter().position(|r| *r == AudioRole::Tank)
    } else {
        None
    };
    let inputs: Vec<usize> = roles
        .iter()
        .enumerate()
        .filter(|(i, role)| match role {
            AudioRole::Tank => true,
            AudioRole::VoiceBroadcast => true,
            // Voz crua só entra na mistura quando não há
            // Broadcast; com Broadcast ela fica só na faixa
            // separada, sem somar duas vozes.
            AudioRole::VoiceRaw => broadcast.is_none() && Some(*i) == voice,
        })
        .map(|(i, _)| i)
        .collect();
    let cleanup_voice = if mix_cleanup && clarity_index.is_none() {
        voice
    } else {
        None
    };
    let filter = if inputs.len() > 1 || cleanup_voice.is_some() {
        let mut graph = String::new();
        let mut labels = String::new();
        for (n, i) in inputs.iter().enumerate() {
            let chain = if Some(*i) == cleanup_voice {
                "highpass=f=70,afftdn=nr=6:nf=-50"
            } else {
                "anull"
            };
            graph.push_str(&format!("[{}:a]{chain}[m{n}];", i + audio_offset));
            labels.push_str(&format!("[m{n}]"));
        }
        if inputs.len() > 1 {
            graph.push_str(&format!(
                "{labels}amix=inputs={}:duration=longest:normalize=0[mix]",
                inputs.len()
            ));
        } else {
            graph.push_str(&format!("{labels}anull[mix]"));
        }
        Some(graph)
    } else {
        None
    };
    MixPlan {
        inputs,
        filter,
        clarity_index,
        pitch_index,
    }
}

/// Lê um WAV PCM ou float e devolve estéreo f32 com a taxa.
/// Formato estranho vira erro com motivo, nunca pânico.
fn read_wav_stereo(path: &Path) -> Result<(u32, Vec<f32>), String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("ler a voz gravada {}: {e}", path.display()))?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(format!("{} não é um WAV legível", path.display()));
    }
    let mut format_tag = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits = 0u16;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let start = pos + 8;
        let end = start.saturating_add(size).min(bytes.len());
        if id == b"fmt " && end - start >= 16 {
            format_tag = u16::from_le_bytes([bytes[start], bytes[start + 1]]);
            channels = u16::from_le_bytes([bytes[start + 2], bytes[start + 3]]);
            sample_rate = u32::from_le_bytes([
                bytes[start + 4],
                bytes[start + 5],
                bytes[start + 6],
                bytes[start + 7],
            ]);
            bits = u16::from_le_bytes([bytes[start + 14], bytes[start + 15]]);
        } else if id == b"data" {
            data = Some(&bytes[start..end]);
        }
        pos = start + size + (size % 2);
    }
    let data = data.ok_or_else(|| format!("{} sem dados de áudio", path.display()))?;
    if channels == 0 || sample_rate == 0 {
        return Err(format!("{} com formato inválido", path.display()));
    }
    let step = (bits as usize).div_ceil(8);
    if step == 0 || !(1..=8).contains(&step) {
        return Err(format!("{} com {bits} bits não suportados", path.display()));
    }
    let frame_bytes = step * channels as usize;
    let frames = data.len() / frame_bytes;
    let sample = |raw: &[u8]| -> f32 {
        if format_tag == 3 {
            match step {
                4 => f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
                8 => f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32,
                _ => 0.0,
            }
        } else {
            match step {
                1 => (raw[0] as f32 - 128.0) / 128.0,
                2 => i16::from_le_bytes([raw[0], raw[1]]) as f32 / 32768.0,
                3 => {
                    let v = (raw[0] as i32) | ((raw[1] as i32) << 8) | ((raw[2] as i32) << 16);
                    let signed = if v & 0x80_0000 != 0 {
                        v - 0x100_0000
                    } else {
                        v
                    };
                    signed as f32 / 8_388_608.0
                }
                4 => i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 / 2_147_483_648.0,
                _ => 0.0,
            }
        }
    };
    let mut stereo = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let base = f * frame_bytes;
        let left = sample(&data[base..base + step]);
        let right = if channels > 1 {
            sample(&data[base + step..base + 2 * step])
        } else {
            left
        };
        stereo.push(left);
        stereo.push(right);
    }
    Ok((sample_rate, stereo))
}

/// Escreve estéreo f32 em WAV float de 32 bits, que o ffmpeg
/// lê para a mistura sem perda audível.
fn write_wav_stereo(path: &Path, sample_rate: u32, stereo: &[f32]) -> Result<(), String> {
    let data_len = (stereo.len() * 4) as u32;
    let mut out = Vec::with_capacity(44 + stereo.len() * 4);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes()); // float
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 8).to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for v in stereo {
        let clean = if v.is_finite() {
            v.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        out.extend_from_slice(&clean.to_le_bytes());
    }
    std::fs::write(path, out)
        .map_err(|e| format!("escrever a voz com clareza {}: {e}", path.display()))
}

/// Gera a cópia da voz com clareza para a mistura, ao lado
/// do WAV cru. O cru não é tocado: ele continua sendo a
/// faixa separada fiel.
fn clarity_wav(
    raw_path: &Path,
    amount: f32,
    model: toma_core::VoiceClarityModel,
) -> Result<PathBuf, String> {
    let (rate, stereo) = read_wav_stereo(raw_path)?;
    let processed =
        toma_core::VoiceClarity::process_stereo_exact_model(&stereo, rate, amount, model);
    let out = raw_path.with_file_name("voz-clareza.wav");
    write_wav_stereo(&out, rate, &processed)?;
    Ok(out)
}

/// Gera a cópia do Tank-G com compensação de afinação
/// para a mistura, ao lado do WAV fiel. O fiel não é
/// tocado: ele continua sendo a faixa separada, e o atraso
/// do processamento é compensado no comprimento exato.
fn pitch_wav(raw_path: &Path, semitones: f32, cents: i32) -> Result<PathBuf, String> {
    let (rate, stereo) = read_wav_stereo(raw_path)?;
    let processed = toma_core::PitchShifter::process_stereo_exact(&stereo, rate, semitones, cents);
    let out = raw_path.with_file_name("tank-g-afinacao.wav");
    write_wav_stereo(&out, rate, &processed)?;
    Ok(out)
}

fn append_log(log_path: Option<&Path>, message: &str) {
    if let Some(path) = log_path {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{message}");
        }
    }
}

/// Muxa vídeo temporário e faixas WAV num MKV final: faixa 1
/// mistura, depois cada fonte separada em FLAC sem perda.
/// Sem vídeo válido, salva só o áudio em vez de perder tudo.
/// A clareza de voz, quando ligada, processa só a cópia da
/// voz crua que entra na mistura, com latência compensada;
/// a faixa separada continua crua e o Tank-G nunca passa
/// por clareza nem pela limpeza leve. A compensação de
/// afinação, quando ligada, processa só a cópia do Tank-G
/// que entra na mistura; a faixa separada do Tank-G
/// continua fiel byte a byte.
pub fn mux_mkv(
    video: &Path,
    audios: &[MuxAudio],
    out: &Path,
    log_path: Option<&Path>,
    mix_cleanup: bool,
    clarity: Option<(f32, toma_core::VoiceClarityModel)>,
    pitch: Option<(f32, i32)>,
) -> Result<(), String> {
    let ffmpeg = find_ffmpeg().ok_or(
        "ffmpeg.exe não encontrado ao lado do Toma. Extraia o zip inteiro e abra o Toma de dentro da pasta.",
    )?;
    let has_video = video.exists()
        && std::fs::metadata(video)
            .map(|m| m.len() > 1024)
            .unwrap_or(false);
    if !has_video && audios.is_empty() {
        return Err("nada foi gravado, sem vídeo e sem áudio para salvar".to_string());
    }
    let audio_offset = if has_video { 1 } else { 0 };
    let roles: Vec<AudioRole> = audios.iter().map(|a| a.role).collect();
    let plan = mix_plan(
        &roles,
        audio_offset,
        mix_cleanup,
        clarity.is_some(),
        pitch.is_some(),
    );

    // Cópia da voz com clareza só para a mistura. Falha aqui
    // não perde a gravação: mistura usa a voz crua e o log
    // conta o motivo.
    let mut mix_paths: Vec<PathBuf> = audios.iter().map(|a| a.path.clone()).collect();
    if let (Some(index), Some((amount, model))) = (plan.clarity_index, clarity) {
        match clarity_wav(&audios[index].path, amount, model) {
            Ok(path) => {
                append_log(
                    log_path,
                    &format!(
                        "clareza de voz na mistura: {} a {} por cento, latência de {} ms compensada, faixa crua intacta",
                        match model {
                            toma_core::VoiceClarityModel::Rust => "RNNoise Rust",
                            toma_core::VoiceClarityModel::Original => "RNNoise original",
                        },
                        (amount * 100.0).round() as i32,
                        model.latency_ms()
                    ),
                );
                mix_paths[index] = path;
            }
            Err(message) => {
                append_log(
                    log_path,
                    &format!("clareza de voz falhou, mistura com voz crua: {message}"),
                );
            }
        }
    }

    // Cópia do Tank-G com compensação de afinação só para
    // a mistura. Falha aqui não perde a gravação: mistura
    // usa o Tank-G fiel e o log conta o motivo.
    if let (Some(index), Some((semitones, cents))) = (plan.pitch_index, pitch) {
        match pitch_wav(&audios[index].path, semitones, cents) {
            Ok(path) => {
                append_log(
                    log_path,
                    &format!(
                        "compensação de afinação na mistura: {semitones:+} semitons e {cents:+} cents, ouvir {} do tocado, atraso de {} ms compensado, faixa do Tank-G intacta",
                        if semitones > 0.0 || (semitones == 0.0 && cents > 0) {
                            "acima"
                        } else {
                            "abaixo"
                        },
                        toma_core::pitch_latency_ms(44_100)
                    ),
                );
                mix_paths[index] = path;
            }
            Err(message) => {
                append_log(
                    log_path,
                    &format!("compensação de afinação falhou, mistura com Tank-G fiel: {message}"),
                );
            }
        }
    }

    let mut cmd = Command::new(&ffmpeg);
    no_window(&mut cmd);
    cmd.args(["-hide_banner", "-y"]);
    if has_video {
        cmd.arg("-i").arg(video);
    }
    // Entradas na ordem das faixas separadas, mas a entrada
    // da mistura pode ser cópia processada, voz com clareza
    // ou Tank-G com compensação de afinação. Para a faixa
    // separada continuar fiel, cada cópia entra como entrada
    // extra no fim e o filtro aponta para ela.
    for audio in audios {
        cmd.arg("-i").arg(&audio.path);
    }
    let mut extra_inputs: Vec<(usize, usize)> = Vec::new();
    for index in [plan.clarity_index, plan.pitch_index].into_iter().flatten() {
        if mix_paths[index] != audios[index].path {
            cmd.arg("-i").arg(&mix_paths[index]);
            extra_inputs.push((index, audio_offset + audios.len() + extra_inputs.len()));
        }
    }
    let plan = if extra_inputs.is_empty() {
        plan
    } else {
        // Reaponta o filtro de cada cópia para a entrada extra.
        let mut filter = plan.filter.clone();
        if let Some(graph) = &mut filter {
            for (index, extra) in &extra_inputs {
                *graph = graph.replace(
                    &format!("[{}:a]", index + audio_offset),
                    &format!("[{extra}:a]"),
                );
            }
        }
        MixPlan { filter, ..plan }
    };
    // Faixas separadas passam pela mesma normalização de
    // carimbo da mistura: aresample com first_pts zero.
    // Sem isso a separada do Tank-G, FLAC direto a 44,1 kHz,
    // podia nascer deslocada da mistura, que o filtro já
    // alinhava, e ele ouviu a separada atrasada com a
    // mistura sincronizada. Taxa e amostras não mudam.
    let mut graph = plan.filter.clone().unwrap_or_default();
    for i in 0..audios.len() {
        if !graph.is_empty() {
            graph.push(';');
        }
        graph.push_str(&format!(
            "[{}:a]aresample=async=1:first_pts=0[sep{i}]",
            i + audio_offset
        ));
    }
    if !graph.is_empty() {
        cmd.args(["-filter_complex", &graph]);
    }
    if has_video {
        cmd.args(["-map", "0:v:0"]);
    }
    // Faixa 1 é sempre a mistura, mesmo com uma fonte só.
    if plan.filter.is_some() {
        cmd.args([
            "-map",
            "[mix]",
            "-metadata:s:a:0",
            &format!("title={}", crate::i18n::t("Mistura")),
        ]);
    } else if let Some(index) = plan.inputs.first() {
        let source = if let Some((_, extra)) = extra_inputs.iter().find(|(i, _)| i == index) {
            *extra
        } else {
            index + audio_offset
        };
        cmd.args([
            "-map",
            &format!("{source}:a:0"),
            "-metadata:s:a:0",
            &format!("title={}", crate::i18n::t("Mistura")),
        ]);
    }
    for (i, audio) in audios.iter().enumerate() {
        cmd.args(["-map", &format!("[sep{i}]")]);
        let idx = i + 1;
        cmd.args([
            &format!("-metadata:s:a:{idx}"),
            &format!("title={}", audio.title),
        ]);
    }
    if has_video {
        cmd.args(["-c:v", "copy"]);
    }
    cmd.args(["-c:a", "flac"]);
    cmd.arg(out);
    let status = cmd
        .stdout(Stdio::null())
        .stderr(stderr_to(log_path))
        .status()
        .map_err(|e| format!("abrir o ffmpeg ({}): {e}", ffmpeg.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "ffmpeg de mux saiu com {status}. Os temporários foram preservados e o log está em Vídeos/Toma/toma.log"
        ))
    }
}

/// Testa um codificador de verdade neste computador,
/// codificando quadros de mentira. Listar o codificador no
/// ffmpeg não prova que a placa aceita, NVENC sem NVIDIA,
/// AMF sem AMD e Quick Sync sem Intel só falham ao codificar,
/// por isso o teste é codificar mesmo, um por um.
pub fn probe_encoder_codec(codec: &str) -> bool {
    let Some(ffmpeg) = find_ffmpeg() else {
        return false;
    };
    let mut cmd = Command::new(ffmpeg);
    no_window(&mut cmd);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    cmd.args(encoder_input_args(codec));
    cmd.args([
        "-f",
        "lavfi",
        "-i",
        "color=black:size=320x240:rate=30",
        "-frames:v",
        "5",
    ]);
    cmd.args(encoder_filter_args(codec));
    cmd.args(["-c:v", codec, "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_ausente_falha_com_motivo_sem_crash() {
        std::env::set_var("TOMA_FFMPEG", "C:\\nao-existe\\ffmpeg.exe");
        assert!(find_ffmpeg().is_none());
        let pipe = VideoPipe::start(1920, 1080, 30, "h264_nvenc", Path::new("video.mkv"), None);
        assert!(pipe.is_err());
        let mux = mux_mkv(
            Path::new("video.mkv"),
            &[],
            Path::new("saida.mkv"),
            None,
            false,
            None,
            None,
        );
        assert!(mux.is_err());
        std::env::remove_var("TOMA_FFMPEG");
    }

    #[test]
    fn selecao_automatica_escolhe_o_melhor_que_funciona() {
        // Notebook AMD: só AMF responde, H.264 ganha do H.265.
        let mut available = [Some(false); 8];
        available[2] = Some(true);
        available[3] = Some(true);
        available[4] = Some(true);
        available[5] = Some(true);
        assert_eq!(best_encoder(&available), 4);
        // Notebook Intel sem H.265: Quick Sync H.264.
        available[4] = Some(false);
        available[5] = Some(false);
        available[6] = Some(true);
        assert_eq!(best_encoder(&available), 6);
        // Nada por hardware: x264 por programa.
        available[6] = Some(false);
        assert_eq!(best_encoder(&available), 2);
        // Ainda testando não conta como funcionando.
        assert_eq!(best_encoder(&[None; 8]), 2);
        // Reserva sempre do mesmo codec.
        for info in ENCODERS.iter().filter(|e| e.hardware) {
            assert_eq!(
                ENCODERS[info.fallback].label,
                if info.label.contains("H.265") {
                    "x265"
                } else {
                    "x264"
                }
            );
        }
    }

    #[test]
    fn mistura_nunca_processa_tank_g_nem_empilha_broadcast() {
        use AudioRole::*;
        // Tank-G e voz crua com limpeza: o filtro de limpeza
        // só na entrada da voz, Tank-G com anull.
        let plan = mix_plan(&[Tank, VoiceRaw], 1, true, false, false);
        assert_eq!(plan.inputs, vec![0, 1]);
        let graph = plan.filter.unwrap();
        assert!(graph.contains("[1:a]anull[m0]"), "{graph}");
        assert!(graph.contains("[2:a]highpass"), "{graph}");
        // Só Tank-G com limpeza ligada: nenhuma limpeza, era
        // o erro de alcançar a guitarra.
        let plan = mix_plan(&[Tank], 1, true, false, false);
        assert_eq!(plan.filter, None);
        assert_eq!(plan.clarity_index, None);
        // Broadcast e voz crua: mistura usa só o Broadcast,
        // clareza não empilha e limpeza não alcança ninguém.
        let plan = mix_plan(&[Tank, VoiceBroadcast, VoiceRaw], 1, true, true, false);
        assert_eq!(plan.inputs, vec![0, 1]);
        assert_eq!(plan.clarity_index, None);
        let graph = plan.filter.unwrap();
        assert!(!graph.contains("highpass"), "{graph}");
        assert!(!graph.contains("[3:a]"), "{graph}");
        // Voz crua com clareza: clareza na voz e limpeza não
        // empilha por cima.
        let plan = mix_plan(&[Tank, VoiceRaw], 1, true, true, false);
        assert_eq!(plan.clarity_index, Some(1));
        assert!(!plan.filter.unwrap().contains("highpass"));
        // Só voz crua com clareza: mistura é a cópia
        // processada, sem filtro.
        let plan = mix_plan(&[VoiceRaw], 0, false, true, false);
        assert_eq!(plan.inputs, vec![0]);
        assert_eq!(plan.clarity_index, Some(0));
        assert_eq!(plan.filter, None);
    }

    #[test]
    fn compensacao_so_na_copia_do_tank_g_da_mistura() {
        use AudioRole::*;
        // Ligada com Tank-G e voz: pitch só no Tank-G,
        // clareza continua só na voz, sem empilhar.
        let plan = mix_plan(&[Tank, VoiceRaw], 1, false, true, true);
        assert_eq!(plan.pitch_index, Some(0));
        assert_eq!(plan.clarity_index, Some(1));
        // Sem Tank-G não há compensação, mesmo ligada.
        let plan = mix_plan(&[VoiceRaw], 0, false, false, true);
        assert_eq!(plan.pitch_index, None);
        // Desligada não aponta para ninguém.
        let plan = mix_plan(&[Tank, VoiceRaw], 1, false, false, false);
        assert_eq!(plan.pitch_index, None);
    }

    #[test]
    fn wav_do_tank_g_desloca_e_fiel_fica_intacto() {
        let dir = std::env::temp_dir().join(format!("toma-afinacao-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let raw = dir.join("tank-g.wav");
        let mut stereo = Vec::new();
        for f in 0..44_100 {
            let t = f as f32 / 44_100.0;
            let v = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 0.3;
            stereo.push(v);
            stereo.push(v);
        }
        write_wav_stereo(&raw, 44_100, &stereo).unwrap();
        let before = std::fs::read(&raw).unwrap();
        let processed = pitch_wav(&raw, 1.0, 0).unwrap();
        assert_eq!(
            std::fs::read(&raw).unwrap(),
            before,
            "faixa separada fiel byte a byte"
        );
        let (rate, out) = read_wav_stereo(&processed).unwrap();
        assert_eq!(rate, 44_100);
        assert_eq!(
            out.len(),
            stereo.len(),
            "mesmo comprimento, atraso compensado"
        );
        assert_ne!(out, stereo, "cópia da mistura deslocada de verdade");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wav_da_voz_processa_e_cru_fica_intacto() {
        let dir = std::env::temp_dir().join(format!("toma-clareza-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let raw = dir.join("am8-cru.wav");
        let mut stereo = Vec::new();
        for f in 0..48_000 {
            let t = f as f32 / 48_000.0;
            let v = (2.0 * std::f32::consts::PI * 160.0 * t).sin() * 0.3;
            stereo.push(v);
            stereo.push(v);
        }
        write_wav_stereo(&raw, 48_000, &stereo).unwrap();
        let before = std::fs::read(&raw).unwrap();
        let processed = clarity_wav(&raw, 0.8, toma_core::VoiceClarityModel::Original).unwrap();
        assert_eq!(std::fs::read(&raw).unwrap(), before, "cru intacto");
        let (rate, out) = read_wav_stereo(&processed).unwrap();
        assert_eq!(rate, 48_000);
        assert_eq!(out.len(), stereo.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
