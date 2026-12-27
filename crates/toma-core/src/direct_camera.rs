//! Câmera direta do celular pela rede local, sem a Câmera
//! Virtual do Windows, sem conta e sem nuvem.
//!
//! Protocolo TOMA-CAM, TCP na rede local, pareamento por
//! código de 6 dígitos mostrado na tela do Toma e lido por QR
//! ou digitado no companheiro do celular, quadros um a um com
//! número de sequência, mesmo pareamento nas duas versões.
//!
//! TOMA-CAM/1 é a reserva: quadros JPEG, qualquer celular
//! codifica sem codec de vídeo e o Toma decodifica com a
//! crate image. No teste real de 2026-12-26 o JPEG caiu para
//! 640x360 a 0 fps na mesma rede em que a Câmera Virtual do
//! Windows ia bem: JPEG de cena real pede 6 a 17 Mbps, banda
//! que o Wi-Fi do celular não sustentou. TOMA-CAM/2 é o
//! caminho principal: H.264 Annex B, uma access unit por
//! quadro, 30 fps, bitrate adaptativo de 8 Mbps a 1 Mbps
//! pedido pelo receptor com `RATE n`, ou bitrate fixo
//! escolhido no celular, em que o receptor não manda
//! `RATE` nenhum, decodificado pelo ffmpeg que já
//! acompanha o Toma.
//!
//! Este módulo é só o protocolo testável: código, carga do QR,
//! apresentação, cabeçalho de quadro e contagem de únicos,
//! duplicados e descartados. Rede e decodificação ficam no app.

/// Porta padrão da câmera direta na rede local.
pub const DIRECT_CAMERA_PORT: u16 = 47821;
/// Teto de um quadro. JPEG 1080p com qualidade alta e access
/// unit H.264 com IDR a 8 Mbps ficam bem abaixo disso; acima
/// é quadro quebrado ou abuso, descarta a conexão em vez de
/// alocar sem limite.
pub const DIRECT_CAMERA_MAX_FRAME: usize = 2 * 1024 * 1024;
/// Cabeçalho de quadro, 24 bytes big-endian: sequência u64,
/// instante u64, tamanho u32 e flags u32. Na v1 as flags vão
/// zeradas; na v2 marcam keyframe e config, abaixo.
pub const DIRECT_CAMERA_HEADER: usize = 8 + 8 + 4 + 4;
/// Flag de quadro-chave: access unit com IDR, decodifica
/// sozinha e é onde o fluxo se recupera de perda.
pub const FLAG_KEYFRAME: u32 = 1;
/// Flag de configuração: access unit carrega SPS/PPS. Sozinha,
/// sem keyframe, é só configuração, não é quadro: não conta
/// fps nem único, mas vai para o decodificador.
pub const FLAG_CONFIG: u32 = 2;
/// Flag de controle: a carga é texto de controle, não
/// vídeo. Não conta como quadro, fps nem único.
pub const FLAG_CONTROL: u32 = 4;

/// Código de pareamento de 6 dígitos a partir de entropia de
/// quem chama. Gira a cada sessão de pareamento: código velho
/// não reconecta.
pub fn pairing_code(entropy: u64) -> String {
    format!("{:06}", entropy % 1_000_000)
}

/// Carga do QR mostrado na tela do Toma. O companheiro lê e
/// conecta direto, sem conta e sem passar por servidor nenhum.
pub fn pairing_payload(host: &str, port: u16, code: &str) -> Option<String> {
    if !valid_ipv4(host) || code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!(
        "toma-cam://pair?v=1&host={host}&port={port}&code={code}"
    ))
}

fn valid_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

/// Codec da sessão, escolhido na apresentação. H.264 é o
/// caminho principal, JPEG fica de reserva para celular sem
/// codificador H.264 utilizável.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectCodec {
    Mjpeg,
    H264,
}

/// Modo de bitrate da v2 H.264, escolhido no celular.
/// Adaptativo é a escada do receptor, `RATE n` de 8 Mbps a
/// 1 Mbps conforme o fps entregue. Fixo é o valor que a
/// pessoa escolheu no companheiro: o receptor não manda
/// `RATE` de adaptação, não troca sozinho para adaptativo
/// e só avisa se o fps entregue ficar bem abaixo dos 30
/// pedidos de forma sustentada, sinal de que o fixo pode
/// não caber na rede.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitrateMode {
    #[default]
    Adaptive,
    Fixed { kbps: u32 },
}

/// Faixa aceita do bitrate fixo, kbps. Larga de propósito:
/// quem escolhe é a pessoa no celular, o receptor só
/// recusa valor quebrado ou absurdo para o quadro máximo
/// do protocolo.
pub const BITRATE_FIXED_MIN_KBPS: u32 = 100;
pub const BITRATE_FIXED_MAX_KBPS: u32 = 100_000;

impl BitrateMode {
    pub fn is_fixed(&self) -> bool {
        matches!(self, BitrateMode::Fixed { .. })
    }
    pub fn fixed_kbps(&self) -> Option<u32> {
        match self {
            BitrateMode::Adaptive => None,
            BitrateMode::Fixed { kbps } => Some(*kbps),
        }
    }
    /// Fixo válido ou None: fora da faixa é protocolo
    /// quebrado, não vira adaptativo em silêncio.
    pub fn fixed(kbps: u32) -> Option<Self> {
        (BITRATE_FIXED_MIN_KBPS..=BITRATE_FIXED_MAX_KBPS)
            .contains(&kbps)
            .then_some(BitrateMode::Fixed { kbps })
    }
}

/// Apresentação do celular ao conectar, uma linha. O nome vai
/// por último e pode ter espaços, é o nome que aparece na
/// fonte, por exemplo o nome do aparelho.
///
/// v1, reserva JPEG:
/// `TOMA-CAM/1 <código> <largura> <altura> <fps_milli> MJPEG <nome>`
/// Largura e altura são as do JPEG, já em pé.
///
/// v2, principal H.264:
/// `TOMA-CAM/2 <código> <displayW> <displayH> 30000 H264 <rotation> <nome>`
/// Largura e altura são as de exibição, já com a rotação
/// aplicada: é o tamanho do quadro que o Toma publica.
/// `rotation` é o giro horário, 0, 90, 180 ou 270 graus, que
/// o receptor aplica no quadro codificado para ele ficar em
/// pé. Celular deitado codificando 1280x720 para exibir em pé
/// manda display 720x1280 e rotation 90 ou 270, conforme o
/// lado. A linha pode trazer `bitrateMode=adaptive` ou
/// `bitrateMode=fixed` com `bitrateKbps=N`, em qualquer
/// posição depois da versão; sem os campos vale
/// adaptativo, como nos companheiros antigos. A resposta
/// é `OK TOMA-CAM/2 RATE n`, com o nível inicial da
/// escada, no adaptativo, e só `OK TOMA-CAM/2` no fixo,
/// sem `RATE` para não atropelar a escolha do celular.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectHello {
    pub code: String,
    pub width: u32,
    pub height: u32,
    pub fps_milli: u32,
    pub codec: DirectCodec,
    /// Giro horário a aplicar, só na v2; na v1 é sempre 0.
    pub rotation: u16,
    /// Modo de bitrate da v2; na v1 e sem os campos na
    /// apresentação é sempre adaptativo.
    pub bitrate_mode: BitrateMode,
    pub name: String,
}

