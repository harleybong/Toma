//! Clareza de voz em gravação já pronta, pela Biblioteca.
//!
//! O original nunca é tocado: a faixa de voz escolhida é
//! extraída para temporário, processada pelo mesmo RNNoise da
//! gravação ao vivo, em uma ou duas passadas, e remontada num
//! MKV novo ao lado. Vídeo e demais faixas são copiados sem
//! reencodar, a faixa processada entra em FLAC com título
//! indicando clareza e modelo. Tudo fora da interface, com
//! progresso, cancelar e erro com motivo. Nenhum processo
//! filho com janela de console.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use toma_core::{VoiceClarity, VoiceClarityModel};

#[derive(Clone, Debug, PartialEq)]
pub struct StreamInfo {
    pub index: usize,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioTrack {
    /// Índice absoluto da faixa no arquivo, para o -map.
    pub index: usize,
    /// Posição entre as faixas de áudio, para o -c:a:N.
    pub audio_index: usize,
    pub title: String,
    pub sample_rate: u32,
    pub channels: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Probe {
    pub streams: Vec<StreamInfo>,
    pub audio: Vec<AudioTrack>,
}

/// Lê a saída do ffmpeg -i: faixas, títulos, taxa e canais.
/// Título vem nas linhas de metadado logo abaixo da faixa.
pub fn parse_probe(text: &str) -> Probe {
    let mut probe = Probe::default();
    let mut audio_index = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Stream #") {
            // Stream #0:2(por): Audio: flac, 48000 Hz, stereo, s32
            let Some((head, tail)) = rest.split_once(':') else {
                continue;
            };
            let _ = head;
            let Some((idx_part, desc)) = tail.split_once(':') else {
                continue;
            };
            let idx_text: String = idx_part
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let Ok(index) = idx_text.parse::<usize>() else {
                continue;
            };
            let desc = desc.trim();
            let kind = if desc.starts_with("Video:") {
                "video"
            } else if desc.starts_with("Audio:") {
                "audio"
            } else if desc.starts_with("Subtitle:") {
                "subtitle"
            } else {
                "other"
            }
            .to_string();
            probe.streams.push(StreamInfo {
                index,
                kind: kind.clone(),
            });
            if kind == "audio" {
                let mut rate = 48_000u32;
                let mut channels = 2u32;
                for part in desc.split(',') {
                    let part = part.trim();
                    if let Some(hz) = part.strip_suffix(" Hz") {
                        if let Ok(v) = hz.trim().parse::<u32>() {
                            rate = v;
                        }
                    }
                    channels = match part {
                        "mono" => 1,
                        "stereo" => 2,
                        "5.1" | "5.1(side)" => 6,
                        "7.1" => 8,
                        _ => channels,
                    };
                    if let Some(n) = part.strip_suffix(" channels") {
                        if let Ok(v) = n.trim().parse::<u32>() {
                            channels = v;
                        }
                    }
                }
                probe.audio.push(AudioTrack {
                    index,
                    audio_index,
                    title: String::new(),
                    sample_rate: rate,
                    channels,
                });
                audio_index += 1;
            }
        } else if let Some(rest) = trimmed.strip_prefix("title") {
            if let Some((_, value)) = rest.split_once(':') {
                let value = value.trim();
                if !value.is_empty() {
                    if let Some(last) = probe.audio.last_mut() {
                        if last.title.is_empty() {
                            last.title = value.to_string();
                        }
                    }
                }
            }
        }
    }
    probe
}

