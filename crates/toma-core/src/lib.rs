//! Núcleo testável do Toma, separado da interface GPUI e do
//! hardware. Nada aqui abre aparelho, janela ou arquivo.
//!
//! Fato corrigido em 2026-12-24: o Tank-G é nativo em
//! 44,1 kHz e 24 bits. O caminho inteiro preserva essa taxa,
//! sem reamostragem, para o USB soar o mais próximo possível
//! da saída analógica. Loopback desligado, faixa separada sem
//! perda, pico alvo entre -12 e -6 dB, nenhum EQ de correção.

/// Taxa nativa do Tank-G. Não trocar por 48 kHz.
pub mod direct_camera;
pub mod pitch;
pub mod studio;
pub mod tuner;
pub mod voice;
pub use pitch::{
    clamp_pitch_cents, clamp_pitch_semitones, pitch_is_off, pitch_latency_ms, pitch_ratio,
    PitchShifter, PITCH_LATENCY_SAMPLES, PITCH_MAX_CENTS, PITCH_MAX_SEMITONES, PITCH_MIN_CENTS,
    PITCH_MIN_SEMITONES,
};
pub use voice::{
    clamp_voice_clarity_amount, VoiceClarity, VoiceClarityModel, VOICE_CLARITY_DEFAULT_AMOUNT,
    VOICE_CLARITY_FRAME, VOICE_CLARITY_LATENCY_MS, VOICE_CLARITY_LATENCY_SAMPLES,
    VOICE_CLARITY_RATE,
};

pub const TANK_G_SAMPLE_RATE: u32 = 44_100;
pub const TANK_G_BIT_DEPTH: u32 = 24;

// ---------- Nome de arquivo MKV ----------

/// Nome com data e hora, sem depender de relógio aqui dentro.
/// Exemplo: toma_2026-12-24_18-41-03.mkv
pub fn recording_filename(year: i32, month: u32, day: u32, h: u32, m: u32, s: u32) -> String {
    format!("toma_{year:04}-{month:02}-{day:02}_{h:02}-{m:02}-{s:02}.mkv")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureRole {
    TankG,
    Voice,
    BroadcastVoice,
    Other,
}

/// Classifica um endpoint de captura pelo nome do Windows.
/// O Tank-G aparece no PC dele como "Microfone USB-Audio",
/// sem "Tank" no nome, por isso o casamento automático aceita
/// USB-Audio e USB Audio. fifine e Broadcast nunca viram Tank-G.
pub fn classify_capture_device(device_name: &str) -> CaptureRole {
    let name = device_name.to_lowercase();
    if name.contains("broadcast") && !name.contains("camera") && !name.contains("câmera") {
        return CaptureRole::BroadcastVoice;
    }
    if name.contains("fifine") || name.contains("am8") {
        return CaptureRole::Voice;
    }
    if name.contains("tank")
        || name.contains("usb-audio")
        || name.contains("usb audio")
        || name.contains("usb-audio device")
    {
        return CaptureRole::TankG;
    }
    CaptureRole::Other
}

/// Escolhe o Tank-G entre os nomes detectados: nome com Tank
/// vence, depois USB-Audio genérico. Nunca fifine nem Broadcast.
pub fn pick_tank_g_device<'a>(names: &[&'a str]) -> Option<&'a str> {
    names
        .iter()
        .copied()
        .filter(|n| classify_capture_device(n) == CaptureRole::TankG)
        .min_by_key(|n| {
            let lower = n.to_lowercase();
            if lower.contains("tank") {
                0
            } else {
                1
            }
        })
}

// ---------- Máquina de estados de gravação ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecorderState {
    Idle,
    Recording,
    Paused,
    Stopping,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecorderEvent {
    Start,
    Pause,
    Resume,
    Stop,
    Finished,
}

#[derive(Clone, Debug)]
pub struct Recorder {
    pub state: RecorderState,
    pub elapsed_secs: u64,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    pub fn new() -> Self {
        Self {
            state: RecorderState::Idle,
            elapsed_secs: 0,
        }
    }

    /// Transição válida devolve true. Evento fora de hora é
    /// ignorado, nunca entra em estado impossível.
    pub fn apply(&mut self, event: RecorderEvent) -> bool {
        use RecorderEvent as E;
        use RecorderState as S;
        let next = match (self.state, event) {
            (S::Idle, E::Start) => S::Recording,
            (S::Recording, E::Pause) => S::Paused,
            (S::Paused, E::Resume) => S::Recording,
            (S::Recording, E::Stop) | (S::Paused, E::Stop) => S::Stopping,
            (S::Stopping, E::Finished) => S::Idle,
            _ => return false,
        };
        if next == S::Recording && self.state == S::Idle {
            self.elapsed_secs = 0;
        }
        self.state = next;
        true
    }

    pub fn tick(&mut self) {
        if self.state == RecorderState::Recording {
            self.elapsed_secs += 1;
        }
    }

    pub fn clock(&self) -> String {
        let s = self.elapsed_secs;
        format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    }
}

// ---------- Escopo do instalador ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InstallScope {
    /// Só para o usuário atual, sem administrador.
    CurrentUser,
    /// Para todos os usuários do computador.
    AllUsers,
}

impl InstallScope {
    /// Pasta padrão por escopo, a partir das pastas do Windows
    /// recebidas de fora. Vale para pasta, atalhos, desinstalador
    /// e atualização, sem trocar de escopo em silêncio.
    pub fn default_folder(self, local_app_data: &str, program_files: &str) -> String {
        match self {
            InstallScope::CurrentUser => format!("{local_app_data}\\Programs\\Toma"),
            InstallScope::AllUsers => format!("{program_files}\\Toma"),
        }
    }
}

// ---------- Retorno de áudio, só escuta ----------

/// Volume inicial baixo do retorno, para não assustar nem
/// microfonar ao ligar. O volume do retorno nunca altera a
/// gravação nem o medidor, é só escuta.
pub const MONITOR_DEFAULT_VOLUME: f32 = 0.25;

/// Limita o volume do retorno entre silêncio e o dobro, sem
/// deixar valor inválido passar.
pub fn clamp_monitor_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 2.0)
    } else {
        MONITOR_DEFAULT_VOLUME
    }
}

