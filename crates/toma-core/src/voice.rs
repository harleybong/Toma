//! Clareza de voz com isolamento por IA, só para a voz.
//!
//! Supressão de ruído RNNoise pela porta Rust `nnnoiseless`
//! (BSD-3-Clause, modelo embutido), seguida de passa-alta
//! suave, presença e compressor leve com limitador. Isto só
//! roda na cópia da voz que vai para a mistura e para o
//! retorno: a faixa crua gravada não passa por aqui e o
//! Tank-G nunca passa por aqui.
//!
//! O RNNoise trabalha em mono a 48 kHz, em quadros de 480
//! amostras (10 ms). Só a voz é reamostrada para 48 kHz e de
//! volta para a taxa dela. A latência é um quadro, 10 ms, no
//! modelo Rust e dois quadros, 20 ms, no original, que
//! guarda o quadro anterior para o filtro de pitch. No
//! arquivo da mistura a latência é compensada deslocando a
//! voz processada, para ela não atrasar contra a guitarra.
//! No retorno ao vivo ela soma aos pacotes do WASAPI e ao
//! anel de escuta.

use nnnoiseless::DenoiseState;
use std::collections::VecDeque;

/// Taxa que o RNNoise exige.
pub const VOICE_CLARITY_RATE: u32 = 48_000;
/// Quadro do RNNoise: 480 amostras a 48 kHz, 10 ms.
pub const VOICE_CLARITY_FRAME: usize = 480;
/// Latência do algoritmo em amostras a 48 kHz: um quadro.
pub const VOICE_CLARITY_LATENCY_SAMPLES: usize = VOICE_CLARITY_FRAME;
/// Latência do algoritmo em milissegundos.
pub const VOICE_CLARITY_LATENCY_MS: u32 = 10;
/// Intensidade padrão: isolamento forte sem apagar a voz.
pub const VOICE_CLARITY_DEFAULT_AMOUNT: f32 = 0.8;

/// Modelo da clareza. Mesmo algoritmo RNNoise nos dois,
/// pesos e implementação diferentes: a porta Rust
/// nnnoiseless e o código C original do FiltroVoz.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum VoiceClarityModel {
    #[default]
    Rust,
    Original,
}

impl VoiceClarityModel {
    pub fn from_index(index: usize) -> Self {
        match index {
            1 => VoiceClarityModel::Original,
            _ => VoiceClarityModel::Rust,
        }
    }

    pub fn index(self) -> usize {
        match self {
            VoiceClarityModel::Rust => 0,
            VoiceClarityModel::Original => 1,
        }
    }

    /// Latência do algoritmo em amostras a 48 kHz.
    pub fn latency_samples(self) -> usize {
        match self {
            VoiceClarityModel::Rust => VOICE_CLARITY_FRAME,
            VoiceClarityModel::Original => VOICE_CLARITY_FRAME * 2,
        }
    }

    pub fn latency_ms(self) -> u32 {
        (self.latency_samples() * 1000 / VOICE_CLARITY_RATE as usize) as u32
    }
}

/// Pesos do FiltroVoz embutidos no binário, SHA-256
/// 47edcad7baeffb6442d9bfe8ea3b3ae728b50055c3abca1d69b4e31a806da27d.
static FILTROVOZ_MODELO: &[u8] = include_bytes!("../vendor/filtrovoz/modelo.bin");

mod filtrovoz {
    use std::ffi::c_void;

    #[repr(C)]
    pub struct Voz {
        _private: [u8; 0],
    }

    extern "C" {
        pub fn voz_criar_memoria(
            dados: *const u8,
            tamanho: i32,
            nivel: i32,
            ganho: i32,
        ) -> *mut Voz;
        pub fn voz_nivel(v: *mut Voz, nivel: i32);
        pub fn voz_processar(v: *mut Voz, bloco: *mut f32) -> i32;
        pub fn voz_liberar(v: *mut Voz);
    }

    pub struct FiltroVoz {
        ptr: *mut Voz,
    }

    // Uma instância por fluxo e thread, como pede o voz.h:
    // o dono move a instância, nunca compartilha entre
    // threads ao mesmo tempo.
    unsafe impl Send for FiltroVoz {}