pub fn parse_hello(line: &str) -> Option<DirectHello> {
    let line = line.trim_end();
    let version = line.split(' ').next()?;
    // Campos de bitrate da v2 saem da linha antes do resto:
    // valem em qualquer posição depois da versão, antes ou
    // depois do nome, e o nome fica sem eles. Campo
    // repetido ou valor inválido é apresentação quebrada.
    let mut bitrate_mode = BitrateMode::Adaptive;
    let cleaned;
    let line = if version == "TOMA-CAM/2" {
        let mut mode_token: Option<&str> = None;
        let mut kbps_token: Option<&str> = None;
        let mut kept: Vec<&str> = Vec::new();
        for token in line.split(' ') {
            if let Some(value) = token.strip_prefix("bitrateMode=") {
                if mode_token.replace(value).is_some() {
                    return None;
                }
            } else if let Some(value) = token.strip_prefix("bitrateKbps=") {
                if kbps_token.replace(value).is_some() {
                    return None;
                }
            } else if !token.is_empty() {
                kept.push(token);
            }
        }
        bitrate_mode = match mode_token {
            None | Some("adaptive") => BitrateMode::Adaptive,
            Some("fixed") => BitrateMode::fixed(kbps_token?.parse().ok()?)?,
            Some(_) => return None,
        };
        cleaned = kept.join(" ");
        cleaned.as_str()
    } else {
        line
    };
    // A v2 tem um campo a mais, a rotação, antes do nome.
    let mut parts = line.splitn(if version == "TOMA-CAM/2" { 8 } else { 7 }, ' ');
    let codec = match parts.next()? {
        "TOMA-CAM/1" => DirectCodec::Mjpeg,
        "TOMA-CAM/2" => DirectCodec::H264,
        _ => return None,
    };
    let code = parts.next()?.to_string();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let width: u32 = parts.next()?.parse().ok()?;
    let height: u32 = parts.next()?.parse().ok()?;
    let fps_milli: u32 = parts.next()?.parse().ok()?;
    let rotation = match codec {
        DirectCodec::Mjpeg => {
            if parts.next()? != "MJPEG" {
                return None;
            }
            0
        }
        DirectCodec::H264 => {
            if parts.next()? != "H264" {
                return None;
            }
            match parts.next()?.parse::<u16>().ok()? {
                rotation @ (0 | 90 | 180 | 270) => rotation,
                _ => return None,
            }
        }
    };
    let name = parts.next().unwrap_or("Celular").trim().to_string();
    if !(160..=3840).contains(&width)
        || !(120..=2160).contains(&height)
        || !(1_000..=120_000).contains(&fps_milli)
        || name.is_empty()
        || name.len() > 64
    {
        return None;
    }
    Some(DirectHello {
        code,
        width,
        height,
        fps_milli,
        codec,
        rotation,
        bitrate_mode,
        name,
    })
}

pub fn hello_line(code: &str, width: u32, height: u32, fps_milli: u32, name: &str) -> String {
    format!("TOMA-CAM/1 {code} {width} {height} {fps_milli} MJPEG {name}\n")
}

pub fn hello_line_v2(
    code: &str,
    display_width: u32,
    display_height: u32,
    fps_milli: u32,
    rotation: u16,
    name: &str,
) -> String {
    format!(
        "TOMA-CAM/2 {code} {display_width} {display_height} {fps_milli} H264 {rotation} {name}\n"
    )
}

/// Apresentação v2 com o modo de bitrate escolhido no
/// celular, campos antes do nome.
pub fn hello_line_v2_bitrate(
    code: &str,
    display_width: u32,
    display_height: u32,
    fps_milli: u32,
    rotation: u16,
    bitrate_mode: BitrateMode,
    name: &str,
) -> String {
    match bitrate_mode {
        BitrateMode::Adaptive => format!(
            "TOMA-CAM/2 {code} {display_width} {display_height} {fps_milli} H264 {rotation} bitrateMode=adaptive {name}\n"
        ),
        BitrateMode::Fixed { kbps } => format!(
            "TOMA-CAM/2 {code} {display_width} {display_height} {fps_milli} H264 {rotation} bitrateMode=fixed bitrateKbps={kbps} {name}\n"
        ),
    }
}

/// Cabeçalho de um quadro, 24 bytes big-endian: sequência
/// crescente do celular, instante de captura em
/// microssegundos no relógio do celular, tamanho da carga e
/// flags. A sequência separa quadro único de duplicado e
/// conta o buraco dos descartados, igual à câmera do
/// Windows. Na v1 a carga é um JPEG e as flags vão zeradas;
/// na v2 a carga é uma access unit H.264 Annex B e as flags
/// marcam keyframe e config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectFrameHeader {
    pub seq: u64,
    pub timestamp_us: u64,
    pub len: u32,
    pub flags: u32,
}

impl DirectFrameHeader {
    pub fn is_keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
    }
    /// Só configuração, SPS/PPS sem quadro: vai para o
    /// decodificador, não conta como quadro entregue.
    pub fn is_config_only(&self) -> bool {
        self.flags & FLAG_CONFIG != 0 && !self.is_keyframe() && !self.is_control()
    }
    pub fn is_control(&self) -> bool {
        self.flags & FLAG_CONTROL != 0
    }
}

pub fn encode_header(header: DirectFrameHeader) -> [u8; DIRECT_CAMERA_HEADER] {
    let mut out = [0u8; DIRECT_CAMERA_HEADER];
    out[0..8].copy_from_slice(&header.seq.to_be_bytes());
    out[8..16].copy_from_slice(&header.timestamp_us.to_be_bytes());
    out[16..20].copy_from_slice(&header.len.to_be_bytes());
    out[20..24].copy_from_slice(&header.flags.to_be_bytes());
    out
}

pub fn decode_header(bytes: &[u8]) -> Option<DirectFrameHeader> {
    if bytes.len() < DIRECT_CAMERA_HEADER {
        return None;
    }
    let seq = u64::from_be_bytes(bytes[0..8].try_into().ok()?);
    let timestamp_us = u64::from_be_bytes(bytes[8..16].try_into().ok()?);
    let len = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let flags = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if len == 0 || len as usize > DIRECT_CAMERA_MAX_FRAME {
        return None;
    }
    Some(DirectFrameHeader {
        seq,
        timestamp_us,
        len,
        flags,
    })
}

/// Contagem honesta da recepção: únicos de verdade,
/// duplicados que chegaram repetidos e descartados pelo
/// buraco de sequência, rede ou celular atrasado.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DirectStats {
    pub unique: u64,
    pub duplicated: u64,
    pub dropped: u64,
    /// Quadro que chegou mas foi substituído por um mais novo
    /// antes de decodificar: nunca mostrar imagem velha.
    pub stale_dropped: u64,
    last_seq: Option<u64>,
}

impl DirectStats {
    /// Registra um quadro e diz se ele é novo. Quadro repetido
    /// ou atrasado não entra na prévia nem na gravação.
    pub fn observe(&mut self, seq: u64) -> bool {
        match self.last_seq {
            None => {
                self.last_seq = Some(seq);
                self.unique += 1;
                true
            }
            Some(last) if seq == last + 1 => {
                self.last_seq = Some(seq);
                self.unique += 1;
                true
            }
            Some(last) if seq > last + 1 => {
                self.dropped += seq - last - 1;
                self.last_seq = Some(seq);
                self.unique += 1;
                true
            }
            Some(_) => {
                self.duplicated += 1;
                false
            }
        }
    }

    /// Access unit só de configuração da v2: ocupa sequência,
    /// então a contagem acompanha para o quadro seguinte não
    /// parecer buraco, mas não é quadro único nem entregue.
    /// Devolve se é nova, duplicada não vai ao decodificador.
    pub fn observe_nonframe(&mut self, seq: u64) -> bool {
        match self.last_seq {
            Some(last) if seq <= last => {
                self.duplicated += 1;
                false
            }
            Some(last) => {
                self.dropped += seq - last - 1;
                self.last_seq = Some(seq);
                true
            }
            None => {
                self.last_seq = Some(seq);
                true
            }
        }
    }