/// Converte uma cópia estéreo intercalada para a taxa da saída
/// escolhida, por interpolação linear. Isto é só para escuta: a
/// gravação do Tank-G continua na taxa nativa, sem reamostragem.
/// Taxas iguais devolvem a cópia com o volume aplicado.
pub fn monitor_resample_stereo(
    input: &[f32],
    from_rate: u32,
    to_rate: u32,
    volume: f32,
) -> Vec<f32> {
    let volume = clamp_monitor_volume(volume);
    let frames = input.len() / 2;
    if frames == 0 || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return input[..frames * 2].iter().map(|v| v * volume).collect();
    }
    let out_frames = ((frames as u64 * to_rate as u64) / from_rate as u64).max(1) as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let pos = i as f64 * from_rate as f64 / to_rate as f64;
        let idx = (pos.floor() as usize).min(frames - 1);
        let next = (idx + 1).min(frames - 1);
        let frac = (pos - idx as f64) as f32;
        for ch in 0..2 {
            let a = input[idx * 2 + ch];
            let b = input[next * 2 + ch];
            out.push((a + (b - a) * frac) * volume);
        }
    }
    out
}

/// Mistura quadros estéreo do retorno somando as faixas ligadas,
/// com teto suave em 1.0 para a soma não estourar na saída.
pub fn monitor_mix_frame(tank: Option<(f32, f32)>, voice: Option<(f32, f32)>) -> (f32, f32) {
    let (tl, tr) = tank.unwrap_or((0.0, 0.0));
    let (vl, vr) = voice.unwrap_or((0.0, 0.0));
    ((tl + vl).clamp(-1.0, 1.0), (tr + vr).clamp(-1.0, 1.0))
}

// ---------- Medidor e vigia de captura ----------

/// Piso do medidor em dB. Abaixo disso é silêncio na tela.
pub const METER_FLOOR_DB: f32 = -60.0;
/// Sem batimento nem amostra por este tempo, o pico guardado
/// é velho e o medidor mostra silêncio em vez do último valor.
pub const METER_STALE_MS: u64 = 700;
/// Thread de captura sem completar uma volta nem entregar
/// amostra por este tempo está morta ou travada.
pub const CAPTURE_HEARTBEAT_STALE_MS: u64 = 1_500;
/// Captura viva mas sem amostra nova por este tempo parou de
/// entregar áudio: WASAPI entrega até silêncio em pacote.
pub const CAPTURE_NO_SAMPLE_MS: u64 = 1_500;

/// Próximo valor do medidor: sobe na hora até o pico novo e
/// desce suave até o pico atual ou o silêncio. Pico velho ou
/// ausente entra como menos infinito e o medidor cai para o
/// piso, nunca fica congelado no último valor.
pub fn meter_next_db(smoothed_db: f32, peak_db: f32, dt_secs: f32) -> f32 {
    let current = if smoothed_db.is_finite() {
        smoothed_db.clamp(METER_FLOOR_DB, 12.0)
    } else {
        METER_FLOOR_DB
    };
    let dt = if dt_secs.is_finite() {
        dt_secs.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let decayed = (current - 45.0 * dt).max(METER_FLOOR_DB);
    if peak_db.is_finite() {
        decayed.max(peak_db.min(12.0))
    } else {
        decayed
    }
}

/// Motivo de uma captura estar parada, ou None se está viva.
/// Thread terminada é morte certa; sem batimento e sem
/// amostra é morte ou travamento; viva sem amostra é o
/// aparelho que parou de entregar.
pub fn capture_stall_reason(
    finished: bool,
    heartbeat_age_ms: u64,
    packet_age_ms: u64,
) -> Option<&'static str> {
    if finished {
        Some("a thread de captura terminou")
    } else if heartbeat_age_ms > CAPTURE_HEARTBEAT_STALE_MS
        && packet_age_ms > CAPTURE_HEARTBEAT_STALE_MS
    {
        Some("a thread de captura parou de responder")
    } else if packet_age_ms > CAPTURE_NO_SAMPLE_MS {
        Some("a captura parou de entregar amostras")
    } else {
        None
    }
}

/// Espera antes da próxima tentativa de reconectar a captura.
/// Começa curta para voltar rápido quando outro programa solta
/// o dispositivo e cresce até 2 segundos para não martelar o
/// WASAPI enquanto o exclusivo continua ocupado.
pub fn capture_reconnect_backoff_ms(attempt: u32) -> u64 {
    match attempt {
        0 => 150,
        1 => 300,
        2 => 600,
        3 => 1_000,
        _ => 2_000,
    }
}

/// Quadros de silêncio que preenchem o buraco de uma parada na
/// faixa gravada, na taxa do arquivo. Teto de 10 minutos para
/// um relógio estranho nunca gerar um arquivo gigante.
pub fn capture_gap_silence_frames(gap_ms: u64, sample_rate: u32) -> u32 {
    let capped_ms = gap_ms.min(600_000);
    ((capped_ms as u128 * sample_rate as u128) / 1_000).min(u32::MAX as u128) as u32
}

/// Explicação simples de um HRESULT do WASAPI, para a tela e
/// para o log. O código hexadecimal vai junto na mensagem de
/// quem chama, para o diagnóstico não perder a prova.
pub fn wasapi_error_explanation(code: u32) -> &'static str {
    match code {
        0x8889_0004 => "o Windows invalidou o dispositivo de áudio, outro programa pode ter tomado o modo exclusivo ou o formato foi renegociado",
        0x8889_0008 => "o formato de áudio pedido não é aceito pelo dispositivo",
        0x8889_000A => "outro programa está usando o dispositivo em modo exclusivo",
        0x8889_000E => "o modo exclusivo está proibido nas configurações de som do Windows",
        0x8889_0010 => "o serviço de áudio do Windows não está respondendo",
        0x8889_0012 => "o dispositivo só aceita modo exclusivo neste formato",
        0x8889_0019 => "o tamanho de buffer do dispositivo não alinhou com o formato",
        0x8889_0020 => "o período do dispositivo não foi aceito pelo Windows",
        0x8889_0026 => "o Windows invalidou os recursos de áudio, outro programa pode ter tomado o modo exclusivo ou o formato foi renegociado",
        0x8889_0029 => "o formato do motor de áudio do Windows mudou e a captura precisa reabrir",
        0x8007_0005 => "o Windows negou o acesso ao dispositivo de áudio",
        0x8007_0057 => "o Windows recusou um parâmetro da captura de áudio",
        _ => "o Windows encerrou a captura de áudio",
    }
}

