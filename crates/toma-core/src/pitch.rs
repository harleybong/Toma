//! Compensação digital de afinação do Tank-G: deslocamento
//! de pitch do conjunto, em semitons de -2 a +2 em passos de
//! meio tom e ajuste fino de -50 a +50 cents. Vale só para a
//! mistura e para o retorno; a faixa separada do Tank-G
//! nunca passa por aqui e fica fiel byte a byte.
//!
//! Direção sem ambiguidade: valor positivo faz ouvir acima
//! do tocado. Guitarra afinada meio tom abaixo, para ouvir
//! no tom padrão, pede +1 semitom; afinada um tom abaixo
//! pede +2. Não corrige corda individual nem entonação:
//! desloca o conjunto inteiro, com o timbre do processamento.
//!
//! Algoritmo WSOLA sem dependência nova: estica o tempo
//! pelo fator do deslocamento com janelas de 1024 amostras
//! e salto de síntese de 256, buscando a continuação mais
//! parecida por correlação, e reamostra pelo mesmo fator
//! para voltar à duração original com o pitch deslocado.
//! Os dois canais usam as mesmas posições, para a imagem
//! estéreo não desmanchar. Atraso do processamento é a
//! janela de espera, 2048 amostras, cerca de 46 ms a
//! 44,1 kHz; na mistura esse atraso é compensado e o
//! comprimento sai exato, no retorno ele soma ao atraso do
//! retorno pelo PC e a tela nomeia o número. Em 0 semitom
//! e 0 cent é desvio exato, amostra por amostra, sem atraso.

use std::collections::VecDeque;

pub const PITCH_MIN_SEMITONES: f32 = -2.0;
pub const PITCH_MAX_SEMITONES: f32 = 2.0;
pub const PITCH_MIN_CENTS: i32 = -50;
pub const PITCH_MAX_CENTS: i32 = 50;

/// Janela WSOLA em amostras por canal.
const WINDOW: usize = 1024;
/// Salto de síntese, um quarto da janela: Hann com esse
/// salto soma constante no overlap-add.
const SYNTH_HOP: usize = 256;
/// Busca da continuação mais parecida, para cada lado.
const SEARCH: i64 = 128;
/// Trecho comparado na correlação.
const CORRELATION: usize = 384;
/// Atraso nomeado do processamento, em amostras por canal.
pub const PITCH_LATENCY_SAMPLES: usize = 2048;

pub fn clamp_pitch_semitones(value: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    ((value * 2.0).round() / 2.0).clamp(PITCH_MIN_SEMITONES, PITCH_MAX_SEMITONES)
}

pub fn clamp_pitch_cents(value: i32) -> i32 {
    value.clamp(PITCH_MIN_CENTS, PITCH_MAX_CENTS)
}

/// Fator de frequência do deslocamento: +1 semitom é
/// ouvir um semitom acima do tocado.
pub fn pitch_ratio(semitones: f32, cents: i32) -> f64 {
    let total_cents = clamp_pitch_semitones(semitones) as f64 * 100.0
        + clamp_pitch_cents(cents) as f64;
    2f64.powf(total_cents / 1200.0)
}

pub fn pitch_is_off(semitones: f32, cents: i32) -> bool {
    clamp_pitch_semitones(semitones) == 0.0 && clamp_pitch_cents(cents) == 0
}

pub fn pitch_latency_ms(sample_rate: u32) -> u32 {
    if sample_rate == 0 {
        return 0;
    }
    ((PITCH_LATENCY_SAMPLES as u64 * 1000) / sample_rate as u64) as u32
}

/// Deslocador em fluxo, estéreo intercalado. Entra bloco,
/// sai bloco do mesmo tamanho, atrasado de
/// PITCH_LATENCY_SAMPLES. Trocar o valor reinicia o estado.
pub struct PitchShifter {
    ratio: f64,
    sample_rate: u32,
    /// Entrada guardada, estéreo intercalado, com o índice
    /// absoluto do primeiro quadro em input_base.
    input: VecDeque<f32>,
    input_base: i64,
    input_total: i64,
    /// Posição nominal de análise da próxima janela.
    analysis_nominal: f64,
    /// Overlap-add do sinal esticado e soma das janelas,
    /// com índice absoluto do primeiro quadro em ola_base.
    ola: VecDeque<f32>,
    ola_window: VecDeque<f32>,
    ola_base: i64,
    /// Início da última janela de síntese colocada. Quadro
    /// esticado antes disso já recebeu todas as janelas que
    /// o cobrem e pode ser lido.
    last_synth_start: i64,
    synth_pos: i64,
    /// Posição de leitura do reamostrador, em quadros do
    /// sinal esticado.
    resample_pos: f64,
    /// Saída pronta, estéreo intercalado, começando com o
    /// silêncio do atraso nomeado.
    output: VecDeque<f32>,
    window: Vec<f32>,
}

