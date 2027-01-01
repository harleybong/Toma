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
//! caminho principal: H.265 ou H.264 Annex B, uma access
//! unit por quadro, 30 fps, bitrate adaptativo de 8 Mbps a 1 Mbps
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
/// unit H.265 ou H.264 com IDR a 8 Mbps ficam bem abaixo disso; acima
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

/// Codec da sessão, escolhido na apresentação. H.265 e
/// H.264 são o caminho principal da v2, com o mesmo
/// bitrate e a mesma escada; JPEG fica de reserva para
/// celular sem codificador de vídeo utilizável.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectCodec {
    Mjpeg,
    H264,
    H265,
}

impl DirectCodec {
    /// Rótulo para a tela: o codec em uso, sem abreviar.
    pub fn label(&self) -> &'static str {
        match self {
            DirectCodec::Mjpeg => "JPEG",
            DirectCodec::H264 => "H.264",
            DirectCodec::H265 => "H.265",
        }
    }

    /// Token do protocolo, na apresentação e no controle.
    pub fn token(&self) -> &'static str {
        match self {
            DirectCodec::Mjpeg => "MJPEG",
            DirectCodec::H264 => "H264",
            DirectCodec::H265 => "H265",
        }
    }

    /// Codec de vídeo da v2, decodificado pelo ffmpeg e com
    /// bitrate de codificador; JPEG é a reserva quadro a
    /// quadro, sem bitrate.
    pub fn is_video_codec(&self) -> bool {
        matches!(self, DirectCodec::H264 | DirectCodec::H265)
    }

    /// Formato de entrada crua do ffmpeg, `-f`: `hevc` para
    /// H.265, `h264` para H.264. JPEG não vai para o ffmpeg.
    pub fn ffmpeg_format(&self) -> Option<&'static str> {
        match self {
            DirectCodec::Mjpeg => None,
            DirectCodec::H264 => Some("h264"),
            DirectCodec::H265 => Some("hevc"),
        }
    }

    /// Token de vídeo aceito na apresentação v2 e no HELLO
    /// de controle. `HEVC` entra como sinônimo de H265 para
    /// companheiro que nomeie pelo nome do formato.
    pub fn from_video_token(token: &str) -> Option<Self> {
        match token {
            "H264" => Some(DirectCodec::H264),
            "H265" | "HEVC" => Some(DirectCodec::H265),
            _ => None,
        }
    }
}

/// Modo de bitrate da v2, H.265 ou H.264, escolhido no celular.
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
    Fixed {
        kbps: u32,
    },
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
/// v2, principal H.265 ou H.264:
/// `TOMA-CAM/2 <código> <displayW> <displayH> 30000 H265 <rotation> <nome>`
/// O token do codec é `H265` ou `H264`. O campo opcional
/// `codecFallback=hevc`, antes do nome, diz que o celular
/// tentou H.265, ele não passou no teste do aparelho e a
/// sessão caiu para H.264: só vale com token `H264`, e a
/// tela avisa em vez de fingir que H.265 está em uso.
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
    /// O celular caiu para H.264 porque o H.265 não passou
    /// no teste do aparelho, campo `codecFallback=hevc`.
    /// Só é verdade com codec H264; sem o campo, falso.
    pub codec_fallback: bool,
    pub name: String,
}