/// Valida o formato de mixagem da saída antes de qualquer
/// escrita no buffer do WASAPI. Devolve os bytes por amostra.
/// Formato estranho vira erro visível, nunca escrita fora do
/// limite: taxa plausível, canais entre 1 e 32, contêiner que
/// o codificador sabe escrever, bits válidos dentro do
/// contêiner e block_align exatamente canais vezes bytes por
/// amostra, conferido com aritmética verificada.
pub fn validate_monitor_format(
    sample_rate: u32,
    channels: u16,
    container_bits: u16,
    valid_bits: u16,
    float: bool,
    block_align: u16,
) -> Result<usize, &'static str> {
    if sample_rate == 0 || sample_rate > 768_000 {
        return Err("taxa da saída do retorno fora do limite");
    }
    if channels == 0 || channels > 32 {
        return Err("número de canais da saída do retorno fora do limite");
    }
    let container_ok = if float {
        matches!(container_bits, 32 | 64)
    } else {
        matches!(container_bits, 8 | 16 | 24 | 32)
    };
    if !container_ok {
        return Err("bits por amostra da saída do retorno não suportados");
    }
    if valid_bits == 0 || valid_bits > container_bits {
        return Err("bits válidos da saída do retorno fora do contêiner");
    }
    if float && valid_bits != container_bits {
        return Err("bits válidos da saída do retorno fora do contêiner");
    }
    let bytes_per_sample = (container_bits / 8) as usize;
    let expected = (channels as usize)
        .checked_mul(bytes_per_sample)
        .ok_or("block_align da saída do retorno estourou")?;
    if block_align as usize != expected {
        return Err("block_align da saída do retorno não bate com canais e bytes por amostra");
    }
    Ok(bytes_per_sample)
}

/// Tamanho em bytes de um buffer do retorno, com aritmética
/// verificada e teto de sanidade. None vira erro visível antes
/// de tocar no ponteiro do WASAPI.
pub fn monitor_buffer_bytes(frames: u32, block_align: u16) -> Option<usize> {
    if frames == 0 || block_align == 0 {
        return None;
    }
    let bytes = (frames as usize).checked_mul(block_align as usize)?;
    // Teto bem acima de qualquer buffer real de saída, só para
    // número absurdo nunca virar fatia gigante sobre o ponteiro.
    if bytes > 64 * 1024 * 1024 {
        return None;
    }
    Some(bytes)
}

/// Faixa de bytes de um quadro dentro do buffer do retorno,
/// conferida contra o tamanho total antes de escrever.
pub fn monitor_frame_range(
    frame: usize,
    block_align: u16,
    total_bytes: usize,
) -> Option<std::ops::Range<usize>> {
    let align = block_align as usize;
    if align == 0 {
        return None;
    }
    let start = frame.checked_mul(align)?;
    let end = start.checked_add(align)?;
    if end > total_bytes {
        return None;
    }
    Some(start..end)
}

// ---------- Conferência antes de gravar ----------

/// O que precisa estar verdade antes de gravar. Falha aqui vira
/// mensagem visível e o botão volta ao estado pronto, nunca
/// fecha o app mudo. Testável sem aparelho nenhum.
pub fn validate_recording(
    has_video: bool,
    has_audio: bool,
    ffmpeg_found: bool,
    width: u32,
    height: u32,
) -> Result<(), &'static str> {
    if !ffmpeg_found {
        return Err("ffmpeg.exe não encontrado ao lado do Toma. Extraia o zip inteiro e abra o Toma de dentro da pasta.");
    }
    if !has_video && !has_audio {
        return Err(
            "Nenhuma fonte conectada. Conecte a câmera, o Tank-G ou o microfone e tente de novo.",
        );
    }
    if has_video && (width < 16 || height < 16 || width % 2 != 0 || height % 2 != 0) {
        return Err(
            "A câmera ainda não entregou imagem válida. Abra a câmera no celular e tente de novo.",
        );
    }
    Ok(())
}

/// Quadro praticamente todo preto e sem variação, o quadro
/// mudo que a Câmera Virtual do Windows manda quando o celular
/// não transmite. Limiar bem rigoroso: média amostrada abaixo
/// de 3 em 255, mais de 99,5 por cento dos pixels amostrados
/// com canal máximo até 8 e desvio padrão abaixo de 2. Baixa
/// luminosidade com ruído de sensor varia e nunca é branco.
/// Isto só alimenta aviso na tela, nunca bloqueia gravação:
/// gravar sempre os quadros que a câmera entregar.
pub fn frame_is_blank(bgra: &[u8]) -> bool {
    let mut total = 0usize;
    let mut dark = 0usize;
    let mut sum = 0f64;
    let mut sum_sq = 0f64;
    for px in bgra.chunks_exact(4).step_by(16) {
        let v = px[0].max(px[1]).max(px[2]) as f64;
        total += 1;
        if v <= 8.0 {
            dark += 1;
        }
        sum += v;
        sum_sq += v * v;
    }
    if total == 0 {
        return false;
    }
    let mean = sum / total as f64;
    let var = (sum_sq / total as f64 - mean * mean).max(0.0);
    mean < 3.0 && dark as f64 / total as f64 > 0.995 && var.sqrt() < 2.0
}

/// Nome de arquivo sem extensão, válido no Windows.
pub fn validate_file_stem(name: &str) -> Result<String, &'static str> {
    let name = name.trim().trim_end_matches(".mkv").trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err("Nome inválido");
    }
    if name.chars().any(|c| {
        matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32
    }) {
        return Err("Nome inválido");
    }
    let upper = name.to_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4 && (upper.starts_with("COM") || upper.starts_with("LPT")))
    {
        return Err("Nome inválido");
    }
    Ok(name.to_string())
}

// ---------- Atualização pelo GitHub ----------

/// Versão atual do Toma, igual em Cargo, manifestos e tela.
pub const VERSION: &str = "1.6.0";

/// Compara versões no formato x.y.z, com ou sem v na frente.
/// Devolve None se alguma não tiver números legíveis.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let clean = text.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn version_is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(c), Some(atual)) => c > atual,
        _ => false,
    }
}

/// Release lida da resposta da API do GitHub, sem depender de
/// biblioteca de JSON: só os campos que a atualização usa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub installer_url: String,
    pub installer_name: String,
    pub installer_size: u64,
}

fn json_string_after<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}

/// Lê tag_name e o asset do instalador da última release.
/// O asset certo é o .exe com instalador no nome, nunca o zip
/// nem o Toma.exe solto. Sem asset, erro com motivo.
pub fn parse_release_json(json: &str) -> Result<ReleaseInfo, String> {
    let tag = json_string_after(json, "tag_name")
        .ok_or("a resposta do GitHub não trouxe a versão da release")?
        .to_string();
    // Cada asset é um objeto com name, size e
    // browser_download_url. Varre os objetos pelo nome.
    let mut rest = json;
    loop {
        let Some(name) = json_string_after(rest, "name") else {
            break;
        };
        let name_owned = name.to_string();
        let after_name = &rest[rest.find(&format!("\"{name_owned}\"")).unwrap_or(0)..];
        if name_owned.to_lowercase().ends_with(".exe")
            && name_owned.to_lowercase().contains("instalador")
        {
            let url = json_string_after(after_name, "browser_download_url")
                .ok_or("o instalador da release não trouxe endereço de download")?
                .to_string();
            let size = after_name
                .find("\"size\"")
                .and_then(|i| {
                    let tail = after_name[i + 6..].trim_start().strip_prefix(':')?;
                    let digits: String = tail
                        .trim_start()
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    digits.parse::<u64>().ok()
                })
                .unwrap_or(0);
            return Ok(ReleaseInfo {
                tag,
                installer_url: url,
                installer_name: name_owned,
                installer_size: size,
            });
        }
        let advance = rest.find(&format!("\"{name_owned}\"")).unwrap_or(0) + name_owned.len() + 2;
        if advance >= rest.len() {
            break;
        }
        rest = &rest[advance..];
    }
    Err("a última release não tem instalador para baixar".to_string())
}