    /// Reconexão do mesmo celular: a sequência pode recomeçar,
    /// a contagem da sessão continua.
    pub fn reset_sequence(&mut self) {
        self.last_seq = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codigo_e_carga_do_qr() {
        assert_eq!(pairing_code(1_234_567), "234567");
        assert_eq!(pairing_code(42), "000042");
        assert_eq!(
            pairing_payload("192.168.0.10", DIRECT_CAMERA_PORT, "234567").unwrap(),
            "toma-cam://pair?v=1&host=192.168.0.10&port=47821&code=234567"
        );
        assert!(pairing_payload("999.1.1.1", 47821, "234567").is_none());
        assert!(pairing_payload("192.168.0.10", 47821, "12345").is_none());
    }

    #[test]
    fn apresentacao_valida_e_invalida() {
        let hello = parse_hello("TOMA-CAM/1 234567 1280 720 30000 MJPEG Galaxy S25+\n")
            .expect("apresentação válida");
        assert_eq!(hello.name, "Galaxy S25+");
        assert_eq!(hello.width, 1280);
        assert_eq!(
            hello_line("234567", 1280, 720, 30000, "Galaxy S25+"),
            "TOMA-CAM/1 234567 1280 720 30000 MJPEG Galaxy S25+\n"
        );
        assert!(parse_hello("TOMA-CAM/2 234567 1280 720 30000 MJPEG X").is_none());
        assert!(parse_hello("TOMA-CAM/1 23456 1280 720 30000 MJPEG X").is_none());
        assert!(parse_hello("TOMA-CAM/1 234567 1280 720 30000 H264 X").is_none());
        assert!(parse_hello("TOMA-CAM/1 234567 99999 720 30000 MJPEG X").is_none());
    }

    #[test]
    fn cabecalho_e_contagem_de_quadros() {
        let header = DirectFrameHeader {
            seq: 7,
            timestamp_us: 1_000_000,
            len: 1234,
            flags: 0,
        };
        assert_eq!(decode_header(&encode_header(header)), Some(header));
        assert!(decode_header(&encode_header(DirectFrameHeader { len: 0, ..header })).is_none());

        let mut stats = DirectStats::default();
        assert!(stats.observe(10));
        assert!(stats.observe(11));
        assert!(!stats.observe(11), "duplicado não entra");
        assert!(stats.observe(14), "buraco conta descartado");
        assert_eq!(stats.unique, 3);
        assert_eq!(stats.duplicated, 1);
        assert_eq!(stats.dropped, 2);
        stats.reset_sequence();
        assert!(stats.observe(1), "reconexão recomeça a sequência");
    }
}

/// Níveis de taxa adaptativa, escada de banda decrescente.
/// JPEG de cena real a 720p qualidade 55 fica na casa de
/// 50 a 90 KB: 24 fps pede 10 a 17 Mbps e 15 fps pede 6 a
/// 11 Mbps, bem mais que os poucos Mbps do H.264 da Câmera
/// Virtual do Windows na mesma rede. Por isso a escada
/// desce em fps e tamanho juntos, e o controlador abaixo
/// assenta no maior nível que a rede sustenta de verdade.
///
/// Correção do teste real em 2026-12-26, imagem aparecendo
/// mas rede fraca e ruim com a câmera do Windows boa na
/// mesma rede: o controlador antigo descia com uma única
/// janela abaixo de 55 por cento, incluindo a janela de
/// partida e a de transição de nível, e só subia com 8
/// janelas seguidas acima de 90 por cento do fps pedido.
/// Como o ritmo do celular e a borda da janela de 1 s
/// comem alguns quadros sempre, 90 por cento por 8 s era
/// quase inalcançável: catraca que só desce. Agora descer
/// exige perda provada em 2 janelas seguidas, subir exige
/// 2 janelas boas, a partida e a transição têm carência,
/// e a janela é normalizada pela duração real medida.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLevel { pub width: u32, pub height: u32, pub fps: u32, pub quality: u32 }
pub const RATE_LEVELS: [RateLevel; 5] = [
    RateLevel { width: 1280, height: 720, fps: 24, quality: 55 },
    RateLevel { width: 1280, height: 720, fps: 15, quality: 50 },
    RateLevel { width: 854, height: 480, fps: 15, quality: 55 },
    RateLevel { width: 854, height: 480, fps: 12, quality: 45 },
    RateLevel { width: 640, height: 360, fps: 10, quality: 45 },
];
pub const RATE_START_LEVEL: usize = 1;

/// Núcleo comum dos controladores de taxa, testável sem
/// rede. Janela de cerca de 1 segundo normalizada pela
/// duração real: entregue abaixo de 70 por cento do pedido
/// em 2 janelas seguidas desce um nível, perda provada;
/// entregue 85 por cento ou mais em 2 janelas seguidas sobe
/// um nível. Entre os dois, fica onde está, sem oscilar. As
/// 2 primeiras janelas da sessão e a primeira depois de
/// cada troca não derrubam o nível, são partida e
/// transição, mas contam para subir, então rede boa chega
/// ao topo rápido. Depois de descer por perda provada, não
/// volta ao nível que falhou por 10 janelas: sem isso a
/// fronteira oscila, nível baixo entrega tudo, sobe, nível
/// alto perde, desce, a cada poucos segundos, provado na
/// rede simulada de 4 Mbps.
#[derive(Clone, Debug)]
struct WindowController {
    level: usize,
    max_level: usize,
    good_windows: u32,
    bad_windows: u32,
    grace_windows: u32,
    blocked_up_windows: u32,
}

impl WindowController {
    fn new(start_level: usize, max_level: usize) -> Self {
        Self {
            level: start_level,
            max_level,
            good_windows: 0,
            bad_windows: 0,
            grace_windows: 2,
            blocked_up_windows: 0,
        }
    }

    /// Zera as contagens sem mexer no nível, com carência
    /// de transição: troca de modo de bitrate no meio da
    /// sessão não derruba nem sobe a escada pela janela
    /// mista dos dois modos.
    fn reset_counters(&mut self, grace_windows: u32) {
        self.good_windows = 0;
        self.bad_windows = 0;
        self.grace_windows = grace_windows;
        self.blocked_up_windows = 0;
    }

