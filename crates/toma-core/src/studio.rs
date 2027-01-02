//! Lógica pura dos recursos de estúdio da rodada 1.6.0:
//! contagem regressiva e metrônomo só no retorno, tomadas
//! numeradas, marcadores que viram capítulos do MKV,
//! exportação pronta para postar, calibração guiada de
//! ganho, atalho global ou pedal, guias de enquadramento,
//! cópia de segurança conferida por SHA-256, fila única de
//! varredura por evento e rotação de log.
//!
//! Nada aqui abre aparelho, janela, arquivo ou processo:
//! são só contas, nomes e listas de argumentos testáveis.
//! Quem chama decide onde o clique do metrônomo toca (só
//! no retorno, nunca na gravação), executa o ffmpeg com os
//! argumentos prontos e lê os arquivos da cópia.

use std::collections::BTreeMap;
use std::fmt;

// ---------- Contagem regressiva e metrônomo ----------

/// BPM mínimo e máximo aceitos no metrônomo.
pub const METRONOME_MIN_BPM: u32 = 30;
pub const METRONOME_MAX_BPM: u32 = 240;
/// Tempos por compasso aceitos, de 1 a 12.
pub const METRONOME_MAX_BEATS_PER_BAR: u32 = 12;

/// Metrônomo de retorno: o clique vai só para a escuta de
/// quem grava, nunca para a faixa gravada.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metronome {
    pub bpm: u32,
    pub beats_per_bar: u32,
}

impl Default for Metronome {
    fn default() -> Self {
        Self {
            bpm: 120,
            beats_per_bar: 4,
        }
    }
}

impl Metronome {
    /// None se o BPM sair de 30..=240 ou o compasso sair de
    /// 1..=12. Valor inválido nunca vira metrônomo torto.
    pub fn new(bpm: u32, beats_per_bar: u32) -> Option<Self> {
        let candidate = Self { bpm, beats_per_bar };
        candidate.is_valid().then_some(candidate)
    }

    pub fn is_valid(&self) -> bool {
        (METRONOME_MIN_BPM..=METRONOME_MAX_BPM).contains(&self.bpm)
            && (1..=METRONOME_MAX_BEATS_PER_BAR).contains(&self.beats_per_bar)
    }

    /// Segundos entre um clique e o seguinte. Metrônomo
    /// inválido (montado campo a campo) devolve 0, e
    /// `click_times` devolve lista vazia nesse caso.
    pub fn beat_interval_secs(&self) -> f64 {
        if self.is_valid() {
            60.0 / self.bpm as f64
        } else {
            0.0
        }
    }

    /// Instantes dos cliques em `duration_secs`, do zero
    /// até antes do fim, cada um com o acento do tempo 1
    /// do compasso. Duração inválida ou metrônomo inválido
    /// devolve lista vazia.
    pub fn click_times(&self, duration_secs: f64) -> Vec<(f64, bool)> {
        if !duration_secs.is_finite() || duration_secs <= 0.0 || !self.is_valid() {
            return Vec::new();
        }
        let interval = self.beat_interval_secs();
        let mut clicks = Vec::new();
        let mut beat: u64 = 0;
        loop {
            let at = beat as f64 * interval;
            if at >= duration_secs {
                break;
            }
            clicks.push((at, beat % self.beats_per_bar as u64 == 0));
            beat += 1;
        }
        clicks
    }
}

/// Duração do clique gerado, em milissegundos.
pub const CLICK_DURATION_MS: u32 = 30;

/// Amostras mono de um clique curto, seno com envelope que
/// decai até zero, pronto para somar no retorno. O acento
/// do tempo 1 é mais agudo e um pouco mais alto, mas o
/// pico nunca passa de 0,5: clique nenhum clipa a escuta.
/// Taxa zero devolve lista vazia.
pub fn generate_click_samples(sample_rate: u32, accent: bool) -> Vec<f32> {
    if sample_rate == 0 {
        return Vec::new();
    }
    let frames = ((sample_rate as u64 * CLICK_DURATION_MS as u64) / 1_000).max(1) as usize;
    let (frequency, peak) = if accent {
        (2_000.0f64, 0.5f64)
    } else {
        (1_200.0f64, 0.35f64)
    };
    (0..frames)
        .map(|i| {
            let t = i as f64 / sample_rate as f64;
            let progress = i as f64 / frames as f64;
            // Envelope exponencial com fechamento linear no
            // fim: começa no pico e termina em zero, sem
            // estalo de corte seco.
            let envelope = (-6.0 * progress).exp() * (1.0 - progress);
            let sample = (2.0 * std::f64::consts::PI * frequency * t).sin() * peak * envelope;
            sample.clamp(-0.5, 0.5) as f32
        })
        .collect()
}

/// Passos da contagem regressiva antes de gravar, do maior
/// para o 1: `countdown_steps(3)` é `[3, 2, 1]`. Zero
/// devolve lista vazia, sem contagem. O teto de uma hora
/// só protege contra número absurdo virar lista gigante.
pub fn countdown_steps(secs: u32) -> Vec<u32> {
    (1..=secs.min(3_600)).rev().collect()
}

// ---------- Tomadas numeradas ----------

/// Nome base limpo para arquivo no Windows: tira a
/// extensão .mkv, troca caractere proibido e espaço por
/// hífen, colapsa hífen repetido e apara hífen e ponto das
/// pontas. Vazio vira "toma" e nome reservado do Windows
/// ganha prefixo, para a tomada nunca nascer impossível
/// de salvar.
fn sanitize_take_base(base: &str) -> String {
    let trimmed = base.trim();
    let without_ext =
        if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".mkv") {
            &trimmed[..trimmed.len() - 4]
        } else {
            trimmed
        };
    let mut clean = String::new();
    for c in without_ext.chars() {
        let invalid = matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || (c as u32) < 32
            || c.is_whitespace();
        if invalid {
            if !clean.ends_with('-') && !clean.is_empty() {
                clean.push('-');
            }
        } else {
            clean.push(c);
        }
    }
    let clean = clean.trim_matches(|c| c == '-' || c == '.').to_string();
    // Teto de comprimento com corte em fronteira de
    // caractere, sobrando espaço para o sufixo da tomada.
    let clean: String = clean.chars().take(100).collect();
    let clean = clean.trim_end_matches(|c| c == '-' || c == '.').to_string();
    if clean.is_empty() {
        return "toma".to_string();
    }
    let upper = clean.to_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4 && (upper.starts_with("COM") || upper.starts_with("LPT")))
    {
        format!("toma-{clean}")
    } else {
        clean
    }
}