    impl FiltroVoz {
        pub fn new(nivel: i32) -> Option<Self> {
            let ptr = unsafe {
                voz_criar_memoria(
                    super::FILTROVOZ_MODELO.as_ptr(),
                    super::FILTROVOZ_MODELO.len() as i32,
                    nivel,
                    0, // VOZ_SEM_GANHO: ganho é o compressor daqui
                )
            };
            if ptr.is_null() {
                None
            } else {
                Some(Self { ptr })
            }
        }

        pub fn set_nivel(&mut self, nivel: i32) {
            unsafe { voz_nivel(self.ptr, nivel) }
        }

        /// Processa 480 amostras normalizadas no próprio
        /// bloco. Erro do núcleo vira bloco intacto, nunca
        /// derruba quem chamou.
        pub fn process(&mut self, bloco: &mut [f32; 480]) {
            let status = unsafe { voz_processar(self.ptr, bloco.as_mut_ptr()) };
            if status != 0 {
                let _ = status;
            }
        }
    }

    impl Drop for FiltroVoz {
        fn drop(&mut self) {
            unsafe { voz_liberar(self.ptr) }
        }
    }

    pub fn _unused(_: *mut c_void) {}
}

/// Intensidade da tela para o nível interno do FiltroVoz:
/// leve, moderado, alto e máximo dele.
fn filtrovoz_nivel(amount: f32) -> i32 {
    if amount <= 0.4 {
        0
    } else if amount <= 0.6 {
        1
    } else if amount <= 0.8 {
        2
    } else {
        3
    }
}

pub fn clamp_voice_clarity_amount(amount: f32) -> f32 {
    if amount.is_finite() {
        amount.clamp(0.0, 1.0)
    } else {
        VOICE_CLARITY_DEFAULT_AMOUNT
    }
}

/// Reamostrador linear com estado entre pacotes. Só a voz
/// passa por aqui, nunca o Tank-G.
struct Resampler {
    from_rate: u32,
    to_rate: u32,
    /// Posição fracionária de leitura dentro do buffer.
    pos: f64,
    buffer: Vec<f32>,
}

impl Resampler {
    fn new(from_rate: u32, to_rate: u32) -> Self {
        Self {
            from_rate: from_rate.max(1),
            to_rate: to_rate.max(1),
            pos: 0.0,
            buffer: Vec::new(),
        }
    }

    fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.from_rate == self.to_rate {
            out.extend_from_slice(input);
            return;
        }
        self.buffer.extend_from_slice(input);
        let step = self.from_rate as f64 / self.to_rate as f64;
        while self.pos + 1.0 < self.buffer.len() as f64 {
            let idx = self.pos.floor() as usize;
            let frac = (self.pos - idx as f64) as f32;
            let a = self.buffer[idx];
            let b = self.buffer[idx + 1];
            out.push(a + (b - a) * frac);
            self.pos += step;
        }
        let consumed = (self.pos.floor() as usize).min(self.buffer.len());
        self.buffer.drain(..consumed);
        self.pos -= consumed as f64;
    }
}

/// Biquad simples, coeficientes RBJ, estado direto I.
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn highpass(rate: u32, freq: f32, q: f32) -> Self {
        let w = 2.0 * std::f32::consts::PI * freq / rate as f32;
        let alpha = w.sin() / (2.0 * q);
        let cos = w.cos();
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos) / 2.0) / a0,
            b1: (-(1.0 + cos)) / a0,
            b2: ((1.0 + cos) / 2.0) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn peaking(rate: u32, freq: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w = 2.0 * std::f32::consts::PI * freq / rate as f32;
        let alpha = w.sin() / (2.0 * q);
        let cos = w.cos();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        if y.is_finite() {
            y
        } else {
            0.0
        }
    }
}