    /// Devolve o nível novo quando muda, para mandar
    /// `RATE n`. `expected_fps` é o fps pedido no nível
    /// atual e `window_ms` a duração real da janela medida.
    fn observe_window(
        &mut self,
        frames: u32,
        window_ms: u32,
        expected_fps: u32,
    ) -> Option<usize> {
        if window_ms == 0 || expected_fps == 0 {
            return None;
        }
        // Entregue em milésimos do pedido, sem ponto
        // flutuante: fps real contra fps pedido.
        let delivered_milli = frames as u64 * 1_000_000 / window_ms as u64;
        let expected_milli = expected_fps as u64 * 1000;
        let ratio_milli = delivered_milli * 1000 / expected_milli;
        let grace = self.grace_windows > 0;
        if grace {
            self.grace_windows -= 1;
        }
        let blocked_up = self.blocked_up_windows > 0;
        if blocked_up {
            self.blocked_up_windows -= 1;
        }
        if ratio_milli >= 850 {
            self.bad_windows = 0;
            if blocked_up {
                self.good_windows = 0;
                return None;
            }
            self.good_windows += 1;
            if self.good_windows >= 2 && self.level > 0 {
                self.level -= 1;
                self.good_windows = 0;
                self.grace_windows = 1;
                return Some(self.level);
            }
            return None;
        }
        if ratio_milli < 700 {
            self.good_windows = 0;
            if grace {
                return None;
            }
            self.bad_windows += 1;
            if self.bad_windows >= 2 && self.level < self.max_level {
                self.level += 1;
                self.bad_windows = 0;
                self.grace_windows = 1;
                self.blocked_up_windows = 10;
                return Some(self.level);
            }
            return None;
        }
        // Zona morta entre 70 e 85 por cento: assenta aqui.
        self.good_windows = 0;
        self.bad_windows = 0;
        None
    }
}

/// Controlador de taxa da reserva JPEG, v1: o pedido de
/// cada nível é o fps da escada RATE_LEVELS.
#[derive(Clone, Debug)]
pub struct AdaptiveRate {
    inner: WindowController,
}
impl Default for AdaptiveRate {
    fn default() -> Self {
        Self::new()
    }
}
impl AdaptiveRate {
    pub fn new() -> Self {
        Self {
            inner: WindowController::new(RATE_START_LEVEL, RATE_LEVELS.len() - 1),
        }
    }
    pub fn level(&self) -> usize {
        self.inner.level
    }
    pub fn current(&self) -> RateLevel {
        RATE_LEVELS[self.inner.level]
    }
    /// Rede fraca de verdade: caiu para 480p a 12 fps ou
    /// menos. 480p a 15 fps entregando tudo não é fraqueza.
    pub fn weak(&self) -> bool {
        self.inner.level >= 3
    }
    pub fn observe_window(&mut self, frames: u32, window_ms: u32) -> Option<usize> {
        let expected = self.current().fps;
        self.inner.observe_window(frames, window_ms, expected)
    }
}

/// Escada de bitrate da v2 H.264, em kbps. O celular mantém
/// 30 fps e o tamanho codificado; o que desce é o bitrate
/// do codificador, de 8 Mbps, qualidade alta em 720p e boa
/// em 1080p, até 1 Mbps, que qualquer Wi-Fi fraco sustenta
/// com imagem mole mas movimento inteiro. É a diferença
/// para o JPEG: lá descer banda custava fps e tamanho.
pub const H264_RATE_KBPS: [u32; 5] = [8000, 5000, 3000, 1800, 1000];
/// Começa em 5 Mbps e sobe ao topo com 2 janelas boas, sem
/// despejar 8 Mbps numa rede ainda não provada.
pub const H264_RATE_START_LEVEL: usize = 1;
/// Fps que a v2 pede sempre, o da apresentação.
pub const H264_TARGET_FPS: u32 = 30;

/// Controlador de taxa da v2: mede o fps entregue contra os
/// 30 pedidos. No adaptativo, se o bitrate do nível não
/// cabe na rede, o TCP segura o celular e o fps entregue
/// cai; perda provada em 2 janelas desce o bitrate, 2
/// janelas boas sobem, com a mesma carência e trava
/// anti-oscilação da v1. No fixo não há adaptação: a
/// janela nunca devolve nível novo, então o receptor nunca
/// manda `RATE`, e o que a janela alimenta é só o aviso
/// honesto de que o fixo pode não caber na rede, fps bem
/// abaixo de 30, menos de 70 por cento, em 3 janelas
/// seguidas depois da carência de partida ou de troca. O
/// aviso sai com janela boa de 85 por cento ou mais e
/// nunca troca o modo sozinho.
#[derive(Clone, Debug)]
pub struct H264AdaptiveRate {
    inner: WindowController,
    mode: BitrateMode,
    fixed_low_windows: u32,
    fixed_grace_windows: u32,
    fixed_warning: bool,
}
impl Default for H264AdaptiveRate {
    fn default() -> Self {
        Self::new()
    }
}
impl H264AdaptiveRate {
    pub fn new() -> Self {
        Self::with_mode(BitrateMode::Adaptive)
    }
    pub fn with_mode(mode: BitrateMode) -> Self {
        Self {
            inner: WindowController::new(H264_RATE_START_LEVEL, H264_RATE_KBPS.len() - 1),
            mode,
            fixed_low_windows: 0,
            fixed_grace_windows: 2,
            fixed_warning: false,
        }
    }
    pub fn mode(&self) -> BitrateMode {
        self.mode
    }
    /// Troca de modo no meio da transmissão, sem reparear.
    /// O nível da escada fica guardado para a volta ao
    /// adaptativo, as contagens zeram com carência de
    /// transição e o aviso do fixo recomeça do zero.
    pub fn set_mode(&mut self, mode: BitrateMode) {
        self.mode = mode;
        self.inner.reset_counters(2);
        self.fixed_low_windows = 0;
        self.fixed_grace_windows = 2;
        self.fixed_warning = false;
    }
    pub fn level(&self) -> usize {
        self.inner.level
    }
    /// Bitrate que vale agora: o fixo escolhido no celular
    /// ou o do nível atual da escada adaptativa.
    pub fn bitrate_kbps(&self) -> u32 {
        match self.mode {
            BitrateMode::Fixed { kbps } => kbps,
            BitrateMode::Adaptive => H264_RATE_KBPS[self.inner.level],
        }
    }
    /// Rede fraca no adaptativo: 1,8 Mbps ou menos, nível 3
    /// em diante. No fixo a taxa não é reduzida, então rede
    /// fraca aqui é falsa e quem avisa é o aviso do fixo.
    pub fn weak(&self) -> bool {
        !self.mode.is_fixed() && self.inner.level >= 3
    }
    /// Aviso de que o bitrate fixo pode não caber na rede:
    /// fps entregue bem abaixo de 30 de forma sustentada em
    /// modo fixo. No adaptativo é sempre falso.
    pub fn fixed_warning(&self) -> bool {
        self.mode.is_fixed() && self.fixed_warning
    }
    /// Devolve o nível novo para mandar `RATE n`, só no
    /// adaptativo. No fixo devolve sempre None, é a decisão
    /// de não adaptar, e só atualiza o aviso.
    pub fn observe_window(&mut self, frames: u32, window_ms: u32) -> Option<usize> {
        if self.mode.is_fixed() {
            self.observe_fixed_window(frames, window_ms);
            return None;
        }
        self.inner
            .observe_window(frames, window_ms, H264_TARGET_FPS)
    }
    fn observe_fixed_window(&mut self, frames: u32, window_ms: u32) {
        if window_ms == 0 {
            return;
        }
        if self.fixed_grace_windows > 0 {
            self.fixed_grace_windows -= 1;
            return;
        }
        // Entregue em milésimos dos 30 pedidos, igual ao
        // controlador adaptativo.
        let ratio_milli = frames as u64 * 1_000_000 / window_ms as u64 * 1000
            / (H264_TARGET_FPS as u64 * 1000);
        if ratio_milli < 700 {
            self.fixed_low_windows += 1;
            if self.fixed_low_windows >= 3 {
                self.fixed_warning = true;
            }
        } else if ratio_milli >= 850 {
            self.fixed_low_windows = 0;
            self.fixed_warning = false;
        } else {
            // Zona morta: quebra a sequência baixa, mas o
            // aviso só sai com janela boa de verdade.
            self.fixed_low_windows = 0;
        }
    }
}

/// Controle de fluxo dentro da sessão pareada, sem
/// reparear. O Toma manda a linha `STOP` e o celular libera
/// a câmera e responde um quadro de controle, flags 4, com
/// carga `IDLE`: a sessão fica ociosa, a fonte some da
/// lista e a conexão continua aberta. O Toma manda `START`
/// e o celular reabre a câmera e responde controle com
/// carga `HELLO <displayW> <displayH> <rotation>`, porque
/// tamanho e rotação podem ter mudado com o celular virado,
/// e depois volta a mandar access units. A pessoa também
/// troca o bitrate no celular durante a transmissão e ele
/// avisa pelo mesmo quadro de controle, carga `BITRATE
/// adaptive` ou `BITRATE fixed N`, sem reparear e sem
/// reiniciar o decodificador. Quadro de controle nunca
/// conta como quadro de vídeo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectControl {
    Idle,
    Hello {
        width: u32,
        height: u32,
        rotation: u16,
        /// Modo de bitrate vindo no HELLO de religar, quando
        /// o companheiro manda os campos; sem eles, fica o
        /// modo que já estava na sessão.
        bitrate_mode: Option<BitrateMode>,
    },
    Bitrate(BitrateMode),
}