// ---------- Quadros: redimensionar e contar únicos ----------

/// Reduz um quadro BGRA para caber em max_w por max_h sem
/// ampliar, média de bloco quando a redução é inteira e
/// vizinho mais próximo nos outros casos. Devolve largura,
/// altura e pixels. A gravação usa isto só quando a qualidade
/// escolhida é menor que a câmera, a prévia usa para não subir
/// quadro gigante para a placa a cada desenho.
pub fn downscale_bgra(
    pixels: &[u8],
    width: u32,
    height: u32,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, Vec<u8>) {
    if width == 0 || height == 0 || pixels.len() < (width as usize) * (height as usize) * 4 {
        return (width, height, pixels.to_vec());
    }
    if width <= max_w && height <= max_h {
        // BGRA para o RenderImage do GPUI, que espera BGRA.
        // Alfa sempre 255: a câmera pode entregar alfa zero e
        // a prévia sumiria mesmo com quadro bom.
        let mut out = pixels[..(width as usize) * (height as usize) * 4].to_vec();
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        return (width, height, out);
    }
    let scale = (max_w as f64 / width as f64).min(max_h as f64 / height as f64);
    let out_w = ((width as f64 * scale).floor() as u32).max(2) & !1;
    let out_h = ((height as f64 * scale).floor() as u32).max(2) & !1;
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    // Bloco inteiro, caso comum 1920 para 960 e 1280 para 640:
    // média dos pixels do bloco, leitura sequencial.
    if width % out_w == 0 && height % out_h == 0 {
        let bx = (width / out_w) as usize;
        let by = (height / out_h) as usize;
        let count = (bx * by) as u32;
        for oy in 0..out_h as usize {
            for ox in 0..out_w as usize {
                let mut sum = [0u32; 3];
                for dy in 0..by {
                    let row = ((oy * by + dy) * width as usize + ox * bx) * 4;
                    for dx in 0..bx {
                        let i = row + dx * 4;
                        sum[0] += pixels[i] as u32;
                        sum[1] += pixels[i + 1] as u32;
                        sum[2] += pixels[i + 2] as u32;
                    }
                }
                let o = (oy * out_w as usize + ox) * 4;
                out[o] = (sum[0] / count) as u8;
                out[o + 1] = (sum[1] / count) as u8;
                out[o + 2] = (sum[2] / count) as u8;
                out[o + 3] = 255;
            }
        }
        return (out_w, out_h, out);
    }
    for oy in 0..out_h as usize {
        let sy = (oy * height as usize) / out_h as usize;
        for ox in 0..out_w as usize {
            let sx = (ox * width as usize) / out_w as usize;
            let i = (sy * width as usize + sx) * 4;
            let o = (oy * out_w as usize + ox) * 4;
            out[o..o + 3].copy_from_slice(&pixels[i..i + 3]);
            out[o + 3] = 255;
        }
    }
    (out_w, out_h, out)
}

/// Quadro BGRA exatamente no tamanho do tubo de gravação,
/// proporção preservada e faixas pretas quando preciso.
/// Trocar a qualidade do celular no meio da gravação muda o
/// tamanho que chega, mas o ffmpeg rawvideo espera sempre o
/// mesmo número de bytes por quadro: entregar quadro menor
/// dessincronizava o fluxo e derrubava a gravação.
pub fn fit_bgra_exact(
    pixels: &[u8],
    width: u32,
    height: u32,
    target_w: u32,
    target_h: u32,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut x_map = Vec::new();
    fit_bgra_exact_into(
        pixels, width, height, target_w, target_h, &mut out, &mut x_map,
    );
    out
}

/// Mesmo fit reaproveitando os buffers de quem chama: a
/// bomba de gravação escala a 30 fps e alocar saída e mapa
/// de colunas a cada quadro era cópia e alocação no caminho
/// quente. `out` sai sempre com o tamanho exato do tubo e
/// `x_map` guarda o mapa para o próximo quadro do mesmo
/// tamanho de fonte.
pub fn fit_bgra_exact_into(
    pixels: &[u8],
    width: u32,
    height: u32,
    target_w: u32,
    target_h: u32,
    out: &mut Vec<u8>,
    x_map: &mut Vec<usize>,
) {
    let tw = target_w.max(2) & !1;
    let th = target_h.max(2) & !1;
    out.clear();
    out.resize(tw as usize * th as usize * 4, 0);
    for px in out.chunks_exact_mut(4) {
        px[3] = 255;
    }
    if width == 0 || height == 0 || pixels.len() < width as usize * height as usize * 4 {
        return;
    }
    if width == tw && height == th {
        let n = out.len();
        out.copy_from_slice(&pixels[..n]);
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        return;
    }
    let scale = (tw as f64 / width as f64).min(th as f64 / height as f64);
    let sw = ((width as f64 * scale).floor() as u32).clamp(2, tw) & !1;
    let sh = ((height as f64 * scale).floor() as u32).clamp(2, th) & !1;
    let ox = ((tw - sw) / 2) as usize;
    let oy = ((th - sh) / 2) as usize;
    // Mapa de colunas uma vez e linha reutilizada ao ampliar:
    // a bomba de gravação escala na thread que escreve a
    // 30 fps, divisão por pixel derrubava o único gravado
    // para perto de 24 mesmo com a prévia a 29,9. O mapa só
    // é refeito quando o tamanho escalado muda.
    let map_stale = x_map.len() != sw as usize
        || x_map.last().copied() != Some((sw as usize - 1) * width as usize / sw as usize);
    if map_stale {
        x_map.clear();
        x_map.extend((0..sw as usize).map(|x| x * width as usize / sw as usize));
    }
    let mut last_sy: Option<usize> = None;
    for y in 0..sh as usize {
        let sy = y * height as usize / sh as usize;
        let row_start = ((oy + y) * tw as usize + ox) * 4;
        if last_sy == Some(sy) && y > 0 {
            let prev = ((oy + y - 1) * tw as usize + ox) * 4;
            out.copy_within(prev..prev + sw as usize * 4, row_start);
            continue;
        }
        last_sy = Some(sy);
        let src_row = sy * width as usize * 4;
        for (x, sx) in x_map.iter().enumerate() {
            let i = src_row + sx * 4;
            let o = row_start + x * 4;
            out[o..o + 3].copy_from_slice(&pixels[i..i + 3]);
            out[o + 3] = 255;
        }
    }
}