/// Faixa de voz provável: nome de microfone ou Broadcast,
/// nunca mistura nem guitarra. Sem palpite, a primeira.
pub fn default_voice_track(audio: &[AudioTrack]) -> usize {
    let score = |title: &str| -> i32 {
        let t = title.to_lowercase();
        let mut s = 0;
        for good in [
            "fifine",
            "microphone",
            "microfone",
            "broadcast",
            "voice",
            "voz",
            "am8",
        ] {
            if t.contains(good) {
                s += 2;
            }
        }
        for bad in [
            "mistura",
            "mix",
            "mezcla",
            "tank",
            "usb-audio",
            "usb audio",
            "guitar",
        ] {
            if t.contains(bad) {
                s -= 3;
            }
        }
        s
    };
    audio
        .iter()
        .enumerate()
        .max_by_key(|(_, a)| score(&a.title))
        .map(|(i, _)| i)
        .unwrap_or(0)
}

/// Nome do arquivo novo, sufixo claro com o modelo, sem
/// sobrescrever o que já existe.
pub fn output_path(input: &Path, model: VoiceClarityModel) -> PathBuf {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "gravacao".into());
    let suffix = match model {
        VoiceClarityModel::Rust => "clareza-rnnoise-rust",
        VoiceClarityModel::Original => "clareza-rnnoise-original",
    };
    let dir = input.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut candidate = dir.join(format!("{stem}-{suffix}.mkv"));
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{stem}-{suffix}-{n}.mkv"));
        n += 1;
    }
    candidate
}

pub struct JobShared {
    pub progress: Mutex<f32>,
    pub stage: Mutex<String>,
    pub done: Mutex<Option<Result<PathBuf, String>>>,
    pub cancel: AtomicBool,
}

impl JobShared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            progress: Mutex::new(0.0),
            stage: Mutex::new(String::new()),
            done: Mutex::new(None),
            cancel: AtomicBool::new(false),
        })
    }
    fn set(&self, progress: f32, stage: &str) {
        if let Ok(mut p) = self.progress.lock() {
            *p = progress.clamp(0.0, 1.0);
        }
        if let Ok(mut s) = self.stage.lock() {
            *s = stage.to_string();
        }
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

pub fn probe_file(ffmpeg: &Path, input: &Path) -> Result<Probe, String> {
    let mut cmd = Command::new(ffmpeg);
    no_window(&mut cmd);
    let out = cmd
        .arg("-hide_banner")
        .arg("-i")
        .arg(input)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("abrir o ffmpeg: {e}"))?;
    let probe = parse_probe(&String::from_utf8_lossy(&out.stderr));
    if probe.audio.is_empty() {
        return Err("nenhuma faixa de áudio nesta gravação".into());
    }
    Ok(probe)
}

/// Roda o ffmpeg esperando sem travar, matando se cancelar.
/// Devolve o rabo do erro para a mensagem ter motivo.
fn run_ffmpeg(
    ffmpeg: &Path,
    args: &[std::ffi::OsString],
    shared: &JobShared,
    what: &str,
) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    no_window(&mut cmd);
    let mut child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{what}: abrir o ffmpeg: {e}"))?;
    let mut stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut text = String::new();
        if let Some(mut pipe) = stderr.take() {
            let _ = pipe.read_to_string(&mut text);
        }
        text
    });
    loop {
        if shared.cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err("cancelado".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let text = reader.join().unwrap_or_default();
                if status.success() {
                    return Ok(());
                }
                let tail: Vec<&str> = text.lines().rev().take(3).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                return Err(format!("{what}: {}", tail.join(" ")));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => return Err(format!("{what}: {e}")),
        }
    }
}