pub fn parse_control(payload: &[u8]) -> Option<DirectControl> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    if text == "IDLE" {
        return Some(DirectControl::Idle);
    }
    if text == "BITRATE adaptive" {
        return Some(DirectControl::Bitrate(BitrateMode::Adaptive));
    }
    if let Some(kbps) = text.strip_prefix("BITRATE fixed ") {
        let mode = BitrateMode::fixed(kbps.trim().parse().ok()?)?;
        return Some(DirectControl::Bitrate(mode));
    }
    let mut parts = text.split_whitespace();
    if parts.next()? != "HELLO" {
        return None;
    }
    let width: u32 = parts.next()?.parse().ok()?;
    let height: u32 = parts.next()?.parse().ok()?;
    let rotation = match parts.next()?.parse::<u16>().ok()? {
        rotation @ (0 | 90 | 180 | 270) => rotation,
        _ => return None,
    };
    if !(160..=3840).contains(&width) || !(120..=2160).contains(&height) {
        return None;
    }
    // Campos opcionais de bitrate no fim, mesmos do hello:
    // bitrateMode=adaptive|fixed e bitrateKbps=N. Token
    // desconhecido ou repetido é controle quebrado.
    let mut mode_token: Option<&str> = None;
    let mut kbps_token: Option<&str> = None;
    for token in parts {
        if let Some(value) = token.strip_prefix("bitrateMode=") {
            if mode_token.replace(value).is_some() {
                return None;
            }
        } else if let Some(value) = token.strip_prefix("bitrateKbps=") {
            if kbps_token.replace(value).is_some() {
                return None;
            }
        } else {
            return None;
        }
    }
    let bitrate_mode = match mode_token {
        None => None,
        Some("adaptive") => Some(BitrateMode::Adaptive),
        Some("fixed") => Some(BitrateMode::fixed(kbps_token?.parse().ok()?)?),
        Some(_) => return None,
    };
    Some(DirectControl::Hello {
        width,
        height,
        rotation,
        bitrate_mode,
    })
}

pub fn control_idle_payload() -> Vec<u8> {
    b"IDLE".to_vec()
}

pub fn control_hello_payload(width: u32, height: u32, rotation: u16) -> Vec<u8> {
    format!("HELLO {width} {height} {rotation}").into_bytes()
}

pub fn control_bitrate_payload(mode: BitrateMode) -> Vec<u8> {
    match mode {
        BitrateMode::Adaptive => b"BITRATE adaptive".to_vec(),
        BitrateMode::Fixed { kbps } => format!("BITRATE fixed {kbps}").into_bytes(),
    }
}

/// Tipos de NAL de uma access unit Annex B, na ordem. Start
/// code de 3 ou 4 bytes; o byte seguinte traz o tipo nos 5
/// bits baixos. A prevenção de emulação do H.264 garante
/// que 00 00 01 não aparece dentro da carga, então varrer
/// start codes é seguro.
pub fn annexb_nal_types(payload: &[u8]) -> Vec<u8> {
    nal_starts(payload)
        .iter()
        .filter_map(|&start| {
            payload
                .get(start + start_code_len(&payload[start..]))
                .map(|byte| byte & 0x1f)
        })
        .collect()
}

/// Posições dos start codes, incluindo o zero_byte do de
/// 4 bytes, 00 00 00 01, para a access unit separada sair
/// byte a byte igual à que entrou.
fn nal_starts(payload: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= payload.len() {
        if payload[i] == 0 && payload[i + 1] == 0 && payload[i + 2] == 1 {
            starts.push(if i > 0 && payload[i - 1] == 0 { i - 1 } else { i });
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
}

fn start_code_len(nal: &[u8]) -> usize {
    if nal.starts_with(&[0, 0, 0, 1]) {
        4
    } else {
        3
    }
}

/// Flags de uma access unit a partir das NALs dela: IDR,
/// tipo 5, é keyframe; SPS 7 ou PPS 8 é config. Quem manda
/// usa para preencher o cabeçalho, quem recebe confere.
pub fn h264_flags_for_au(payload: &[u8]) -> u32 {
    let mut flags = 0;
    for nal_type in annexb_nal_types(payload) {
        match nal_type {
            5 => flags |= FLAG_KEYFRAME,
            7 | 8 => flags |= FLAG_CONFIG,
            _ => {}
        }
    }
    flags
}

/// Separador de access units de um fluxo Annex B contínuo,
/// para quem codifica em fluxo, como o emissor de prova com
/// ffmpeg, mandar uma access unit por quadro do protocolo.
/// Alimenta com pedaços de qualquer tamanho e devolve as
/// access units completas. Fronteira: AUD, tipo 9, abre
/// access unit nova; slice que começa no primeiro macroblock
/// do quadro, first_mb_in_slice zero, abre quadro novo;
/// depois de uma NAL de vídeo, tipos 1 e 5, qualquer NAL
/// seguinte que não seja fim de sequência ou de fluxo, 10 e
/// 11, pertence à próxima, então SPS e PPS colados no IDR
/// seguinte viajam com ele. Slice de continuação do mesmo
/// quadro, codificador com sliced threads como o x264 de
/// latência zero, fica na mesma access unit: sem isso cada
/// slice virava um quadro falso e o fps triplicava.
#[derive(Default)]
pub struct AnnexBAuSplitter {
    /// Resto ainda sem start code seguinte, uma NAL parcial.
    pending: Vec<u8>,
    current: Vec<u8>,
    current_has_vcl: bool,
}

impl AnnexBAuSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(data);
        let starts = nal_starts(&self.pending);
        let mut done = Vec::new();
        if starts.is_empty() {
            // Sem start code ainda: só guarda um rabo que
            // possa ser começo de start code partido,
            // incluindo o zero_byte do de 4 bytes.
            let keep = self.pending.len().min(3);
            self.pending.drain(..self.pending.len() - keep);
            return done;
        }
        // NALs completas são as que têm start code seguinte;
        // a última fica esperando o resto chegar.
        let complete_end = *starts.last().unwrap();
        let complete: Vec<u8> = self.pending.drain(..complete_end).collect();
        let complete_starts = nal_starts(&complete);
        for (index, &start) in complete_starts.iter().enumerate() {
            let end = complete_starts
                .get(index + 1)
                .copied()
                .unwrap_or(complete.len());
            if let Some(au) = self.push_nal(&complete[start..end]) {
                done.push(au);
            }
        }
        done
    }

    /// Fim do fluxo: entrega o que ficou guardado. Pode ser
    /// mais de uma access unit se a última NAL abria quadro
    /// novo.
    pub fn flush(&mut self) -> Vec<Vec<u8>> {
        let rest = std::mem::take(&mut self.pending);
        let starts = nal_starts(&rest);
        let mut done = Vec::new();
        for (index, &start) in starts.iter().enumerate() {
            let end = starts.get(index + 1).copied().unwrap_or(rest.len());
            if let Some(au) = self.push_nal(&rest[start..end]) {
                done.push(au);
            }
        }
        if !self.current.is_empty() {
            done.push(std::mem::take(&mut self.current));
            self.current_has_vcl = false;
        }
        done
    }

    fn push_nal(&mut self, nal: &[u8]) -> Option<Vec<u8>> {
        let nal_type = nal
            .get(start_code_len(nal))
            .map(|byte| byte & 0x1f)
            .unwrap_or(0);
        let is_vcl = nal_type == 1 || nal_type == 5;
        let boundary = !self.current.is_empty()
            && (nal_type == 9
                || (self.current_has_vcl
                    && nal_type != 10
                    && nal_type != 11
                    && (!is_vcl || first_mb_in_slice(nal) == Some(0))));
        let finished = if boundary {
            self.current_has_vcl = false;
            Some(std::mem::take(&mut self.current))
        } else {
            None
        };
        if is_vcl {
            self.current_has_vcl = true;
        }
        self.current.extend_from_slice(nal);
        finished
    }
}