/// Nome do arquivo de uma tomada: `base-tomada-03.mkv`, e
/// a tomada marcada como boa ganha `-boa` antes da
/// extensão. Tomada zero vira 1, número acima de 99 cresce
/// sem truncar.
pub fn take_file_name(base: &str, take: u32, good: bool) -> String {
    let base = sanitize_take_base(base);
    let take = take.max(1);
    if good {
        format!("{base}-tomada-{take:02}-boa.mkv")
    } else {
        format!("{base}-tomada-{take:02}.mkv")
    }
}

/// Número da tomada num nome de arquivo, com ou sem pasta
/// na frente e com ou sem o `-boa`. None se o nome não
/// seguir o padrão das tomadas.
pub fn parse_take_number(name: &str) -> Option<u32> {
    let file = name.rsplit(['/', '\\']).next()?;
    let marker = "-tomada-";
    // Última ocorrência: a base pode conter "tomada" no
    // meio, quem manda é o sufixo final.
    let start = file.rfind(marker)? + marker.len();
    let rest = &file[start..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let suffix = rest[digits.len()..].to_lowercase();
    if !matches!(suffix.as_str(), "" | ".mkv" | "-boa" | "-boa.mkv") {
        return None;
    }
    let number: u32 = digits.parse().ok()?;
    (number > 0).then_some(number)
}

/// A tomada do nome está marcada como boa.
pub fn is_good_take(name: &str) -> bool {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let lower = file.to_lowercase();
    parse_take_number(file).is_some() && (lower.ends_with("-boa") || lower.ends_with("-boa.mkv"))
}

/// Próxima tomada a partir da maior que já existe: sem
/// nenhuma, a primeira é a 1.
pub fn next_take(existing_max: Option<u32>) -> u32 {
    existing_max.map_or(1, |max| max.saturating_add(1).max(1))
}

/// Próxima tomada olhando os nomes que já existem na
/// pasta, ignorando o que não for tomada.
pub fn next_take_from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> u32 {
    next_take(names.into_iter().filter_map(parse_take_number).max())
}

// ---------- Marcadores e capítulos do MKV ----------

/// Marcador apertado durante a gravação, que vira capítulo
/// do MKV na finalização.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    pub start_ms: u64,
    pub title: String,
}

impl Chapter {
    pub fn new(start_ms: u64, title: impl Into<String>) -> Self {
        Self {
            start_ms,
            title: title.into(),
        }
    }
}