/// Uma passada de clareza em pedaços de um segundo, com
/// progresso e cancelar entre pedaços. Mesmo número de
/// quadros da entrada, latência do modelo compensada.
fn process_pass(
    input: &[f32],
    rate: u32,
    amount: f32,
    model: VoiceClarityModel,
    shared: &JobShared,
    from: f32,
    to: f32,
    stage: &str,
) -> Result<Vec<f32>, String> {
    let frames = input.len() / 2;
    let mut clarity = VoiceClarity::with_model(amount, model);
    let chunk = (rate as usize).max(480) * 2;
    let mut collected: Vec<f32> = Vec::with_capacity(input.len());
    let mut at = 0usize;
    while at < input.len() {
        if shared.cancelled() {
            return Err("cancelado".into());
        }
        let end = (at + chunk).min(input.len());
        collected.extend_from_slice(&clarity.process_stereo(&input[at..end], rate));
        at = end;
        let frac = at as f32 / input.len().max(1) as f32;
        shared.set(from + (to - from) * frac, stage);
    }
    // Rabo de silêncio para o último quadro sair do modelo.
    let tail = vec![0.0f32; (rate as usize / 5).max(960) * 2];
    collected.extend_from_slice(&clarity.process_stereo(&tail, rate));
    let latency = (rate as usize * model.latency_ms() as usize) / 1000;
    let mut out = vec![0.0f32; frames * 2];
    for f in 0..frames {
        let idx = latency + f;
        if idx * 2 + 1 < collected.len() {
            out[f * 2] = collected[idx * 2];
            out[f * 2 + 1] = collected[idx * 2 + 1];
        }
    }
    Ok(out)
}

pub struct JobRequest {
    pub ffmpeg: PathBuf,
    pub input: PathBuf,
    pub probe: Probe,
    pub track: AudioTrack,
    pub model: VoiceClarityModel,
    pub amount: f32,
    pub two_passes: bool,
    pub title: String,
    pub stages: [String; 4],
}

/// Trabalho inteiro em thread própria. O original só é lido.
pub fn run_job(req: JobRequest, shared: Arc<JobShared>) {
    let result = run_job_inner(&req, &shared);
    if let Ok(mut done) = shared.done.lock() {
        *done = Some(result);
    }
}