/// first_mb_in_slice do cabeçalho da slice, primeiro campo
/// Exp-Golomb depois do byte de cabeçalho da NAL. Zero é a
/// primeira slice do quadro; maior que zero é continuação
/// do mesmo quadro. Tira a prevenção de emulação, 00 00 03
/// vira 00 00, antes de ler os bits.
fn first_mb_in_slice(nal: &[u8]) -> Option<u32> {
    let body = nal.get(start_code_len(nal) + 1..)?;
    let mut rbsp = Vec::with_capacity(body.len().min(8));
    let mut zeros = 0;
    for &byte in body.iter().take(8) {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        rbsp.push(byte);
    }
    let mut leading_zeros = 0usize;
    loop {
        let byte = *rbsp.get(leading_zeros / 8)?;
        if byte & (0x80 >> (leading_zeros % 8)) != 0 {
            break;
        }
        leading_zeros += 1;
        if leading_zeros > 31 {
            return None;
        }
    }
    if leading_zeros == 0 {
        return Some(0);
    }
    let mut value = 1u32 << leading_zeros;
    for i in 0..leading_zeros {
        let bit = leading_zeros + 1 + i;
        let byte = *rbsp.get(bit / 8)?;
        if byte & (0x80 >> (bit % 8)) != 0 {
            value |= 1 << (leading_zeros - 1 - i);
        }
    }
    Some(value - 1)
}

/// Filtro do ffmpeg que leva o quadro codificado ao tamanho
/// de exibição da apresentação, sem esticar: gira conforme
/// a rotação, escala mantendo a proporção para caber e
/// completa com tarja se a proporção codificada não for a
/// de exibição. Saída BGRA do tamanho exato, quadro a
/// quadro, para o receptor ler tamanho fixo do pipe.
///
/// transpose do ffmpeg: 1 é 90 graus horário, 2 é 90
/// anti-horário, ou seja 270 horário; 180 é virar nos dois
/// eixos.
pub fn display_filter(width: u32, height: u32, rotation: u16) -> String {
    let turn = match rotation {
        90 => "transpose=1,",
        180 => "hflip,vflip,",
        270 => "transpose=2,",
        _ => "",
    };
    if rotation == 0 {
        // Sem giro o quadro já vem no tamanho de exibição:
        // scale e pad por quadro só queimam CPU do PC.
        return "format=bgra".to_string();
    }
    format!(
        "{turn}scale={width}:{height}:force_original_aspect_ratio=decrease,\
         pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,format=bgra"
    )
}

#[cfg(test)]
mod rate_tests {
    use super::*;

    fn feed(rate: &mut AdaptiveRate, frames: &[u32]) -> Vec<Option<usize>> {
        frames.iter().map(|f| rate.observe_window(*f, 1000)).collect()
    }

    #[test]
    fn partida_ruim_nao_derruba_e_rede_boa_sobe_rapido() {
        // Partida: câmera do celular ainda abrindo.
        let mut rate = AdaptiveRate::new();
        assert_eq!(feed(&mut rate, &[0, 3]), vec![None, None]);
        assert_eq!(rate.level(), 1, "carência de partida segura o nível");
        // Rede boa sustentada: sobe ao topo em 2 janelas.
        assert_eq!(feed(&mut rate, &[14, 15]), vec![None, Some(0)]);
        assert!(!rate.weak());
    }

    #[test]
    fn um_segundo_ruim_isolado_nao_desce() {
        let mut rate = AdaptiveRate::new();
        feed(&mut rate, &[14, 15]); // topo
        assert_eq!(rate.level(), 0);
        // Oscilação de Wi-Fi de 1 s no meio de rede boa.
        assert_eq!(rate.observe_window(4, 1000), None);
        assert_eq!(rate.observe_window(22, 1000), None);
        assert_eq!(rate.level(), 0, "perda não provada, não desce");
    }

    #[test]
    fn perda_provada_desce_e_assenta_sem_oscilar() {
        let mut rate = AdaptiveRate::new();
        feed(&mut rate, &[0, 0]); // carência
        // 720p15 entregando 6 fps de verdade: desce após 2.
        assert_eq!(feed(&mut rate, &[6, 6]), vec![None, Some(2)]);
        assert!(!rate.weak(), "480p15 ainda não é rede fraca");
        // Transição tem carência, depois 480p15 entregando
        // 13 fps fica: zona boa sem subir de volta na hora
        // porque 13 de 15 é 86 por cento, sobe só com 2 boas
        // seguidas e a primeira foi a de transição contando.
        assert_eq!(rate.observe_window(13, 1000), None);
        assert_eq!(rate.observe_window(11, 1000), None, "zona morta assenta");
        assert_eq!(rate.level(), 2);
        // Piora provada desce de novo e aí sim é fraca.
        assert_eq!(feed(&mut rate, &[5, 5]), vec![None, Some(3)]);
        assert!(rate.weak());
        // No fundo não desce além do último.
        feed(&mut rate, &[0, 0, 0, 0, 0]);
        assert_eq!(rate.level(), 4);
        assert_eq!(rate.observe_window(0, 1000), None);
    }

    #[test]
    fn fronteira_nao_oscila() {
        // 480p15 entrega tudo, 720p15 entrega 9: sem trava
        // subia e descia a cada poucos segundos.
        let mut rate = AdaptiveRate::new();
        feed(&mut rate, &[0, 0, 9, 9]);
        assert_eq!(rate.level(), 2);
        for _ in 0..5 {
            assert_eq!(feed(&mut rate, &[15, 15]), vec![None, None]);
            assert_eq!(rate.level(), 2, "não volta ao nível que falhou");
        }
        // Passada a trava, rede que melhorou sobe de novo.
        let mut subida = None;
        for _ in 0..4 { subida = rate.observe_window(15, 1000).or(subida); }
        assert!(subida.is_some() && rate.level() < 2, "voltou a subir");
    }

    #[test]
    fn janela_mais_longa_e_normalizada() {
        // Leitura bloqueada estica a janela para 1,4 s:
        // 20 quadros nela são 14,3 fps, rede boa em 720p15,
        // não os 20 contra 15 que a conta antiga fazia nem
        // queda falsa quando a janela encolhia.
        let mut rate = AdaptiveRate::new();
        assert_eq!(rate.observe_window(20, 1400), None);
        assert_eq!(rate.observe_window(20, 1400), Some(0));
        // Janela curta com poucos quadros não é perda.
        let mut rate = AdaptiveRate::new();
        feed(&mut rate, &[0, 0]);
        assert_eq!(rate.observe_window(4, 500), None, "8 fps reais em 720p15");
        assert_eq!(rate.level(), 1);
    }
}

#[cfg(test)]
mod v2_tests {
    use super::*;

    #[test]
    fn apresentacao_v2_e_reserva_v1() {
        let hello = parse_hello("TOMA-CAM/2 234567 720 1280 30000 H264 90 Galaxy S25+\n")
            .expect("apresentação v2 válida");
        assert_eq!(hello.codec, DirectCodec::H264);
        assert_eq!((hello.width, hello.height, hello.rotation), (720, 1280, 90));
        assert_eq!(hello.name, "Galaxy S25+");
        assert_eq!(
            hello_line_v2("234567", 720, 1280, 30000, 90, "Galaxy S25+"),
            "TOMA-CAM/2 234567 720 1280 30000 H264 90 Galaxy S25+\n"
        );
        for rotation in [0, 90, 180, 270] {
            let line = hello_line_v2("234567", 1280, 720, 30000, rotation, "X");
            assert_eq!(parse_hello(&line).unwrap().rotation, rotation);
        }
        assert!(parse_hello("TOMA-CAM/2 234567 1280 720 30000 H264 45 X").is_none());
        assert!(parse_hello("TOMA-CAM/2 234567 1280 720 30000 MJPEG 0 X").is_none());
        assert!(parse_hello("TOMA-CAM/2 234567 1280 720 30000 H264 X").is_none());
        // Reserva v1 continua entrando, rotação zero.
        let hello = parse_hello("TOMA-CAM/1 234567 1280 720 30000 MJPEG Galaxy S25+\n").unwrap();
        assert_eq!(hello.codec, DirectCodec::Mjpeg);
        assert_eq!(hello.rotation, 0);
    }