/// Escape do formato ffmetadata: `=`, `;`, `#`, `\` e a
/// quebra de linha vão com barra invertida na frente.
fn escape_ffmetadata(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '=' | ';' | '#' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\\n"),
            '\r' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Capítulos no formato ffmetadata que o ffmpeg embute no
/// MKV, com TIMEBASE de milissegundos. Ordena por início,
/// descarta duplicado no mesmo instante e capítulo no fim
/// ou depois do fim da gravação. O END de cada um é o
/// início do seguinte; o do último é a duração, ou um
/// segundo depois do início quando a duração não é
/// conhecida (zero). Título vazio vira "Capítulo N".
pub fn chapters_to_ffmetadata(chapters: &[Chapter], duration_ms: u64) -> String {
    let mut sorted: Vec<&Chapter> = chapters
        .iter()
        .filter(|c| duration_ms == 0 || c.start_ms < duration_ms)
        .collect();
    // Ordenação estável: no mesmo instante, o marcador
    // apertado primeiro é o que fica.
    sorted.sort_by_key(|c| c.start_ms);
    sorted.dedup_by_key(|c| c.start_ms);

    let mut out = String::from(";FFMETADATA1\n");
    for (index, chapter) in sorted.iter().enumerate() {
        let end_ms = match sorted.get(index + 1) {
            Some(next) => next.start_ms,
            None if duration_ms > chapter.start_ms => duration_ms,
            None => chapter.start_ms.saturating_add(1_000),
        };
        let title = chapter.title.trim();
        let title = if title.is_empty() {
            format!("Capítulo {}", index + 1)
        } else {
            title.to_string()
        };
        out.push_str("\n[CHAPTER]\nTIMEBASE=1/1000\n");
        out.push_str(&format!("START={}\nEND={}\n", chapter.start_ms, end_ms));
        out.push_str(&format!("title={}\n", escape_ffmetadata(&title)));
    }
    out
}

// ---------- Exportar pronto para postar ----------

/// Argumentos do ffmpeg para exportar um MP4 pronto para
/// postar: H.264 com AAC e faststart, para o vídeo começar
/// a tocar antes de baixar inteiro. Vertical corta o
/// centro para 9:16 e escala para 1080x1920. Corte de
/// silêncio apara o silêncio do começo e do fim do áudio
/// com silenceremove e o truque do areverse, sem mexer no
/// meio da gravação.
///
/// Limite honesto do corte: ele age só no áudio, então um
/// silêncio inicial longo desloca o som em relação à
/// imagem pelo tempo aparado. Silêncio curto de abertura,
/// que é o caso comum, não aparece; para aparar os dois
/// juntos seria preciso detectar o silêncio antes e cortar
/// vídeo e áudio no mesmo instante.
///
/// Cada argumento vai separado na lista, sem passar por
/// shell: caminho com espaço ou acento chega inteiro ao
/// ffmpeg.
pub fn export_mp4_args(
    input: &str,
    output: &str,
    vertical: bool,
    cut_silence: bool,
) -> Vec<String> {
    let video_filter = if vertical {
        // Corte central para 9:16 valendo para fonte deitada
        // e em pé, lados pares para o H.264, depois escala
        // exata do formato vertical das redes.
        "crop='trunc(min(iw,ih*9/16)/2)*2':'trunc(min(ih,iw*16/9)/2)*2',\
         scale=1080:1920:flags=lanczos,setsar=1"
            .to_string()
    } else {
        // Mesmo tamanho, só garantindo lados pares.
        "scale='trunc(iw/2)*2':'trunc(ih/2)*2',setsar=1".to_string()
    };
    let mut args: Vec<String> = ["-hide_banner", "-y", "-i", input, "-vf", &video_filter]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if cut_silence {
        args.push("-af".to_string());
        args.push(
            "silenceremove=start_periods=1:start_threshold=-45dB:start_silence=0.1,\
             areverse,\
             silenceremove=start_periods=1:start_threshold=-45dB:start_silence=0.1,\
             areverse"
                .to_string(),
        );
    }
    args.extend(
        [
            "-c:v",
            "libx264",
            "-preset",
            "medium",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-movflags",
            "+faststart",
            output,
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    args
}

// ---------- Calibração guiada de ganho ----------

/// Pico alvo da calibração, no meio da zona boa de -12 a
/// -6 dB que o medidor já usa.
pub const GAIN_TARGET_PEAK_DB: f32 = -9.0;
/// Ajuste sugerido nunca passa disso para nenhum lado.
pub const GAIN_MAX_ADJUST_DB: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GainStatus {
    /// Pico dentro da zona boa, ajuste fino ou nenhum.
    Ok,
    /// Pico abaixo da zona boa, precisa subir o ganho.
    TooQuiet,
    /// Pico acima da zona boa, perto demais do teto.
    TooHot,
    /// Pico no teto, a gravação já estourou.
    Clipping,
    /// Sem sinal aproveitável: silêncio, ou só o ruído do
    /// ambiente sem voz por cima.
    NoSignal,
}

/// Conselho da calibração: quanto ajustar no ganho, em dB,
/// e o estado do sinal medido.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainAdvice {
    pub adjust_db: f32,
    pub status: GainStatus,
}

/// Conselho a partir do pico medido tocando ou falando no
/// volume de verdade e do ruído de fundo em silêncio. O
/// ajuste leva o pico ao alvo de -9 dB, limitado a ±24 dB.
/// Sem sinal, o ajuste é zero: subir ganho no silêncio só
/// amplifica ruído, o passo certo é conferir a fonte. O
/// ruído entra para reconhecer medição que é só ambiente:
/// pico a menos de 3 dB do ruído não é voz nem instrumento.
pub fn gain_advice(peak_db: f32, noise_db: f32) -> GainAdvice {
    let no_signal = !peak_db.is_finite()
        || peak_db <= -60.0
        || (noise_db.is_finite() && peak_db - noise_db < 3.0);
    if no_signal {
        return GainAdvice {
            adjust_db: 0.0,
            status: GainStatus::NoSignal,
        };
    }
    let status = if peak_db >= -0.1 {
        GainStatus::Clipping
    } else if peak_db > -6.0 {
        GainStatus::TooHot
    } else if peak_db < -12.0 {
        GainStatus::TooQuiet
    } else {
        GainStatus::Ok
    };
    GainAdvice {
        adjust_db: (GAIN_TARGET_PEAK_DB - peak_db).clamp(-GAIN_MAX_ADJUST_DB, GAIN_MAX_ADJUST_DB),
        status,
    }
}

// ---------- Atalho global e pedal ----------

/// Tecla principal do atalho: função F1 a F12, que é o
/// que pedal costuma enviar, ou uma letra com modificador.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyKey {
    Function(u8),
    Letter(char),
}

/// Atalho global validado, pronto para registrar no
/// Windows com `modifiers()` e `vk_code()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    ctrl: bool,
    alt: bool,
    shift: bool,
    key: HotkeyKey,
}

impl Hotkey {
    /// None para tecla de função fora de F1..=F12, letra
    /// fora de A..=Z ou letra sem nenhum modificador, que
    /// roubaria a digitação do sistema inteiro.
    pub fn new(ctrl: bool, alt: bool, shift: bool, key: HotkeyKey) -> Option<Self> {
        let valid = match key {
            HotkeyKey::Function(n) => (1..=12).contains(&n),
            HotkeyKey::Letter(c) => c.is_ascii_alphabetic() && (ctrl || alt || shift),
        };
        if !valid {
            return None;
        }
        let key = match key {
            HotkeyKey::Letter(c) => HotkeyKey::Letter(c.to_ascii_uppercase()),
            function => function,
        };
        Some(Self {
            ctrl,
            alt,
            shift,
            key,
        })
    }

    pub fn ctrl(&self) -> bool {
        self.ctrl
    }

    pub fn alt(&self) -> bool {
        self.alt
    }

    pub fn shift(&self) -> bool {
        self.shift
    }

    pub fn key(&self) -> HotkeyKey {
        self.key
    }

    /// Código de tecla virtual do Windows: F1 é 0x70 e as
    /// seguintes sobem de um em um, letra é o próprio
    /// código ASCII maiúsculo.
    pub fn vk_code(&self) -> u32 {
        match self.key {
            HotkeyKey::Function(n) => 0x70 + (n as u32 - 1),
            HotkeyKey::Letter(c) => c as u32,
        }
    }