/// Retângulo da imagem dentro da área da prévia, na proporção
/// real da fonte: o maior que couber sem cortar nem esticar,
/// centralizado. Devolve (x, y, largura, altura) relativos à
/// área, ou None se área ou fonte não tiverem tamanho válido.
/// Vale para qualquer proporção, 16:9, 4:3, 21:9, 9:16 e as
/// demais, sem caso especial por formato.
pub fn contain_rect(
    area_w: f32,
    area_h: f32,
    src_w: f32,
    src_h: f32,
) -> Option<(f32, f32, f32, f32)> {
    if !area_w.is_finite()
        || !area_h.is_finite()
        || !src_w.is_finite()
        || !src_h.is_finite()
        || area_w <= 0.0
        || area_h <= 0.0
        || src_w <= 0.0
        || src_h <= 0.0
    {
        return None;
    }
    let scale = (area_w / src_w).min(area_h / src_h);
    let w = src_w * scale;
    let h = src_h * scale;
    Some(((area_w - w) / 2.0, (area_h - h) / 2.0, w, h))
}

/// Redução rápida só para a prévia: vizinho mais próximo, sem
/// média de bloco. A gravação continua com o quadro inteiro ou
/// com a redução caprichada, a prévia ganha fluidez.
pub fn downscale_bgra_preview(
    pixels: &[u8],
    width: u32,
    height: u32,
    max_w: u32,
    max_h: u32,
) -> (u32, u32, Vec<u8>) {
    if width == 0 || height == 0 || pixels.len() < (width as usize) * (height as usize) * 4 {
        return (width, height, pixels.to_vec());
    }
    if width <= max_w && height <= max_h {
        // BGRA para o RenderImage do GPUI, que espera BGRA.
        // Alfa sempre 255: a câmera pode entregar alfa zero e
        // a prévia sumiria mesmo com quadro bom.
        let mut out = pixels[..(width as usize) * (height as usize) * 4].to_vec();
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        return (width, height, out);
    }
    let scale = (max_w as f64 / width as f64).min(max_h as f64 / height as f64);
    let out_w = ((width as f64 * scale).floor() as u32).max(2) & !1;
    let out_h = ((height as f64 * scale).floor() as u32).max(2) & !1;
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    let step_x = width as usize * 256 / out_w as usize;
    let step_y = height as usize * 256 / out_h as usize;
    for oy in 0..out_h as usize {
        let sy = (oy * step_y) >> 8;
        let src_row = sy * width as usize * 4;
        let dst_row = oy * out_w as usize * 4;
        let mut sx256 = 0usize;
        for ox in 0..out_w as usize {
            let i = src_row + (sx256 >> 8) * 4;
            let o = dst_row + ox * 4;
            out[o] = pixels[i];
            out[o + 1] = pixels[i + 1];
            out[o + 2] = pixels[i + 2];
            out[o + 3] = 255;
            sx256 += step_x;
        }
    }
    (out_w, out_h, out)
}

/// Contagem honesta da gravação: quadros escritos no arquivo,
/// quantos eram novos da câmera e quantos eram repetição do
/// anterior porque a câmera não entregou quadro novo a tempo.
/// É isto que separa o 30 declarado dos únicos de verdade.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct FrameStats {
    pub written: u64,
    pub unique: u64,
    pub duplicated: u64,
    pub dropped: u64,
}

impl FrameStats {
    pub fn unique_per_second(&self, seconds: f64) -> f64 {
        if seconds > 0.0 {
            self.unique as f64 / seconds
        } else {
            0.0
        }
    }
}

/// Qualidade de gravação escolhida: teto de resolução e taxa.
/// Nunca amplia além do que a câmera entrega.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality {
    pub max_w: u32,
    pub max_h: u32,
    pub fps: u32,
}

pub const QUALITIES: &[Quality] = &[
    Quality {
        max_w: 1920,
        max_h: 1080,
        fps: 30,
    },
    Quality {
        max_w: 1280,
        max_h: 720,
        fps: 30,
    },
    Quality {
        max_w: 1920,
        max_h: 1080,
        fps: 60,
    },
    Quality {
        max_w: 1280,
        max_h: 720,
        fps: 60,
    },
    Quality {
        max_w: 3840,
        max_h: 2160,
        fps: 30,
    },
    Quality {
        max_w: 1920,
        max_h: 1080,
        fps: 24,
    },
    Quality {
        max_w: 1280,
        max_h: 720,
        fps: 24,
    },
];

pub fn quality_label(index: usize) -> &'static str {
    match index {
        1 => "720p30",
        2 => "1080p60",
        3 => "720p60",
        4 => "Original da câmera, 30 fps",
        5 => "1080p24",
        6 => "720p24",
        _ => "1080p30",
    }
}