    #[test]
    fn cabecalho_v2_flags_e_controle() {
        let header = DirectFrameHeader {
            seq: 9,
            timestamp_us: 300_000,
            len: 40_000,
            flags: FLAG_KEYFRAME | FLAG_CONFIG,
        };
        let bytes = encode_header(header);
        assert_eq!(bytes.len(), 24);
        assert_eq!(&bytes[20..24], &3u32.to_be_bytes(), "flags big-endian no fim");
        assert_eq!(decode_header(&bytes), Some(header));
        assert!(header.is_keyframe() && !header.is_config_only() && !header.is_control());

        let config = DirectFrameHeader { flags: FLAG_CONFIG, ..header };
        assert!(config.is_config_only());
        let control = DirectFrameHeader { flags: FLAG_CONTROL, ..header };
        assert!(control.is_control() && !control.is_config_only());

        assert_eq!(parse_control(&control_idle_payload()), Some(DirectControl::Idle));
        assert_eq!(
            parse_control(&control_hello_payload(720, 1280, 270)),
            Some(DirectControl::Hello { width: 720, height: 1280, rotation: 270, bitrate_mode: None })
        );
        assert_eq!(
            parse_control(b"HELLO 1280 720 0 bitrateMode=fixed bitrateKbps=6000"),
            Some(DirectControl::Hello {
                width: 1280,
                height: 720,
                rotation: 0,
                bitrate_mode: Some(BitrateMode::Fixed { kbps: 6000 }),
            })
        );
        assert!(parse_control(b"HELLO 720 1280 45").is_none());
        assert!(parse_control(b"HELLO 72 1280 0").is_none());
        assert!(parse_control(b"START").is_none());

        // Controle e config ocupam sequência sem contar quadro.
        let mut stats = DirectStats::default();
        assert!(stats.observe_nonframe(1));
        assert!(stats.observe(2));
        assert!(!stats.observe_nonframe(2), "controle duplicado não entra");
        assert!(stats.observe_nonframe(5), "buraco conta descartado");
        assert_eq!((stats.unique, stats.duplicated, stats.dropped), (1, 1, 2));
    }

    #[test]
    fn taxa_h264_sobe_desce_e_nao_oscila() {
        let mut rate = H264AdaptiveRate::new();
        assert_eq!((rate.level(), rate.bitrate_kbps()), (1, 5000));
        assert!(!rate.weak());
        // Partida ruim tem carência, rede boa sobe ao topo.
        assert_eq!(rate.observe_window(0, 1000), None);
        assert_eq!(rate.observe_window(3, 1000), None);
        assert_eq!(rate.level(), 1);
        assert_eq!(rate.observe_window(29, 1000), None);
        assert_eq!(rate.observe_window(30, 1000), Some(0));
        assert_eq!(rate.bitrate_kbps(), 8000);
        // Um segundo ruim isolado não desce.
        assert_eq!(rate.observe_window(10, 1000), None);
        assert_eq!(rate.observe_window(30, 1000), None);
        assert_eq!(rate.level(), 0);
        // Perda provada desce um nível por vez, com carência
        // de transição entre descidas.
        assert_eq!(rate.observe_window(15, 1000), None);
        assert_eq!(rate.observe_window(15, 1000), Some(1));
        assert_eq!(rate.observe_window(15, 1000), None, "transição");
        assert_eq!(rate.observe_window(15, 1000), None);
        assert_eq!(rate.observe_window(15, 1000), Some(2));
        assert_eq!(rate.bitrate_kbps(), 3000);
        assert!(!rate.weak(), "3 Mbps ainda não é rede fraca");
        // Zona morta, 24 de 30, assenta sem subir nem descer.
        for _ in 0..4 {
            assert_eq!(rate.observe_window(24, 1000), None);
        }
        assert_eq!(rate.level(), 2);
        // Piora provada: fraca do nível 3 em diante, fundo no 4.
        rate.observe_window(10, 1000);
        assert_eq!(rate.observe_window(10, 1000), Some(3));
        assert!(rate.weak());
        assert_eq!(rate.bitrate_kbps(), 1800);
        rate.observe_window(10, 1000);
        rate.observe_window(10, 1000);
        assert_eq!(rate.observe_window(10, 1000), Some(4));
        assert_eq!(rate.bitrate_kbps(), 1000);
        for _ in 0..4 {
            assert_eq!(rate.observe_window(0, 1000), None);
        }
        assert_eq!(rate.level(), 4, "não desce além do fundo");
        // Fronteira não oscila: entregar tudo no fundo não
        // volta na hora ao nível que falhou.
        for _ in 0..6 {
            assert_eq!(rate.observe_window(30, 1000), None);
        }
        assert_eq!(rate.level(), 4);
        // Passada a trava, rede que melhorou sobe de novo.
        let mut subida = None;
        for _ in 0..6 {
            subida = rate.observe_window(30, 1000).or(subida);
        }
        assert!(subida.is_some() && rate.level() < 4);
        // Janela normalizada: 42 quadros em 1,4 s são 30 fps.
        let mut rate = H264AdaptiveRate::new();
        assert_eq!(rate.observe_window(42, 1400), None);
        assert_eq!(rate.observe_window(42, 1400), Some(0));
    }

    #[test]
    fn apresentacao_v2_com_bitrate_fixo_e_adaptativo() {
        // Sem os campos, companheiro antigo: adaptativo.
        let hello = parse_hello("TOMA-CAM/2 234567 1280 720 30000 H264 0 Galaxy S25+\n").unwrap();
        assert_eq!(hello.bitrate_mode, BitrateMode::Adaptive);
        // Fixo com os campos antes do nome, nome com espaços.
        let hello = parse_hello(
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=fixed bitrateKbps=12000 Galaxy S25+\n",
        )
        .unwrap();
        assert_eq!(hello.bitrate_mode, BitrateMode::Fixed { kbps: 12000 });
        assert_eq!(hello.name, "Galaxy S25+", "campos não vazam para o nome");
        // Campos depois do nome e em outra ordem também valem.
        let hello = parse_hello(
            "TOMA-CAM/2 234567 720 1280 30000 H264 90 Galaxy S25+ bitrateKbps=8000 bitrateMode=fixed\n",
        )
        .unwrap();
        assert_eq!(hello.bitrate_mode, BitrateMode::Fixed { kbps: 8000 });
        assert_eq!((hello.name.as_str(), hello.rotation), ("Galaxy S25+", 90));
        // Adaptativo explícito, com ou sem kbps junto.
        for line in [
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=adaptive Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=adaptive bitrateKbps=5000 Galaxy S25+",
        ] {
            assert_eq!(parse_hello(line).unwrap().bitrate_mode, BitrateMode::Adaptive);
        }
        // Ida e volta pela linha montada.
        for mode in [BitrateMode::Adaptive, BitrateMode::Fixed { kbps: 15000 }] {
            let line = hello_line_v2_bitrate("234567", 1280, 720, 30000, 0, mode, "Galaxy S25+");
            let hello = parse_hello(&line).unwrap();
            assert_eq!(hello.bitrate_mode, mode);
            assert_eq!(hello.name, "Galaxy S25+");
        }
        // Fixo sem kbps, fora da faixa, modo desconhecido e
        // campo repetido são apresentação quebrada.
        for line in [
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=fixed Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=fixed bitrateKbps=0 Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=fixed bitrateKbps=999999 Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=fixed bitrateKbps=abc Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=turbo Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 bitrateMode=fixed bitrateMode=adaptive bitrateKbps=8000 Galaxy S25+",
        ] {
            assert!(parse_hello(line).is_none(), "{line}");
        }
        // Reserva v1 não tem modo: adaptativo sempre.
        let hello = parse_hello("TOMA-CAM/1 234567 1280 720 30000 MJPEG Galaxy S25+\n").unwrap();
        assert_eq!(hello.bitrate_mode, BitrateMode::Adaptive);
    }