pub fn parse_hello(line: &str) -> Option<DirectHello> {
    let line = line.trim_end();
    let version = line.split(' ').next()?;
    // Campos de bitrate e de fallback da v2 saem da linha
    // antes do resto: valem em qualquer posição depois da
    // versão, o lugar canônico é antes do nome, e o nome
    // fica sem eles. Campo repetido ou valor inválido é
    // apresentação quebrada.
    let mut bitrate_mode = BitrateMode::Adaptive;
    let mut codec_fallback = false;
    let cleaned;
    let line = if version == "TOMA-CAM/2" {
        let mut mode_token: Option<&str> = None;
        let mut kbps_token: Option<&str> = None;
        let mut fallback_token: Option<&str> = None;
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
            } else if let Some(value) = token.strip_prefix("codecFallback=") {
                if fallback_token.replace(value).is_some() {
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
        codec_fallback = match fallback_token {
            None => false,
            Some("hevc") => true,
            Some(_) => return None,
        };
        cleaned = kept.join(" ");
        cleaned.as_str()
    } else {
        line
    };
    // A v2 tem um campo a mais, a rotação, antes do nome.
    let mut parts = line.splitn(if version == "TOMA-CAM/2" { 8 } else { 7 }, ' ');
    let is_v2 = match parts.next()? {
        "TOMA-CAM/1" => false,
        "TOMA-CAM/2" => true,
        _ => return None,
    };
    let code = parts.next()?.to_string();
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let width: u32 = parts.next()?.parse().ok()?;
    let height: u32 = parts.next()?.parse().ok()?;
    let fps_milli: u32 = parts.next()?.parse().ok()?;
    let (codec, rotation) = if !is_v2 {
        if parts.next()? != "MJPEG" {
            return None;
        }
        (DirectCodec::Mjpeg, 0)
    } else {
        // Token do codec da v2: H265 ou H264, mais nada.
        let codec = DirectCodec::from_video_token(parts.next()?)?;
        // Fallback é cair do H.265 para o H.264: com H.265
        // em uso o campo se contradiz e a apresentação é
        // quebrada, não vira aviso falso na tela.
        if codec_fallback && codec != DirectCodec::H264 {
            return None;
        }
        let rotation = match parts.next()?.parse::<u16>().ok()? {
            rotation @ (0 | 90 | 180 | 270) => rotation,
            _ => return None,
        };
        (codec, rotation)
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
        codec_fallback,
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
    hello_line_v2_codec(
        code,
        display_width,
        display_height,
        fps_milli,
        DirectCodec::H264,
        rotation,
        bitrate_mode,
        false,
        name,
    )
}

/// Apresentação v2 completa: codec H.265 ou H.264, modo de
/// bitrate e fallback, campos antes do nome. O fallback só
/// sai com H.264, que é para onde o celular caiu.
#[allow(clippy::too_many_arguments)]
pub fn hello_line_v2_codec(
    code: &str,
    display_width: u32,
    display_height: u32,
    fps_milli: u32,
    codec: DirectCodec,
    rotation: u16,
    bitrate_mode: BitrateMode,
    codec_fallback: bool,
    name: &str,
) -> String {
    let token = codec.token();
    let fallback = if codec_fallback && codec == DirectCodec::H264 {
        " codecFallback=hevc"
    } else {
        ""
    };
    match bitrate_mode {
        BitrateMode::Adaptive => format!(
            "TOMA-CAM/2 {code} {display_width} {display_height} {fps_milli} {token} {rotation} bitrateMode=adaptive{fallback} {name}\n"
        ),
        BitrateMode::Fixed { kbps } => format!(
            "TOMA-CAM/2 {code} {display_width} {display_height} {fps_milli} {token} {rotation} bitrateMode=fixed bitrateKbps={kbps}{fallback} {name}\n"
        ),
    }
}

/// Cabeçalho de um quadro, 24 bytes big-endian: sequência
/// crescente do celular, instante de captura em
/// microssegundos no relógio do celular, tamanho da carga e
/// flags. A sequência separa quadro único de duplicado e
/// conta o buraco dos descartados, igual à câmera do
/// Windows. Na v1 a carga é um JPEG e as flags vão zeradas;
/// na v2 a carga é uma access unit H.265 ou H.264 Annex B e as flags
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
pub struct RateLevel {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: u32,
}
pub const RATE_LEVELS: [RateLevel; 5] = [
    RateLevel {
        width: 1280,
        height: 720,
        fps: 24,
        quality: 55,
    },
    RateLevel {
        width: 1280,
        height: 720,
        fps: 15,
        quality: 50,
    },
    RateLevel {
        width: 854,
        height: 480,
        fps: 15,
        quality: 55,
    },
    RateLevel {
        width: 854,
        height: 480,
        fps: 12,
        quality: 45,
    },
    RateLevel {
        width: 640,
        height: 360,
        fps: 10,
        quality: 45,
    },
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

    /// Desce um nível na hora, fora da janela: recuperação
    /// de imagem travada no receptor, que reinicia o
    /// decodificador e pede keyframe ao celular. A descida
    /// tem a mesma carência de transição e trava de volta
    /// da perda provada, para não oscilar logo depois.
    /// No fundo da escada devolve None, não há para onde
    /// descer.
    fn force_down(&mut self) -> Option<usize> {
        self.good_windows = 0;
        self.bad_windows = 0;
        if self.level >= self.max_level {
            return None;
        }
        self.level += 1;
        self.grace_windows = 1;
        self.blocked_up_windows = 10;
        Some(self.level)
    }

    /// Devolve o nível novo quando muda, para mandar
    /// `RATE n`. `expected_fps` é o fps pedido no nível
    /// atual e `window_ms` a duração real da janela medida.
    fn observe_window(&mut self, frames: u32, window_ms: u32, expected_fps: u32) -> Option<usize> {
        self.observe_window_with_drops(frames, window_ms, expected_fps, 0)
    }

    /// Janela contando também o descarte de publicação, o
    /// quadro já decodificado que o buffer de jitter ou a
    /// fila cheia jogaram fora. Descarte acima de um décimo
    /// dos quadros recebidos na janela é perda provada na
    /// hora e força a descida, mesmo com fps entregue alto:
    /// era a rajada depois de um bloqueio contando como
    /// janela boa e mantendo 8 Mbps com a imagem travada e
    /// descarte em massa. Janela com menos de 10 quadros é
    /// amostra curta demais para forçar, um descarte nela
    /// não prova nada. Janela com descarte alto nunca conta
    /// como boa, nem no fundo da escada.
    fn observe_window_with_drops(
        &mut self,
        frames: u32,
        window_ms: u32,
        expected_fps: u32,
        publication_dropped: u32,
    ) -> Option<usize> {
        if frames >= 10 && publication_dropped as u64 * 10 > frames as u64 {
            return self.force_down();
        }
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
    /// Janela com o descarte de publicação da janela:
    /// descarte alto força a descida, ver WindowController.
    pub fn observe_window_with_drops(
        &mut self,
        frames: u32,
        window_ms: u32,
        publication_dropped: u32,
    ) -> Option<usize> {
        let expected = self.current().fps;
        self.inner
            .observe_window_with_drops(frames, window_ms, expected, publication_dropped)
    }
    /// Desce um nível na hora, recuperação de imagem
    /// travada. None no fundo da escada.
    pub fn force_down(&mut self) -> Option<usize> {
        self.inner.force_down()
    }
}

/// Escada de bitrate da v2, H.265 e H.264 iguais, em kbps. O celular mantém
/// 30 fps e o tamanho codificado; o que desce é o bitrate
/// do codificador, de 8 Mbps, qualidade alta em 720p e boa
/// em 1080p, até 1 Mbps, que qualquer Wi-Fi fraco sustenta
/// com imagem mole mas movimento inteiro. É a diferença
/// para o JPEG: lá descer banda custava fps e tamanho.
pub const VIDEO_RATE_KBPS: [u32; 5] = [8000, 5000, 3000, 1800, 1000];
/// Nome antigo da escada, de quando a v2 era só H.264.
pub const H264_RATE_KBPS: [u32; 5] = VIDEO_RATE_KBPS;
/// Começa em 5 Mbps e sobe ao topo com 2 janelas boas, sem
/// despejar 8 Mbps numa rede ainda não provada.
pub const VIDEO_RATE_START_LEVEL: usize = 1;
pub const H264_RATE_START_LEVEL: usize = VIDEO_RATE_START_LEVEL;
/// Fps que a v2 pede sempre, o da apresentação.
pub const VIDEO_TARGET_FPS: u32 = 30;
pub const H264_TARGET_FPS: u32 = VIDEO_TARGET_FPS;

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
pub struct VideoAdaptiveRate {
    inner: WindowController,
    mode: BitrateMode,
    target_fps: u32,
    fixed_low_windows: u32,
    fixed_grace_windows: u32,
    fixed_warning: bool,
}
impl Default for VideoAdaptiveRate {
    fn default() -> Self {
        Self::new()
    }
}
impl VideoAdaptiveRate {
    pub fn new() -> Self {
        Self::with_mode(BitrateMode::Adaptive)
    }
    pub fn with_mode(mode: BitrateMode) -> Self {
        Self::with_mode_target(mode, VIDEO_TARGET_FPS)
    }
    pub fn with_mode_target(mode: BitrateMode, target_fps: u32) -> Self {
        Self {
            inner: WindowController::new(VIDEO_RATE_START_LEVEL, VIDEO_RATE_KBPS.len() - 1),
            mode,
            target_fps: target_fps.clamp(1, 120),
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
            BitrateMode::Adaptive => VIDEO_RATE_KBPS[self.inner.level],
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
        self.observe_window_with_drops(frames, window_ms, 0)
    }
    /// Janela com o descarte de publicação da janela: no
    /// adaptativo, descarte alto força a descida mesmo com
    /// fps entregue alto, a rajada pós-bloqueio não conta
    /// como janela boa. No fixo não há descida para forçar,
    /// a escolha é da pessoa; o descarte alto conta como
    /// janela baixa para o aviso de que o fixo pode não
    /// caber, igual a fps entregue baixo.
    pub fn observe_window_with_drops(
        &mut self,
        frames: u32,
        window_ms: u32,
        publication_dropped: u32,
    ) -> Option<usize> {
        if self.mode.is_fixed() {
            let drop_heavy = frames >= 10 && publication_dropped as u64 * 10 > frames as u64;
            self.observe_fixed_window(if drop_heavy { 0 } else { frames }, window_ms);
            return None;
        }
        self.inner.observe_window_with_drops(
            frames,
            window_ms,
            self.target_fps,
            publication_dropped,
        )
    }
    /// Desce um nível na hora, recuperação de imagem
    /// travada no receptor. No fixo devolve None e não
    /// mexe em nada: quem escolheu o bitrate foi a pessoa
    /// no celular, o receptor não atropela com RATE.
    pub fn force_down(&mut self) -> Option<usize> {
        if self.mode.is_fixed() {
            return None;
        }
        self.inner.force_down()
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
        let ratio_milli =
            frames as u64 * 1_000_000 / window_ms as u64 * 1000 / (self.target_fps as u64 * 1000);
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

/// Nome antigo do controlador, de quando a v2 era só H.264.
/// H.265 e H.264 usam a mesma escada e o mesmo controlador.
pub type H264AdaptiveRate = VideoAdaptiveRate;

/// Controle de fluxo dentro da sessão pareada, sem
/// reparear. O Toma manda a linha `STOP` e o celular libera
/// a câmera e responde um quadro de controle, flags 4, com
/// carga `IDLE`: a sessão fica ociosa, a fonte some da
/// lista e a conexão continua aberta. O Toma manda `START`
/// e o celular reabre a câmera e responde controle com
/// carga `HELLO <displayW> <displayH> <rotation>`, porque
/// tamanho e rotação podem ter mudado com o celular virado,
/// e depois volta a mandar access units. O HELLO pode
/// trazer o codec novo, token solto `H264` ou `H265` ou
/// campo `codec=H264` ou `codec=H265`, e o campo
/// `codecFallback=hevc` quando caiu para H.264; sem codec
/// no HELLO fica o da apresentação, como no companheiro
/// atual, e codec diferente reinicia o decodificador no
/// receptor. A pessoa também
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
        /// Codec vindo no HELLO de religar, quando o
        /// companheiro manda o token; sem ele, fica o codec
        /// que já estava na sessão.
        codec: Option<DirectCodec>,
        /// Fallback vindo no HELLO, campo
        /// `codecFallback=hevc`; sem o campo, o receptor
        /// mantém o aviso se o codec não mudou e limpa se
        /// mudou para H.265 ou para H.264 sem o campo.
        codec_fallback: Option<bool>,
        fps_milli: Option<u32>,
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
    // Campos opcionais no fim, mesmos do hello:
    // bitrateMode=adaptive|fixed, bitrateKbps=N, codec novo
    // como token solto H264 ou H265 ou campo codec=H264 ou
    // codec=H265, e codecFallback=hevc. Token desconhecido,
    // codec desconhecido ou campo repetido é controle
    // quebrado; fallback com H.265 em uso se contradiz.
    let mut mode_token: Option<&str> = None;
    let mut kbps_token: Option<&str> = None;
    let mut codec: Option<DirectCodec> = None;
    let mut codec_fallback: Option<bool> = None;
    let mut fps_milli: Option<u32> = None;
    for token in parts {
        if let Some(value) = token.strip_prefix("bitrateMode=") {
            if mode_token.replace(value).is_some() {
                return None;
            }
        } else if let Some(value) = token.strip_prefix("bitrateKbps=") {
            if kbps_token.replace(value).is_some() {
                return None;
            }
        } else if let Some(value) = token.strip_prefix("codecFallback=") {
            if value != "hevc" || codec_fallback.replace(true).is_some() {
                return None;
            }
        } else if let Some(value) = token.strip_prefix("codec=") {
            let parsed = match value {
                "MJPEG" => DirectCodec::Mjpeg,
                "h264" => DirectCodec::H264,
                "h265" | "hevc" => DirectCodec::H265,
                _ => DirectCodec::from_video_token(value)?,
            };
            if codec.replace(parsed).is_some() {
                return None;
            }
        } else if let Some(value) = token.strip_prefix("fps=") {
            let fps: u32 = value.parse().ok()?;
            if !(1..=120).contains(&fps) || fps_milli.replace(fps * 1000).is_some() {
                return None;
            }
        } else if token == "MJPEG" {
            if codec.replace(DirectCodec::Mjpeg).is_some() {
                return None;
            }
        } else if let Some(parsed) = DirectCodec::from_video_token(token) {
            if codec.replace(parsed).is_some() {
                return None;
            }
        } else {
            return None;
        }
    }
    if codec_fallback == Some(true) {
        match codec {
            // Fallback sem token de codec só pode ser a
            // queda para H.264 que o campo anuncia.
            None => codec = Some(DirectCodec::H264),
            Some(DirectCodec::H264) => {}
            Some(_) => return None,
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
        codec,
        codec_fallback,
        fps_milli,
    })
}

pub fn control_idle_payload() -> Vec<u8> {
    b"IDLE".to_vec()
}

pub fn control_hello_payload(width: u32, height: u32, rotation: u16) -> Vec<u8> {
    format!("HELLO {width} {height} {rotation}").into_bytes()
}

/// HELLO de religar com o codec que vai valer, token solto
/// depois da rotação, e o campo de fallback quando o
/// celular caiu do H.265 para o H.264.
pub fn control_hello_payload_codec(
    width: u32,
    height: u32,
    rotation: u16,
    codec: DirectCodec,
    codec_fallback: bool,
) -> Vec<u8> {
    let fallback = if codec_fallback && codec == DirectCodec::H264 {
        " codecFallback=hevc"
    } else {
        ""
    };
    format!(
        "HELLO {width} {height} {rotation} {}{fallback}",
        codec.token()
    )
    .into_bytes()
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
            starts.push(if i > 0 && payload[i - 1] == 0 {
                i - 1
            } else {
                i
            });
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

/// Tipos de NAL de uma access unit H.265 Annex B, na ordem.
/// O cabeçalho da NAL tem 2 bytes e o tipo ocupa os 6 bits
/// do meio do primeiro: VPS 32, SPS 33, PPS 34, prefixo SEI
/// 39, IDR 19 e 20, CRA 21, AUD 35.
pub fn hevc_nal_types(payload: &[u8]) -> Vec<u8> {
    nal_starts(payload)
        .iter()
        .filter_map(|&start| {
            payload
                .get(start + start_code_len(&payload[start..]))
                .map(|byte| (byte >> 1) & 0x3f)
        })
        .collect()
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

/// Flags de uma access unit H.265: BLA, IDR e CRA, tipos 16
/// a 21, são ponto de acesso aleatório e contam keyframe;
/// VPS 32, SPS 33 ou PPS 34 é config.
pub fn hevc_flags_for_au(payload: &[u8]) -> u32 {
    let mut flags = 0;
    for nal_type in hevc_nal_types(payload) {
        match nal_type {
            16..=21 => flags |= FLAG_KEYFRAME,
            32 | 33 | 34 => flags |= FLAG_CONFIG,
            _ => {}
        }
    }
    flags
}

/// Flags da access unit conforme o codec da sessão. JPEG
/// não tem NAL e devolve zero.
pub fn flags_for_au(codec: DirectCodec, payload: &[u8]) -> u32 {
    match codec {
        DirectCodec::Mjpeg => 0,
        DirectCodec::H264 => h264_flags_for_au(payload),
        DirectCodec::H265 => hevc_flags_for_au(payload),
    }
}

/// Separador de access units de um fluxo Annex B contínuo,
/// H.264 por padrão ou H.265 com `with_codec`, para quem
/// codifica em fluxo, como o emissor de prova com ffmpeg,
/// mandar uma access unit por quadro do protocolo.
/// Alimenta com pedaços de qualquer tamanho e devolve as
/// access units completas. No H.264, fronteira: AUD, tipo 9, abre
/// access unit nova; slice que começa no primeiro macroblock
/// do quadro, first_mb_in_slice zero, abre quadro novo;
/// depois de uma NAL de vídeo, tipos 1 e 5, qualquer NAL
/// seguinte que não seja fim de sequência ou de fluxo, 10 e
/// 11, pertence à próxima, então SPS e PPS colados no IDR
/// seguinte viajam com ele. Slice de continuação do mesmo
/// quadro, codificador com sliced threads como o x264 de
/// latência zero, fica na mesma access unit: sem isso cada
/// slice virava um quadro falso e o fps triplicava. No
/// H.265 a fronteira é a mesma ideia com os tipos dele:
/// AUD 35 abre access unit nova; depois de uma NAL de vídeo,
/// tipos 0 a 31, VPS, SPS, PPS e prefixo SEI pertencem à
/// próxima, e slice com first_slice_segment_in_pic_flag
/// ligado abre quadro novo, continuação fica na mesma.
pub struct AnnexBAuSplitter {
    codec: DirectCodec,
    /// Resto ainda sem start code seguinte, uma NAL parcial.
    pending: Vec<u8>,
    current: Vec<u8>,
    current_has_vcl: bool,
}

impl Default for AnnexBAuSplitter {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnexBAuSplitter {
    pub fn new() -> Self {
        Self::with_codec(DirectCodec::H264)
    }

    pub fn with_codec(codec: DirectCodec) -> Self {
        Self {
            codec,
            pending: Vec::new(),
            current: Vec::new(),
            current_has_vcl: false,
        }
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
        let header = nal.get(start_code_len(nal)).copied().unwrap_or(0);
        let (is_vcl, boundary) = if self.codec == DirectCodec::H265 {
            let nal_type = (header >> 1) & 0x3f;
            let is_vcl = nal_type <= 31;
            // Depois do vídeo, o que abre quadro novo é AUD,
            // configuração e prefixo SEI do próximo, ou slice
            // inicial. Sufixo SEI 40, fim de sequência 36,
            // fim de fluxo 37 e filler 38 ficam na atual.
            let opens_next =
                matches!(nal_type, 32 | 33 | 34 | 35 | 39) || (is_vcl && hevc_first_slice(nal));
            (
                is_vcl,
                !self.current.is_empty()
                    && (nal_type == 35 || (self.current_has_vcl && opens_next)),
            )
        } else {
            let nal_type = header & 0x1f;
            let is_vcl = nal_type == 1 || nal_type == 5;
            (
                is_vcl,
                !self.current.is_empty()
                    && (nal_type == 9
                        || (self.current_has_vcl
                            && nal_type != 10
                            && nal_type != 11
                            && (!is_vcl || first_mb_in_slice(nal) == Some(0)))),
            )
        };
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

/// first_slice_segment_in_pic_flag do H.265: primeiro bit
/// depois do cabeçalho de 2 bytes da NAL. Ligado é a
/// primeira slice do quadro; desligado é continuação.
fn hevc_first_slice(nal: &[u8]) -> bool {
    nal.get(start_code_len(nal) + 2)
        .map(|byte| byte & 0x80 != 0)
        .unwrap_or(false)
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

/// Buffer de jitter da publicação, depois do decodificador.
///
/// Access unit H.265 ou H.264 nunca é descartada antes do
/// decodificador: descartar no meio da cadeia quebra a
/// imagem até o próximo keyframe. Quem estabiliza o ritmo é
/// este estágio, sobre quadros já decodificados, a caminho
/// do FrameSlot que prévia e bomba de gravação leem.
///
/// Cada quadro entra com o carimbo de captura do celular e
/// a hora de chegada no receptor, e sai na hora marcada
/// pelo carimbo: o primeiro quadro ancora a linha do tempo
/// com um atraso alvo de cerca de 2 a 3 quadros, teto de
/// 100 ms, e os seguintes saem espaçados pelo carimbo, não
/// pela chegada irregular da rede. Quadro velho vencido na
/// fila, ou que sobra numa rajada além do teto da fila, é
/// descartado e contado em `dropped`, nunca fingido como
/// entregue. Quadro atrasado depois de um buraco da rede
/// reancora a linha do tempo e sai na hora: descartar ele
/// também só alongaria o engasgo. Duplicado de verdade continua sendo
/// contado na bomba de gravação, quando ela repete o mesmo
/// quadro publicado; aqui nenhum quadro é repetido.
#[derive(Clone, Debug)]
pub struct JitterPlayout {
    interval_us: i64,
    target_delay_us: i64,
    anchor_capture_us: Option<i64>,
    anchor_playout_us: i64,
    last_capture_us: Option<i64>,
    queue: std::collections::VecDeque<(u64, i64, i64)>,
    pub dropped: u64,
    pub played: u64,
}

/// Teto da fila de publicação: rajada maior que isto perde
/// os quadros mais velhos em vez de acumular atraso.
pub const JITTER_MAX_QUEUE: usize = 6;

/// Teto de futuro da hora marcada: quadro com due além da
/// chegada mais isto é salto ou deriva do carimbo de
/// captura, não espera de verdade. A linha do tempo
/// reancora para trás e o quadro sai no atraso alvo, em
/// vez de congelar a imagem até o due distante enquanto a
/// fila cheia descarta os seguintes em massa.
pub const JITTER_MAX_FUTURE_US: i64 = 250_000;

impl JitterPlayout {
    pub fn new(fps_milli: u32) -> Self {
        let fps_milli = fps_milli.clamp(1_000, 120_000) as i64;
        let interval_us = 1_000_000_000 / fps_milli;
        // Cerca de 2,5 quadros de atraso alvo, teto de
        // 100 ms para fps baixo não atrasar a prévia demais.
        let target_delay_us = (interval_us * 5 / 2).min(100_000);
        Self {
            interval_us,
            target_delay_us,
            anchor_capture_us: None,
            anchor_playout_us: 0,
            last_capture_us: None,
            queue: std::collections::VecDeque::new(),
            dropped: 0,
            played: 0,
        }
    }

    pub fn interval_us(&self) -> i64 {
        self.interval_us
    }

    pub fn target_delay_us(&self) -> i64 {
        self.target_delay_us
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    pub fn is_queued(&self, seq: u64) -> bool {
        self.queue.iter().any(|(queued, _, _)| *queued == seq)
    }

    /// Hora marcada do próximo quadro, para quem publica
    /// dormir até lá em vez de acordar em relógio fixo.
    pub fn next_due_us(&self) -> Option<i64> {
        self.queue.front().map(|(_, _, due)| *due)
    }

    /// Entra quadro decodificado. `capture_us` é o carimbo
    /// do celular, `arrival_us` a chegada no receptor, os
    /// dois em microssegundos nos relógios de cada um; só
    /// diferenças importam.
    pub fn push(&mut self, seq: u64, capture_us: i64, arrival_us: i64) {
        // Carimbo que volta ou salta demais é sessão nova,
        // relógio do celular trocado ou START: reancora sem
        // contar a fila velha como entregue.
        if let Some(last) = self.last_capture_us {
            if capture_us < last - self.interval_us || capture_us > last + 1_000_000 {
                self.dropped += self.queue.len() as u64;
                self.queue.clear();
                self.anchor_capture_us = None;
            }
        }
        self.last_capture_us = Some(capture_us);
        let anchor_capture = match self.anchor_capture_us {
            Some(anchor) => anchor,
            None => {
                self.anchor_capture_us = Some(capture_us);
                self.anchor_playout_us = arrival_us + self.target_delay_us;
                capture_us
            }
        };
        let mut due = self.anchor_playout_us + (capture_us - anchor_capture);
        if due < arrival_us - self.interval_us / 2 {
            // Buraco da rede maior que o buffer: o quadro
            // novo sai na hora e a linha do tempo anda junto,
            // os próximos voltam a sair espaçados. Quem já
            // esperava vencido na fila é o quadro velho e é
            // ele que conta descartado, não o mais novo.
            while let Some((_, _, queued_due)) = self.queue.front() {
                if *queued_due < arrival_us - self.interval_us {
                    self.queue.pop_front();
                    self.dropped += 1;
                } else {
                    break;
                }
            }
            let shift = arrival_us - due;
            self.anchor_playout_us += shift;
            for (_, _, queued_due) in self.queue.iter_mut() {
                *queued_due += shift;
            }
            due = arrival_us;
        }
        if due > arrival_us + JITTER_MAX_FUTURE_US {
            // Salto ou deriva do carimbo empurrou o due para
            // o futuro distante: sem reancorar, a publicação
            // congela até lá e a fila no teto descarta os
            // quadros seguintes em massa, imagem travada com
            // AU chegando. Reancora para trás até o atraso
            // alvo, fila e âncora juntas para a ordem se
            // manter; quem já esperava pode vencer na hora e
            // o pop_due descarta o velho do meio, no máximo
            // a fila guardada, nunca a leva seguinte.
            let shift = arrival_us + self.target_delay_us - due;
            self.anchor_playout_us += shift;
            for (_, _, queued_due) in self.queue.iter_mut() {
                *queued_due += shift;
            }
            due = arrival_us + self.target_delay_us;
        }
        self.queue.push_back((seq, capture_us, due));
        while self.queue.len() > JITTER_MAX_QUEUE {
            self.queue.pop_front();
            self.dropped += 1;
        }
    }

    /// Quadro que já pode publicar na hora dada, se houver.
    /// Se a publicação atrasou mais de um intervalo, os
    /// quadros vencidos do meio são descartados como velhos
    /// e sai o mais novo vencido, sem rajada de quadros
    /// atrasados um atrás do outro.
    pub fn pop_due(&mut self, now_us: i64) -> Option<u64> {
        let (_, _, due) = *self.queue.front()?;
        if due > now_us {
            return None;
        }
        while self.queue.len() > 1 {
            let (_, _, next_due) = self.queue[1];
            if next_due <= now_us - self.interval_us {
                self.queue.pop_front();
                self.dropped += 1;
            } else {
                break;
            }
        }
        let (seq, _, _) = self.queue.pop_front()?;
        self.played += 1;
        Some(seq)
    }

    /// Fim da sessão: sai o quadro mais novo guardado e o
    /// resto conta descartado, sem publicar rajada velha
    /// depois que a sessão acabou.
    pub fn flush_newest(&mut self) -> Option<u64> {
        let (seq, _, _) = self.queue.pop_back()?;
        self.dropped += self.queue.len() as u64;
        self.queue.clear();
        self.played += 1;
        Some(seq)
    }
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
        frames
            .iter()
            .map(|f| rate.observe_window(*f, 1000))
            .collect()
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
    fn descarte_de_publicacao_forca_descida_e_nunca_conta_boa() {
        // Rajada pós-bloqueio: fps entregue alto, mas um
        // quinto dos quadros descartados na publicação.
        // Sem contar o descarte era janela boa e a taxa
        // ficava no topo com a imagem travada.
        let mut rate = VideoAdaptiveRate::new();
        rate.observe_window(30, 1000);
        assert_eq!(rate.observe_window(30, 1000), Some(0), "topo, 8 Mbps");
        assert_eq!(
            rate.observe_window_with_drops(30, 1000, 7),
            Some(1),
            "descarte acima de um décimo força a descida na hora"
        );
        assert_eq!(rate.bitrate_kbps(), 5000);
        // Descarte alto repetido segue descendo, nunca sobe.
        assert_eq!(rate.observe_window_with_drops(30, 1000, 7), Some(2));
        assert_eq!(rate.observe_window_with_drops(30, 1000, 7), Some(3));
        assert_eq!(rate.observe_window_with_drops(30, 1000, 7), Some(4));
        assert_eq!(
            rate.observe_window_with_drops(30, 1000, 7),
            None,
            "no fundo não desce além, mas também não conta boa"
        );
        for _ in 0..4 {
            assert_eq!(rate.observe_window_with_drops(30, 1000, 7), None);
        }
        assert_eq!(rate.level(), 4, "janela com descarte alto nunca sobe");
        // Descarte baixo, até um décimo, é janela normal:
        // rede boa sobe como sempre depois da trava.
        let mut rate = VideoAdaptiveRate::new();
        assert_eq!(rate.observe_window_with_drops(30, 1000, 3), None);
        assert_eq!(rate.observe_window_with_drops(30, 1000, 3), Some(0));
        // Amostra curta não força: 2 quadros com 1 descarte
        // é partida, não prova de perda.
        let mut rate = VideoAdaptiveRate::new();
        rate.observe_window(30, 1000);
        assert_eq!(rate.observe_window(30, 1000), Some(0));
        assert_eq!(rate.observe_window_with_drops(2, 1000, 1), None);
        assert_eq!(rate.level(), 0);
        // Reserva JPEG, mesma regra na escada dela.
        let mut rate = AdaptiveRate::new();
        feed(&mut rate, &[14, 15]);
        assert_eq!(rate.level(), 0);
        assert_eq!(rate.observe_window_with_drops(24, 1000, 6), Some(1));
        // Fixo: descarte alto não manda RATE, alimenta o
        // aviso de que o fixo pode não caber.
        let mut rate = VideoAdaptiveRate::with_mode(BitrateMode::Fixed { kbps: 12000 });
        for _ in 0..10 {
            assert_eq!(rate.observe_window_with_drops(30, 1000, 9), None);
        }
        assert_eq!(rate.bitrate_kbps(), 12000, "fixo não é atropelado");
        assert!(rate.fixed_warning(), "descarte alto sustentado avisa");
    }

    #[test]
    fn descida_forcada_da_recuperacao() {
        // Recuperação de imagem travada desce um nível por
        // vez, com trava de volta, e para no fundo.
        let mut rate = VideoAdaptiveRate::new();
        rate.observe_window(30, 1000);
        assert_eq!(rate.observe_window(30, 1000), Some(0));
        assert_eq!(rate.force_down(), Some(1));
        assert_eq!(rate.bitrate_kbps(), 5000);
        for _ in 0..4 {
            assert_eq!(rate.observe_window(30, 1000), None, "trava de volta");
        }
        assert_eq!(rate.level(), 1);
        assert_eq!(rate.force_down(), Some(2));
        assert_eq!(rate.force_down(), Some(3));
        assert_eq!(rate.force_down(), Some(4));
        assert_eq!(rate.force_down(), None, "fundo da escada");
        // Fixo nunca desce pelo receptor.
        let mut rate = VideoAdaptiveRate::with_mode(BitrateMode::Fixed { kbps: 8000 });
        assert_eq!(rate.force_down(), None);
        assert_eq!(rate.bitrate_kbps(), 8000);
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
        for _ in 0..4 {
            subida = rate.observe_window(15, 1000).or(subida);
        }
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
        assert!(!hello.codec_fallback);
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
        assert_eq!(
            &bytes[20..24],
            &3u32.to_be_bytes(),
            "flags big-endian no fim"
        );
        assert_eq!(decode_header(&bytes), Some(header));
        assert!(header.is_keyframe() && !header.is_config_only() && !header.is_control());

        let config = DirectFrameHeader {
            flags: FLAG_CONFIG,
            ..header
        };
        assert!(config.is_config_only());
        let control = DirectFrameHeader {
            flags: FLAG_CONTROL,
            ..header
        };
        assert!(control.is_control() && !control.is_config_only());

        assert_eq!(
            parse_control(&control_idle_payload()),
            Some(DirectControl::Idle)
        );
        assert_eq!(
            parse_control(&control_hello_payload(720, 1280, 270)),
            Some(DirectControl::Hello {
                width: 720,
                height: 1280,
                rotation: 270,
                bitrate_mode: None,
                codec: None,
                codec_fallback: None,
                fps_milli: None
            })
        );
        assert_eq!(
            parse_control(b"HELLO 1280 720 0 bitrateMode=fixed bitrateKbps=6000"),
            Some(DirectControl::Hello {
                width: 1280,
                height: 720,
                rotation: 0,
                bitrate_mode: Some(BitrateMode::Fixed { kbps: 6000 }),
                codec: None,
                codec_fallback: None,
                fps_milli: None,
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
        assert!(
            !rate.weak(),
            "taxa não foi reduzida, quem avisa é o aviso do fixo"
        );
        // Zona morta, 24 de 30, não apaga o aviso; janela
        // boa de verdade apaga.
        assert_eq!(rate.observe_window(24, 1000), None);
        assert!(rate.fixed_warning());
        assert_eq!(rate.observe_window(29, 1000), None);
        assert!(!rate.fixed_warning());
        // Baixa isolada não avisa: precisa sustentar.
        rate.observe_window(10, 1000);
        rate.observe_window(10, 1000);
        assert!(
            !rate.fixed_warning(),
            "2 janelas baixas ainda não é sustentado"
        );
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
        assert_eq!(
            rate.observe_window(10, 1000),
            None,
            "primeira baixa provada"
        );
        assert_eq!(
            rate.observe_window(10, 1000),
            Some(1),
            "adaptativo voltou a adaptar"
        );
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

    #[test]
    fn apresentacao_v2_h265_e_fallback_hevc() {
        // H.265 em uso, sem fallback.
        let hello = parse_hello("TOMA-CAM/2 234567 1280 720 30000 H265 0 Galaxy S25+\n")
            .expect("apresentação H.265 válida");
        assert_eq!(hello.codec, DirectCodec::H265);
        assert!(!hello.codec_fallback);
        assert_eq!(hello.codec.label(), "H.265");
        assert!(hello.codec.is_video_codec());
        assert_eq!(hello.codec.ffmpeg_format(), Some("hevc"));
        assert_eq!(DirectCodec::H264.label(), "H.264");
        assert_eq!(DirectCodec::H264.ffmpeg_format(), Some("h264"));
        assert_eq!(DirectCodec::Mjpeg.label(), "JPEG");
        assert!(!DirectCodec::Mjpeg.is_video_codec());
        assert_eq!(DirectCodec::Mjpeg.ffmpeg_format(), None);

        // Caiu para H.264 porque o HEVC não passou no teste:
        // campo antes do nome, nome com espaços intacto.
        let hello = parse_hello(
            "TOMA-CAM/2 234567 720 1280 30000 H264 90 bitrateMode=fixed bitrateKbps=8000 codecFallback=hevc Galaxy S25+\n",
        )
        .unwrap();
        assert_eq!(hello.codec, DirectCodec::H264);
        assert!(hello.codec_fallback);
        assert_eq!(hello.bitrate_mode, BitrateMode::Fixed { kbps: 8000 });
        assert_eq!(hello.name, "Galaxy S25+", "campo não vaza para o nome");

        // Ida e volta pelas linhas montadas, os dois codecs.
        for (codec, fallback) in [
            (DirectCodec::H265, false),
            (DirectCodec::H264, false),
            (DirectCodec::H264, true),
        ] {
            let line = hello_line_v2_codec(
                "234567",
                1280,
                720,
                30000,
                codec,
                0,
                BitrateMode::Adaptive,
                fallback,
                "Galaxy S25+",
            );
            let hello = parse_hello(&line).unwrap();
            assert_eq!(
                (hello.codec, hello.codec_fallback),
                (codec, fallback),
                "{line}"
            );
            assert_eq!(hello.name, "Galaxy S25+");
        }

        // Rejeições: codec desconhecido, fallback com H.265
        // em uso, valor de fallback errado e campo repetido.
        for line in [
            "TOMA-CAM/2 234567 1280 720 30000 VP9 0 Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 MJPEG 0 Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H265 0 codecFallback=hevc Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 codecFallback=h264 Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 codecFallback= Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H264 0 codecFallback=hevc codecFallback=hevc Galaxy S25+",
            "TOMA-CAM/2 234567 1280 720 30000 H265 45 Galaxy S25+",
            "TOMA-CAM/1 234567 1280 720 30000 H265 Galaxy S25+",
        ] {
            assert!(parse_hello(line).is_none(), "{line}");
        }
        // Companheiro atual, sem campo nenhum, segue entrando.
        let hello = parse_hello("TOMA-CAM/2 234567 1280 720 30000 H264 0 Galaxy S25+").unwrap();
        assert_eq!(
            (hello.codec, hello.codec_fallback),
            (DirectCodec::H264, false)
        );
    }

    #[test]
    fn controle_hello_com_codec_novo() {
        // Sem codec, companheiro atual: fica o da sessão.
        assert_eq!(
            parse_control(b"HELLO 1280 720 0"),
            Some(DirectControl::Hello {
                width: 1280,
                height: 720,
                rotation: 0,
                bitrate_mode: None,
                codec: None,
                codec_fallback: None,
                fps_milli: None,
            })
        );
        // Token solto e campo codec=, os dois codecs.
        for (payload, codec) in [
            (&b"HELLO 1280 720 0 H265"[..], DirectCodec::H265),
            (b"HELLO 1280 720 0 H264", DirectCodec::H264),
            (b"HELLO 720 1280 90 codec=H265", DirectCodec::H265),
            (b"HELLO 720 1280 90 codec=hevc", DirectCodec::H265),
            (
                b"HELLO 720 1280 90 codec=H264 bitrateMode=fixed bitrateKbps=6000",
                DirectCodec::H264,
            ),
        ] {
            match parse_control(payload) {
                Some(DirectControl::Hello { codec: got, .. }) => assert_eq!(got, Some(codec)),
                other => panic!("HELLO com codec quebrou: {other:?}"),
            }
        }
        // Fallback no HELLO, com e sem token de codec.
        for payload in [
            &b"HELLO 1280 720 0 H264 codecFallback=hevc"[..],
            b"HELLO 1280 720 0 codecFallback=hevc",
        ] {
            match parse_control(payload) {
                Some(DirectControl::Hello {
                    codec,
                    codec_fallback,
                    ..
                }) => {
                    assert_eq!(codec, Some(DirectCodec::H264));
                    assert_eq!(codec_fallback, Some(true));
                }
                other => panic!("HELLO com fallback quebrou: {other:?}"),
            }
        }
        // Ida e volta pela carga montada.
        assert_eq!(
            parse_control(&control_hello_payload_codec(
                720,
                1280,
                90,
                DirectCodec::H265,
                false
            )),
            Some(DirectControl::Hello {
                width: 720,
                height: 1280,
                rotation: 90,
                bitrate_mode: None,
                codec: Some(DirectCodec::H265),
                codec_fallback: None,
                fps_milli: None,
            })
        );
        // Rejeições: codec desconhecido, repetido, fallback
        // contradizendo H.265 e token solto desconhecido.
        for payload in [
            &b"HELLO 1280 720 0 VP9"[..],
            b"HELLO 1280 720 0 codec=vp9",
            b"HELLO 1280 720 0 H264 H265",
            b"HELLO 1280 720 0 H265 codecFallback=hevc",
            b"HELLO 1280 720 0 codecFallback=h264",
            b"HELLO 1280 720 0 turbo",
        ] {
            assert!(parse_control(payload).is_none(), "{payload:?}");
        }
    }

    fn hevc_nal(nal_type: u8, body: &[u8]) -> Vec<u8> {
        // Cabeçalho de 2 bytes: forbidden zero, tipo nos 6
        // bits seguintes, camada e temporal zerados.
        let mut out = vec![0, 0, 0, 1, nal_type << 1, 1];
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn annexb_h265_flags_e_separador() {
        let vps = hevc_nal(32, &[1]);
        let sps = hevc_nal(33, &[2]);
        let pps = hevc_nal(34, &[3]);
        let sei = hevc_nal(39, &[4]);
        let idr = hevc_nal(20, &[0x80, 9]);
        let cra = hevc_nal(21, &[0x80, 9]);
        let trail = hevc_nal(1, &[0x80, 7]);
        let mut au_idr = vps.clone();
        au_idr.extend(&sps);
        au_idr.extend(&pps);
        au_idr.extend(&sei);
        au_idr.extend(&idr);
        assert_eq!(hevc_nal_types(&au_idr), vec![32, 33, 34, 39, 20]);
        assert_eq!(hevc_flags_for_au(&au_idr), FLAG_KEYFRAME | FLAG_CONFIG);
        assert_eq!(
            flags_for_au(DirectCodec::H265, &au_idr),
            FLAG_KEYFRAME | FLAG_CONFIG
        );
        assert_eq!(hevc_flags_for_au(&cra), FLAG_KEYFRAME);
        assert_eq!(hevc_flags_for_au(&trail), 0);
        let mut config = vps.clone();
        config.extend(&sps);
        config.extend(&pps);
        assert_eq!(hevc_flags_for_au(&config), FLAG_CONFIG);

        // Fluxo contínuo do x265: configuração e SEI colam no
        // quadro seguinte, slice de continuação fica na mesma
        // access unit, AUD abre a próxima.
        let continuation = hevc_nal(1, &[0x00, 8]);
        let aud = hevc_nal(35, &[0x50]);
        let mut stream = au_idr.clone();
        stream.extend(&trail);
        stream.extend(&continuation);
        stream.extend(&vps);
        stream.extend(&sps);
        stream.extend(&pps);
        stream.extend(&cra);
        stream.extend(&aud);
        stream.extend(&trail);
        let mut splitter = AnnexBAuSplitter::with_codec(DirectCodec::H265);
        let mut aus = Vec::new();
        for chunk in stream.chunks(3) {
            aus.extend(splitter.feed(chunk));
        }
        aus.extend(splitter.flush());
        assert_eq!(aus.len(), 4);
        assert_eq!(aus[0], au_idr);
        let mut second = trail.clone();
        second.extend(&continuation);
        assert_eq!(aus[1], second, "continuação não vira quadro falso");
        let mut third = vps;
        third.extend(&sps);
        third.extend(&pps);
        third.extend(&cra);
        assert_eq!(aus[2], third);
        let mut fourth = aud;
        fourth.extend(&trail);
        assert_eq!(aus[3], fourth);
    }
}

#[cfg(test)]
mod jitter_tests {
    use super::*;

    fn p95_abs_deviation_ms(times_us: &[i64], interval_us: i64) -> f64 {
        let mut devs: Vec<f64> = times_us
            .windows(2)
            .map(|w| ((w[1] - w[0]) - interval_us).abs() as f64 / 1000.0)
            .collect();
        devs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let idx = ((devs.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
        devs[idx.min(devs.len() - 1)]
    }

    fn stddev_interval_ms(times_us: &[i64]) -> f64 {
        let intervals: Vec<f64> = times_us
            .windows(2)
            .map(|w| (w[1] - w[0]) as f64 / 1000.0)
            .collect();
        let mean = intervals.iter().sum::<f64>() / intervals.len() as f64;
        let var = intervals
            .iter()
            .map(|v| (v - mean) * (v - mean))
            .sum::<f64>()
            / intervals.len() as f64;
        var.sqrt()
    }

    /// Chegada irregular simulada: captura a 30 fps, rede com
    /// atraso base de 20 ms mais variação determinística de
    /// 0 a 55 ms, rajadas e buracos, ordem preservada como no
    /// TCP. Antes é publicar na chegada; depois é o buffer
    /// de jitter publicando pelo carimbo. Os números saem no
    /// relatório e aqui viram asserção.
    #[test]
    fn jitter_estabiliza_intervalo_com_chegada_irregular() {
        let interval = 33_333i64;
        let frames = 300u64;
        let mut arrivals: Vec<i64> = Vec::new();
        let mut last_arrival = 0i64;
        let mut state = 0x2545_f491u64;
        for seq in 0..frames {
            // LCG determinístico, mesma prova em toda máquina.
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let jitter_ms = ((state >> 33) % 56) as i64;
            let capture = seq as i64 * interval;
            let arrival = (capture + 20_000 + jitter_ms * 1_000).max(last_arrival + 500);
            last_arrival = arrival;
            arrivals.push(arrival);
        }
        let before_p95 = p95_abs_deviation_ms(&arrivals, interval);
        let before_std = stddev_interval_ms(&arrivals);

        let mut playout = JitterPlayout::new(30_000);
        assert_eq!(playout.interval_us(), interval);
        assert_eq!(playout.target_delay_us(), 83_332);
        let mut published: Vec<i64> = Vec::new();
        let mut next_push = 0usize;
        let end = arrivals[frames as usize - 1] + 500_000;
        let mut now = 0i64;
        while now <= end && published.len() < frames as usize {
            while next_push < frames as usize && arrivals[next_push] <= now {
                playout.push(
                    next_push as u64,
                    next_push as i64 * interval,
                    arrivals[next_push],
                );
                next_push += 1;
            }
            while playout.pop_due(now).is_some() {
                published.push(now);
            }
            now += 1_000;
        }
        let after_p95 = p95_abs_deviation_ms(&published, interval);
        let after_std = stddev_interval_ms(&published);
        eprintln!(
            "jitter simulado 30 fps: antes p95 {before_p95:.1} ms desvio {before_std:.1} ms; depois p95 {after_p95:.1} ms desvio {after_std:.1} ms; publicados {} descartados {}",
            published.len(),
            playout.dropped
        );
        assert!(
            before_p95 > 15.0,
            "chegada tinha que ser irregular: {before_p95}"
        );
        assert!(after_p95 < 3.0, "p95 depois: {after_p95}");
        assert!(
            after_std < before_std / 4.0,
            "desvio {after_std} contra {before_std}"
        );
        assert_eq!(published.len() as u64 + playout.dropped, frames);
        assert!(playout.dropped <= 3, "descartados: {}", playout.dropped);
    }

    #[test]
    fn jitter_descarta_velho_e_reancora_depois_de_buraco() {
        let mut playout = JitterPlayout::new(30_000);
        // Rajada: dez quadros chegam juntos, fila tem teto e
        // os velhos contam descartados.
        for seq in 0..10u64 {
            playout.push(seq, seq as i64 * 33_333, 10_000);
        }
        assert_eq!(playout.queued(), JITTER_MAX_QUEUE);
        assert_eq!(playout.dropped, 4);
        // Publicação atrasada meio segundo: sai o mais novo
        // vencido, os do meio contam descartados, sem rajada.
        let seq = playout.pop_due(600_000).expect("quadro vencido");
        assert_eq!(seq, 9);
        assert_eq!(playout.dropped, 9);
        // Buraco da rede: próximo quadro chega 1 s depois do
        // carimbo esperado, sai na hora reancorando.
        playout.push(10, 333_330, 1_500_000);
        assert_eq!(playout.pop_due(1_500_000), Some(10));
        playout.push(11, 366_663, 1_510_000);
        assert_eq!(playout.pop_due(1_533_332), None);
        assert_eq!(playout.pop_due(1_533_333), Some(11));
        // Carimbo que volta é sessão nova: fila velha conta
        // descartada e a linha do tempo reancora.
        playout.push(12, 399_996, 1_540_000);
        playout.push(13, 0, 1_600_000);
        assert_eq!(playout.dropped, 10);
        assert_eq!(playout.pop_due(1_683_332), Some(13));
    }

    #[test]
    fn jitter_salto_de_carimbo_nao_congela_nem_descarta_em_massa() {
        // Carimbo de captura salta meio segundo para a
        // frente no meio do fluxo, deriva ou troca de
        // relógio do celular, e depois segue espaçado a
        // 30 fps. Sem reancorar para trás, o due do quadro
        // do salto ficava meio segundo no futuro, a imagem
        // congelava até lá e a fila no teto descartava os
        // seguintes em massa.
        let interval = 33_333i64;
        let mut playout = JitterPlayout::new(30_000);
        let mut published: Vec<(u64, i64)> = Vec::new();
        let mut capture = 0i64;
        let mut arrival = 0i64;
        for seq in 0..60u64 {
            if seq == 20 {
                capture += 500_000;
            }
            playout.push(seq, capture, arrival);
            // Publica tudo que venceu até a chegada do
            // próximo, como a thread de publicação faz.
            let until = arrival + interval;
            let mut now = arrival;
            while now < until {
                while let Some(done) = playout.pop_due(now) {
                    published.push((done, now));
                }
                now += 1_000;
            }
            capture += interval;
            arrival += interval;
        }
        // Drena o resto no ritmo.
        let mut now = arrival;
        while published.len() + playout.dropped as usize <= 60 && now < arrival + 1_000_000 {
            while let Some(done) = playout.pop_due(now) {
                published.push((done, now));
            }
            now += 1_000;
            if playout.queued() == 0 {
                break;
            }
        }
        eprintln!(
            "salto de carimbo: publicados {} descartados {}",
            published.len(),
            playout.dropped
        );
        assert_eq!(published.len() as u64 + playout.dropped, 60);
        assert!(
            playout.dropped <= 3,
            "salto não descarta em massa: {}",
            playout.dropped
        );
        // O quadro do salto publica no atraso alvo depois
        // da chegada dele, não meio segundo depois.
        let jump_arrival = 20 * interval;
        let jump_published = published
            .iter()
            .find(|(seq, _)| *seq == 20)
            .map(|(_, at)| *at)
            .expect("quadro do salto publicado");
        assert!(
            jump_published - jump_arrival <= 120_000,
            "salto publicou {} us depois da chegada",
            jump_published - jump_arrival
        );
        // E o fluxo depois do salto segue publicando no
        // ritmo, sem buraco de congelamento.
        let last = published.last().expect("publicou até o fim");
        assert_eq!(last.0, 59);
        assert!(
            last.1 - 59 * interval <= 200_000,
            "fim atrasado: {}",
            last.1
        );
    }

    #[test]
    fn jitter_deriva_de_carimbo_reancora_sem_travar() {
        // Deriva lenta: carimbo anda 36 ms por quadro com
        // chegada a 33,3 ms, o due foge para o futuro aos
        // poucos. A reancoragem segura o atraso perto do
        // alvo em vez de acumular até congelar; o que ela
        // não faz é publicar mais rápido que o carimbo
        // espaça, então algum descarte de fila continua
        // existindo com relógio 8 por cento rápido.
        // Simulação orientada a eventos, como a thread de
        // publicação: acorda no due, não só na chegada.
        let interval = 33_333i64;
        let frames = 300u64;
        let mut playout = JitterPlayout::new(30_000);
        let mut published = 0u64;
        let mut next_push = 0u64;
        let mut now = 0i64;
        let end = frames as i64 * interval + 1_000_000;
        while now <= end {
            while next_push < frames && next_push as i64 * interval <= now {
                let arrival = next_push as i64 * interval;
                playout.push(next_push, next_push as i64 * 36_000, arrival);
                assert!(
                    playout.next_due_us().map(|due| due - arrival).unwrap_or(0)
                        <= JITTER_MAX_FUTURE_US,
                    "due fugiu para o futuro no quadro {next_push}"
                );
                next_push += 1;
            }
            while playout.pop_due(now).is_some() {
                published += 1;
            }
            if next_push >= frames && playout.queued() == 0 {
                break;
            }
            now += 1_000;
        }
        eprintln!(
            "deriva de carimbo: publicados {published} descartados {}",
            playout.dropped
        );
        assert_eq!(published + playout.dropped, frames);
        assert!(published >= 240, "publicados com deriva: {published}");
    }
}

#[cfg(test)]
mod fps24_tests {
    use super::*;
    #[test]
    fn controlador_24_nao_julga_contra_30() {
        let mut rate = VideoAdaptiveRate::with_mode_target(BitrateMode::Adaptive, 24);
        assert_eq!(rate.observe_window(24, 1000), None);
        assert_eq!(rate.observe_window(24, 1000), Some(0));
        let mut fixed = VideoAdaptiveRate::with_mode_target(BitrateMode::Fixed { kbps: 6000 }, 24);
        for _ in 0..6 {
            assert_eq!(fixed.observe_window(24, 1000), None);
        }
        assert!(!fixed.fixed_warning());
        assert!(matches!(
            parse_control(b"HELLO 1920 1080 0 fps=24"),
            Some(DirectControl::Hello {
                fps_milli: Some(24000),
                ..
            })
        ));
    }
}