/// Clareza de voz em fluxo: entra estéreo intercalado na taxa
/// da captura da voz, sai estéreo intercalado na mesma taxa.
/// A voz vira mono para o RNNoise e volta duplicada, porque
/// microfone é fonte mono mesmo quando o Windows entrega
/// estéreo. Estado entre pacotes: resto de quadro, seco
/// atrasado um quadro para casar com o processado e o
/// envelope do compressor.
enum Backend {
    Rust(Box<DenoiseState<'static>>),
    Original(filtrovoz::FiltroVoz),
}

pub struct VoiceClarity {
    backend: Backend,
    model: VoiceClarityModel,
    amount: f32,
    to_48k: Option<Resampler>,
    from_48k: Option<Resampler>,
    input_rate: u32,
    /// Mono a 48 kHz esperando fechar um quadro de 480.
    pending: Vec<f32>,
    /// Seco atrasado um quadro, para a mistura seco e
    /// processado não gerar pente.
    dry_delay: VecDeque<f32>,
    highpass: Biquad,
    presence: Biquad,
    envelope: f32,
    last_vad: f32,
}

impl VoiceClarity {
    pub fn new(amount: f32) -> Self {
        Self::with_model(amount, VoiceClarityModel::Rust)
    }

    pub fn with_model(amount: f32, model: VoiceClarityModel) -> Self {
        let amount = clamp_voice_clarity_amount(amount);
        let backend = match model {
            VoiceClarityModel::Original => {
                match filtrovoz::FiltroVoz::new(filtrovoz_nivel(amount)) {
                    Some(filtro) => Backend::Original(filtro),
                    // Pesos embutidos não abrirem é defeito de
                    // compilação, não do usuário: cai para o
                    // modelo Rust em vez de ficar sem clareza.
                    None => Backend::Rust(DenoiseState::new()),
                }
            }
            VoiceClarityModel::Rust => Backend::Rust(DenoiseState::new()),
        };
        Self {
            backend,
            model,
            amount,
            to_48k: None,
            from_48k: None,
            input_rate: 0,
            pending: Vec::with_capacity(VOICE_CLARITY_FRAME * 2),
            dry_delay: VecDeque::from(vec![0.0; model.latency_samples()]),
            highpass: Biquad::highpass(VOICE_CLARITY_RATE, 80.0, 0.707),
            presence: Biquad::peaking(VOICE_CLARITY_RATE, 3_500.0, 0.9, 3.5),
            envelope: 0.0,
            last_vad: 0.0,
        }
    }

    pub fn set_amount(&mut self, amount: f32) {
        self.amount = clamp_voice_clarity_amount(amount);
        if let Backend::Original(filtro) = &mut self.backend {
            filtro.set_nivel(filtrovoz_nivel(self.amount));
        }
    }

    pub fn model(&self) -> VoiceClarityModel {
        self.model
    }

    pub fn amount(&self) -> f32 {
        self.amount
    }

    /// Probabilidade de voz do último quadro, 0 a 1. Serve
    /// para diagnóstico e teste, não decide nada sozinha.
    pub fn last_vad(&self) -> f32 {
        self.last_vad
    }

    fn ensure_resamplers(&mut self, rate: u32) {
        if self.input_rate != rate {
            self.input_rate = rate;
            self.to_48k = Some(Resampler::new(rate, VOICE_CLARITY_RATE));
            self.from_48k = Some(Resampler::new(VOICE_CLARITY_RATE, rate));
            self.pending.clear();
            self.dry_delay = VecDeque::from(vec![0.0; self.model.latency_samples()]);
        }
    }

    /// Acabamento depois da supressão: passa-alta tira ronco,
    /// presença ajuda a voz a cortar na mistura, compressor
    /// leve segura pico e limitador suave é o teto.
    fn finish(&mut self, sample: f32) -> f32 {
        let mut x = self.highpass.process(sample);
        x = self.presence.process(x);
        // Envelope com ataque de cerca de 5 ms e soltura de
        // cerca de 150 ms a 48 kHz.
        let level = x.abs();
        let coeff = if level > self.envelope {
            0.0042
        } else {
            0.00014
        };
        self.envelope += (level - self.envelope) * coeff;
        // Limiar -18 dB, razão 3 para 1, ganho de compensação
        // de 2 dB só com voz presente. Abaixo do limiar sem
        // compensação, para não levantar o resíduo de ruído
        // que a supressão acabou de baixar.
        let threshold = 0.126f32;
        let gain = if self.envelope > threshold {
            let over_db = 20.0 * (self.envelope / threshold).log10();
            let reduction_db = over_db * (1.0 - 1.0 / 3.0);
            10f32.powf((2.0 - reduction_db) / 20.0)
        } else {
            1.0
        };
        let y = x * gain;
        // Limitador suave com teto perto de -1 dB.
        let ceiling = 0.89f32;
        if y.abs() > ceiling {
            y.signum() * (ceiling + 0.11 * ((y.abs() - ceiling) / 0.11).tanh())
        } else if y.is_finite() {
            y
        } else {
            0.0
        }
    }