    /// Bits de modificador do RegisterHotKey do Windows:
    /// ALT vale 1, CTRL vale 2 e SHIFT vale 4. Quem
    /// registrar pode somar o MOD_NOREPEAT (0x4000) por
    /// fora, para segurar a tecla não repetir o comando.
    pub fn modifiers(&self) -> u32 {
        (if self.alt { 1 } else { 0 })
            | (if self.ctrl { 2 } else { 0 })
            | (if self.shift { 4 } else { 0 })
    }

    /// Forma canônica para mostrar e guardar, a mesma do
    /// Display: "Ctrl+Shift+F9", "Alt+K", "F9".
    pub fn canonical(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        parts.push(match self.key {
            HotkeyKey::Function(n) => format!("F{n}"),
            HotkeyKey::Letter(c) => c.to_string(),
        });
        write!(f, "{}", parts.join("+"))
    }
}

/// Lê um atalho escrito como "F9", "Ctrl+Shift+F9" ou
/// "Alt+K", sem ligar para maiúscula nem espaço em volta
/// do +. None para qualquer coisa fora disso: modificador
/// repetido, tecla desconhecida, F13, letra sozinha sem
/// modificador, parte vazia.
pub fn parse_hotkey(text: &str) -> Option<Hotkey> {
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    let mut key: Option<HotkeyKey> = None;
    for part in text.split('+') {
        let part = part.trim().to_lowercase();
        if part.is_empty() {
            return None;
        }
        match part.as_str() {
            "ctrl" | "control" => {
                if ctrl {
                    return None;
                }
                ctrl = true;
            }
            "alt" => {
                if alt {
                    return None;
                }
                alt = true;
            }
            "shift" => {
                if shift {
                    return None;
                }
                shift = true;
            }
            _ => {
                if key.is_some() {
                    return None;
                }
                key = Some(parse_hotkey_key(&part)?);
            }
        }
    }
    Hotkey::new(ctrl, alt, shift, key?)
}

fn parse_hotkey_key(part: &str) -> Option<HotkeyKey> {
    if let Some(number) = part.strip_prefix('f') {
        if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
            let n: u8 = number.parse().ok()?;
            return (1..=12).contains(&n).then_some(HotkeyKey::Function(n));
        }
        return None;
    }
    let mut chars = part.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => {
            Some(HotkeyKey::Letter(c.to_ascii_uppercase()))
        }
        _ => None,
    }
}

// ---------- Guias de enquadramento ----------

/// Guia desenhada sobre a prévia, sem entrar na gravação.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideKind {
    /// Terços, para compor o enquadramento.
    Thirds,
    /// Cruz central, para alinhar o meio do quadro.
    CenterCross,
    /// Área segura com margem de 5 por cento, o que as
    /// redes e a TV podem cortar nas bordas.
    SafeArea,
    /// As três juntas.
    All,
}

/// Linhas da guia como frações do quadro, cada uma
/// (x1, y1, x2, y2) entre 0 e 1: quem desenha multiplica
/// pela largura e altura da prévia, em qualquer proporção.
pub fn guide_lines(kind: GuideKind) -> Vec<(f32, f32, f32, f32)> {
    match kind {
        GuideKind::Thirds => {
            let third = 1.0 / 3.0;
            vec![
                (third, 0.0, third, 1.0),
                (2.0 * third, 0.0, 2.0 * third, 1.0),
                (0.0, third, 1.0, third),
                (0.0, 2.0 * third, 1.0, 2.0 * third),
            ]
        }
        GuideKind::CenterCross => vec![(0.5, 0.0, 0.5, 1.0), (0.0, 0.5, 1.0, 0.5)],
        GuideKind::SafeArea => {
            let (near, far) = (0.05, 0.95);
            vec![
                (near, near, far, near),
                (far, near, far, far),
                (far, far, near, far),
                (near, far, near, near),
            ]
        }
        GuideKind::All => {
            let mut lines = guide_lines(GuideKind::Thirds);
            lines.extend(guide_lines(GuideKind::CenterCross));
            lines.extend(guide_lines(GuideKind::SafeArea));
            lines
        }
    }
}

// ---------- Cópia de segurança conferida ----------

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Um bloco de 64 bytes na compressão do SHA-256.
fn sha256_compress(state: &mut [u32; 8], block: &[u8]) {
    debug_assert_eq!(block.len(), 64);
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
        state[0], state[1], state[2], state[3], state[4], state[5], state[6], state[7],
    );
    for i in 0..64 {
        let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(sum1)
            .wrapping_add(choice)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = sum0.wrapping_add(majority);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *slot = slot.wrapping_add(value);
    }
}

/// SHA-256 incremental, sem dependência nova, para
/// conferir a cópia de segurança byte a byte lendo o
/// arquivo em pedaços, sem carregar uma gravação inteira
/// na memória.
#[derive(Clone, Debug)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buffer: [0; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                sha256_compress(&mut self.state, &block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            sha256_compress(&mut self.state, &data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        // Preenchimento: um bit 1, zeros até sobrar espaço
        // para o tamanho original em 64 bits no fim do
        // bloco. O tamanho é o de antes do preenchimento.
        let bit_len = self.total_len.wrapping_mul(8);
        self.push_padding_byte(0x80);
        while self.buffer_len != 56 {
            self.push_padding_byte(0);
        }
        for byte in bit_len.to_be_bytes() {
            self.push_padding_byte(byte);
        }
        debug_assert_eq!(self.buffer_len, 0);
        let mut digest = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    /// O resumo final já em hexadecimal minúsculo.
    pub fn finalize_hex(self) -> String {
        self.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn push_padding_byte(&mut self, byte: u8) {
        self.buffer[self.buffer_len] = byte;
        self.buffer_len += 1;
        if self.buffer_len == 64 {
            let block = self.buffer;
            sha256_compress(&mut self.state, &block);
            self.buffer_len = 0;
        }
    }
}

/// SHA-256 de um conteúdo já em memória, de uma vez.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