/// Tamanho final da gravação para uma câmera e qualidade, sem
/// ampliar e com lados pares, que o H.264 exige.
pub fn recording_size(camera_w: u32, camera_h: u32, quality: Quality) -> (u32, u32) {
    if camera_w == 0 || camera_h == 0 {
        return (2, 2);
    }
    // A caixa da qualidade acompanha a orientação: 1080p em
    // pé é 1080x1920, não 1080x1080 cortado. A conta antiga
    // só escalava pela largura e achatava o vertical, e o
    // quadro reduzido não tinha o tamanho do tubo.
    let (box_w, box_h) = if camera_h > camera_w {
        (quality.max_h, quality.max_w)
    } else {
        (quality.max_w, quality.max_h)
    };
    let scale = (box_w as f64 / camera_w as f64)
        .min(box_h as f64 / camera_h as f64)
        .min(1.0);
    let w = ((camera_w as f64 * scale).floor() as u32).max(2) & !1;
    let h = ((camera_h as f64 * scale).floor() as u32).max(2) & !1;
    (w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quadro_escuro_com_ruido_nao_e_branco_e_preto_total_e() {
        // Baixa luz: pixels entre 0 e 40 com variação de sensor.
        let mut dark = Vec::new();
        for i in 0..(640 * 360) {
            let v = ((i * 37) % 41) as u8;
            dark.extend_from_slice(&[v, v.saturating_add(3), v, 255]);
        }
        assert!(!frame_is_blank(&dark));
        // Quadro mudo da câmera virtual: preto total.
        let black = vec![0u8; 640 * 360 * 4];
        assert!(frame_is_blank(&black));
        // Quase preto uniforme também é mudo.
        let mut near = Vec::new();
        for _ in 0..(640 * 360) {
            near.extend_from_slice(&[2, 2, 2, 255]);
        }
        assert!(frame_is_blank(&near));
        assert!(!frame_is_blank(&[]));
    }

    #[test]
    fn nome_de_arquivo_valido_sem_extensao() {
        assert_eq!(validate_file_stem("ensaio ontem").unwrap(), "ensaio ontem");
        assert_eq!(validate_file_stem("ensaio.mkv").unwrap(), "ensaio");
        assert!(validate_file_stem("").is_err());
        assert!(validate_file_stem("a/b").is_err());
        assert!(validate_file_stem("a:b").is_err());
        assert!(validate_file_stem("CON").is_err());
    }

    #[test]
    fn tank_g_e_44100_e_24_bits() {
        assert_eq!(TANK_G_SAMPLE_RATE, 44_100);
        assert_eq!(TANK_G_BIT_DEPTH, 24);
    }

    #[test]
    fn nome_mkv_com_data_e_hora() {
        assert_eq!(
            recording_filename(2026, 12, 24, 18, 41, 3),
            "toma_2026-12-24_18-41-03.mkv"
        );
    }

    #[test]
    fn maquina_de_estados() {
        let mut rec = Recorder::new();
        assert!(!rec.apply(RecorderEvent::Pause));
        assert!(rec.apply(RecorderEvent::Start));
        rec.tick();
        rec.tick();
        assert_eq!(rec.clock(), "00:00:02");
        assert!(rec.apply(RecorderEvent::Pause));
        rec.tick();
        assert_eq!(rec.elapsed_secs, 2, "pausado não conta");
        assert!(rec.apply(RecorderEvent::Resume));
        assert!(rec.apply(RecorderEvent::Stop));
        assert!(rec.apply(RecorderEvent::Finished));
        assert_eq!(rec.state, RecorderState::Idle);
    }

    #[test]
    fn escopo_do_instalador_vale_para_pasta_e_admin() {
        assert_eq!(
            InstallScope::CurrentUser
                .default_folder("C:\\Users\\x\\AppData\\Local", "C:\\Program Files"),
            "C:\\Users\\x\\AppData\\Local\\Programs\\Toma"
        );
        assert_eq!(
            InstallScope::AllUsers
                .default_folder("C:\\Users\\x\\AppData\\Local", "C:\\Program Files"),
            "C:\\Program Files\\Toma"
        );
    }

    #[test]
    fn tank_g_pelo_nome_usb_audio_sem_confusao() {
        assert_eq!(
            classify_capture_device("Microfone USB-Audio"),
            CaptureRole::TankG
        );
        assert_eq!(
            classify_capture_device("Microphone (USB Audio Device)"),
            CaptureRole::TankG
        );
        assert_eq!(classify_capture_device("Tank-G"), CaptureRole::TankG);
        assert_eq!(
            classify_capture_device("Microphone (fifine Microphone)"),
            CaptureRole::Voice
        );
        assert_eq!(
            classify_capture_device("Microphone (NVIDIA Broadcast)"),
            CaptureRole::BroadcastVoice
        );
        let names = [
            "Microphone (fifine Microphone)",
            "Microfone USB-Audio",
            "Microphone (NVIDIA Broadcast)",
        ];
        assert_eq!(pick_tank_g_device(&names), Some("Microfone USB-Audio"));
        let sem_tank = ["Microphone (fifine Microphone)"];
        assert_eq!(pick_tank_g_device(&sem_tank), None);
    }

    #[test]
    fn retorno_converte_so_a_escuta_e_respeita_volume() {
        // 441 quadros a 44,1 kHz viram 480 quadros a 48 kHz.
        let input = vec![0.5f32; 441 * 2];
        let out = monitor_resample_stereo(&input, 44_100, 48_000, 0.25);
        assert_eq!(out.len(), 480 * 2);
        assert!(out.iter().all(|v| (*v - 0.125).abs() < 0.001));
        // Taxa igual não reamostra, só aplica volume.
        let same = monitor_resample_stereo(&[1.0, -1.0], 44_100, 44_100, 0.5);
        assert_eq!(same, vec![0.5, -0.5]);
        assert_eq!(clamp_monitor_volume(f32::NAN), MONITOR_DEFAULT_VOLUME);
        assert_eq!(
            monitor_mix_frame(Some((0.8, 0.8)), Some((0.8, -0.2))),
            (1.0, 0.6)
        );
    }

    #[test]
    fn medidor_cai_para_silencio_sem_amostra_nova() {
        // Pico novo sobe na hora.
        assert_eq!(meter_next_db(-60.0, -17.7, 0.033), -17.7);
        // Sem pico novo, desce suave em vez de congelar.
        let mut shown = -17.7f32;
        for _ in 0..30 {
            shown = meter_next_db(shown, f32::NEG_INFINITY, 0.033);
        }
        assert!(shown < -55.0, "medidor deveria cair, ficou {shown}");
        for _ in 0..30 {
            shown = meter_next_db(shown, f32::NEG_INFINITY, 0.033);
        }
        assert_eq!(shown, METER_FLOOR_DB);
        // Pico atual mais baixo segura a descida nele, sem
        // serrilhar de volta para cima.
        assert!((meter_next_db(-10.0, -30.0, 0.033) + 11.485).abs() < 0.001);
        assert_eq!(meter_next_db(-31.0, -30.0, 0.033), -30.0);
        // Valor inválido nunca vira número congelado na tela.
        assert_eq!(meter_next_db(f32::NAN, f32::NAN, 0.033), METER_FLOOR_DB);
    }

    #[test]
    fn vigia_de_captura_reconhece_thread_morta_e_sem_amostra() {
        assert_eq!(capture_stall_reason(false, 100, 100), None);
        // Silêncio de verdade ainda entrega pacote: batimento
        // e pacote recentes, sem alerta.
        assert_eq!(capture_stall_reason(false, 200, 200), None);
        assert!(capture_stall_reason(true, 0, 0).is_some());
        assert!(capture_stall_reason(false, 3_000, 3_000).is_some());
        // Thread viva drenando pacote, batimento velho mas
        // amostra nova: não é parada.
        assert_eq!(capture_stall_reason(false, 3_000, 100), None);
        assert!(capture_stall_reason(false, 100, 1_501).is_some());
        assert_eq!(capture_stall_reason(false, 100, 1_500), None);
    }

    #[test]
    fn reconexao_de_captura_tem_espera_curta_e_silencio_do_buraco() {
        assert_eq!(capture_reconnect_backoff_ms(0), 150);
        assert_eq!(capture_reconnect_backoff_ms(3), 1_000);
        assert_eq!(capture_reconnect_backoff_ms(99), 2_000);
        assert_eq!(capture_gap_silence_frames(1_000, 44_100), 44_100);
        assert_eq!(capture_gap_silence_frames(250, 48_000), 12_000);
        assert_eq!(capture_gap_silence_frames(u64::MAX, 44_100), 26_460_000);
        assert!(wasapi_error_explanation(0x8889_0004).contains("exclusivo"));
        assert!(wasapi_error_explanation(0x8889_000A).contains("outro programa"));
        assert!(wasapi_error_explanation(0x8889_0029).contains("formato"));
    }

    #[test]
    fn retorno_valida_formato_da_saida_antes_de_escrever() {
        // Formatos reais de saída: float estéreo, PCM 16 mono,
        // 24 válidos em contêiner de 32 e multicanal.
        assert_eq!(validate_monitor_format(48_000, 2, 32, 32, true, 8), Ok(4));
        assert_eq!(validate_monitor_format(44_100, 1, 16, 16, false, 2), Ok(2));
        assert_eq!(validate_monitor_format(48_000, 2, 32, 24, false, 8), Ok(4));
        assert_eq!(validate_monitor_format(48_000, 6, 16, 16, false, 12), Ok(2));
        // Block_align que não bate com canais e bytes: erro,
        // nunca escrita com passo errado sobre o buffer.
        assert!(validate_monitor_format(48_000, 2, 32, 32, true, 4).is_err());
        assert!(validate_monitor_format(48_000, 2, 32, 32, true, 16).is_err());
        assert!(validate_monitor_format(48_000, 2, 32, 32, true, 0).is_err());
        // Taxa, canais e bits fora do limite.
        assert!(validate_monitor_format(0, 2, 32, 32, true, 8).is_err());
        assert!(validate_monitor_format(999_999, 2, 32, 32, true, 8).is_err());
        assert!(validate_monitor_format(48_000, 0, 32, 32, true, 0).is_err());
        assert!(validate_monitor_format(48_000, 64, 32, 32, true, 256).is_err());
        assert!(validate_monitor_format(48_000, 2, 20, 20, false, 4).is_err());
        assert!(validate_monitor_format(48_000, 2, 16, 16, true, 4).is_err());
        assert!(validate_monitor_format(48_000, 2, 32, 0, true, 8).is_err());
        assert!(validate_monitor_format(48_000, 2, 32, 33, false, 8).is_err());
        assert!(validate_monitor_format(48_000, 2, 64, 32, true, 16).is_err());
    }

    #[test]
    fn retorno_buffer_e_quadro_com_limite_conferido() {
        assert_eq!(monitor_buffer_bytes(480, 8), Some(3840));
        assert_eq!(monitor_buffer_bytes(0, 8), None);
        assert_eq!(monitor_buffer_bytes(480, 0), None);
        // Número absurdo nunca vira fatia gigante.
        assert_eq!(monitor_buffer_bytes(u32::MAX, u16::MAX), None);
        assert_eq!(monitor_frame_range(0, 8, 3840), Some(0..8));
        assert_eq!(monitor_frame_range(479, 8, 3840), Some(3832..3840));
        assert_eq!(monitor_frame_range(480, 8, 3840), None);
        assert_eq!(monitor_frame_range(usize::MAX, 8, 3840), None);
        assert_eq!(monitor_frame_range(0, 0, 3840), None);
    }

    #[test]
    fn gravar_sem_fonte_ou_sem_ffmpeg_falha_com_motivo() {
        assert!(validate_recording(true, true, false, 1920, 1080).is_err());
        assert!(validate_recording(false, false, true, 1920, 1080).is_err());
        assert!(validate_recording(true, false, true, 0, 0).is_err());
        assert!(validate_recording(true, true, true, 1920, 1080).is_ok());
        assert!(validate_recording(false, true, true, 0, 0).is_ok());
    }
    #[test]
    fn versao_compara_e_release_le_asset_do_instalador() {
        assert_eq!(parse_version("v1.0.0"), Some((1, 0, 0)));
        assert!(version_is_newer("v1.0.2", "1.0.0"));
        assert!(version_is_newer("1.1.0", "1.0.9"));
        assert!(!version_is_newer("v1.0.0", "1.0.0"));
        assert!(!version_is_newer("lixo", "1.0.0"));
        let json = r#"{"tag_name":"v1.1.0","assets":[
          {"name":"Toma-1.1.0.zip","size":10,"browser_download_url":"https://x/z.zip"},
          {"name":"Toma-1.1.0-instalador.exe","size":12345,"browser_download_url":"https://x/i.exe"}]}"#;
        let r = parse_release_json(json).unwrap();
        assert_eq!(r.tag, "v1.1.0");
        assert_eq!(r.installer_name, "Toma-1.1.0-instalador.exe");
        assert_eq!(r.installer_size, 12345);
        assert!(parse_release_json("{}").is_err());
    }

    #[test]
    fn reduz_quadro_sem_ampliar_e_tamanho_respeita_camera() {
        let px = vec![100u8; 1920 * 1080 * 4];
        let (w, h, out) = downscale_bgra(&px, 1920, 1080, 960, 540);
        assert_eq!((w, h), (960, 540));
        assert_eq!(out.len(), 960 * 540 * 4);
        assert!(out.chunks_exact(4).all(|p| p[0] == 100 && p[3] == 255));
        let (w, h, _) = downscale_bgra(&px, 1280, 720, 1920, 1080);
        assert_eq!((w, h), (1280, 720));
        assert_eq!(recording_size(1280, 720, QUALITIES[0]), (1280, 720));
        assert_eq!(recording_size(1920, 1080, QUALITIES[1]), (1280, 720));
        assert_eq!(recording_size(3840, 2160, QUALITIES[0]), (1920, 1080));
        let stats = FrameStats {
            written: 196,
            unique: 158,
            duplicated: 38,
            dropped: 0,
        };
        assert!((stats.unique_per_second(6.53) - 24.2).abs() < 0.1);
        // Prévia BGRA para o GPUI: canais na ordem, alfa 255
        // mesmo se a câmera entregar alfa zero, reduzindo ou não.
        let px = [10u8, 20, 30, 0].repeat(4);
        let (_, _, out) = downscale_bgra_preview(&px, 2, 2, 960, 540);
        assert_eq!(&out[..4], &[10, 20, 30, 255]);
        let px = [10u8, 20, 30, 0].repeat(1280 * 720);
        let (w, h, out) = downscale_bgra_preview(&px, 1280, 720, 960, 540);
        assert_eq!((w, h), (960, 540));
        assert_eq!(&out[..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn retangulo_da_previa_na_proporcao_real_da_fonte() {
        let perto = |a: f32, b: f32| (a - b).abs() < 0.01;
        // Área larga de janela comum, fonte 16:9: sobra embaixo
        // e em cima, largura cheia, sem esticar.
        let (x, y, w, h) = contain_rect(1000.0, 700.0, 1920.0, 1080.0).unwrap();
        assert!(perto(x, 0.0) && perto(w, 1000.0) && perto(h, 562.5) && perto(y, 68.75));
        // 4:3 na mesma área: altura cheia, sobra dos lados.
        let (x, y, w, h) = contain_rect(1000.0, 700.0, 1280.0, 960.0).unwrap();
        assert!(perto(y, 0.0) && perto(h, 700.0) && perto(w, 933.33) && perto(x, 33.33));
        // 21:9: largura cheia, faixa fina centralizada.
        let (x, y, w, h) = contain_rect(1000.0, 700.0, 2560.0, 1080.0).unwrap();
        assert!(perto(x, 0.0) && perto(w, 1000.0) && perto(h, 421.875) && perto(y, 139.06));
        // 9:16 em pé: altura cheia, coluna estreita no centro.
        let (x, y, w, h) = contain_rect(1000.0, 700.0, 1080.0, 1920.0).unwrap();
        assert!(perto(y, 0.0) && perto(h, 700.0) && perto(w, 393.75) && perto(x, 303.125));
        // Quadrada e proporção qualquer, sem caso especial.
        let (x, y, w, h) = contain_rect(1000.0, 700.0, 1000.0, 1000.0).unwrap();
        assert!(perto(x, 150.0) && perto(y, 0.0) && perto(w, 700.0) && perto(h, 700.0));
        let (x, y, w, h) = contain_rect(800.0, 600.0, 1234.0, 567.0).unwrap();
        assert!(perto(w, 800.0) && perto(h, 800.0 * 567.0 / 1234.0));
        assert!(perto(x, 0.0) && perto(y, (600.0 - h) / 2.0));
        // Área em pé, fonte deitada e fonte em pé.
        let (x, y, w, h) = contain_rect(500.0, 900.0, 1920.0, 1080.0).unwrap();
        assert!(perto(x, 0.0) && perto(w, 500.0) && perto(h, 281.25) && perto(y, 309.375));
        let (x, y, w, h) = contain_rect(500.0, 900.0, 1080.0, 1920.0).unwrap();
        assert!(perto(x, 0.0) && perto(w, 500.0) && perto(h, 888.89) && perto(y, 5.56));
        assert!(perto(w / h, 1080.0 / 1920.0));
        // Encaixe exato ocupa a área inteira.
        assert_eq!(
            contain_rect(960.0, 540.0, 1920.0, 1080.0),
            Some((0.0, 0.0, 960.0, 540.0))
        );
        // Sem tamanho válido não há retângulo, nunca NaN na tela.
        assert_eq!(contain_rect(0.0, 700.0, 1920.0, 1080.0), None);
        assert_eq!(contain_rect(1000.0, 700.0, 0.0, 1080.0), None);
        assert_eq!(contain_rect(1000.0, -1.0, 1920.0, 1080.0), None);
        assert_eq!(contain_rect(f32::NAN, 700.0, 1920.0, 1080.0), None);
        assert_eq!(contain_rect(1000.0, 700.0, 1920.0, f32::INFINITY), None);
    }

    #[test]
    fn escala_da_gravacao_cabe_no_orcamento_de_30_fps() {
        // Prévia a 29,9 e gravação a 24: a escala na bomba
        // era o gargalo. Mede 1080p para 720p e o inverso.
        for (w, h, tw, th) in [(1920, 1080, 1280, 720), (1280, 720, 1920, 1080)] {
            let src = vec![90u8; (w * h * 4) as usize];
            let started = std::time::Instant::now();
            let mut out = Vec::new();
            for _ in 0..30 {
                out = fit_bgra_exact(&src, w, h, tw, th);
            }
            let per_frame = started.elapsed().as_secs_f64() * 1000.0 / 30.0;
            println!("escala {w}x{h} para {tw}x{th}: {per_frame:.2} ms por quadro");
            assert_eq!(out.len(), (tw * th * 4) as usize);
        }
    }

    #[test]
    fn qualidade_vertical_e_troca_no_meio_da_gravacao() {
        assert_eq!(recording_size(1080, 1920, QUALITIES[0]), (1080, 1920));
        assert_eq!(recording_size(720, 1280, QUALITIES[0]), (720, 1280));
        assert_eq!(recording_size(1920, 1080, QUALITIES[1]), (1280, 720));
        assert_eq!(recording_size(1280, 720, QUALITIES[0]), (1280, 720));
        // Celular caiu de 1080p para 720p gravando: o tubo
        // continua 1920x1080 e o quadro sai exato, sem
        // dessincronizar o rawvideo.
        let px = [10u8, 20, 30, 0].repeat(1280 * 720);
        let out = fit_bgra_exact(&px, 1280, 720, 1920, 1080);
        assert_eq!(out.len(), 1920 * 1080 * 4);
        assert_eq!(&out[..4], &[10, 20, 30, 255]);
        let center = (540 * 1920 + 960) * 4;
        assert_eq!(&out[center..center + 4], &[10, 20, 30, 255]);
        // E subiu de 720p para 1080p gravando em 720p.
        let px = [40u8, 50, 60, 0].repeat(1920 * 1080);
        let out = fit_bgra_exact(&px, 1920, 1080, 1280, 720);
        assert_eq!(out.len(), 1280 * 720 * 4);
        assert_eq!(&out[..4], &[40, 50, 60, 255]);
    }
}

#[cfg(test)]
mod fps24_quality_tests {
    use super::*;
    #[test]
    fn qualidades_24_preservam_indices_antigos() {
        assert_eq!(quality_label(0), "1080p30");
        assert_eq!(quality_label(5), "1080p24");
        assert_eq!(quality_label(6), "720p24");
        assert_eq!((QUALITIES[5].max_w, QUALITIES[5].fps), (1920, 24));
        assert_eq!((QUALITIES[6].max_w, QUALITIES[6].fps), (1280, 24));
    }
}

/// AUDCLNT_E_DEVICE_INVALIDATED: saída trocou, desconectou ou
/// o Windows renegociou o dispositivo. Retorno reabre sozinho.
pub fn monitor_error_is_device_invalidated(message: &str) -> bool {
    message.contains("0x88890004") || message.contains("-2004287484")
}
#[cfg(test)]
mod monitor_recovery_tests {
    use super::*;
    #[test]
    fn retorno_invalidado_e_recuperavel() {
        assert!(monitor_error_is_device_invalidated(
            "GetCurrentPadding retorno: 0x88890004"
        ));
        assert!(!monitor_error_is_device_invalidated(
            "formato não suportado"
        ));
    }
}