fn run_job_inner(req: &JobRequest, shared: &JobShared) -> Result<PathBuf, String> {
    let dir = req
        .input
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let raw_in = dir.join(format!(".toma-clareza-{stamp}-entrada.raw"));
    let raw_out = dir.join(format!(".toma-clareza-{stamp}-saida.raw"));
    let output = output_path(&req.input, req.model);
    let tmp_out = dir.join(format!(".toma-clareza-{stamp}-saida.mkv"));
    let cleanup = |paths: &[&Path]| {
        for p in paths {
            let _ = std::fs::remove_file(p);
        }
    };

    // 1. Extrair a faixa de voz como f32 estéreo na taxa dela.
    shared.set(0.02, &req.stages[0]);
    let rate = req.track.sample_rate.max(8_000);
    let extract: Vec<std::ffi::OsString> = vec![
        "-hide_banner".into(),
        "-v".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        req.input.clone().into(),
        "-map".into(),
        format!("0:{}", req.track.index).into(),
        "-ac".into(),
        "2".into(),
        "-ar".into(),
        rate.to_string().into(),
        "-f".into(),
        "f32le".into(),
        raw_in.clone().into(),
    ];
    if let Err(e) = run_ffmpeg(&req.ffmpeg, &extract, shared, &req.stages[0]) {
        cleanup(&[&raw_in]);
        return Err(e);
    }
    let bytes = std::fs::read(&raw_in).map_err(|e| format!("ler a faixa extraída: {e}"))?;
    cleanup(&[&raw_in]);
    if bytes.len() < 8 {
        return Err("a faixa de voz está vazia".into());
    }
    let mut samples: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    if samples.len() % 2 == 1 {
        samples.pop();
    }

    // 2. Clareza, uma ou duas passadas.
    let passes = if req.two_passes { 2 } else { 1 };
    for pass in 0..passes {
        let from = 0.10 + 0.65 * (pass as f32 / passes as f32);
        let to = 0.10 + 0.65 * ((pass + 1) as f32 / passes as f32);
        match process_pass(
            &samples,
            rate,
            req.amount,
            req.model,
            shared,
            from,
            to,
            &req.stages[1],
        ) {
            Ok(done) => samples = done,
            Err(e) => return Err(e),
        }
    }

    // 3. Escrever o processado e remontar copiando o resto.
    shared.set(0.78, &req.stages[2]);
    {
        let mut file = std::fs::File::create(&raw_out)
            .map_err(|e| format!("escrever o áudio processado: {e}"))?;
        let mut buf: Vec<u8> = Vec::with_capacity(samples.len() * 4);
        for s in &samples {
            buf.extend_from_slice(&s.clamp(-1.0, 1.0).to_le_bytes());
        }
        file.write_all(&buf)
            .map_err(|e| format!("escrever o áudio processado: {e}"))?;
    }
    let mut args: Vec<std::ffi::OsString> = vec![
        "-hide_banner".into(),
        "-v".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        req.input.clone().into(),
        "-f".into(),
        "f32le".into(),
        "-ar".into(),
        rate.to_string().into(),
        "-ac".into(),
        "2".into(),
        "-i".into(),
        raw_out.clone().into(),
    ];
    // Mesma ordem de faixas do original: a alvo vem do
    // processado, as outras são copiadas sem reencodar.
    for stream in &req.probe.streams {
        args.push("-map".into());
        if stream.index == req.track.index {
            args.push("1:a:0".into());
        } else {
            args.push(format!("0:{}", stream.index).into());
        }
    }
    args.push("-c".into());
    args.push("copy".into());
    args.push(format!("-c:a:{}", req.track.audio_index).into());
    args.push("flac".into());
    args.push(format!("-metadata:s:a:{}", req.track.audio_index).into());
    args.push(format!("title={}", req.title).into());
    args.push(tmp_out.clone().into());
    shared.set(0.85, &req.stages[3]);
    if let Err(e) = run_ffmpeg(&req.ffmpeg, &args, shared, &req.stages[3]) {
        cleanup(&[&raw_out, &tmp_out]);
        return Err(e);
    }
    cleanup(&[&raw_out]);
    if shared.cancelled() {
        cleanup(&[&tmp_out]);
        return Err("cancelado".into());
    }
    // Só vira arquivo final depois de remontar inteiro, e
    // nunca por cima de outro: nome conferido de novo aqui.
    let output = if output.exists() {
        output_path(&req.input, req.model)
    } else {
        output
    };
    std::fs::rename(&tmp_out, &output).map_err(|e| format!("salvar o arquivo novo: {e}"))?;
    shared.set(1.0, &req.stages[3]);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
Input #0, matroska,webm, from 'toma.mkv':
  Duration: 00:00:30.00, start: 0.000000, bitrate: 10000 kb/s
  Stream #0:0: Video: h264 (High), yuv420p, 1280x720, 30 fps
  Stream #0:1: Audio: flac, 48000 Hz, stereo, s32 (24 bit)
    Metadata:
      title           : Mistura
  Stream #0:2: Audio: flac, 44100 Hz, stereo, s32 (24 bit)
    Metadata:
      title           : Microfone USB-Audio
  Stream #0:3: Audio: flac, 48000 Hz, stereo, s32 (24 bit)
    Metadata:
      title           : Microphone (fifine Microphone)
";

    #[test]
    fn probe_le_faixas_titulos_e_taxas() {
        let probe = parse_probe(SAMPLE);
        assert_eq!(probe.streams.len(), 4);
        assert_eq!(probe.audio.len(), 3);
        assert_eq!(probe.audio[0].title, "Mistura");
        assert_eq!(probe.audio[1].sample_rate, 44_100);
        assert_eq!(probe.audio[2].index, 3);
        assert_eq!(probe.audio[2].audio_index, 2);
    }

    #[test]
    fn voz_padrao_e_o_microfone_nao_a_mistura() {
        let probe = parse_probe(SAMPLE);
        assert_eq!(default_voice_track(&probe.audio), 2);
    }

    #[test]
    fn nome_novo_tem_sufixo_do_modelo() {
        let dir = std::env::temp_dir().join("toma-clareza-teste-nome");
        let _ = std::fs::create_dir_all(&dir);
        let input = dir.join("toma_2026.mkv");
        let out = output_path(&input, VoiceClarityModel::Rust);
        assert!(out
            .to_string_lossy()
            .ends_with("toma_2026-clareza-rnnoise-rust.mkv"));
        let out = output_path(&input, VoiceClarityModel::Original);
        assert!(out
            .to_string_lossy()
            .ends_with("toma_2026-clareza-rnnoise-original.mkv"));
    }
}