/// SHA-256 em hexadecimal minúsculo, a forma que vai no
/// manifesto da cópia.
pub fn sha256_hex(data: &[u8]) -> String {
    sha256(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Um arquivo da cópia de segurança: nome, tamanho em
/// bytes e SHA-256 do conteúdo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupEntry {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

impl BackupEntry {
    pub fn new(name: impl Into<String>, size: u64, sha256: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            size,
            sha256: sha256.into(),
        }
    }

    /// Entrada a partir do conteúdo lido, com tamanho e
    /// hash calculados aqui.
    pub fn from_content(name: impl Into<String>, content: &[u8]) -> Self {
        Self::new(name, content.len() as u64, sha256_hex(content))
    }
}

/// Nome no manifesto com barra invertida e quebra de linha
/// escapadas, para um nome estranho não quebrar o formato
/// de uma linha por arquivo.
fn escape_manifest_name(name: &str) -> String {
    name.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

fn unescape_manifest_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Manifesto da cópia, uma linha por arquivo ordenada por
/// nome: hash, tamanho e nome, separados por dois
/// espaços. As entradas são (nome, tamanho, hash). O nome
/// vai por último, então espaço no nome não confunde a
/// leitura de volta.
pub fn backup_manifest(entries: &[(String, u64, String)]) -> String {
    let mut sorted: Vec<&(String, u64, String)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::from("# Manifesto de cópia de segurança do Toma v1\n");
    for (name, size, hash) in sorted {
        out.push_str(&format!(
            "{}  {}  {}\n",
            hash.to_lowercase(),
            size,
            escape_manifest_name(name)
        ));
    }
    out
}

/// O mesmo manifesto a partir das entradas tipadas.
pub fn backup_manifest_entries(entries: &[BackupEntry]) -> String {
    let tuples: Vec<(String, u64, String)> = entries
        .iter()
        .map(|e| (e.name.clone(), e.size, e.sha256.clone()))
        .collect();
    backup_manifest(&tuples)
}

/// Confere o manifesto contra o que foi encontrado na
/// cópia, entradas (nome, tamanho, hash). Ok só se bater
/// tudo; senão devolve cada divergência nomeada, em ordem:
/// arquivo ausente, arquivo extra, tamanho diferente, hash
/// diferente, duplicado e linha inválida do manifesto.
pub fn verify_manifest(
    manifest: &str,
    actual: &[(String, u64, String)],
) -> Result<(), Vec<String>> {
    let mut problems: Vec<String> = Vec::new();
    let mut expected: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for line in manifest.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.splitn(3, "  ");
        let parsed = match (fields.next(), fields.next(), fields.next()) {
            (Some(hash), Some(size), Some(name)) => size
                .parse::<u64>()
                .ok()
                .map(|size| (unescape_manifest_name(name), size, hash.to_lowercase())),
            _ => None,
        };
        match parsed {
            Some((name, size, hash)) => {
                if expected.insert(name.clone(), (size, hash)).is_some() {
                    problems.push(format!("duplicado no manifesto: {name}"));
                }
            }
            None => problems.push(format!("linha inválida no manifesto: {line}")),
        }
    }

    let mut found: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for (name, size, hash) in actual {
        if found
            .insert(name.clone(), (*size, hash.to_lowercase()))
            .is_some()
        {
            problems.push(format!("duplicado na cópia: {name}"));
        }
    }

    for (name, (size, hash)) in &expected {
        match found.get(name) {
            None => problems.push(format!("ausente na cópia: {name}")),
            Some((found_size, found_hash)) => {
                if found_size != size {
                    problems.push(format!(
                        "tamanho diferente: {name} (esperado {size}, encontrado {found_size})"
                    ));
                }
                if found_hash != hash {
                    problems.push(format!("hash diferente: {name}"));
                }
            }
        }
    }
    for name in found.keys() {
        if !expected.contains_key(name) {
            problems.push(format!("extra na cópia: {name}"));
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        problems.sort();
        Err(problems)
    }
}

// ---------- Fila única de varredura por evento ----------

/// Fila de uma varredura só: evento em rajada não empilha
/// varredura atrás de varredura. Pedido que chega durante
/// a execução vira um único pedido pendente, e pedido
/// manual nunca se perde nem é rebaixado por um automático
/// que chegue depois.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanQueue {
    running: bool,
    pending: bool,
    manual_pending: bool,
}

impl ScanQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn has_pending(&self) -> bool {
        self.pending
    }

    pub fn manual_pending(&self) -> bool {
        self.manual_pending
    }

    /// Pede uma varredura. True quer dizer comece agora;
    /// false quer dizer já há uma rodando e este pedido
    /// ficou coalescido no pendente, para rodar uma vez
    /// só quando a atual terminar.
    pub fn request(&mut self, manual: bool) -> bool {
        if self.running {
            self.pending = true;
            if manual {
                self.manual_pending = true;
            }
            false
        } else {
            self.running = true;
            self.pending = false;
            self.manual_pending = false;
            true
        }
    }

    /// A varredura atual terminou. Some(manual) quer dizer
    /// rode de novo agora, com a prioridade do pedido
    /// pendente, e a fila continua marcada como rodando;
    /// None quer dizer acabou, fila livre.
    pub fn finish(&mut self) -> Option<bool> {
        if self.pending {
            let manual = self.manual_pending;
            self.pending = false;
            self.manual_pending = false;
            self.running = true;
            Some(manual)
        } else {
            self.running = false;
            None
        }
    }

    /// Esquece o pedido pendente, por exemplo ao fechar o
    /// app. A varredura em andamento não é afetada.
    pub fn clear_pending(&mut self) {
        self.pending = false;
        self.manual_pending = false;
    }
}

// ---------- Log enxuto ----------

/// Teto do arquivo de log antes de rotacionar: 1 MiB.
pub const LOG_ROTATE_BYTES: u64 = 1024 * 1024;