    #[test]
    fn controle_bitrate_troca_sem_reparear() {
        assert_eq!(
            parse_control(b"BITRATE adaptive"),
            Some(DirectControl::Bitrate(BitrateMode::Adaptive))
        );
        assert_eq!(
            parse_control(b"BITRATE fixed 12000"),
            Some(DirectControl::Bitrate(BitrateMode::Fixed { kbps: 12000 }))
        );
        assert_eq!(
            parse_control(&control_bitrate_payload(BitrateMode::Fixed { kbps: 3000 })),
            Some(DirectControl::Bitrate(BitrateMode::Fixed { kbps: 3000 }))
        );
        assert_eq!(
            parse_control(&control_bitrate_payload(BitrateMode::Adaptive)),
            Some(DirectControl::Bitrate(BitrateMode::Adaptive))
        );
        for payload in [
            &b"BITRATE fixed"[..],
            b"BITRATE fixed 0",
            b"BITRATE fixed abc",
            b"BITRATE turbo 8000",
            b"BITRATE",
        ] {
            assert!(parse_control(payload).is_none(), "{payload:?}");
        }
    }

    #[test]
    fn fixo_nao_adapta_e_avisa_se_nao_caber() {
        let mut rate = H264AdaptiveRate::with_mode(BitrateMode::Fixed { kbps: 12000 });
        assert_eq!(rate.bitrate_kbps(), 12000);
        assert!(!rate.weak() && !rate.fixed_warning());
        // Rede ruim sustentada: nunca devolve nível, ou seja
        // o receptor nunca manda RATE, e o nível da escada
        // nem se mexe.
        for _ in 0..10 {
            assert_eq!(rate.observe_window(10, 1000), None, "fixo não adapta");
        }
        assert_eq!(rate.level(), H264_RATE_START_LEVEL);
        assert_eq!(rate.bitrate_kbps(), 12000);
        // Carência de 2 janelas mais 3 baixas: aviso ligado,
        // sem trocar sozinho para adaptativo.
        assert!(rate.fixed_warning());
        assert_eq!(rate.mode(), BitrateMode::Fixed { kbps: 12000 });
        assert!(!rate.weak(), "taxa não foi reduzida, quem avisa é o aviso do fixo");
        // Zona morta, 24 de 30, não apaga o aviso; janela
        // boa de verdade apaga.
        assert_eq!(rate.observe_window(24, 1000), None);
        assert!(rate.fixed_warning());
        assert_eq!(rate.observe_window(29, 1000), None);
        assert!(!rate.fixed_warning());
        // Baixa isolada não avisa: precisa sustentar.
        rate.observe_window(10, 1000);
        rate.observe_window(10, 1000);
        assert!(!rate.fixed_warning(), "2 janelas baixas ainda não é sustentado");
        rate.observe_window(29, 1000);
        rate.observe_window(10, 1000);
        rate.observe_window(10, 1000);
        assert!(!rate.fixed_warning(), "sequência quebrada recomeça");
        rate.observe_window(10, 1000);
        assert!(rate.fixed_warning());
    }

    #[test]
    fn troca_de_modo_no_meio_da_sessao() {
        // Começa adaptativo e sobe ao topo.
        let mut rate = H264AdaptiveRate::new();
        rate.observe_window(30, 1000);
        assert_eq!(rate.observe_window(30, 1000), Some(0));
        assert_eq!(rate.bitrate_kbps(), 8000);
        // Troca para fixo: para de adaptar na hora, aviso
        // recomeça com carência.
        rate.set_mode(BitrateMode::Fixed { kbps: 20000 });
        assert_eq!(rate.bitrate_kbps(), 20000);
        for _ in 0..4 {
            assert_eq!(rate.observe_window(5, 1000), None);
        }
        assert!(!rate.fixed_warning(), "carência da troca mais 2 baixas");
        assert_eq!(rate.observe_window(5, 1000), None);
        assert!(rate.fixed_warning());
        // Volta ao adaptativo: aviso some, escada retoma do
        // nível guardado e volta a mandar RATE quando a
        // rede provar perda.
        rate.set_mode(BitrateMode::Adaptive);
        assert!(!rate.fixed_warning());
        assert_eq!((rate.level(), rate.bitrate_kbps()), (0, 8000));
        assert_eq!(rate.observe_window(10, 1000), None, "carência da troca");
        assert_eq!(rate.observe_window(10, 1000), None, "carência da troca");
        assert_eq!(rate.observe_window(10, 1000), None, "primeira baixa provada");
        assert_eq!(rate.observe_window(10, 1000), Some(1), "adaptativo voltou a adaptar");
        assert_eq!(rate.bitrate_kbps(), 5000);
    }

    fn nal(nal_type: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 1, 0x60 | nal_type];
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn annexb_flags_e_separador_de_access_units() {
        let sps = nal(7, &[1, 2, 3]);
        let pps = nal(8, &[4]);
        let idr = nal(5, &[0x80, 9, 9, 9]);
        let p_frame = nal(1, &[0x80, 7]);
        let mut au_idr = sps.clone();
        au_idr.extend(&pps);
        au_idr.extend(&idr);
        assert_eq!(annexb_nal_types(&au_idr), vec![7, 8, 5]);
        assert_eq!(h264_flags_for_au(&au_idr), FLAG_KEYFRAME | FLAG_CONFIG);
        assert_eq!(h264_flags_for_au(&p_frame), 0);
        let mut config = sps.clone();
        config.extend(&pps);
        assert_eq!(h264_flags_for_au(&config), FLAG_CONFIG);
        // Start code de 3 bytes também conta.
        assert_eq!(annexb_nal_types(&[0, 0, 1, 0x65, 1]), vec![5]);

        // Fluxo contínuo: SPS/PPS colam no IDR, P sozinho,
        // AUD abre a próxima, resto sai no flush.
        let aud = nal(9, &[0xf0]);
        let mut stream = au_idr.clone();
        stream.extend(&p_frame);
        stream.extend(&aud);
        stream.extend(&p_frame);
        let mut splitter = AnnexBAuSplitter::new();
        let mut aus = Vec::new();
        for chunk in stream.chunks(3) {
            aus.extend(splitter.feed(chunk));
        }
        aus.extend(splitter.flush());
        assert_eq!(aus.len(), 3);
        assert_eq!(aus[0], au_idr);
        assert_eq!(aus[1], p_frame);
        let mut third = aud;
        third.extend(&p_frame);
        assert_eq!(aus[2], third);
        // Quadro com várias slices, x264 de latência zero:
        // slice de continuação, first_mb maior que zero,
        // fica na mesma access unit.
        let first_slice = nal(1, &[0x80, 1]);
        let second_slice = nal(1, &[0x40, 2]);
        let third_slice = nal(1, &[0x60, 3]);
        let next_frame = nal(1, &[0x80, 4]);
        let mut sliced = first_slice.clone();
        sliced.extend(&second_slice);
        sliced.extend(&third_slice);
        sliced.extend(&next_frame);
        let mut splitter = AnnexBAuSplitter::new();
        let mut aus = splitter.feed(&sliced);
        aus.extend(splitter.flush());
        assert_eq!(aus.len(), 2, "três slices são um quadro só");
        assert_eq!(aus[1], next_frame);
        // Byte a byte dá o mesmo resultado.
        let mut splitter = AnnexBAuSplitter::new();
        let mut aus = Vec::new();
        for byte in &stream {
            aus.extend(splitter.feed(&[*byte]));
        }
        aus.extend(splitter.flush());
        assert_eq!(aus.len(), 3);
    }

    #[test]
    fn filtro_de_exibicao_gira_sem_esticar() {
        // Sem giro o quadro já vem no tamanho de exibição:
        // só o formato, sem scale e pad queimando CPU.
        assert_eq!(display_filter(1280, 720, 0), "format=bgra");
        assert!(display_filter(720, 1280, 90).starts_with("transpose=1,scale=720:1280:"));
        assert!(display_filter(720, 1280, 270).starts_with("transpose=2,scale=720:1280:"));
        assert!(display_filter(1280, 720, 180).starts_with("hflip,vflip,scale=1280:720:"));
    }
}