impl PitchShifter {
    pub fn new(semitones: f32, cents: i32, sample_rate: u32) -> Self {
        let window = (0..WINDOW)
            .map(|i| {
                let phase = std::f32::consts::TAU * i as f32 / WINDOW as f32;
                0.5 - 0.5 * phase.cos()
            })
            .collect();
        let mut shifter = Self {
            ratio: pitch_ratio(semitones, cents),
            sample_rate,
            input: VecDeque::new(),
            input_base: 0,
            input_total: 0,
            analysis_nominal: 0.0,
            ola: VecDeque::new(),
            ola_window: VecDeque::new(),
            ola_base: 0,
            last_synth_start: -1,
            synth_pos: 0,
            resample_pos: 0.0,
            output: VecDeque::new(),
            window,
        };
        shifter.reset();
        shifter
    }

    pub fn set(&mut self, semitones: f32, cents: i32, sample_rate: u32) {
        let ratio = pitch_ratio(semitones, cents);
        if (ratio - self.ratio).abs() > f64::EPSILON || sample_rate != self.sample_rate {
            self.ratio = ratio;
            self.sample_rate = sample_rate;
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.input.clear();
        self.input_base = 0;
        self.input_total = 0;
        self.analysis_nominal = 0.0;
        self.ola.clear();
        self.ola_window.clear();
        self.ola_base = 0;
        self.last_synth_start = -1;
        self.synth_pos = 0;
        self.resample_pos = 0.0;
        self.output.clear();
        if (self.ratio - 1.0).abs() > f64::EPSILON {
            // Silêncio inicial do atraso nomeado: a saída
            // nunca adianta a entrada nem encolhe o bloco.
            self.output
                .extend(std::iter::repeat(0.0).take(PITCH_LATENCY_SAMPLES * 2));
        }
    }

    pub fn latency_samples(&self) -> usize {
        if (self.ratio - 1.0).abs() <= f64::EPSILON {
            0
        } else {
            PITCH_LATENCY_SAMPLES
        }
    }

    fn input_frame(&self, frame: i64) -> (f32, f32) {
        let offset = frame - self.input_base;
        if offset < 0 {
            return (0.0, 0.0);
        }
        let index = offset as usize * 2;
        (
            self.input.get(index).copied().unwrap_or(0.0),
            self.input.get(index + 1).copied().unwrap_or(0.0),
        )
    }

    fn input_mono(&self, frame: i64) -> f32 {
        let (left, right) = self.input_frame(frame);
        (left + right) * 0.5
    }

    /// Uma janela WSOLA: escolhe a continuação mais parecida
    /// com o que já está no overlap-add e soma a janela.
    fn place_frame(&mut self) {
        let nominal = self.analysis_nominal.round() as i64;
        let chosen = if self.last_synth_start < 0 {
            nominal.max(0)
        } else {
            // Alvo: o trecho já sintetizado onde esta janela
            // vai entrar. Candidato bom continua a onda sem
            // clique nem tremulação.
            let mut target = [0f32; CORRELATION];
            for (i, slot) in target.iter_mut().enumerate() {
                let frame = self.synth_pos + i as i64;
                let offset = frame - self.ola_base;
                if offset >= 0 {
                    let index = offset as usize * 2;
                    let left = self.ola.get(index).copied().unwrap_or(0.0);
                    let right = self.ola.get(index + 1).copied().unwrap_or(0.0);
                    let sum = self
                        .ola_window
                        .get(offset as usize)
                        .copied()
                        .unwrap_or(0.0);
                    *slot = if sum > 0.001 {
                        (left + right) * 0.5 / sum
                    } else {
                        0.0
                    };
                }
            }
            let mut best = nominal;
            let mut best_score = f32::NEG_INFINITY;
            for delta in -SEARCH..=SEARCH {
                let candidate = nominal + delta;
                if candidate < 0 {
                    continue;
                }
                let mut score = 0.0f32;
                for (i, want) in target.iter().enumerate() {
                    score += want * self.input_mono(candidate + i as i64);
                }
                if score > best_score {
                    best_score = score;
                    best = candidate;
                }
            }
            best
        };
        // Garante espaço no overlap-add até o fim da janela.
        let end = self.synth_pos + WINDOW as i64;
        while self.ola_base + (self.ola.len() / 2) as i64 <= end {
            self.ola.push_back(0.0);
            self.ola.push_back(0.0);
            self.ola_window.push_back(0.0);
        }
        for i in 0..WINDOW {
            let (left, right) = self.input_frame(chosen + i as i64);
            let weight = self.window[i];
            let offset = (self.synth_pos + i as i64 - self.ola_base) as usize;
            self.ola[offset * 2] += left * weight;
            self.ola[offset * 2 + 1] += right * weight;
            self.ola_window[offset] += weight;
        }
        self.last_synth_start = self.synth_pos;
        self.synth_pos += SYNTH_HOP as i64;
        self.analysis_nominal += SYNTH_HOP as f64 / self.ratio;
    }

    fn stretched_frame(&self, frame: i64) -> (f32, f32) {
        let offset = frame - self.ola_base;
        if offset < 0 {
            return (0.0, 0.0);
        }
        let index = offset as usize;
        let sum = self.ola_window.get(index).copied().unwrap_or(0.0);
        if sum <= 0.001 {
            return (0.0, 0.0);
        }
        (
            self.ola.get(index * 2).copied().unwrap_or(0.0) / sum,
            self.ola.get(index * 2 + 1).copied().unwrap_or(0.0) / sum,
        )
    }

    /// Gera tudo que a entrada guardada permite e reamostra
    /// para a fila de saída.
    fn generate(&mut self) {
        while self.analysis_nominal.round() as i64 + SEARCH + WINDOW as i64 <= self.input_total {
            self.place_frame();
        }
        // Reamostrador linear pelo fator: duração volta ao
        // original, pitch fica deslocado.
        loop {
            let pos = self.resample_pos;
            let frame = pos.floor() as i64;
            if frame + 1 >= self.last_synth_start {
                break;
            }
            let frac = (pos - frame as f64) as f32;
            let (l0, r0) = self.stretched_frame(frame);
            let (l1, r1) = self.stretched_frame(frame + 1);
            self.output.push_back(l0 + (l1 - l0) * frac);
            self.output.push_back(r0 + (r1 - r0) * frac);
            self.resample_pos += self.ratio;
        }
        // Poda o que não volta a ser lido, para o fluxo
        // longo não acumular memória.
        let keep_from = (self.analysis_nominal.round() as i64 - SEARCH - WINDOW as i64).max(0);
        while self.input_base < keep_from && self.input.len() >= 2 {
            self.input.pop_front();
            self.input.pop_front();
            self.input_base += 1;
        }
        let ola_keep = (self.resample_pos.floor() as i64 - 2).max(0);
        while self.ola_base < ola_keep && self.ola.len() >= 2 {
            self.ola.pop_front();
            self.ola.pop_front();
            self.ola_window.pop_front();
            self.ola_base += 1;
        }
    }

    /// Bloco estéreo intercalado entra, bloco do mesmo
    /// tamanho sai. Em 0 é cópia exata.
    pub fn process_stereo(&mut self, input: &[f32]) -> Vec<f32> {
        if (self.ratio - 1.0).abs() <= f64::EPSILON {
            return input.to_vec();
        }
        self.input.extend(input.iter().copied());
        self.input_total += (input.len() / 2) as i64;
        self.generate();
        let mut out = Vec::with_capacity(input.len());
        for _ in 0..input.len() {
            out.push(self.output.pop_front().unwrap_or(0.0));
        }
        out
    }

    /// Fora de fluxo, para a mistura: mesmo comprimento da
    /// entrada, atraso compensado, sem tocar no arquivo de
    /// origem. Em 0 devolve cópia exata.
    pub fn process_stereo_exact(
        input: &[f32],
        sample_rate: u32,
        semitones: f32,
        cents: i32,
    ) -> Vec<f32> {
        if pitch_is_off(semitones, cents) {
            return input.to_vec();
        }
        let mut shifter = PitchShifter::new(semitones, cents, sample_rate);
        let mut collected = shifter.process_stereo(input);
        // Drena o atraso com silêncio para o fim da faixa
        // não perder os últimos quadros deslocados.
        let flush = vec![0.0f32; (PITCH_LATENCY_SAMPLES + WINDOW) * 2];
        collected.extend(shifter.process_stereo(&flush));
        let start = PITCH_LATENCY_SAMPLES * 2;
        let mut out = collected[start..].to_vec();
        out.truncate(input.len());
        out.resize(input.len(), 0.0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_stereo(freq: f32, seconds: f32, rate: u32) -> Vec<f32> {
        let frames = (seconds * rate as f32) as usize;
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let value =
                (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin() * 0.5;
            out.push(value);
            out.push(value);
        }
        out
    }

    /// Frequência dominante por varredura de Goertzel no
    /// canal esquerdo, pulando as bordas do processamento.
    fn dominant_freq(stereo: &[f32], rate: u32) -> f32 {
        let mono: Vec<f32> = stereo.iter().step_by(2).copied().collect();
        let skip = rate as usize / 4;
        let slice = &mono[skip.min(mono.len())..mono.len().saturating_sub(skip)];
        let mut best_freq = 0.0f32;
        let mut best_power = f32::NEG_INFINITY;
        let mut freq = 100.0f32;
        while freq <= 600.0 {
            let omega = std::f32::consts::TAU * freq / rate as f32;
            let coeff = 2.0 * omega.cos();
            let (mut s1, mut s2) = (0.0f32, 0.0f32);
            for sample in slice {
                let s0 = sample + coeff * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
            if power > best_power {
                best_power = power;
                best_freq = freq;
            }
            freq += 0.5;
        }
        best_freq
    }

    #[test]
    fn limites_e_direcao_do_deslocamento() {
        assert_eq!(clamp_pitch_semitones(3.0), 2.0);
        assert_eq!(clamp_pitch_semitones(-3.0), -2.0);
        assert_eq!(clamp_pitch_semitones(0.7), 0.5);
        assert_eq!(clamp_pitch_semitones(f32::NAN), 0.0);
        assert_eq!(clamp_pitch_cents(80), 50);
        assert_eq!(clamp_pitch_cents(-80), -50);
        // Meio tom abaixo tocado, ouvir no padrão: +1.
        assert!((pitch_ratio(1.0, 0) - 1.0594631).abs() < 0.0001);
        assert!((pitch_ratio(-1.0, 0) - 0.9438743).abs() < 0.0001);
        assert!((pitch_ratio(0.5, 50) - pitch_ratio(1.0, 0)).abs() < 1e-9);
        assert!(pitch_is_off(0.0, 0));
        assert!(!pitch_is_off(0.0, 10));
        assert_eq!(pitch_latency_ms(44_100), 46);
    }

    #[test]
    fn zero_e_copia_exata_sem_atraso() {
        let input = sine_stereo(220.0, 0.5, 44_100);
        let out = PitchShifter::process_stereo_exact(&input, 44_100, 0.0, 0);
        assert_eq!(out, input);
        let mut shifter = PitchShifter::new(0.0, 0, 44_100);
        assert_eq!(shifter.latency_samples(), 0);
        assert_eq!(shifter.process_stereo(&input), input);
    }

    #[test]
    fn um_semitom_acima_e_abaixo_na_frequencia() {
        let rate = 44_100;
        let input = sine_stereo(220.0, 1.5, rate);
        let up = PitchShifter::process_stereo_exact(&input, rate, 1.0, 0);
        assert_eq!(up.len(), input.len(), "comprimento exato na mistura");
        let freq_up = dominant_freq(&up, rate);
        assert!(
            (freq_up - 233.08).abs() < 3.0,
            "+1 semitom de 220 Hz deu {freq_up} Hz, esperado perto de 233,08"
        );
        let down = PitchShifter::process_stereo_exact(&input, rate, -1.0, 0);
        assert_eq!(down.len(), input.len());
        let freq_down = dominant_freq(&down, rate);
        assert!(
            (freq_down - 207.65).abs() < 3.0,
            "-1 semitom de 220 Hz deu {freq_down} Hz, esperado perto de 207,65"
        );
        // Meio tom mais ajuste fino de 50 cents é o mesmo +1.
        let half = PitchShifter::process_stereo_exact(&input, rate, 0.5, 50);
        let freq_half = dominant_freq(&half, rate);
        assert!(
            (freq_half - 233.08).abs() < 3.0,
            "+0,5 semitom e +50 cents deu {freq_half} Hz"
        );
        // Extremos da faixa também deslocam de verdade.
        let two = PitchShifter::process_stereo_exact(&input, rate, 2.0, 0);
        let freq_two = dominant_freq(&two, rate);
        assert!(
            (freq_two - 246.94).abs() < 4.0,
            "+2 semitons de 220 Hz deu {freq_two} Hz, esperado perto de 246,94"
        );
    }

    #[test]
    fn fluxo_em_blocos_mantem_tamanho_e_frequencia() {
        let rate = 44_100;
        let input = sine_stereo(220.0, 1.5, rate);
        let mut shifter = PitchShifter::new(1.0, 0, rate);
        assert_eq!(shifter.latency_samples(), PITCH_LATENCY_SAMPLES);
        let mut out = Vec::new();
        for chunk in input.chunks(960) {
            let processed = shifter.process_stereo(chunk);
            assert_eq!(processed.len(), chunk.len());
            out.extend(processed);
        }
        assert_eq!(out.len(), input.len());
        // O começo é o silêncio do atraso nomeado.
        assert!(out[..1000].iter().all(|v| *v == 0.0));
        let freq = dominant_freq(&out, rate);
        assert!(
            (freq - 233.08).abs() < 3.0,
            "fluxo +1 semitom deu {freq} Hz"
        );
    }
}