/// O log chegou no teto e deve rotacionar, para o arquivo
/// nunca crescer sem limite no disco de quem usa.
pub fn should_rotate_log(size_bytes: u64) -> bool {
    size_bytes >= LOG_ROTATE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metronomo_valida_bpm_e_compasso() {
        assert!(Metronome::new(30, 4).is_some());
        assert!(Metronome::new(240, 4).is_some());
        assert!(Metronome::new(29, 4).is_none());
        assert!(Metronome::new(241, 4).is_none());
        assert!(Metronome::new(120, 0).is_none());
        assert!(Metronome::new(120, 13).is_none());
        assert_eq!(Metronome::default().bpm, 120);
    }

    #[test]
    fn metronomo_acento_no_tempo_um() {
        let metro = Metronome::new(120, 4).unwrap();
        let clicks = metro.click_times(2.0);
        assert_eq!(
            clicks,
            vec![(0.0, true), (0.5, false), (1.0, false), (1.5, false),]
        );
        // Compasso de 3: o acento volta no quarto clique.
        let waltz = Metronome::new(60, 3).unwrap();
        let accents: Vec<bool> = waltz.click_times(7.0).iter().map(|c| c.1).collect();
        assert_eq!(accents, vec![true, false, false, true, false, false, true]);
        assert!(metro.click_times(0.0).is_empty());
        assert!(metro.click_times(f64::NAN).is_empty());
        assert!(Metronome {
            bpm: 999,
            beats_per_bar: 4
        }
        .click_times(10.0)
        .is_empty());
    }

    #[test]
    fn clique_curto_com_envelope_e_sem_clip() {
        for accent in [true, false] {
            let samples = generate_click_samples(44_100, accent);
            assert_eq!(samples.len(), 44_100 * 30 / 1_000);
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak <= 0.5, "clique clipou: pico {peak}");
            assert!(peak > 0.1, "clique inaudível: pico {peak}");
            // Termina perto de zero, sem corte seco.
            assert!(samples.last().unwrap().abs() < 0.01);
        }
        let accent_peak = generate_click_samples(48_000, true)
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        let plain_peak = generate_click_samples(48_000, false)
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(accent_peak > plain_peak, "acento tem que se destacar");
        assert!(generate_click_samples(0, true).is_empty());
    }

    #[test]
    fn contagem_regressiva_desce_ate_um() {
        assert_eq!(countdown_steps(3), vec![3, 2, 1]);
        assert_eq!(countdown_steps(1), vec![1]);
        assert!(countdown_steps(0).is_empty());
    }

    #[test]
    fn tomada_numerada_e_boa() {
        assert_eq!(take_file_name("ensaio", 3, false), "ensaio-tomada-03.mkv");
        assert_eq!(
            take_file_name("ensaio", 3, true),
            "ensaio-tomada-03-boa.mkv"
        );
        assert_eq!(
            take_file_name("ensaio", 100, false),
            "ensaio-tomada-100.mkv"
        );
        assert_eq!(take_file_name("ensaio", 0, false), "ensaio-tomada-01.mkv");
    }

    #[test]
    fn tomada_limpa_base_proibida_no_windows() {
        assert_eq!(
            take_file_name("minha música: parte 1/2", 1, false),
            "minha-música-parte-1-2-tomada-01.mkv"
        );
        assert_eq!(
            take_file_name("  ensaio.mkv ", 2, false),
            "ensaio-tomada-02.mkv"
        );
        assert_eq!(take_file_name("", 1, false), "toma-tomada-01.mkv");
        assert_eq!(take_file_name("CON", 1, false), "toma-CON-tomada-01.mkv");
        assert_eq!(take_file_name("...", 1, false), "toma-tomada-01.mkv");
    }

    #[test]
    fn tomada_le_numero_e_proxima() {
        assert_eq!(parse_take_number("ensaio-tomada-03.mkv"), Some(3));
        assert_eq!(parse_take_number("ensaio-tomada-03-boa.mkv"), Some(3));
        assert_eq!(
            parse_take_number("C:\\gravacoes\\ensaio-tomada-12.mkv"),
            Some(12)
        );
        assert_eq!(parse_take_number("ensaio.mkv"), None);
        assert_eq!(parse_take_number("ensaio-tomada-00.mkv"), None);
        assert_eq!(parse_take_number("ensaio-tomada-03-copia.mkv"), None);
        assert!(is_good_take("ensaio-tomada-03-boa.mkv"));
        assert!(!is_good_take("ensaio-tomada-03.mkv"));
        assert_eq!(next_take(None), 1);
        assert_eq!(next_take(Some(3)), 4);
        assert_eq!(
            next_take_from_names([
                "ensaio-tomada-01.mkv",
                "outro.mkv",
                "ensaio-tomada-07-boa.mkv",
            ]),
            8
        );
        assert_eq!(next_take_from_names([] as [&str; 0]), 1);
    }

    #[test]
    fn capitulos_ffmetadata_ordenados_e_com_fim() {
        let chapters = [
            Chapter::new(65_000, "Refrão"),
            Chapter::new(0, "Intro"),
            Chapter::new(65_000, "Duplicado"),
            Chapter::new(30_000, ""),
        ];
        let text = chapters_to_ffmetadata(&chapters, 120_000);
        assert!(text.starts_with(";FFMETADATA1\n"));
        assert_eq!(text.matches("[CHAPTER]").count(), 3);
        assert!(text.contains("TIMEBASE=1/1000\nSTART=0\nEND=30000\ntitle=Intro"));
        assert!(text.contains("START=30000\nEND=65000\ntitle=Capítulo 2"));
        // O último termina na duração da gravação.
        assert!(text.contains("START=65000\nEND=120000\ntitle=Refrão"));
        assert!(!text.contains("Duplicado"));
    }

    #[test]
    fn capitulos_escapam_titulo_e_respeitam_duracao() {
        let chapters = [
            Chapter::new(1_000, "a=b; c#d \\ fim\nnova linha"),
            Chapter::new(9_000, "Depois do fim"),
        ];
        let text = chapters_to_ffmetadata(&chapters, 5_000);
        assert!(text.contains("title=a\\=b\\; c\\#d \\\\ fim\\\nnova linha"));
        assert!(!text.contains("Depois do fim"));
        // Duração desconhecida: o último dura um segundo.
        let text = chapters_to_ffmetadata(&chapters[..1], 0);
        assert!(text.contains("START=1000\nEND=2000"));
        assert_eq!(chapters_to_ffmetadata(&[], 10_000), ";FFMETADATA1\n");
    }

    #[test]
    fn exportacao_mp4_basica_com_faststart() {
        let args = export_mp4_args("entrada com espaço.mkv", "saida.mp4", false, false);
        assert_eq!(args[args.len() - 1], "saida.mp4");
        let input_at = args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(args[input_at + 1], "entrada com espaço.mkv");
        assert!(args.windows(2).any(|w| w == ["-c:v", "libx264"]));
        assert!(args.windows(2).any(|w| w == ["-c:a", "aac"]));
        assert!(args.windows(2).any(|w| w == ["-movflags", "+faststart"]));
        assert!(!args.iter().any(|a| a.contains("silenceremove")));
        assert!(!args.iter().any(|a| a.contains("1080:1920")));
    }

    #[test]
    fn exportacao_vertical_e_corte_de_silencio() {
        let args = export_mp4_args("in.mkv", "out.mp4", true, true);
        let vf_at = args.iter().position(|a| a == "-vf").unwrap();
        let vf = &args[vf_at + 1];
        assert!(vf.contains("crop="), "vertical sem corte central: {vf}");
        assert!(vf.contains("scale=1080:1920"), "vertical sem escala: {vf}");
        let af_at = args.iter().position(|a| a == "-af").unwrap();
        let af = &args[af_at + 1];
        assert!(af.contains("silenceremove=start_periods=1:start_threshold=-45dB"));
        assert_eq!(af.matches("areverse").count(), 2, "truque dos dois lados");
        assert_eq!(af.matches("silenceremove").count(), 2);
    }

    #[test]
    fn calibracao_nos_extremos_e_na_zona_boa() {
        let ok = gain_advice(-9.0, -50.0);
        assert_eq!(ok.status, GainStatus::Ok);
        assert_eq!(ok.adjust_db, 0.0);
        assert_eq!(gain_advice(-12.0, -50.0).status, GainStatus::Ok);
        assert_eq!(gain_advice(-6.0, -50.0).status, GainStatus::Ok);

        let quiet = gain_advice(-21.0, -55.0);
        assert_eq!(quiet.status, GainStatus::TooQuiet);
        assert_eq!(quiet.adjust_db, 12.0);

        let hot = gain_advice(-3.0, -50.0);
        assert_eq!(hot.status, GainStatus::TooHot);
        assert_eq!(hot.adjust_db, -6.0);

        let clipping = gain_advice(0.0, -50.0);
        assert_eq!(clipping.status, GainStatus::Clipping);
        assert_eq!(clipping.adjust_db, -9.0);
        assert_eq!(gain_advice(2.0, -50.0).status, GainStatus::Clipping);

        // Ajuste limitado a 24 dB mesmo com pico no chão.
        let floor = gain_advice(-50.0, -58.0);
        assert_eq!(floor.status, GainStatus::TooQuiet);
        assert_eq!(floor.adjust_db, 24.0);
    }

    #[test]
    fn calibracao_sem_sinal_nao_manda_subir_ganho() {
        for (peak, noise) in [
            (f32::NEG_INFINITY, -50.0),
            (f32::NAN, -50.0),
            (-60.0, -70.0),
            // Só o ruído do ambiente, sem voz por cima.
            (-38.0, -40.0),
        ] {
            let advice = gain_advice(peak, noise);
            assert_eq!(advice.status, GainStatus::NoSignal, "pico {peak}");
            assert_eq!(advice.adjust_db, 0.0);
        }
    }

    #[test]
    fn atalho_funcao_e_combinacao() {
        let f9 = parse_hotkey("F9").unwrap();
        assert_eq!(f9.vk_code(), 0x78);
        assert_eq!(f9.modifiers(), 0);
        assert_eq!(f9.canonical(), "F9");
        assert_eq!(parse_hotkey("f1").unwrap().vk_code(), 0x70);
        assert_eq!(parse_hotkey("F12").unwrap().vk_code(), 0x7B);

        let combo = parse_hotkey("ctrl + shift + f9").unwrap();
        assert!(combo.ctrl() && combo.shift() && !combo.alt());
        assert_eq!(combo.modifiers(), 2 | 4);
        assert_eq!(combo.to_string(), "Ctrl+Shift+F9");
        // A forma canônica lê de volta igual.
        assert_eq!(parse_hotkey(&combo.canonical()), Some(combo));

        let letter = parse_hotkey("Alt+K").unwrap();
        assert_eq!(letter.key(), HotkeyKey::Letter('K'));
        assert_eq!(letter.vk_code(), 'K' as u32);
        assert_eq!(letter.modifiers(), 1);
    }

    #[test]
    fn atalho_invalido_e_recusado() {
        for text in [
            "",
            "F13",
            "F0",
            "K",
            "Ctrl+",
            "Ctrl+Ctrl+F9",
            "Ctrl+F9+F10",
            "Win+F9",
            "Ctrl+1",
            "Ctrl+KK",
            "Ctrl++F9",
            "banana",
        ] {
            assert_eq!(parse_hotkey(text), None, "aceitou {text:?}");
        }
        assert!(Hotkey::new(false, false, false, HotkeyKey::Letter('K')).is_none());
        assert!(Hotkey::new(true, false, false, HotkeyKey::Function(13)).is_none());
    }

    #[test]
    fn guias_em_fracoes_do_quadro() {
        let thirds = guide_lines(GuideKind::Thirds);
        assert_eq!(thirds.len(), 4);
        assert!((thirds[0].0 - 1.0 / 3.0).abs() < f32::EPSILON);
        assert_eq!((thirds[0].1, thirds[0].3), (0.0, 1.0));

        let cross = guide_lines(GuideKind::CenterCross);
        assert_eq!(cross, vec![(0.5, 0.0, 0.5, 1.0), (0.0, 0.5, 1.0, 0.5)]);

        let safe = guide_lines(GuideKind::SafeArea);
        assert_eq!(safe.len(), 4);
        assert!(safe
            .iter()
            .all(|(x1, y1, x2, y2)| [x1, y1, x2, y2].iter().all(|v| **v == 0.05 || **v == 0.95)));

        assert_eq!(guide_lines(GuideKind::All).len(), 10);
        for kind in [
            GuideKind::Thirds,
            GuideKind::CenterCross,
            GuideKind::SafeArea,
            GuideKind::All,
        ] {
            assert!(guide_lines(kind).iter().all(|(x1, y1, x2, y2)| {
                [x1, y1, x2, y2].iter().all(|v| (0.0..=1.0).contains(*v))
            }));
        }
    }

    #[test]
    fn sha256_vetores_conhecidos() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // 56 bytes: o preenchimento transborda para um
        // segundo bloco, o caso que quebra implementação
        // apressada.
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(sha256(b"abc").len(), 32);
        assert_ne!(sha256_hex(b"abc"), sha256_hex(b"abd"));
    }

    #[test]
    fn sha256_em_pedacos_bate_com_o_de_uma_vez() {
        // Pedaços de tamanhos tortos cruzando a fronteira
        // do bloco de 64 bytes, como leitura de arquivo.
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let mut hasher = Sha256::new();
        let mut rest = &data[..];
        for size in [1usize, 63, 64, 65, 1_000, 7, 4_096] {
            let take = size.min(rest.len());
            hasher.update(&rest[..take]);
            rest = &rest[take..];
        }
        hasher.update(rest);
        assert_eq!(hasher.finalize_hex(), sha256_hex(&data));
        // Pedaço vazio não muda nada.
        let mut empty = Sha256::default();
        empty.update(&[]);
        empty.update(b"abc");
        assert_eq!(empty.finalize(), sha256(b"abc"));
    }

    #[test]
    fn manifesto_da_copia_confere_e_nomeia_divergencia() {
        let entries = vec![
            BackupEntry::from_content("ensaio final.mkv", b"video"),
            BackupEntry::from_content("capa.png", b"imagem"),
        ];
        let manifest = backup_manifest_entries(&entries);
        // Ordenado por nome, capa antes de ensaio.
        assert!(manifest.find("capa.png").unwrap() < manifest.find("ensaio").unwrap());
        let actual: Vec<(String, u64, String)> = entries
            .iter()
            .map(|e| (e.name.clone(), e.size, e.sha256.clone()))
            .collect();
        assert_eq!(verify_manifest(&manifest, &actual), Ok(()));

        // Hash trocado, arquivo sumido e arquivo extra são
        // nomeados um a um.
        let mut broken = actual.clone();
        broken[0].2 = sha256_hex(b"outra coisa");
        broken.remove(1);
        broken.push(("sobra.tmp".to_string(), 3, sha256_hex(b"tmp")));
        let problems = verify_manifest(&manifest, &broken).unwrap_err();
        assert!(
            problems.iter().any(|p| p.contains("hash diferente")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("ausente")),
            "{problems:?}"
        );
        assert!(problems.iter().any(|p| p.contains("extra")), "{problems:?}");
    }

    #[test]
    fn manifesto_tamanho_diferente_e_linha_invalida() {
        let manifest = backup_manifest(&[("a.mkv".to_string(), 10, sha256_hex(b"0123456789"))]);
        let actual = vec![("a.mkv".to_string(), 9, sha256_hex(b"0123456789"))];
        let problems = verify_manifest(&manifest, &actual).unwrap_err();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("tamanho diferente"));
        assert!(problems[0].contains("a.mkv"));

        let problems = verify_manifest("linha torta\n", &[]).unwrap_err();
        assert!(problems[0].contains("linha inválida"));
        // Hash em maiúscula na cópia ainda confere.
        let upper = vec![(
            "a.mkv".to_string(),
            10,
            sha256_hex(b"0123456789").to_uppercase(),
        )];
        assert_eq!(verify_manifest(&manifest, &upper), Ok(()));
    }

    #[test]
    fn fila_coalesce_pedidos_e_manual_nao_se_perde() {
        let mut queue = ScanQueue::new();
        assert!(queue.request(false), "primeiro pedido começa agora");
        assert!(queue.is_running());
        // Rajada durante a execução vira um pendente só.
        assert!(!queue.request(false));
        assert!(!queue.request(true));
        assert!(!queue.request(false), "automático não rebaixa o manual");
        assert!(queue.has_pending());
        assert!(queue.manual_pending());
        assert_eq!(queue.finish(), Some(true), "roda de novo como manual");
        assert!(queue.is_running());
        assert_eq!(queue.finish(), None);
        assert!(!queue.is_running());
    }

    #[test]
    fn fila_automatica_e_limpeza_de_pendente() {
        let mut queue = ScanQueue::default();
        assert!(queue.request(true));
        assert!(!queue.request(false));
        assert_eq!(queue.finish(), Some(false));
        assert!(!queue.request(false));
        queue.clear_pending();
        assert_eq!(queue.finish(), None);
        assert!(queue.request(false), "fila livre aceita de novo");
    }

    #[test]
    fn log_rotaciona_em_um_mebibyte() {
        assert!(!should_rotate_log(0));
        assert!(!should_rotate_log(LOG_ROTATE_BYTES - 1));
        assert!(should_rotate_log(LOG_ROTATE_BYTES));
        assert!(should_rotate_log(LOG_ROTATE_BYTES * 4));
    }
}