/// Nome seguro de arquivo a partir do título da faixa.
pub fn sanitize_file_part(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '(' | ')') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('-').trim().to_string();
    if cleaned.is_empty() {
        "faixa".into()
    } else {
        cleaned
    }
}

/// Arquivo de uma faixa separada: gravação mais nome da
/// faixa, sem sobrescrever o que já existe.
pub fn split_output_path(input: &Path, out_dir: &Path, title: &str, format: usize) -> PathBuf {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "gravacao".into());
    let ext = if format == 1 { "wav" } else { "flac" };
    let part = sanitize_file_part(title);
    let mut candidate = out_dir.join(format!("{stem} - {part}.{ext}"));
    let mut n = 2;
    while candidate.exists() {
        candidate = out_dir.join(format!("{stem} - {part} ({n}).{ext}"));
        n += 1;
    }
    candidate
}

pub struct SplitRequest {
    pub ffmpeg: PathBuf,
    pub input: PathBuf,
    pub tracks: Vec<AudioTrack>,
    pub format: usize,
    pub out_dir: PathBuf,
    pub stage: String,
}

/// Separa as faixas escolhidas, uma por vez, com progresso e
/// cancelar. FLAC copia sem perda quando a faixa já é FLAC,
/// WAV sai em PCM de 24 bits. Original só é lido.
pub fn run_split_job(req: SplitRequest, shared: Arc<JobShared>) {
    let result = run_split_inner(&req, &shared);
    if let Ok(mut done) = shared.done.lock() {
        *done = Some(result);
    }
}

fn run_split_inner(req: &SplitRequest, shared: &JobShared) -> Result<PathBuf, String> {
    if req.tracks.is_empty() {
        return Err("nenhuma faixa escolhida".into());
    }
    std::fs::create_dir_all(&req.out_dir).map_err(|e| format!("criar a pasta de saída: {e}"))?;
    let total = req.tracks.len() as f32;
    for (i, track) in req.tracks.iter().enumerate() {
        if shared.cancelled() {
            return Err("cancelado".into());
        }
        let title = if track.title.is_empty() {
            format!("faixa {}", track.audio_index + 1)
        } else {
            track.title.clone()
        };
        shared.set(i as f32 / total, &format!("{}: {title}", req.stage));
        let output = split_output_path(&req.input, &req.out_dir, &title, req.format);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let ext = if req.format == 1 { "wav" } else { "flac" };
        let tmp = req.out_dir.join(format!(".toma-faixa-{stamp}-{i}.{ext}"));
        let codec = if req.format == 1 { "pcm_s24le" } else { "flac" };
        let args: Vec<std::ffi::OsString> = vec![
            "-hide_banner".into(),
            "-v".into(),
            "error".into(),
            "-y".into(),
            "-i".into(),
            req.input.clone().into(),
            "-map".into(),
            format!("0:{}", track.index).into(),
            "-vn".into(),
            "-c:a".into(),
            codec.into(),
            "-metadata".into(),
            format!("title={title}").into(),
            tmp.clone().into(),
        ];
        if let Err(e) = run_ffmpeg(&req.ffmpeg, &args, shared, &req.stage) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        let output = if output.exists() {
            split_output_path(&req.input, &req.out_dir, &title, req.format)
        } else {
            output
        };
        std::fs::rename(&tmp, &output).map_err(|e| format!("salvar a faixa separada: {e}"))?;
        shared.set((i + 1) as f32 / total, &format!("{}: {title}", req.stage));
    }
    Ok(req.out_dir.clone())
}