    /// Processa um pacote estéreo intercalado da voz e
    /// devolve estéreo intercalado na mesma taxa. O tamanho
    /// pode variar um pouco entre pacotes por causa do quadro
    /// de 480 e da reamostragem; quem consome é o anel do
    /// retorno ou o arquivo da mistura com compensação.
    pub fn process_stereo(&mut self, input: &[f32], sample_rate: u32) -> Vec<f32> {
        let rate = sample_rate.max(1);
        self.ensure_resamplers(rate);
        let frames = input.len() / 2;
        let mut mono = Vec::with_capacity(frames);
        for f in 0..frames {
            let l = input[f * 2];
            let r = input[f * 2 + 1];
            let v = (l + r) * 0.5;
            mono.push(if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            });
        }
        let mut at_48k = Vec::new();
        if let Some(resampler) = &mut self.to_48k {
            resampler.push(&mono, &mut at_48k);
        }
        self.pending.extend_from_slice(&at_48k);

        let mut wet_mono: Vec<f32> = Vec::new();
        while self.pending.len() >= VOICE_CLARITY_FRAME {
            let frame: Vec<f32> = self.pending.drain(..VOICE_CLARITY_FRAME).collect();
            let mut out = [0.0f32; VOICE_CLARITY_FRAME];
            match &mut self.backend {
                Backend::Rust(denoise) => {
                    // O RNNoise espera amostras na escala de
                    // 16 bits.
                    let scaled: Vec<f32> = frame.iter().map(|v| v * 32768.0).collect();
                    self.last_vad = denoise.process_frame(&mut out, &scaled);
                    for wet in out.iter_mut() {
                        *wet /= 32768.0;
                    }
                }
                Backend::Original(filtro) => {
                    // O FiltroVoz trabalha normalizado e a
                    // intensidade já vai no nível interno
                    // dele, por isso o seco não mistura de
                    // novo aqui embaixo.
                    out.copy_from_slice(&frame);
                    filtro.process(&mut out);
                    self.last_vad = 0.0;
                }
            }
            for (i, wet) in out.iter().enumerate() {
                let finished = self.finish(*wet);
                let dry = self.dry_delay.pop_front().unwrap_or(0.0);
                self.dry_delay.push_back(frame[i]);
                let mixed = match self.model {
                    VoiceClarityModel::Rust => dry * (1.0 - self.amount) + finished * self.amount,
                    VoiceClarityModel::Original => finished,
                };
                wet_mono.push(mixed);
            }
        }

        let mut back = Vec::new();
        if let Some(resampler) = &mut self.from_48k {
            resampler.push(&wet_mono, &mut back);
        }
        let mut stereo = Vec::with_capacity(back.len() * 2);
        for v in back {
            let clean = if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            stereo.push(clean);
            stereo.push(clean);
        }
        stereo
    }

    /// Processa a voz inteira para a mistura do arquivo, com
    /// o mesmo número de quadros da entrada e a latência de
    /// um quadro compensada: a voz processada não atrasa
    /// contra a guitarra na mistura. A faixa crua continua
    /// sendo o arquivo original, isto aqui é só a cópia da
    /// mistura.
    pub fn process_stereo_exact(input: &[f32], sample_rate: u32, amount: f32) -> Vec<f32> {
        Self::process_stereo_exact_model(input, sample_rate, amount, VoiceClarityModel::Rust)
    }

    pub fn process_stereo_exact_model(
        input: &[f32],
        sample_rate: u32,
        amount: f32,
        model: VoiceClarityModel,
    ) -> Vec<f32> {
        let frames = input.len() / 2;
        if frames == 0 {
            return Vec::new();
        }
        let rate = sample_rate.max(1);
        let mut clarity = VoiceClarity::with_model(amount, model);
        // Alimenta a entrada e um rabo de silêncio para o
        // último quadro sair do RNNoise.
        let tail_frames = (rate as usize / 10).max(VOICE_CLARITY_FRAME);
        let mut padded = input[..frames * 2].to_vec();
        padded.resize((frames + tail_frames) * 2, 0.0);
        let processed = clarity.process_stereo(&padded, rate);
        // Compensa a latência do modelo na taxa da voz: um
        // quadro no Rust, dois no original.
        let latency_frames = (rate as usize * model.latency_ms() as usize) / 1000;
        let start = latency_frames.min(processed.len() / 2);
        let mut out = Vec::with_capacity(frames * 2);
        for f in 0..frames {
            let idx = start + f;
            if idx * 2 + 1 < processed.len() {
                out.push(processed[idx * 2]);
                out.push(processed[idx * 2 + 1]);
            } else {
                out.push(0.0);
                out.push(0.0);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt()
    }

    fn noise(frames: usize, level: f32, seed: u32) -> Vec<f32> {
        let mut state = seed;
        let mut out = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = ((state >> 9) as f32 / (1 << 23) as f32 - 1.0) * level;
            out.push(v);
            out.push(v);
        }
        out
    }

    fn tone_plus_noise(frames: usize, rate: u32) -> Vec<f32> {
        let mut out = noise(frames, 0.08, 7);
        for f in 0..frames {
            let t = f as f32 / rate as f32;
            // Harmônicos simples para parecer voz mais que
            // seno puro, que o RNNoise pode tratar como ruído.
            let v = (2.0 * std::f32::consts::PI * 160.0 * t).sin() * 0.25
                + (2.0 * std::f32::consts::PI * 320.0 * t).sin() * 0.12
                + (2.0 * std::f32::consts::PI * 480.0 * t).sin() * 0.06;
            out[f * 2] += v;
            out[f * 2 + 1] += v;
        }
        out
    }

    #[test]
    fn rnnoise_isola_ruido_e_preserva_voz() {
        let rate = 48_000;
        let frames = rate as usize * 3; // 3 segundos, modelo aquece
        let only_noise = noise(frames, 0.05, 42);
        let cleaned_noise = VoiceClarity::process_stereo_exact(&only_noise, rate, 1.0);
        // Depois do aquecimento do modelo, o ruído cai muito.
        let tail = &cleaned_noise[frames * 4 / 3..];
        assert!(
            rms(tail) < rms(&only_noise[frames * 4 / 3..]) * 0.35,
            "ruído deveria cair: entrada {} saída {}",
            rms(&only_noise[frames * 4 / 3..]),
            rms(tail)
        );

        let voice = tone_plus_noise(frames, rate);
        let cleaned_voice = VoiceClarity::process_stereo_exact(&voice, rate, 1.0);
        let voice_tail = &cleaned_voice[frames * 4 / 3..];
        assert!(
            rms(voice_tail) > 0.08,
            "voz deveria sobreviver ao isolamento, RMS {}",
            rms(voice_tail)
        );
        assert_eq!(cleaned_voice.len(), voice.len());
    }

    #[test]
    fn intensidade_zero_e_seco_e_latencia_compensada() {
        let rate = 48_000;
        let input = tone_plus_noise(rate as usize / 2, rate);
        let out = VoiceClarity::process_stereo_exact(&input, rate, 0.0);
        assert_eq!(out.len(), input.len());
        // Seco com latência compensada casa com a entrada,
        // a menos da reamostragem que aqui nem existe.
        let diff: Vec<f32> = out
            .iter()
            .zip(input.iter())
            .skip(480 * 2)
            .map(|(a, b)| a - b)
            .collect();
        assert!(rms(&diff) < 0.01, "seco divergiu: {}", rms(&diff));
        assert_eq!(VOICE_CLARITY_LATENCY_MS, 10);
        assert_eq!(VOICE_CLARITY_FRAME, 480);
    }

    #[test]
    fn reamostra_so_a_voz_e_mantem_tamanho_exato() {
        // Voz a 44,1 kHz e a 16 kHz: entra e sai na mesma
        // taxa e com o mesmo número de quadros no arquivo.
        for rate in [44_100u32, 16_000, 48_000] {
            let input = tone_plus_noise(rate as usize / 2, rate);
            let out = VoiceClarity::process_stereo_exact(&input, rate, 0.8);
            assert_eq!(out.len(), input.len(), "taxa {rate}");
            assert!(out.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        }
    }

    #[test]
    fn fluxo_em_pacotes_nao_perde_quadro() {
        let mut clarity = VoiceClarity::new(0.8);
        let input = tone_plus_noise(48_000, 48_000);
        let mut produced = 0usize;
        // Pacotes irregulares, como o WASAPI entrega.
        let mut offset = 0;
        for packet in [480usize, 240, 960, 128, 480, 2048] {
            let mut done = 0;
            while done < 48_000 / 6 && offset + packet <= 48_000 {
                let slice = &input[offset * 2..(offset + packet) * 2];
                produced += clarity.process_stereo(slice, 48_000).len() / 2;
                offset += packet;
                done += packet;
            }
        }
        // Sai um quadro atrasado, nunca some nem duplica em
        // massa: produzido fica a um quadro do consumido.
        assert!(
            produced + VOICE_CLARITY_FRAME >= offset && produced <= offset,
            "consumido {offset} produzido {produced}"
        );
    }

    #[test]
    fn modelo_original_isola_e_compensa_dois_quadros() {
        let rate = 48_000;
        let frames = rate as usize * 3;
        let only_noise = noise(frames, 0.05, 42);
        let cleaned = VoiceClarity::process_stereo_exact_model(
            &only_noise,
            rate,
            0.8,
            VoiceClarityModel::Original,
        );
        assert_eq!(cleaned.len(), only_noise.len());
        let tail = &cleaned[frames * 4 / 3..];
        assert!(
            rms(tail) < rms(&only_noise[frames * 4 / 3..]) * 0.5,
            "original deveria isolar: entrada {} saída {}",
            rms(&only_noise[frames * 4 / 3..]),
            rms(tail)
        );
        let voice = tone_plus_noise(frames, rate);
        let cleaned_voice = VoiceClarity::process_stereo_exact_model(
            &voice,
            rate,
            0.8,
            VoiceClarityModel::Original,
        );
        assert!(rms(&cleaned_voice[frames * 4 / 3..]) > 0.05);
        assert_eq!(VoiceClarityModel::Rust.latency_ms(), 10);
        assert_eq!(VoiceClarityModel::Original.latency_ms(), 20);
        assert_eq!(
            VoiceClarityModel::from_index(1),
            VoiceClarityModel::Original
        );
        assert_eq!(VoiceClarityModel::from_index(9), VoiceClarityModel::Rust);
        // Fluxo em pacotes no original também não perde quadro.
        let mut clarity = VoiceClarity::with_model(0.8, VoiceClarityModel::Original);
        let mut produced = 0usize;
        for chunk in voice.chunks(960) {
            produced += clarity.process_stereo(chunk, rate).len() / 2;
        }
        assert!(produced + 960 >= frames && produced <= frames);
    }

    #[test]
    fn limitador_segura_teto_e_compressor_nao_explode() {
        let rate = 48_000;
        let mut loud = Vec::new();
        for f in 0..rate as usize {
            let t = f as f32 / rate as f32;
            let v = (2.0 * std::f32::consts::PI * 200.0 * t).sin() * 0.99;
            loud.push(v);
            loud.push(v);
        }
        let out = VoiceClarity::process_stereo_exact(&loud, rate, 1.0);
        assert!(out.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        assert_eq!(
            clamp_voice_clarity_amount(f32::NAN),
            VOICE_CLARITY_DEFAULT_AMOUNT
        );
        assert_eq!(clamp_voice_clarity_amount(2.0), 1.0);
    }
}
