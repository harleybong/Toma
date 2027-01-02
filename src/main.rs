//! Toma, gravador de vídeo e áudio para PC.
//! Interface GPUI idêntica à prévia aprovada em 2026-12-24:
//! janela livre com maximizar e tela cheia, menu superior,
//! três painéis, mixer vertical, barra de estado embaixo.
//!
//! Versão 1.4.0: gravação MKV com faixas separadas, retorno,
//! mixer, biblioteca, atualização pelo GitHub e Ko-fi nos
//! Ajustes. A prévia roda na taxa que a câmera entregar, em
//! entidade própria, sem redesenhar a tela inteira por quadro.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod audio_win;
// Câmera direta do celular pela rede local, prévia aprovada
// em 2026-12-26 e tela idêntica a previa-camera-direta.html.
mod direct_camera;
mod i18n;
mod library_clarity;
mod record;
mod update;
mod video_win;
mod windows;

use gpui::{
    canvas, div, point, prelude::*, px, rgb, size, AnyElement, App, Application, Bounds,
    ClipboardItem, Context, CursorStyle, Div, Entity, FocusHandle, FontWeight, RenderImage,
    TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use i18n::t;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use toma_core::{
    classify_capture_device, pick_tank_g_device, CaptureRole, Recorder, RecorderEvent,
    RecorderState,
};

const BG: u32 = 0x1c1917;
const PANEL: u32 = 0x1a1714;
const CENTER: u32 = 0x141110;
const BAR: u32 = 0x292524;
const CARD: u32 = 0x211d1a;
const BORDER: u32 = 0x35302b;
const TEXT: u32 = 0xe7e5e4;
const MUTED: u32 = 0xa8a29e;
const AMBER: u32 = 0xf59e0b;
const RED: u32 = 0xdc2626;

/// Log em Vídeos/Toma/toma.log, com reserva ao lado do app.
/// Erro ao gravar nunca fecha mudo: vira mensagem na tela e
/// linha aqui.
fn log_path() -> PathBuf {
    let dir = recordings_dir(0);
    let _ = std::fs::create_dir_all(&dir);
    dir.join("toma.log")
}

fn log_line(message: &str) {
    // Log enxuto: acima de 1 MiB gira para toma.log.1 antes
    // de anexar, nunca cresce sem limite no disco dele.
    let path0 = log_path();
    if std::fs::metadata(&path0).map(|m| m.len()).unwrap_or(0) > 1_048_576 {
        let _ = std::fs::rename(&path0, path0.with_extension("log.1"));
    }
    let path = log_path();
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(file, "[{secs}] {message}");
    }
}

/// Módulos do QR com cache de uma entrada pela carga
/// exata: o painel de pareamento redesenha a cada tique e
/// o QR só muda quando o código ou o endereço muda.
fn qr_modules_cached(payload: &str) -> Vec<bool> {
    static CACHE: Mutex<Option<(String, Vec<bool>)>> = Mutex::new(None);
    if let Ok(guard) = CACHE.lock() {
        if let Some((text, modules)) = &*guard {
            if text == payload {
                return modules.clone();
            }
        }
    }
    let modules: Vec<bool> = qrcode::QrCode::new(payload.as_bytes())
        .map(|qr| {
            qr.to_colors()
                .into_iter()
                .map(|c| c == qrcode::Color::Dark)
                .collect()
        })
        .unwrap_or_default();
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((payload.to_string(), modules.clone()));
    }
    modules
}

/// Identidade do cache de codificadores: computador e
/// ffmpeg exato (caminho, tamanho e data). Sem ffmpeg, sem
/// cache e sem teste, igual a antes.
fn encoder_cache_key() -> Option<String> {
    let ffmpeg = record::find_ffmpeg()?;
    let meta = std::fs::metadata(&ffmpeg).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let computer = std::env::var("COMPUTERNAME").unwrap_or_default();
    Some(format!(
        "{computer}|{}|{}|{mtime}",
        ffmpeg.display(),
        meta.len()
    ))
}

fn encoder_cache_path() -> PathBuf {
    config_path().with_file_name("codificadores-cache.txt")
}

fn load_encoder_cache(key: &str) -> Option<[Option<bool>; 8]> {
    let text = std::fs::read_to_string(encoder_cache_path()).ok()?;
    let mut lines = text.lines();
    if lines.next()? != key {
        return None;
    }
    let values = lines.next()?;
    let mut out = [None; 8];
    for (i, part) in values.split(',').enumerate() {
        if i >= 8 {
            break;
        }
        out[i] = match part {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        };
    }
    if out.iter().any(|v| v.is_none()) {
        return None;
    }
    Some(out)
}

fn save_encoder_cache(key: &str, values: &[Option<bool>; 8]) {
    let encoded: Vec<&str> = values
        .iter()
        .map(|v| match v {
            Some(true) => "1",
            Some(false) => "0",
            None => "?",
        })
        .collect();
    let path = encoder_cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, format!("{key}\n{}\n", encoded.join(",")));
}

/// Marcadores virando capítulos no MKV: remux com cópia de
/// todas as faixas e metadado ffmetadata, temporário ao lado
/// e troca só no fim. Falha mantém o arquivo original.
fn apply_chapters(out: &std::path::Path, ffmetadata: &str) -> Result<(), String> {
    let ffmpeg = record::find_ffmpeg().ok_or("ffmpeg não encontrado")?;
    let meta_path = out.with_extension("capitulos.txt");
    std::fs::write(&meta_path, ffmetadata).map_err(|e| format!("escrever capítulos: {e}"))?;
    let tmp = out.with_extension("capitulos.mkv");
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args([
        "-y",
        "-i",
        &out.to_string_lossy(),
        "-i",
        &meta_path.to_string_lossy(),
        "-map",
        "0",
        "-map_metadata",
        "1",
        "-codec",
        "copy",
        &tmp.to_string_lossy(),
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let result = cmd.output().map_err(|e| format!("capítulos: {e}"));
    let _ = std::fs::remove_file(&meta_path);
    let output = result?;
    if !output.status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap_or("ffmpeg recusou os capítulos")
            .to_string());
    }
    std::fs::rename(&tmp, out).map_err(|e| format!("trocar arquivo com capítulos: {e}"))
}

/// Motivo de saída registrado antes de encerrar, para o log
/// final dizer por que o Toma fechou e nunca fechar calado:
/// fechamento normal, sair pela bandeja, janela destruída,
/// segunda instância ou pânico no laço principal.
static MOTIVO_SAIDA: Mutex<Option<&'static str>> = Mutex::new(None);

fn marcar_motivo_saida(motivo: &'static str) {
    if let Ok(mut guard) = MOTIVO_SAIDA.lock() {
        if guard.is_none() {
            *guard = Some(motivo);
        }
    }
    log_line(&format!("saída: {motivo}"));
}

fn motivo_saida() -> &'static str {
    MOTIVO_SAIDA
        .lock()
        .ok()
        .and_then(|guard| *guard)
        .unwrap_or("laço principal terminou sem motivo registrado")
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let nome = thread.name().unwrap_or("(sem nome)");
        let local = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "local desconhecido".to_string());
        let mensagem = if let Some(texto) = info.payload().downcast_ref::<&str>() {
            texto.to_string()
        } else if let Some(texto) = info.payload().downcast_ref::<String>() {
            texto.clone()
        } else {
            "pânico sem mensagem".to_string()
        };
        // Backtrace forçado mesmo sem RUST_BACKTRACE: no
        // notebook é a única prova de onde quebrou. Símbolos
        // podem vir reduzidos no release com strip.
        let backtrace = std::backtrace::Backtrace::force_capture();
        log_line(&format!(
            "pânico na thread {nome} em {local}: {mensagem}\nbacktrace:\n{backtrace}"
        ));
    }));
}

// ---------- Prévia fluida, entidade própria ----------

/// Estado dividido entre a thread da prévia, a bomba de
/// gravação e a tela. Taxas em milésimos de quadro por segundo
/// para caber em atômico sem trava.
struct PreviewShared {
    source: Mutex<Option<Arc<video_win::FrameSlot>>>,
    image: Mutex<Option<Arc<RenderImage>>>,
    /// Quadros já pintados esperando sair do atlas do GPUI.
    /// Cada RenderImage novo tem id novo e paint_image guarda
    /// a textura no atlas até drop_image: sem liberar os
    /// velhos, a prévia a 30 fps vazava memória até o OOM
    /// que derrubou o Toma gravando em 2026-12-31, log com
    /// ffmpeg Cannot allocate memory e processo sem linha
    /// de saída. Fila de dois: o mais velho sai quando o
    /// terceiro entra, longe da cena ainda na tela.
    painted: Mutex<std::collections::VecDeque<Arc<RenderImage>>>,
    version: AtomicU64,
    active: AtomicBool,
    dark: AtomicBool,
    has_frame: AtomicBool,
    camera_fps_milli: AtomicU32,
    preview_fps_milli: AtomicU32,
    frame_w: AtomicU32,
    frame_h: AtomicU32,
    /// Tamanho real da área central medido no canvas, em bits
    /// de f32. É o que permite ao selo de fps acompanhar o
    /// retângulo da imagem no desenho seguinte, sem
    /// porcentagem encadeada nem layout novo.
    area_w_bits: AtomicU32,
    area_h_bits: AtomicU32,
    negotiated_fps_milli: AtomicU32,
    encoder_label: Mutex<String>,
    recording: AtomicBool,
    rec_written: AtomicU64,
    rec_unique: AtomicU64,
    rec_duplicated: AtomicU64,
    rec_dropped: AtomicU64,
    /// Guias de enquadramento e espelho, só na prévia:
    /// 0 sem guias, 1 terços, 2 área segura e centro.
    guides: AtomicU32,
    mirror: AtomicBool,
}

impl PreviewShared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            source: Mutex::new(None),
            image: Mutex::new(None),
            painted: Mutex::new(std::collections::VecDeque::new()),
            version: AtomicU64::new(0),
            active: AtomicBool::new(true),
            dark: AtomicBool::new(false),
            has_frame: AtomicBool::new(false),
            camera_fps_milli: AtomicU32::new(0),
            preview_fps_milli: AtomicU32::new(0),
            frame_w: AtomicU32::new(0),
            frame_h: AtomicU32::new(0),
            area_w_bits: AtomicU32::new(0),
            area_h_bits: AtomicU32::new(0),
            negotiated_fps_milli: AtomicU32::new(0),
            encoder_label: Mutex::new("NVENC".to_string()),
            recording: AtomicBool::new(false),
            rec_written: AtomicU64::new(0),
            rec_unique: AtomicU64::new(0),
            rec_duplicated: AtomicU64::new(0),
            rec_dropped: AtomicU64::new(0),
            guides: AtomicU32::new(0),
            mirror: AtomicBool::new(false),
        })
    }
    fn fps(milli: &AtomicU32) -> f64 {
        milli.load(Ordering::Relaxed) as f64 / 1000.0
    }
}

/// Thread da prévia: dorme esperando quadro novo da câmera,
/// reduz para no máximo 960 por 540 fora da interface e só
/// então avisa a entidade da prévia. Era o relógio de 100 ms da
/// interface redesenhando a tela inteira: 10 quadros por
/// segundo na prévia, a sensação de travado que ele relatou.
fn spawn_preview_thread(shared: Arc<PreviewShared>) {
    std::thread::Builder::new()
        .name("toma-previa".to_string())
        .spawn(move || loop {
            // Pânico na prévia reinicia a thread com log, não
            // mata a prévia calada nem derruba o processo.
            let shared_loop = Arc::clone(&shared);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                preview_loop(shared_loop)
            }));
            if result.is_err() {
                log_line("pânico capturado na thread da prévia, reiniciando a prévia");
                std::thread::sleep(Duration::from_millis(200));
            }
        })
        .ok();
}

fn preview_loop(shared: Arc<PreviewShared>) {
    let mut last_seq: u64 = 0;
    let mut delivered_at: Option<(u64, std::time::Instant)> = None;
    let mut shown: u64 = 0;
    let mut shown_at = std::time::Instant::now();
    let mut blank_since: Option<std::time::Instant> = None;
    loop {
        let slot = shared.source.lock().ok().and_then(|s| s.clone());
        let Some(slot) = slot else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let Some(frame) = slot.wait_next(last_seq, Duration::from_millis(200)) else {
            // Câmera parou de entregar: a taxa cai para
            // zero no diagnóstico, sem número velho.
            if let Some((_, at)) = delivered_at {
                if at.elapsed() > Duration::from_secs(2) {
                    shared.camera_fps_milli.store(0, Ordering::Relaxed);
                    shared.preview_fps_milli.store(0, Ordering::Relaxed);
                }
            }
            continue;
        };
        last_seq = frame.seq;
        let now = std::time::Instant::now();
        match delivered_at {
            None => delivered_at = Some((frame.seq, now)),
            Some((seq0, at0)) => {
                let dt = now.duration_since(at0).as_secs_f64();
                if dt >= 0.5 {
                    let fps = (frame.seq - seq0) as f64 / dt;
                    shared
                        .camera_fps_milli
                        .store((fps * 1000.0) as u32, Ordering::Relaxed);
                    delivered_at = Some((frame.seq, now));
                }
            }
        }
        shared.frame_w.store(frame.width, Ordering::Relaxed);
        shared.frame_h.store(frame.height, Ordering::Relaxed);
        shared.has_frame.store(true, Ordering::Relaxed);
        if !shared.active.load(Ordering::Relaxed) {
            continue;
        }
        // Aviso de quadro mudo, sustentado por cerca de
        // 5 segundos. Baixa luz com ruído não é mudo.
        if toma_core::frame_is_blank(&frame.pixels) {
            let since = *blank_since.get_or_insert(now);
            shared.dark.store(
                now.duration_since(since) > Duration::from_secs(5),
                Ordering::Relaxed,
            );
        } else {
            blank_since = None;
            shared.dark.store(false, Ordering::Relaxed);
        }
        let (w, h, mut pixels) =
            toma_core::downscale_bgra_preview(&frame.pixels, frame.width, frame.height, 960, 540);
        // Espelho só na prévia: inverte a cópia reduzida que
        // vai para a tela. O quadro da câmera e a gravação
        // nunca passam por aqui.
        if shared.mirror.load(Ordering::Relaxed) && w > 1 {
            let row = w as usize * 4;
            for y in 0..h as usize {
                let start = y * row;
                for x in 0..(w as usize / 2) {
                    let a = start + x * 4;
                    let b = start + (w as usize - 1 - x) * 4;
                    for c in 0..4 {
                        pixels.swap(a + c, b + c);
                    }
                }
            }
        }
        if let Some(buffer) = image::ImageBuffer::from_raw(w, h, pixels) {
            if let Ok(mut slot_img) = shared.image.lock() {
                *slot_img = Some(Arc::new(RenderImage::new(smallvec::smallvec![
                    image::Frame::new(buffer)
                ])));
            }
            shared.version.fetch_add(1, Ordering::Relaxed);
            shown += 1;
            let dt = now.duration_since(shown_at).as_secs_f64();
            if dt >= 0.5 {
                shared
                    .preview_fps_milli
                    .store(((shown as f64 / dt) * 1000.0) as u32, Ordering::Relaxed);
                shown = 0;
                shown_at = now;
            }
        }
    }
}

/// Prévia desenhada na entidade principal, estrutura provada
/// até a 0.1.6. A entidade própria com cadeia de porcentagem
/// dentro de posição absoluta colapsou no PC dele na 1.0.0 e
/// de novo na 1.0.1, imagem sumida e texto em coluna. Aqui a
/// imagem é filha direta do contêiner flexível do centro, sem
/// entidade filha, sem absoluto em volta e sem porcentagem
/// encadeada. O relógio de quadro novo avisa a entidade
/// principal, que redesenha a 30 por segundo com a imagem já
/// reduzida fora da interface.
///
/// Proporção real da fonte, 16:9, 4:3, 21:9, 9:16 ou outra:
/// a pintura já era Contain nos limites reais do canvas. O
/// que acompanha o retângulo da imagem agora é o fundo preto,
/// a moldura e os selos, em vez da área central inteira. A
/// estrutura é a mesma de antes, só a conta muda: o canvas
/// mede a área no prepaint e guarda o tamanho, e o desenho
/// seguinte posiciona os selos pelo retângulo calculado no
/// núcleo. Trocar de fonte ou formato muda a proporção no
/// desenho seguinte, quadro novo redesenha na hora; mudar o
/// tamanho da janela acerta imagem e moldura na pintura e os
/// selos no desenho seguinte.
fn preview_element(shared: &Arc<PreviewShared>) -> Div {
    let image = shared.image.lock().ok().and_then(|i| i.clone());
    let dark = shared.dark.load(Ordering::Relaxed);
    let has_frame = shared.has_frame.load(Ordering::Relaxed);
    let w = shared.frame_w.load(Ordering::Relaxed);
    let h = shared.frame_h.load(Ordering::Relaxed);
    let camera_fps = PreviewShared::fps(&shared.camera_fps_milli);
    let preview_fps = PreviewShared::fps(&shared.preview_fps_milli);
    let encoder = shared
        .encoder_label
        .lock()
        .map(|e| e.clone())
        .unwrap_or_else(|_| "NVENC".into());
    let recording = shared.recording.load(Ordering::Relaxed);
    let badge = if has_frame {
        format!(
            "{w}x{h} · {} {camera_fps:.1} fps · {} {preview_fps:.1} fps",
            t("câmera"),
            t("prévia")
        )
    } else {
        t("Sem imagem da câmera ainda").to_string()
    };
    // Retângulo real da imagem: proporção da imagem pintada,
    // que é a da fonte, direta ou do Windows, dentro da área
    // medida pelo canvas. Sem imagem ou sem medida ainda, os
    // selos ficam nos cantos de antes e o fundo segue preto.
    let has_image = image.is_some();
    let (src_w, src_h) = match &image {
        Some(img) => {
            let s = img.size(0);
            (i32::from(s.width) as f32, i32::from(s.height) as f32)
        }
        None => (w as f32, h as f32),
    };
    let area_w = f32::from_bits(shared.area_w_bits.load(Ordering::Relaxed));
    let area_h = f32::from_bits(shared.area_h_bits.load(Ordering::Relaxed));
    let rect = if has_image {
        toma_core::contain_rect(area_w, area_h, src_w, src_h)
    } else {
        None
    };
    // Largura estimada dos selos a 11 px, só para não se
    // sobreporem num retângulo estreito, 9:16 em janela
    // pequena: o do codificador desce uma linha dentro do
    // retângulo e o de fps não passa da borda da área.
    let badge_w = badge.chars().count() as f32 * 6.0 + 16.0;
    let encoder_w = encoder.chars().count() as f32 * 6.0 + 16.0;
    let (badge_top, badge_left, encoder_top, encoder_right, rec_bottom, rec_left) = match rect {
        Some((x, y, rw, rh)) => (
            y + 10.,
            (x + 10.).min((area_w - badge_w - 10.).max(10.)),
            if rw < badge_w + encoder_w + 30. {
                y + 42.
            } else {
                y + 10.
            },
            (area_w - x - rw).max(0.) + 10.,
            (area_h - y - rh).max(0.) + 10.,
            x + 10.,
        ),
        None => (10., 10., 10., 10., 10., 10.),
    };
    let shared_for_canvas = Arc::clone(shared);
    let shared_for_paint = Arc::clone(shared);
    div()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .relative()
            .overflow_hidden()
            // Com imagem, fora do retângulo é o fundo do painel
            // central; o preto fica só atrás da imagem, pintado
            // pelo canvas. Sem imagem, preto na área toda como
            // antes, estado de espera não muda.
            .bg(rgb(if has_image { CENTER } else { 0x000000 }))
            .when_some(image, |d, image| {
                // Canvas nos limites reais, sem porcentagem:
                // size_full aqui colapsava a prévia no PC dele.
                d.child(
                    canvas(
                        move |bounds, _, _| {
                            // Mede a área real para os selos do
                            // desenho seguinte acompanharem o
                            // retângulo da imagem.
                            shared_for_canvas.area_w_bits.store(
                                f32::from(bounds.size.width).to_bits(),
                                Ordering::Relaxed,
                            );
                            shared_for_canvas.area_h_bits.store(
                                f32::from(bounds.size.height).to_bits(),
                                Ordering::Relaxed,
                            );
                        },
                        move |bounds, _, window, _| {
                            let iw = f32::from(bounds.size.width);
                            let ih = f32::from(bounds.size.height);
                            let src = image.size(0);
                            let sw = i32::from(src.width) as f32;
                            let sh = i32::from(src.height) as f32;
                            let Some((rx, ry, dw, dh)) =
                                toma_core::contain_rect(iw, ih, sw, sh)
                            else {
                                return;
                            };
                            let x = f32::from(bounds.origin.x) + rx;
                            let y = f32::from(bounds.origin.y) + ry;
                            let rect_bounds = Bounds {
                                origin: point(px(x), px(y)),
                                size: size(px(dw), px(dh)),
                            };
                            // Fundo preto e moldura só no
                            // retângulo da imagem, na proporção
                            // real da fonte, sem cortar nem
                            // esticar.
                            window.paint_quad(gpui::fill(rect_bounds, rgb(0x000000)));
                            // Libera do atlas os quadros
                            // velhos da prévia, senão cada
                            // quadro novo vaza uma textura.
                            if let Ok(mut painted) = shared_for_paint.painted.lock() {
                                if painted.back().map(|old| old.id) != Some(image.id) {
                                    painted.push_back(Arc::clone(&image));
                                    while painted.len() > 2 {
                                        if let Some(old) = painted.pop_front() {
                                            let _ = window.drop_image(old);
                                        }
                                    }
                                }
                            }
                            let _ = window.paint_image(
                                rect_bounds,
                                gpui::Corners::default(), image, 0, false);
                            window.paint_quad(gpui::outline(
                                rect_bounds,
                                rgb(0x44403c),
                                gpui::BorderStyle::default(),
                            ));
                            // Guias de enquadramento só na
                            // prévia, sobre o retângulo real da
                            // imagem: terços ou área segura e
                            // centro. Nunca entram no arquivo.
                            let guides = shared_for_paint.guides.load(Ordering::Relaxed);
                            if guides > 0 {
                                let line = |lx: f32, ly: f32, lw: f32, lh: f32, window: &mut Window| {
                                    window.paint_quad(gpui::fill(
                                        Bounds {
                                            origin: point(px(x + lx * dw), px(y + ly * dh)),
                                            size: size(px((lw * dw).max(1.0)), px((lh * dh).max(1.0))),
                                        },
                                        gpui::rgba(0xf59e0b88),
                                    ));
                                };
                                if guides == 1 {
                                    for f in [1.0f32 / 3.0, 2.0 / 3.0] {
                                        line(f, 0.0, 0.0, 1.0, window);
                                        line(0.0, f, 1.0, 0.0, window);
                                    }
                                } else {
                                    line(0.05, 0.05, 0.90, 0.0, window);
                                    line(0.05, 0.95, 0.90, 0.0, window);
                                    line(0.05, 0.05, 0.0, 0.90, window);
                                    line(0.95, 0.05, 0.0, 0.90, window);
                                    line(0.5, 0.42, 0.0, 0.16, window);
                                    line(0.42, 0.5, 0.16, 0.0, window);
                                }
                            }
                        },
                    )
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.)),
                )
            })
            .child(
                div()
                    .absolute()
                    .top(px(badge_top))
                    .left(px(badge_left))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(gpui::rgba(0x000000bb))
                    .text_size(px(11.))
                    .whitespace_nowrap()
                    .child(badge),
            )
            .child(
                div()
                    .absolute()
                    .top(px(encoder_top))
                    .right(px(encoder_right))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(gpui::rgba(0x000000bb))
                    .text_color(rgb(0xfbbf24))
                    .text_size(px(11.))
                    .whitespace_nowrap()
                    .child(encoder),
            )
            .when(recording, |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(rec_bottom))
                        .left(px(rec_left))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(gpui::rgba(0x000000bb))
                        .text_size(px(11.))
                        .child(format!(
                            "{} {} · {} {} · {} {}",
                            shared.rec_unique.load(Ordering::Relaxed),
                            t("quadros únicos"),
                            shared.rec_duplicated.load(Ordering::Relaxed),
                            t("duplicados"),
                            shared.rec_dropped.load(Ordering::Relaxed),
                            t("descartados")
                        )),
                )
            })
            .when(!has_frame || dark, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(px(16.))
                        .right(px(16.))
                        .bottom(px(16.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .px_4()
                        .py_3()
                        .rounded_md()
                        .bg(gpui::rgba(0x000000cc))
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .child(t("Sem imagem da câmera ainda").to_string()),
                        )
                        .child(
                            div()
                                .text_color(rgb(MUTED))
                                .text_center()
                                .child(t("A câmera foi detectada, mas não está mandando imagem. Abra a câmera no S25+, confira se ele está transmitindo para o Windows e libere a permissão de câmera se o Windows pedir.").to_string()),
                        ),
                )
            })
}

/// Medidor na sua entidade, relógio próprio de 33 ms, sem
/// roubar quadro da prévia nem redesenhar a tela inteira.
struct MeterView {
    source: Arc<Mutex<Option<audio_win::PeakHandle>>>,
    smoothed_db: f32,
}

impl MeterView {
    fn new(source: Arc<Mutex<Option<audio_win::PeakHandle>>>, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| loop {
            // Medidor sem fonte e já no piso dorme: acordar a
            // 30 fps para desenhar silêncio é relógio à toa.
            let idle = this
                .read_with(cx, |meter, _| {
                    meter.smoothed_db <= -59.0
                        && meter.source.lock().map(|s| s.is_none()).unwrap_or(true)
                })
                .unwrap_or(false);
            cx.background_executor()
                .timer(Duration::from_millis(if idle { 250 } else { 33 }))
                .await;
            if this
                .update(cx, |meter, cx| {
                    let peak = meter
                        .source
                        .lock()
                        .ok()
                        .and_then(|s| s.clone())
                        .map(|h| h.peak_db())
                        .unwrap_or(f32::NEG_INFINITY);
                    // Sobe na hora, desce suave até o pico atual
                    // ou o silêncio. Pico velho já vem como
                    // menos infinito do PeakHandle.
                    meter.smoothed_db = toma_core::meter_next_db(meter.smoothed_db, peak, 0.033);
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
        })
        .detach();
        Self {
            source,
            smoothed_db: -60.0,
        }
    }
}

impl Render for MeterView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let handle = self.source.lock().ok().and_then(|s| s.clone());
        let peak = handle
            .as_ref()
            .map(|h| h.peak_db())
            .unwrap_or(f32::NEG_INFINITY);
        let clipped = handle.as_ref().map(|h| h.clipped()).unwrap_or(false);
        // Mostra o valor com decaimento, nunca o pico cru
        // guardado: era o max com o pico que congelava o
        // medidor no último valor quando a captura parava.
        let _ = peak;
        let shown = self.smoothed_db;
        let fill = ((shown + 48.0) / 48.0).clamp(0.0, 1.0) * 190.0;
        let color = if clipped || shown > -6.0 {
            0xf87171
        } else if shown >= -12.0 {
            0x4ade80
        } else {
            0x22c55e
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .child(
                div()
                    .w(px(14.))
                    .h(px(190.))
                    .rounded_md()
                    .bg(rgb(0x0c0a09))
                    .flex()
                    .flex_col()
                    .justify_end()
                    .child(div().w(px(14.)).h(px(fill)).rounded_md().bg(rgb(color))),
            )
            .child(
                div()
                    .w(px(64.))
                    .text_center()
                    .text_size(px(11.))
                    .text_color(rgb(if clipped { 0xf87171 } else { 0x4ade80 }))
                    .font_weight(FontWeight::BOLD)
                    .child(if shown > toma_core::METER_FLOOR_DB + 1.0 {
                        format!("{shown:.1} dB")
                    } else {
                        t("silêncio").to_string()
                    }),
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Record,
    Tuner,
    Library,
    Settings,
}

/// Painel de clareza em gravação pronta, na Biblioteca.
struct ClarityPanel {
    name: String,
    probe: Option<library_clarity::Probe>,
    track: usize,
    error: String,
    result: String,
    job: Option<Arc<library_clarity::JobShared>>,
}

/// Painel de separar faixas de áudio da gravação escolhida.
struct SplitPanel {
    name: String,
    probe: Option<library_clarity::Probe>,
    selected: Vec<bool>,
    format: usize,
    out_dir: String,
    error: String,
    result: String,
    job: Option<Arc<library_clarity::JobShared>>,
}

struct Toma {
    tab: Tab,
    recorder: Recorder,
    about_open: bool,
    open_menu: Option<usize>,
    settings_category: usize,
    // Ajustes interativos, estado guardado no app.
    encoder: usize,
    /// Escolha manual guardada: respeitada quando ainda
    /// funciona neste computador. Sem ela, a abertura escolhe
    /// sozinha o melhor codificador disponível.
    encoder_manual: bool,
    encoder_auto_done: bool,
    quality: usize,
    broadcast_camera: bool,
    broadcast_voice: bool,
    record_raw_voice: bool,
    record_dry_tank: bool,
    tank_loopback: bool,
    tank_exclusive: bool,
    mic_exclusive: bool,
    tank_gain_db: i32,
    mic_gain_db: i32,
    selected_camera: Option<String>,
    camera_enabled: bool,
    camera_on_launch: bool,
    camera_start_pending: bool,
    ask_name: bool,
    name_prompt: Option<(PathBuf, String, String)>,
    library_search: String,
    library_newest: bool,
    library_selected: Option<String>,
    rename_target: Option<(String, String, String)>,
    delete_target: Option<String>,
    details_target: Option<String>,
    clarity_target: Option<ClarityPanel>,
    split_target: Option<SplitPanel>,
    split_folder_pick: Option<mpsc::Receiver<Option<String>>>,
    library_clarity_two_pass: bool,
    split_format: usize,
    split_folder: String,
    text_focus: usize,
    /// Foco real do GPUI: sem isto o on_key_down da raiz
    /// nunca recebe tecla, porque o despacho segue o
    /// elemento focado e nada era focável. A raiz guarda o
    /// foco e os campos clicados chamam window.focus aqui.
    focus_handle: FocusHandle,
    /// Cursor e âncora de seleção do campo ativo, em bytes.
    text_cursor: usize,
    text_anchor: Option<usize>,
    devices_loaded: bool,
    file_naming: usize,
    shortcut_record: usize,
    fullscreen_on_launch: bool,
    close_to_tray: bool,
    launch_with_windows: bool,
    update: Arc<update::UpdateShared>,
    update_phase_seen: String,
    /// Atualização automática guardada: confere ao abrir e
    /// baixa sozinha, instala ao fechar ou com um toque,
    /// nunca no meio de uma gravação.
    auto_update: bool,
    /// Instalador da atualização já aberto nesta sessão,
    /// para fechar e parar gravação não abrirem duas vezes.
    update_install_started: bool,
    /// Atualização pronta chegou gravando e espera parar.
    update_waiting_recording: bool,
    tank_capture: Option<audio_win::LiveCapture>,
    mic_capture: Option<audio_win::LiveCapture>,
    broadcast_capture: Option<audio_win::LiveCapture>,
    camera: Option<video_win::LiveCamera>,
    /// Receptor da câmera direta. Sem manter pareamento,
    /// ligado só a pedido pelo botão Parear celular: abrir o
    /// Toma não escuta a rede nem chama o celular. Com manter
    /// pareamento ligado, já escuta ao abrir com o código
    /// guardado, sem ligar a câmera do celular até ele
    /// conectar por conta própria.
    direct_receiver: Option<direct_camera::DirectCameraReceiver>,
    direct_pairing_open: bool,
    /// A fonte de vídeo escolhida é a câmera direta, guardado
    /// entre aberturas.
    direct_selected: bool,
    /// Manter pareamento com o celular, código e nome
    /// guardados na config. O código nunca vai para o log.
    direct_keep_pairing: bool,
    direct_saved_code: Option<String>,
    direct_saved_name: Option<String>,
    /// Receptor escutando ao abrir pelo pareamento guardado:
    /// a primeira conexão é aceita e vira a fonte, sem QR
    /// novo. Desligar a câmera ou esquecer o aparelho tira
    /// isto, para reconexão automática não religar sozinha
    /// o que a pessoa desligou.
    direct_auto_accept: bool,
    /// Último estado visto da câmera direta, para avisar uma
    /// vez por conexão, queda e reconexão.
    direct_seen: String,
    /// Aviso do bitrate fixo já mostrado nesta sequência:
    /// banner uma vez quando entra, de novo só se sair e
    /// voltar.
    direct_fixed_warning_seen: bool,
    direct_lan_ip: Option<String>,
    /// Afinador em aba própria lendo o Tank-G. Abrir a aba
    /// liga a detecção, sair desliga. Modo cromático ou
    /// afinação específica e corda alvo guardados, referência
    /// A4 guardada.
    tuner_open: bool,
    tuner_a4: i32,
    /// 0 é cromático, 1 a 7 é índice em TUNINGS mais um.
    tuner_mode: usize,
    /// Corda alvo escolhida, None é detecção automática.
    tuner_string: Option<usize>,
    tuner_reading: Arc<Mutex<Option<(toma_core::tuner::TunerReading, Instant)>>>,
    tuner_source: Arc<Mutex<Option<audio_win::TunerHandle>>>,
    tuner_stop: Arc<AtomicBool>,
    tuner_a4_shared: Arc<AtomicU32>,
    devices_rx: Option<mpsc::Receiver<Devices>>,
    scan_in_flight: bool,
    /// Só varredura manual mostra Atualizando fontes. A
    /// periódica é silenciosa: trocar o texto do botão a
    /// cada 3 s fazia o painel piscar, captura dele.
    scan_manual: bool,
    /// Atualizar fontes pedido enquanto uma varredura já
    /// rodava: roda de novo logo que ela voltar.
    refresh_queued: bool,
    /// Varredura comum pedida durante outra, por exemplo ao
    /// parar de gravar com uma varredura em andamento.
    scan_queued: bool,
    /// Última enumeração de cada tipo falhou no COM: lista
    /// inconclusiva, mantém o que estava e não derruba nada.
    audio_enum_failed: bool,
    render_enum_failed: bool,
    camera_enum_failed: bool,
    /// Aviso da barra de estado com prazo: mensagem nova fica
    /// alguns segundos e depois a barra volta ao estado das
    /// fontes, em vez de aviso velho ficar para sempre ou
    /// aviso novo nunca aparecer.
    status_seen: String,
    status_until: Option<Instant>,
    selected_tank_device: Option<String>,
    selected_voice_device: Option<String>,
    tank_error: Option<String>,
    voice_error: Option<String>,
    // Retorno de áudio, só escuta, desligado por padrão.
    monitor_tank: bool,
    monitor_voice: bool,
    tank_muted: bool,
    voice_muted: bool,
    monitor_volume: f32,
    mix_cleanup: bool,
    /// Clareza de voz com isolamento por IA, só na voz da
    /// mistura e do retorno. Ligada por padrão, pausada
    /// sozinha quando a voz vem do Broadcast já processado.
    voice_clarity: bool,
    voice_clarity_amount: f32,
    voice_clarity_model: usize,
    /// Compensação de afinação do Tank-G, só na mistura e
    /// no retorno. Zero é desligado e a faixa separada
    /// continua fiel em qualquer valor.
    tank_pitch_semitones: f32,
    tank_pitch_cents: i32,
    save_settings: bool,
    monitor_output: Option<audio_win::MonitorOutput>,
    /// Abertura do retorno em andamento fora da interface.
    /// O resultado volta por este canal e o relógio lento
    /// aplica, nunca o clique espera a saída abrir.
    monitor_opening: Option<mpsc::Receiver<Result<audio_win::MonitorOutput, String>>>,
    /// Saída pedida na abertura em andamento.
    monitor_opening_device: Option<Option<String>>,
    monitor_opening_since: Option<Instant>,
    /// Saída pedida na saída já aberta, para trocar de
    /// dispositivo sem fechar e abrir à toa.
    monitor_output_device: Option<Option<String>>,
    /// Depois de uma falha, não tenta abrir de novo a cada
    /// varredura: só clique explícito no retorno ou troca de
    /// saída tenta outra vez. Desconexão tem trava própria
    /// que solta quando a saída volta.
    monitor_blocked: bool,
    monitor_blocked_disconnect: bool,
    monitor_retry_at: Option<Instant>,
    monitor_retry_attempts: u32,
    selected_output_device: Option<String>,
    render_devices: Vec<audio_win::AudioDevice>,
    monitor_error: Option<String>,
    error_banner: Option<String>,
    audio_devices: Vec<audio_win::AudioDevice>,
    cameras: Vec<String>,
    status: String,
    frame_size: (u32, u32),
    folder_pick: Option<mpsc::Receiver<Option<String>>>,
    preview_shared: Arc<PreviewShared>,
    tank_meter: Entity<MeterView>,
    voice_meter: Entity<MeterView>,
    tank_meter_source: Arc<Mutex<Option<audio_win::PeakHandle>>>,
    voice_meter_source: Arc<Mutex<Option<audio_win::PeakHandle>>>,
    folder_path: String,
    folder_edit: String,
    /// Resultado do teste real de cada codificador por
    /// hardware neste computador. None é ainda testando.
    encoder_ok: Arc<Mutex<[Option<bool>; 8]>>,
    rec_fps: u32,
    quit_requested: bool,
    /// O tratador de fechar a janela já foi registrado uma
    /// vez; registrar a cada desenho trocava o callback no
    /// meio do caminho de fechamento.
    should_close_registered: bool,
    tray_rebuild: bool,
    fullscreen_pending: bool,
    probe_cache: std::collections::HashMap<String, (String, String)>,
    #[cfg(windows)]
    tray: Option<tray_icon::TrayIcon>,
    video_pump: Option<(
        Arc<AtomicBool>,
        std::thread::JoinHandle<(record::VideoPipe, toma_core::FrameStats)>,
    )>,
    /// Vigia de captura: aviso já mostrado nesta gravação e
    /// última hora de aviso, para não repetir o banner a
    /// cada tique nem a cada reconexão seguida.
    capture_stops_seen: [u32; 3],
    capture_reconnects_seen: [u32; 3],
    capture_notice_at: [Option<std::time::Instant>; 3],
    capture_notice_pending: [bool; 3],
    capture_notice_since: [Option<std::time::Instant>; 3],
    capture_notice_message: [Option<String>; 3],
    rec_dir: Option<PathBuf>,
    rec_audio: Vec<record::MuxAudio>,
    // Rodada 1.6.0: contagem e metrônomo só no retorno,
    // tomadas numeradas, marcadores que viram capítulos,
    // guias e espelho só na prévia, atalho global e pedal.
    countdown_secs: usize,
    countdown_until: Option<Instant>,
    countdown_last_click: i64,
    metronome_on: bool,
    metronome_bpm: i32,
    metronome_stop: Arc<AtomicBool>,
    take_number: u32,
    last_recording: Option<PathBuf>,
    markers: Vec<(u64, String)>,
    rec_started: Option<Instant>,
    guides: usize,
    mirror_preview: bool,
    global_hotkey: String,
    global_hotkey_on: bool,
    start_minimized_autostart: bool,
    export_vertical: bool,
    export_cut_silence: bool,
    export_target: Option<String>,
    export_job: Option<Arc<Mutex<Option<Result<String, String>>>>>,
    calibration_result: String,
    backup_status: String,
    backup_job: Option<Arc<Mutex<Option<Result<String, String>>>>>,
    backup_after_pick: bool,
    library: Vec<LibraryItem>,
    tick_count: u32,
}

struct Devices {
    tank: Option<audio_win::LiveCapture>,
    mic: Option<audio_win::LiveCapture>,
    broadcast: Option<audio_win::LiveCapture>,
    camera: Option<video_win::LiveCamera>,
    /// None é enumeração inconclusiva por falha de COM:
    /// mantém a lista anterior e não derruba captura viva.
    audio_devices: Option<Vec<audio_win::AudioDevice>>,
    cameras: Option<Vec<String>>,
    tank_error: Option<String>,
    voice_error: Option<String>,
    render_devices: Option<Vec<audio_win::AudioDevice>>,
    /// Varredura pedida pelo botão Atualizar fontes: a barra
    /// de estado mostra o que foi achado ao voltar.
    manual_refresh: bool,
}

fn open_tank(
    selected: &Option<String>,
    devices: &[audio_win::AudioDevice],
    exclusive: bool,
) -> (Option<audio_win::LiveCapture>, Option<String>) {
    let active_names: Vec<&str> = devices
        .iter()
        .filter(|d| d.active)
        .map(|d| d.name.as_str())
        .collect();
    let target: Option<String> = match selected {
        Some(name) if active_names.iter().any(|n| *n == name.as_str()) => Some(name.clone()),
        Some(_) => None,
        None => pick_tank_g_device(&active_names).map(|n| n.to_string()),
    };
    match target {
        Some(name) => match audio_win::start_capture_exact(
            &name,
            exclusive,
            toma_core::TANK_G_SAMPLE_RATE,
            toma_core::TANK_G_BIT_DEPTH as u16,
            log_line,
        ) {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        },
        None => (None, None),
    }
}

fn open_voice(
    selected: &Option<String>,
    devices: &[audio_win::AudioDevice],
    exclusive: bool,
) -> (Option<audio_win::LiveCapture>, Option<String>) {
    let active: Vec<&audio_win::AudioDevice> = devices.iter().filter(|d| d.active).collect();
    let target: Option<String> = match selected {
        Some(name) if active.iter().any(|d| &d.name == name) => Some(name.clone()),
        Some(_) => None,
        None => active
            .iter()
            .find(|d| classify_capture_device(&d.name) == CaptureRole::Voice)
            .map(|d| d.name.clone()),
    };
    match target {
        Some(name) => match audio_win::start_capture_exact(&name, exclusive, 48000, 16, log_line) {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        },
        None => (None, None),
    }
}

/// Uma varredura completa fora da interface: enumera guitarra,
/// voz, Broadcast, saída do retorno e câmera, e abre só o que
/// falta. Captura saudável nunca é derrubada nem reaberta por
/// varredura, nem pela manual do botão Atualizar fontes: quem
/// decide se ela continua é a presença na enumeração, aplicada
/// no `poll_devices`. Enumeração que falha no COM volta None,
/// inconclusiva, e nada abre nem fecha por ela.
#[allow(clippy::too_many_arguments)]
fn scan_devices(
    need_tank: bool,
    need_voice: bool,
    need_broadcast: bool,
    need_camera: bool,
    selected_tank: &Option<String>,
    selected_voice: &Option<String>,
    selected_camera: &Option<String>,
    exclusive: bool,
    mic_exclusive: bool,
    manual_refresh: bool,
) -> Devices {
    let audio_devices = audio_win::list_capture_devices();
    let render_devices = audio_win::list_render_devices();
    let cameras: Option<Vec<String>> =
        video_win::list_cameras().map(|list| list.into_iter().map(|c| c.name).collect());
    let audio_slice: &[audio_win::AudioDevice] = audio_devices.as_deref().unwrap_or(&[]);
    let (tank, tank_error) = if need_tank && audio_devices.is_some() {
        open_tank(selected_tank, audio_slice, exclusive)
    } else {
        (None, None)
    };
    let (mic, voice_error) = if need_voice && audio_devices.is_some() {
        open_voice(selected_voice, audio_slice, mic_exclusive)
    } else {
        (None, None)
    };
    // Broadcast só abre se o dispositivo virtual estiver na
    // enumeração conclusiva, sem tentar abrir o que não está
    // conectado a cada varredura. Inconclusiva tenta, porque
    // ele pode estar lá e a lista é que falhou.
    let broadcast_present = match &audio_devices {
        Some(list) => list
            .iter()
            .any(|d| d.active && classify_capture_device(&d.name) == CaptureRole::BroadcastVoice),
        None => true,
    };
    let broadcast = if need_broadcast && broadcast_present {
        audio_win::start_capture("NVIDIA Broadcast", false, 48000, 16, log_line).ok()
    } else {
        None
    };
    let camera = if need_camera {
        match &cameras {
            Some(list) if !list.is_empty() => match selected_camera {
                Some(name) if list.iter().any(|c| c == name) => video_win::start_camera(name).ok(),
                _ => video_win::start_camera("Windows")
                    .or_else(|_| video_win::start_camera(""))
                    .ok(),
            },
            _ => None,
        }
    } else {
        None
    };
    Devices {
        tank,
        mic,
        broadcast,
        camera,
        audio_devices,
        cameras,
        tank_error,
        voice_error,
        render_devices,
        manual_refresh,
    }
}

fn recordings_dir(folder: usize) -> PathBuf {
    let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
    let base = match folder {
        1 => "Documents",
        2 => "Desktop",
        _ => "Videos",
    };
    PathBuf::from(home).join(base).join("Toma")
}

fn timestamp_name() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        - 3 * 3600;
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    // Civil a partir de dias desde 1970, algoritmo de Hinnant.
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    toma_core::recording_filename(
        y as i32,
        m as u32,
        d as u32,
        (tod / 3600) as u32,
        ((tod % 3600) / 60) as u32,
        (tod % 60) as u32,
    )
}

fn config_path() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".config")
        });
    base.join("Toma").join("config.txt")
}

/// Escolhas guardadas entre aberturas, em texto simples na
/// pasta do usuário. Sem dado pessoal além do caminho da pasta
/// que a própria pessoa escolheu.
#[derive(Clone)]
struct Config {
    camera: Option<String>,
    ask_name: bool,
    lang: usize,
    encoder: usize,
    encoder_manual: bool,
    quality: usize,
    folder: String,
    naming: usize,
    shortcut: usize,
    fullscreen: bool,
    close_tray: bool,
    autostart: bool,
    broadcast_voice: bool,
    raw_voice: bool,
    dry_tank: bool,
    loopback: bool,
    exclusive: bool,
    mic_exclusive: bool,
    tank_gain: i32,
    mic_gain: i32,
    monitor_volume: f32,
    mix_cleanup: bool,
    voice_clarity: bool,
    voice_clarity_amount: f32,
    voice_clarity_model: usize,
    tank_pitch_semitones: f32,
    tank_pitch_cents: i32,
    auto_update: bool,
    library_clarity_two_pass: bool,
    split_format: usize,
    split_folder: String,
    save_settings: bool,
    tank_device: Option<String>,
    voice_device: Option<String>,
    output_device: Option<String>,
    monitor_tank: bool,
    monitor_voice: bool,
    tank_muted: bool,
    voice_muted: bool,
    broadcast_camera: bool,
    camera_on_launch: bool,
    direct_camera: bool,
    /// Manter pareamento com o celular: código e nome do
    /// aparelho guardados entre aberturas e receptor já
    /// escutando ao abrir. Desligado, nada fica guardado e
    /// o código gira a cada pareamento, como antes.
    direct_keep_pairing: bool,
    direct_pairing_code: Option<String>,
    direct_pairing_name: Option<String>,
    tuner_a4: i32,
    tuner_mode: usize,
    tuner_string: i32,
    countdown_secs: usize,
    metronome_bpm: i32,
    guides: usize,
    mirror_preview: bool,
    global_hotkey: String,
    global_hotkey_on: bool,
    start_minimized_autostart: bool,
    export_vertical: bool,
    export_cut_silence: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            camera: None,
            ask_name: false,
            lang: 0,
            encoder: 0,
            encoder_manual: false,
            quality: 0,
            folder: recordings_dir(0).display().to_string(),
            naming: 0,
            shortcut: 0,
            fullscreen: false,
            close_tray: false,
            autostart: false,
            broadcast_voice: true,
            raw_voice: true,
            dry_tank: true,
            loopback: false,
            exclusive: true,
            mic_exclusive: false,
            tank_gain: 0,
            mic_gain: 0,
            monitor_volume: toma_core::MONITOR_DEFAULT_VOLUME,
            mix_cleanup: false,
            voice_clarity: true,
            voice_clarity_amount: toma_core::VOICE_CLARITY_DEFAULT_AMOUNT,
            voice_clarity_model: 0,
            tank_pitch_semitones: 0.0,
            tank_pitch_cents: 0,
            auto_update: false,
            library_clarity_two_pass: false,
            split_format: 0,
            split_folder: String::new(),
            save_settings: true,
            tank_device: None,
            voice_device: None,
            output_device: None,
            monitor_tank: false,
            monitor_voice: false,
            tank_muted: false,
            voice_muted: false,
            broadcast_camera: false,
            camera_on_launch: false,
            direct_camera: false,
            direct_keep_pairing: false,
            direct_pairing_code: None,
            direct_pairing_name: None,
            tuner_a4: 440,
            tuner_mode: 0,
            tuner_string: -1,
            countdown_secs: 0,
            metronome_bpm: 100,
            guides: 0,
            mirror_preview: false,
            global_hotkey: "F8".to_string(),
            global_hotkey_on: false,
            start_minimized_autostart: false,
            export_vertical: true,
            export_cut_silence: true,
        }
    }
}

/// Código de pareamento guardado só vale com 6 dígitos,
/// igual ao do protocolo; qualquer outra coisa na config é
/// lixo e não vira código aceito na rede.
fn valid_pairing_code(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())
}

/// Nome do aparelho guardado sem quebra de linha, que
/// quebraria o formato da config, e com teto de tamanho.
fn clean_pairing_name(name: &str) -> Option<String> {
    let cleaned: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn parse_config(text: &str) -> Config {
    let mut cfg = Config::default();
    {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let flag = value == "1";
            match key {
                "camera" if !value.is_empty() => cfg.camera = Some(value.to_string()),
                "ask_name" => cfg.ask_name = flag,
                "lang" => cfg.lang = value.parse().unwrap_or(0).min(2),
                "encoder" => cfg.encoder = value.parse().unwrap_or(0).min(7),
                "encoder_manual" => cfg.encoder_manual = flag,
                "quality" => cfg.quality = value.parse().unwrap_or(0).min(6),
                "folder" if !value.is_empty() => cfg.folder = value.to_string(),
                "naming" => cfg.naming = value.parse().unwrap_or(0).min(1),
                "shortcut" => cfg.shortcut = value.parse().unwrap_or(0).min(2),
                "fullscreen" => cfg.fullscreen = flag,
                "close_tray" => cfg.close_tray = flag,
                "autostart" => cfg.autostart = flag,
                "broadcast_voice" => cfg.broadcast_voice = flag,
                "raw_voice" => cfg.raw_voice = flag,
                "dry_tank" => cfg.dry_tank = flag,
                "loopback" => cfg.loopback = flag,
                "exclusive" => cfg.exclusive = flag,
                "mic_exclusive" => cfg.mic_exclusive = flag,
                "tank_gain" => cfg.tank_gain = value.parse().unwrap_or(0),
                "mic_gain" => cfg.mic_gain = value.parse().unwrap_or(0),
                "mix_cleanup" => cfg.mix_cleanup = flag,
                "voice_clarity" => cfg.voice_clarity = flag,
                "voice_clarity_model" => {
                    cfg.voice_clarity_model = value.parse().unwrap_or(0).min(1)
                }
                "voice_clarity_amount" => {
                    cfg.voice_clarity_amount = toma_core::clamp_voice_clarity_amount(
                        value
                            .parse()
                            .unwrap_or(toma_core::VOICE_CLARITY_DEFAULT_AMOUNT),
                    )
                }
                "tank_pitch_semitones" => {
                    cfg.tank_pitch_semitones =
                        toma_core::clamp_pitch_semitones(value.parse().unwrap_or(0.0))
                }
                "tank_pitch_cents" => {
                    cfg.tank_pitch_cents = toma_core::clamp_pitch_cents(value.parse().unwrap_or(0))
                }
                "auto_update" => cfg.auto_update = flag,
                "library_clarity_two_pass" => cfg.library_clarity_two_pass = flag,
                "split_format" => cfg.split_format = value.parse().unwrap_or(0).min(1),
                "split_folder" => cfg.split_folder = value.to_string(),
                "save_settings" => cfg.save_settings = flag,
                "tank_device" if !value.is_empty() => cfg.tank_device = Some(value.to_string()),
                "voice_device" if !value.is_empty() => cfg.voice_device = Some(value.to_string()),
                "output_device" if !value.is_empty() => cfg.output_device = Some(value.to_string()),
                "monitor_tank" => cfg.monitor_tank = flag,
                "monitor_voice" => cfg.monitor_voice = flag,
                "tank_muted" => cfg.tank_muted = flag,
                "voice_muted" => cfg.voice_muted = flag,
                "broadcast_camera" => cfg.broadcast_camera = flag,
                "camera_on_launch" => cfg.camera_on_launch = flag,
                "direct_camera" => cfg.direct_camera = flag,
                "direct_keep_pairing" => cfg.direct_keep_pairing = flag,
                "direct_pairing_code" if valid_pairing_code(value) => {
                    cfg.direct_pairing_code = Some(value.to_string())
                }
                "direct_pairing_name" => cfg.direct_pairing_name = clean_pairing_name(value),
                "tuner_a4" => cfg.tuner_a4 = value.parse().unwrap_or(440).clamp(415, 466),
                "tuner_mode" => cfg.tuner_mode = value.parse().unwrap_or(0).min(7),
                "tuner_string" => cfg.tuner_string = value.parse().unwrap_or(-1).clamp(-1, 5),
                "countdown_secs" => {
                    cfg.countdown_secs = match value.parse().unwrap_or(0) {
                        3 => 3,
                        5 => 5,
                        10 => 10,
                        _ => 0,
                    }
                }
                "metronome_bpm" => cfg.metronome_bpm = value.parse().unwrap_or(100).clamp(30, 240),
                "guides" => cfg.guides = value.parse().unwrap_or(0).min(2),
                "mirror_preview" => cfg.mirror_preview = flag,
                "global_hotkey" if !value.is_empty() => {
                    cfg.global_hotkey = value.chars().take(24).collect()
                }
                "global_hotkey_on" => cfg.global_hotkey_on = flag,
                "start_minimized_autostart" => cfg.start_minimized_autostart = flag,
                "export_vertical" => cfg.export_vertical = flag,
                "export_cut_silence" => cfg.export_cut_silence = flag,
                "monitor_volume" => {
                    cfg.monitor_volume = toma_core::clamp_monitor_volume(
                        value.parse().unwrap_or(toma_core::MONITOR_DEFAULT_VOLUME),
                    )
                }
                _ => {}
            }
        }
    }
    // Manter pareamento desligado não guarda nada: código ou
    // nome que sobrou na config de uma versão anterior ou de
    // edição manual é apagado na leitura e na próxima gravação.
    if !cfg.direct_keep_pairing {
        cfg.direct_pairing_code = None;
        cfg.direct_pairing_name = None;
    }
    if cfg.direct_pairing_code.is_none() {
        cfg.direct_pairing_name = None;
    }
    cfg
}

fn load_config() -> Config {
    match std::fs::read_to_string(config_path()) {
        Ok(text) => parse_config(&text),
        Err(_) => Config::default(),
    }
}

fn config_to_text(cfg: &Config) -> String {
    let b = |v: bool| if v { 1 } else { 0 };
    // Desligado grava código e nome vazios, nunca o valor
    // antigo: desligar apaga o guardado de verdade.
    let (pairing_code, pairing_name) = if cfg.direct_keep_pairing {
        (
            cfg.direct_pairing_code.clone().unwrap_or_default(),
            cfg.direct_pairing_name.clone().unwrap_or_default(),
        )
    } else {
        (String::new(), String::new())
    };
    format!(
        "camera={}\nask_name={}\nlang={}\nencoder={}\nencoder_manual={}\nquality={}\nfolder={}\nnaming={}\nshortcut={}\nfullscreen={}\nclose_tray={}\nautostart={}\nbroadcast_voice={}\nraw_voice={}\ndry_tank={}\nloopback={}\nexclusive={}\nmic_exclusive={}\ntank_gain={}\nmic_gain={}\nmonitor_volume={}\nmix_cleanup={}\nvoice_clarity={}\nvoice_clarity_amount={}\nvoice_clarity_model={}\ntank_pitch_semitones={}\ntank_pitch_cents={}\nauto_update={}\nlibrary_clarity_two_pass={}\nsplit_format={}\nsplit_folder={}\nsave_settings={}\ntank_device={}\nvoice_device={}\noutput_device={}\nmonitor_tank={}\nmonitor_voice={}\ntank_muted={}\nvoice_muted={}\nbroadcast_camera={}\ncamera_on_launch={}\ndirect_camera={}\ndirect_keep_pairing={}\ndirect_pairing_code={}\ndirect_pairing_name={}\ntuner_a4={}\ntuner_mode={}\ntuner_string={}\ncountdown_secs={}\nmetronome_bpm={}\nguides={}\nmirror_preview={}\nglobal_hotkey={}\nglobal_hotkey_on={}\nstart_minimized_autostart={}\nexport_vertical={}\nexport_cut_silence={}\n",
        cfg.camera.clone().unwrap_or_default(),
        b(cfg.ask_name),
        cfg.lang,
        cfg.encoder,
        b(cfg.encoder_manual),
        cfg.quality,
        cfg.folder,
        cfg.naming,
        cfg.shortcut,
        b(cfg.fullscreen),
        b(cfg.close_tray),
        b(cfg.autostart),
        b(cfg.broadcast_voice),
        b(cfg.raw_voice),
        b(cfg.dry_tank),
        b(cfg.loopback),
        b(cfg.exclusive),
        b(cfg.mic_exclusive),
        cfg.tank_gain,
        cfg.mic_gain,
        cfg.monitor_volume,
        b(cfg.mix_cleanup),
        b(cfg.voice_clarity),
        cfg.voice_clarity_amount,
        cfg.voice_clarity_model,
        cfg.tank_pitch_semitones,
        cfg.tank_pitch_cents,
        b(cfg.auto_update),
        b(cfg.library_clarity_two_pass),
        cfg.split_format,
        cfg.split_folder,
        b(cfg.save_settings),
        cfg.tank_device.clone().unwrap_or_default(),
        cfg.voice_device.clone().unwrap_or_default(),
        cfg.output_device.clone().unwrap_or_default(),
        b(cfg.monitor_tank),
        b(cfg.monitor_voice),
        b(cfg.tank_muted),
        b(cfg.voice_muted),
        b(cfg.broadcast_camera),
        b(cfg.camera_on_launch),
        b(cfg.direct_camera),
        b(cfg.direct_keep_pairing),
        pairing_code,
        pairing_name,
        cfg.tuner_a4,
        cfg.tuner_mode,
        cfg.tuner_string,
        cfg.countdown_secs,
        cfg.metronome_bpm,
        cfg.guides,
        b(cfg.mirror_preview),
        cfg.global_hotkey,
        b(cfg.global_hotkey_on),
        b(cfg.start_minimized_autostart),
        b(cfg.export_vertical),
        b(cfg.export_cut_silence),
    )
}

fn save_config(cfg: &Config) {
    let path = config_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, config_to_text(cfg));
}

#[derive(Clone)]
struct LibraryItem {
    name: String,
    size: String,
    date: String,
    modified: u64,
    duration: String,
    tracks: String,
}

fn format_date(secs: u64) -> String {
    if secs == 0 {
        return "-".into();
    }
    let local = secs as i64 - 3 * 3600;
    let days = local.div_euclid(86400);
    let tod = local.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        tod / 3600,
        (tod % 3600) / 60
    )
}

fn probe_mkv(path: &PathBuf) -> (String, String) {
    let Some(ffmpeg) = record::find_ffmpeg() else {
        return ("-".into(), "-".into());
    };
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.arg("-hide_banner").arg("-i").arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(out) = cmd.output() else {
        return ("-".into(), "-".into());
    };
    let text = String::from_utf8_lossy(&out.stderr);
    let mut duration = "-".to_string();
    let mut streams = 0usize;
    let mut audio = 0usize;
    let mut titles: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("Duration:") {
            duration = rest.split(',').next().unwrap_or("-").trim().to_string();
        }
        if line.contains("Stream #") {
            streams += 1;
            if line.contains("Audio:") {
                audio += 1;
            }
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("title") {
            if let Some((_, value)) = rest.split_once(':') {
                let value = value.trim();
                if !value.is_empty() {
                    titles.push(value.to_string());
                }
            }
        }
    }
    let tracks = if streams == 0 {
        "-".into()
    } else if titles.is_empty() {
        format!("{streams} ({audio} áudio)")
    } else {
        titles.join(", ")
    };
    (duration, tracks)
}

fn open_with_default_player(path: &PathBuf) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let escaped = path.display().to_string().replace('\'', "''");
        let mut cmd = std::process::Command::new("powershell");
        cmd.args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &format!("Start-Process -FilePath '{escaped}'"),
        ]);
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

fn show_in_folder(path: &PathBuf) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer");
        cmd.arg(format!("/select,{}", path.display()));
        cmd.creation_flags(0x0800_0000);
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        }
    }
}

/// Recupera gravação interrompida por queda: pasta
/// temporária com vídeo e WAVs vira MKV recuperado na
/// abertura seguinte, sem apagar o temporário antes de o
/// mux conferir. Instância única garante que nenhum outro
/// Toma está gravando nessa pasta agora.
fn recover_interrupted(folder: &str) {
    let dir = PathBuf::from(folder);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with('.') || !name.ends_with("-temp") {
            continue;
        }
        let temp = entry.path();
        let video = temp.join("video.mkv");
        let mut audios = Vec::new();
        for (file, title, role) in [
            ("tank-g.wav", "Tank-G", record::AudioRole::Tank),
            (
                "voz-broadcast.wav",
                "NVIDIA Broadcast",
                record::AudioRole::VoiceBroadcast,
            ),
            ("am8-cru.wav", "Microfone", record::AudioRole::VoiceRaw),
        ] {
            let path = temp.join(file);
            if path.exists() {
                audios.push(record::MuxAudio {
                    path,
                    title: title.to_string(),
                    role,
                });
            }
        }
        if !video.exists() && audios.is_empty() {
            continue;
        }
        let stamp = name.trim_start_matches('.').trim_end_matches("-temp");
        let out = dir.join(format!("recuperado-{stamp}.mkv"));
        if out.exists() {
            continue;
        }
        log_line(&format!(
            "recuperando gravação interrompida de {}",
            temp.display()
        ));
        match record::mux_mkv(&video, &audios, &out, Some(&log_path()), false, None, None) {
            Ok(()) => {
                log_line(&format!("gravação recuperada em {}", out.display()));
                let done = dir.join(format!(".{stamp}-recuperado"));
                let _ = std::fs::rename(&temp, &done);
            }
            Err(e) => log_line(&format!(
                "recuperação de {} falhou, temporário mantido: {e}",
                temp.display()
            )),
        }
    }
}

impl Toma {
    fn new(cx: &mut Context<Self>) -> Self {
        let cfg = load_config();
        {
            let folder = cfg.folder.clone();
            std::thread::Builder::new()
                .name("toma-recuperacao".to_string())
                .spawn(move || {
                    let _ = std::panic::catch_unwind(|| recover_interrupted(&folder));
                })
                .ok();
        }
        i18n::set_lang(match cfg.lang {
            1 => i18n::Lang::En,
            2 => i18n::Lang::Es,
            _ => i18n::Lang::Pt,
        });
        // Prévia em entidade própria, acordada por quadro novo.
        let preview_shared = PreviewShared::new();
        if let Ok(mut label) = preview_shared.encoder_label.lock() {
            *label = record::ENCODERS[cfg.encoder.min(7)].label.to_string();
        }
        preview_shared
            .guides
            .store(cfg.guides as u32, Ordering::Relaxed);
        preview_shared
            .mirror
            .store(cfg.mirror_preview, Ordering::Relaxed);
        spawn_preview_thread(Arc::clone(&preview_shared));
        {
            let shared = Arc::clone(&preview_shared);
            cx.spawn(async move |this, cx| {
                let mut seen: u64 = 0;
                loop {
                    // Em repouso, fora da aba Gravar ou escondido,
                    // o vigia da prévia acorda 30 vezes menos:
                    // quadro novo só importa com a prévia na tela.
                    let wait = if shared.active.load(Ordering::Relaxed) {
                        8
                    } else {
                        250
                    };
                    cx.background_executor()
                        .timer(Duration::from_millis(wait))
                        .await;
                    let version = shared.version.load(Ordering::Relaxed);
                    if version != seen {
                        seen = version;
                        if this
                            .update(cx, |app, cx| {
                                if app.tab == Tab::Record {
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            })
            .detach();
        }
        let tank_meter_source: Arc<Mutex<Option<audio_win::PeakHandle>>> =
            Arc::new(Mutex::new(None));
        let voice_meter_source: Arc<Mutex<Option<audio_win::PeakHandle>>> =
            Arc::new(Mutex::new(None));
        let tank_meter = cx.new(|cx| MeterView::new(Arc::clone(&tank_meter_source), cx));
        let voice_meter = cx.new(|cx| MeterView::new(Arc::clone(&voice_meter_source), cx));
        // Codificadores por hardware testados de verdade em
        // segundo plano, um por um, sem travar a abertura:
        // NVENC, AMD AMF e Intel Quick Sync, H.264 e H.265.
        // O seletor só mostra o que responder, e a seleção
        // automática escolhe o melhor que funcionar.
        let encoder_ok: Arc<Mutex<[Option<bool>; 8]>> = Arc::new(Mutex::new([
            None,
            None,
            Some(true),
            Some(true),
            None,
            None,
            None,
            None,
        ]));
        // Cache preguiçoso dos codificadores: o teste real de
        // cada hardware roda uma vez e fica guardado com a
        // identidade do ffmpeg e do computador. Abertura
        // seguinte com o mesmo ffmpeg não testa de novo; trocou
        // o ffmpeg ou o computador, testa e regrava. Se um
        // codificador em cache falhar ao gravar, a reserva por
        // programa existente continua protegendo a gravação.
        let encoder_cache_key = encoder_cache_key();
        let encoder_cached = encoder_cache_key.as_deref().and_then(load_encoder_cache);
        if let Some(cached) = encoder_cached {
            if let Ok(mut guard) = encoder_ok.lock() {
                *guard = cached;
            }
            log_line("codificadores: resultado do teste real veio do cache, sem testar de novo");
        } else {
            let slot = Arc::clone(&encoder_ok);
            std::thread::Builder::new()
                .name("toma-codificadores".to_string())
                .spawn(move || {
                    for (index, info) in record::ENCODERS.iter().enumerate() {
                        if !info.hardware {
                            continue;
                        }
                        let ok = std::panic::catch_unwind(|| {
                            record::probe_encoder_codec(info.ffmpeg_name)
                        })
                        .unwrap_or_else(|_| {
                            log_line(&format!(
                                "pânico capturado testando {}, tratando como não respondeu",
                                info.label
                            ));
                            false
                        });
                        log_line(&format!(
                            "{} {} neste computador",
                            info.label,
                            if ok { "respondeu" } else { "não respondeu" }
                        ));
                        if let Ok(mut guard) = slot.lock() {
                            guard[index] = Some(ok);
                        }
                    }
                    if let (Some(key), Ok(guard)) = (encoder_cache_key.clone(), slot.lock()) {
                        save_encoder_cache(&key, &guard);
                    }
                })
                .ok();
        }
        // Relógio lento de estado, 100 ms: dispositivos, bandeja,
        // atualização e relógio da gravação. Não redesenha a tela
        // inteira a cada tique, só quando algo mudou ou a cada
        // segundo. Prévia e medidores têm relógio próprio.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            if this
                .update(cx, |app, cx| {
                    let mut dirty = app.guard_poll("poll_direct", |a| a.poll_direct());
                    dirty |= app.guard_poll("poll_tuner", |a| a.poll_tuner());
                    dirty |= app.guard_poll("poll_encoder_auto", |a| a.poll_encoder_auto());
                    dirty |= app.guard_poll("poll_monitor", |a| a.poll_monitor());
                    dirty |= app.guard_poll("poll_captures", |a| a.poll_captures());
                    dirty |= app.guard_poll("poll_devices", |a| a.poll_devices());
                    dirty |= app.guard_poll("poll_studio", |a| a.poll_studio());
                    dirty |= app.guard_poll("poll_folder_pick", |a| a.poll_folder_pick());
                    dirty |= app.guard_poll("poll_library_clarity", |a| a.poll_library_clarity());
                    dirty |= app.guard_poll("poll_split_tracks", |a| a.poll_split_tracks());
                    dirty |=
                        app.guard_poll("poll_split_folder_pick", |a| a.poll_split_folder_pick());
                    windows::vigia_visibilidade();
                    if windows::pediu_para_frente() {
                        windows::mostrar_janela();
                        dirty = true;
                    }
                    if app.guard_poll("poll_tray", |a| a.poll_tray()) {
                        dirty = true;
                    }
                    app.preview_shared.active.store(
                        app.tab == Tab::Record && windows::visibilidade_desejada(),
                        Ordering::Relaxed,
                    );
                    dirty |= app.guard_poll("poll_update", |a| a.poll_update());
                    if app.status != app.status_seen {
                        app.status_seen = app.status.clone();
                        app.status_until = Some(Instant::now() + Duration::from_secs(8));
                        dirty = true;
                    }
                    app.tick_count += 1;
                    if app.recorder.state == RecorderState::Recording && app.tick_count % 10 == 0 {
                        app.recorder.tick();
                    }
                    if app.quit_requested {
                        // Instala ao fechar, nunca gravando:
                        // gravando, o instalador baixado fica
                        // para a próxima abertura conferir.
                        app.shutdown_direct();
                        app.install_update_if_ready("fechando o Toma");
                        marcar_motivo_saida("sair pedido, encerrando pelo relógio lento");
                        cx.quit();
                        return;
                    }
                    if dirty || app.tick_count % 10 == 0 {
                        cx.notify();
                    }
                })
                .is_err()
            {
                break;
            }
        })
        .detach();
        let (tx, rx) = mpsc::channel::<Devices>();
        let initial_camera = cfg.camera.clone();
        let initial_camera_enabled = cfg.camera_on_launch && !cfg.direct_camera;
        let initial_exclusive = cfg.exclusive;
        let initial_mic_exclusive = cfg.mic_exclusive;
        let initial_tank = cfg.tank_device.clone();
        let initial_voice = cfg.voice_device.clone();
        std::thread::spawn(move || {
            // Câmera desligada ao abrir por padrão: enumerar
            // fontes não abre captura nem chama o celular.
            let devices = scan_devices(
                true,
                true,
                true,
                initial_camera_enabled,
                &initial_tank,
                &initial_voice,
                &initial_camera,
                initial_exclusive,
                initial_mic_exclusive,
                false,
            );
            let _ = tx.send(devices);
        });
        let mut app = Self {
            tab: Tab::Record,
            recorder: Recorder::new(),
            about_open: false,
            open_menu: None,
            settings_category: 0,
            encoder: cfg.encoder,
            encoder_manual: cfg.encoder_manual,
            encoder_auto_done: false,
            quality: cfg.quality,
            broadcast_camera: cfg.broadcast_camera,
            broadcast_voice: cfg.broadcast_voice,
            record_raw_voice: cfg.raw_voice,
            record_dry_tank: cfg.dry_tank,
            tank_loopback: cfg.loopback,
            tank_exclusive: cfg.exclusive,
            mic_exclusive: cfg.mic_exclusive,
            tank_gain_db: cfg.tank_gain,
            mic_gain_db: cfg.mic_gain,
            selected_camera: cfg.camera.clone(),
            camera_enabled: cfg.camera_on_launch,
            camera_on_launch: cfg.camera_on_launch,
            camera_start_pending: false,
            ask_name: cfg.ask_name,
            name_prompt: None,
            library_search: String::new(),
            library_newest: true,
            library_selected: None,
            rename_target: None,
            delete_target: None,
            details_target: None,
            clarity_target: None,
            split_target: None,
            split_folder_pick: None,
            library_clarity_two_pass: cfg.library_clarity_two_pass,
            split_format: cfg.split_format,
            split_folder: cfg.split_folder.clone(),
            text_focus: 0,
            focus_handle: cx.focus_handle(),
            text_cursor: 0,
            text_anchor: None,
            devices_loaded: false,
            file_naming: cfg.naming,
            shortcut_record: cfg.shortcut,
            fullscreen_on_launch: cfg.fullscreen,
            close_to_tray: cfg.close_tray,
            launch_with_windows: cfg.autostart || windows::autostart_ligado(),
            update: update::UpdateShared::new(),
            update_phase_seen: String::new(),
            auto_update: cfg.auto_update,
            update_install_started: false,
            update_waiting_recording: false,
            tank_capture: None,
            mic_capture: None,
            broadcast_capture: None,
            camera: None,
            direct_receiver: None,
            direct_pairing_open: false,
            direct_selected: cfg.direct_camera,
            direct_keep_pairing: cfg.direct_keep_pairing,
            direct_saved_code: cfg.direct_pairing_code.clone(),
            direct_saved_name: cfg.direct_pairing_name.clone(),
            direct_auto_accept: false,
            direct_seen: String::new(),
            direct_fixed_warning_seen: false,
            direct_lan_ip: None,
            tuner_open: false,
            tuner_a4: cfg.tuner_a4,
            tuner_mode: cfg.tuner_mode.min(7),
            tuner_string: if cfg.tuner_string >= 0 {
                Some((cfg.tuner_string as usize).min(5))
            } else {
                None
            },
            tuner_reading: Arc::new(Mutex::new(None)),
            tuner_source: Arc::new(Mutex::new(None)),
            tuner_stop: Arc::new(AtomicBool::new(true)),
            tuner_a4_shared: Arc::new(AtomicU32::new(cfg.tuner_a4 as u32)),
            devices_rx: Some(rx),
            scan_in_flight: true,
            scan_manual: false,
            refresh_queued: false,
            scan_queued: false,
            audio_enum_failed: false,
            render_enum_failed: false,
            camera_enum_failed: false,
            status_seen: String::new(),
            status_until: None,
            selected_tank_device: cfg.tank_device.clone(),
            selected_voice_device: cfg.voice_device.clone(),
            tank_error: None,
            voice_error: None,
            monitor_tank: cfg.monitor_tank,
            monitor_voice: cfg.monitor_voice,
            tank_muted: cfg.tank_muted,
            voice_muted: cfg.voice_muted,
            monitor_volume: cfg.monitor_volume,
            mix_cleanup: cfg.mix_cleanup,
            voice_clarity: cfg.voice_clarity,
            voice_clarity_amount: cfg.voice_clarity_amount,
            voice_clarity_model: cfg.voice_clarity_model,
            tank_pitch_semitones: cfg.tank_pitch_semitones,
            tank_pitch_cents: cfg.tank_pitch_cents,
            save_settings: cfg.save_settings,
            monitor_output: None,
            monitor_opening: None,
            monitor_opening_device: None,
            monitor_opening_since: None,
            monitor_output_device: None,
            monitor_blocked: false,
            monitor_retry_at: None,
            monitor_retry_attempts: 0,
            monitor_blocked_disconnect: false,
            selected_output_device: cfg.output_device.clone(),
            render_devices: Vec::new(),
            monitor_error: None,
            error_banner: None,
            audio_devices: Vec::new(),
            cameras: Vec::new(),
            status: "procurando fontes no Windows".into(),
            frame_size: (1280, 720),
            folder_pick: None,
            preview_shared,
            tank_meter,
            voice_meter,
            tank_meter_source,
            voice_meter_source,
            folder_path: cfg.folder.clone(),
            folder_edit: cfg.folder.clone(),
            encoder_ok,
            rec_fps: 30,
            quit_requested: false,
            should_close_registered: false,
            tray_rebuild: false,
            fullscreen_pending: cfg.fullscreen,
            probe_cache: std::collections::HashMap::new(),
            #[cfg(windows)]
            tray: None,
            video_pump: None,
            capture_stops_seen: [0; 3],
            capture_reconnects_seen: [0; 3],
            capture_notice_at: [None; 3],
            capture_notice_pending: [false; 3],
            capture_notice_since: [None; 3],
            capture_notice_message: [None, None, None],
            rec_dir: None,
            rec_audio: Vec::new(),
            countdown_secs: cfg.countdown_secs,
            countdown_until: None,
            countdown_last_click: -1,
            metronome_on: false,
            metronome_bpm: cfg.metronome_bpm,
            metronome_stop: Arc::new(AtomicBool::new(true)),
            take_number: 1,
            last_recording: None,
            markers: Vec::new(),
            rec_started: None,
            guides: cfg.guides,
            mirror_preview: cfg.mirror_preview,
            global_hotkey: cfg.global_hotkey.clone(),
            global_hotkey_on: cfg.global_hotkey_on,
            start_minimized_autostart: cfg.start_minimized_autostart,
            export_vertical: cfg.export_vertical,
            export_cut_silence: cfg.export_cut_silence,
            export_target: None,
            export_job: None,
            calibration_result: String::new(),
            backup_status: String::new(),
            backup_job: None,
            backup_after_pick: false,
            library: Vec::new(),
            tick_count: 0,
        };
        app.rebuild_tray();
        // Atualização confirmada: marcador da abertura do
        // instalador conferido contra a versão que está
        // rodando agora. Confirmou, avisa; não confirmou,
        // avisa sem baixar de novo.
        match update::confirmar_atualizacao_pendente(toma_core::VERSION) {
            Some(update::ConfirmacaoAtualizacao::Confirmada { versao_alvo }) => {
                app.status = format!(
                    "{} {}",
                    t("Atualização confirmada: você já está na versão"),
                    versao_alvo
                );
                log_line(&format!(
                    "atualização confirmada na abertura: {versao_alvo}"
                ));
            }
            Some(update::ConfirmacaoAtualizacao::AindaNao { versao_alvo, .. }) => {
                app.error_banner = Some(
                    t("A atualização anterior não se confirmou nesta abertura. Confira nos Ajustes e tente de novo.")
                        .to_string(),
                );
                log_line(&format!(
                    "atualização para {versao_alvo} não se confirmou nesta abertura"
                ));
            }
            None => {}
        }
        if app.global_hotkey_on {
            app.apply_global_hotkey();
        }
        // Atualização automática ligada confere ao abrir e
        // baixa sozinha em thread própria, com progresso na
        // barra de estado e nos Ajustes. Instalação da Loja
        // não baixa instalador nem abre a Loja sozinha ao
        // abrir: a Loja atualiza pelo caminho dela e o botão
        // manual continua abrindo a Loja.
        if app.auto_update && !update::instalado_pela_loja() {
            log_line("atualização automática ligada: conferindo ao abrir");
            update::start(Arc::clone(&app.update));
        }
        // Manter pareamento: já escuta ao abrir com o código
        // guardado, sem abrir o painel, sem selecionar fonte
        // nova e sem ligar a câmera do celular. Escutar só
        // aceita a reconexão quando o celular vier; a fonte
        // escolhida guardada continua a mesma e a câmera
        // desligada ao abrir continua desligada até conectar.
        if app.direct_keep_pairing {
            if let Some(code) = app.direct_saved_code.clone() {
                app.direct_auto_accept = true;
                app.direct_lan_ip = Self::lan_ip();
                app.start_direct_receiver_with_code(&code, true);
                if app.direct_receiver.is_some() {
                    log_line(
                        "pareamento guardado: escutando ao abrir, esperando o celular reconectar",
                    );
                }
            }
        }
        app
    }

    /// Guarda as escolhas atuais entre aberturas.
    fn persist(&self) {
        if !self.save_settings {
            // Só o interruptor fica guardado, o resto não
            // grava, menos o pareamento: ligar ou desligar
            // manter pareamento é escolha explícita e desligar
            // tem que apagar o código guardado na hora.
            let mut cfg = load_config();
            cfg.save_settings = false;
            cfg.auto_update = self.auto_update;
            cfg.direct_keep_pairing = self.direct_keep_pairing;
            cfg.direct_pairing_code = if self.direct_keep_pairing {
                self.direct_saved_code.clone()
            } else {
                None
            };
            cfg.direct_pairing_name = if self.direct_keep_pairing {
                self.direct_saved_name.clone()
            } else {
                None
            };
            save_config(&cfg);
            return;
        }
        save_config(&Config {
            camera: self.selected_camera.clone(),
            ask_name: self.ask_name,
            lang: match i18n::lang() {
                i18n::Lang::Pt => 0,
                i18n::Lang::En => 1,
                i18n::Lang::Es => 2,
            },
            encoder: self.encoder,
            encoder_manual: self.encoder_manual,
            quality: self.quality,
            folder: self.folder_path.clone(),
            naming: self.file_naming,
            shortcut: self.shortcut_record,
            fullscreen: self.fullscreen_on_launch,
            close_tray: self.close_to_tray,
            autostart: self.launch_with_windows,
            broadcast_voice: self.broadcast_voice,
            raw_voice: self.record_raw_voice,
            dry_tank: self.record_dry_tank,
            loopback: self.tank_loopback,
            exclusive: self.tank_exclusive,
            mic_exclusive: self.mic_exclusive,
            tank_gain: self.tank_gain_db,
            mic_gain: self.mic_gain_db,
            monitor_volume: self.monitor_volume,
            mix_cleanup: self.mix_cleanup,
            voice_clarity: self.voice_clarity,
            voice_clarity_amount: self.voice_clarity_amount,
            voice_clarity_model: self.voice_clarity_model,
            tank_pitch_semitones: self.tank_pitch_semitones,
            tank_pitch_cents: self.tank_pitch_cents,
            auto_update: self.auto_update,
            library_clarity_two_pass: self.library_clarity_two_pass,
            split_format: self.split_format,
            split_folder: self.split_folder.clone(),
            save_settings: self.save_settings,
            tank_device: self.selected_tank_device.clone(),
            voice_device: self.selected_voice_device.clone(),
            output_device: self.selected_output_device.clone(),
            monitor_tank: self.monitor_tank,
            monitor_voice: self.monitor_voice,
            tank_muted: self.tank_muted,
            voice_muted: self.voice_muted,
            broadcast_camera: self.broadcast_camera,
            camera_on_launch: self.camera_on_launch,
            direct_camera: self.direct_selected,
            direct_keep_pairing: self.direct_keep_pairing,
            direct_pairing_code: if self.direct_keep_pairing {
                self.direct_saved_code.clone()
            } else {
                None
            },
            direct_pairing_name: if self.direct_keep_pairing {
                self.direct_saved_name.clone()
            } else {
                None
            },
            tuner_a4: self.tuner_a4,
            tuner_mode: self.tuner_mode,
            tuner_string: self.tuner_string.map(|i| i as i32).unwrap_or(-1),
            countdown_secs: self.countdown_secs,
            metronome_bpm: self.metronome_bpm,
            guides: self.guides,
            mirror_preview: self.mirror_preview,
            global_hotkey: self.global_hotkey.clone(),
            global_hotkey_on: self.global_hotkey_on,
            start_minimized_autostart: self.start_minimized_autostart,
            export_vertical: self.export_vertical,
            export_cut_silence: self.export_cut_silence,
        });
    }

    fn restore_defaults(&mut self) {
        let cfg = Config::default();
        self.encoder = cfg.encoder;
        self.encoder_manual = cfg.encoder_manual;
        self.encoder_auto_done = false;
        self.quality = cfg.quality;
        self.folder_path = cfg.folder.clone();
        self.folder_edit = cfg.folder;
        self.ask_name = cfg.ask_name;
        self.file_naming = cfg.naming;
        self.shortcut_record = cfg.shortcut;
        self.fullscreen_on_launch = cfg.fullscreen;
        self.close_to_tray = cfg.close_tray;
        self.broadcast_voice = cfg.broadcast_voice;
        self.record_raw_voice = cfg.raw_voice;
        self.record_dry_tank = cfg.dry_tank;
        self.tank_loopback = cfg.loopback;
        self.tank_exclusive = cfg.exclusive;
        self.mic_exclusive = cfg.mic_exclusive;
        self.tank_gain_db = cfg.tank_gain;
        self.mic_gain_db = cfg.mic_gain;
        self.monitor_volume = cfg.monitor_volume;
        self.mix_cleanup = cfg.mix_cleanup;
        self.voice_clarity = cfg.voice_clarity;
        self.voice_clarity_amount = cfg.voice_clarity_amount;
        self.voice_clarity_model = cfg.voice_clarity_model;
        self.tank_pitch_semitones = cfg.tank_pitch_semitones;
        self.tank_pitch_cents = cfg.tank_pitch_cents;
        self.auto_update = cfg.auto_update;
        self.library_clarity_two_pass = cfg.library_clarity_two_pass;
        self.split_format = cfg.split_format;
        self.split_folder = cfg.split_folder;
        self.monitor_tank = false;
        self.monitor_voice = false;
        self.tank_muted = false;
        self.voice_muted = false;
        self.broadcast_camera = false;
        self.camera_on_launch = cfg.camera_on_launch;
        self.direct_selected = false;
        // Restaurar padrões também esquece o pareamento
        // guardado e gira o código, sem derrubar a sessão
        // aqui: quem chama decide o resto da tela.
        self.direct_keep_pairing = false;
        self.direct_saved_code = None;
        self.direct_saved_name = None;
        self.direct_auto_accept = false;
        if let Some(receiver) = &self.direct_receiver {
            receiver.set_code(&Self::new_pairing_code());
        }
        self.tuner_a4 = cfg.tuner_a4;
        self.tuner_a4_shared
            .store(cfg.tuner_a4 as u32, Ordering::Relaxed);
        self.tuner_mode = cfg.tuner_mode;
        self.tuner_string = None;
        self.save_settings = true;
        self.apply_monitor();
        self.persist();
        self.status = t("Configurações restauradas para os padrões.").to_string();
    }

    /// Clique novo nunca derruba o app: pânico vira aviso e log.
    fn guard(&mut self, what: &str, f: impl FnOnce(&mut Self)) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        if result.is_err() {
            log_line(&format!("pânico capturado em {what}, app continua aberto"));
            self.error_banner = Some(t("Algo falhou nesta ação, mas o Toma continua aberto. Veja o log em Vídeos/Toma/toma.log").to_string());
        }
    }

    /// Poll do relógio lento com a mesma proteção do clique:
    /// pânico numa conferência vira aviso e log, não derruba
    /// a tarefa do relógio nem o processo junto.
    fn guard_poll(&mut self, what: &str, f: impl FnOnce(&mut Self) -> bool) -> bool {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        match result {
            Ok(dirty) => dirty,
            Err(_) => {
                log_line(&format!(
                    "pânico capturado em {what} no relógio lento, app continua aberto"
                ));
                self.error_banner = Some(t("Algo falhou nesta ação, mas o Toma continua aberto. Veja o log em Vídeos/Toma/toma.log").to_string());
                true
            }
        }
    }

    fn recordings_path(&self) -> PathBuf {
        PathBuf::from(&self.folder_path)
    }

    /// Ícone da bandeja com menu Abrir e Sair, no idioma atual.
    fn rebuild_tray(&mut self) {
        #[cfg(windows)]
        {
            use tray_icon::menu::{Menu, MenuItem};
            let menu = Menu::new();
            let _ = menu.append(&MenuItem::with_id(
                "toma-abrir",
                t("Abrir o Toma"),
                true,
                None,
            ));
            let _ = menu.append(&MenuItem::with_id("toma-sair", t("Sair"), true, None));
            let icon = image::load_from_memory(include_bytes!("../assets/toma-1024.png"))
                .ok()
                .map(|img| {
                    img.resize(32, 32, image::imageops::FilterType::Triangle)
                        .to_rgba8()
                })
                .and_then(|rgba| {
                    let (w, h) = (rgba.width(), rgba.height());
                    tray_icon::Icon::from_rgba(rgba.into_raw(), w, h).ok()
                });
            let mut builder = tray_icon::TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Toma")
                .with_menu_on_left_click(false);
            if let Some(icon) = icon {
                builder = builder.with_icon(icon);
            }
            self.tray = builder.build().ok();
            if self.tray.is_none() {
                log_line("ícone da bandeja não foi criado, segunda abertura traz a janela");
            }
        }
    }

    /// Cliques da bandeja: abrir traz a janela, sair encerra de
    /// verdade. Menu fica aberto até escolher, como o sistema faz.
    fn poll_tray(&mut self) -> bool {
        #[cfg(windows)]
        {
            let mut dirty = false;
            if self.tray_rebuild {
                self.tray_rebuild = false;
                self.rebuild_tray();
            }
            while let Ok(event) = tray_icon::menu::MenuEvent::receiver().try_recv() {
                match event.id.0.as_str() {
                    "toma-abrir" => {
                        windows::mostrar_janela();
                        dirty = true;
                    }
                    "toma-sair" => {
                        marcar_motivo_saida("sair pelo menu da bandeja");
                        self.quit_requested = true;
                        dirty = true;
                    }
                    _ => {}
                }
            }
            while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
                if matches!(
                    event,
                    tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    } | tray_icon::TrayIconEvent::DoubleClick { .. }
                ) {
                    windows::mostrar_janela();
                    dirty = true;
                }
            }
            dirty
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Troca de aba num lugar só: entrar no Afinador liga a
    /// detecção, sair desliga, Biblioteca relê a pasta. Todo
    /// caminho que troca de aba passa por aqui, menu incluído,
    /// para a detecção nunca ficar ligada fora da aba.
    fn switch_tab(&mut self, tab: Tab) {
        if self.tab == Tab::Tuner && tab != Tab::Tuner {
            self.close_tuner();
        }
        self.tab = tab;
        self.open_menu = None;
        if self.rename_target.is_none() && self.name_prompt.is_none() {
            self.text_focus = 0;
            self.text_anchor = None;
        }
        if tab == Tab::Tuner {
            self.open_tuner();
        }
        if tab == Tab::Library {
            self.refresh_library();
        }
    }

    fn tab_button(
        &self,
        id: &'static str,
        label: &str,
        tab: Tab,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.tab == tab;
        div()
            .id(id)
            .occlude()
            .px_3()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .when(active, |d| {
                d.bg(rgb(AMBER))
                    .text_color(rgb(0x1c1005))
                    .font_weight(FontWeight::BOLD)
            })
            .when(!active, |d| {
                d.text_color(rgb(MUTED))
                    .hover(|s| s.bg(rgb(0x2c2723)).text_color(rgb(TEXT)))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.switch_tab(tab);
                cx.notify();
            }))
            .child(label.to_string())
            .into_any_element()
    }

    fn menu_button(
        &self,
        id: &'static str,
        label: &str,
        idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.open_menu == Some(idx);
        div()
            .id(id)
            .occlude()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .when(open, |d| {
                d.bg(rgb(AMBER))
                    .text_color(rgb(0x1c1005))
                    .font_weight(FontWeight::BOLD)
            })
            .when(!open, |d| {
                d.text_color(rgb(TEXT)).hover(|s| s.bg(rgb(0x44403c)))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_menu = if this.open_menu == Some(idx) {
                    None
                } else {
                    Some(idx)
                };
                cx.notify();
            }))
            .child(label.to_string())
            .into_any_element()
    }

    fn open_recordings_folder(&self) {
        let dir = self.recordings_path();
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(windows)]
        {
            let mut cmd = std::process::Command::new("explorer");
            cmd.arg(&dir);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let _ = cmd.spawn();
        }
        #[cfg(not(windows))]
        {
            let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
        }
    }

    fn clear_camera_preview(&mut self) {
        self.camera = None;
        if let Ok(mut source) = self.preview_shared.source.lock() {
            *source = None;
        }
        if let Ok(mut image) = self.preview_shared.image.lock() {
            *image = None;
        }
        self.preview_shared
            .has_frame
            .store(false, Ordering::Relaxed);
        self.preview_shared.dark.store(false, Ordering::Relaxed);
        self.preview_shared
            .camera_fps_milli
            .store(0, Ordering::Relaxed);
        self.preview_shared
            .preview_fps_milli
            .store(0, Ordering::Relaxed);
        self.preview_shared
            .negotiated_fps_milli
            .store(0, Ordering::Relaxed);
    }

    /// Liga ou desliga a captura de vídeo. Desligada, nenhuma
    /// captura é aberta e o celular não é chamado. A escolha
    /// de iniciar ligada fica nos Ajustes, guardada.
    fn set_camera_enabled(&mut self, enabled: bool) {
        if self.recorder.state == RecorderState::Recording {
            self.status = t("Pare a gravação para ligar ou desligar a câmera.").to_string();
            return;
        }
        self.camera_enabled = enabled;
        self.clear_camera_preview();
        if enabled {
            self.direct_auto_accept = true;
        }
        if enabled && self.direct_selected {
            // Fonte escolhida é o celular direto. Se ele foi
            // desligado pelo PC e o companheiro segue aberto,
            // START chama de volta sem reparear nem QR.
            let stopped = matches!(
                self.direct_status(),
                Some(direct_camera::DirectStatus::Stopped { .. })
            );
            if stopped {
                if let Some(receiver) = &self.direct_receiver {
                    receiver.start_stream();
                }
                self.direct_seen = "starting".to_string();
                self.status = t("Chamando o celular de volta").to_string();
            } else {
                self.open_direct_pairing();
            }
        } else if enabled {
            self.status = t("Ligando a câmera").to_string();
            self.camera_start_pending = true;
            self.spawn_scan(false, false, true);
        } else {
            self.camera_start_pending = false;
            self.direct_auto_accept = false;
            // Desligar manda STOP ao companheiro: ele para de
            // transmitir e libera a câmera do celular. O
            // receptor fica ocioso para o START chamar de
            // volta sem reparear; fechar o Toma também manda
            // STOP no Drop do receptor.
            if let Some(receiver) = &self.direct_receiver {
                receiver.stop_stream();
            }
            self.direct_pairing_open = false;
            self.direct_seen = "stopped".to_string();
            self.status = t("Câmera desligada. Gravar continua possível só com áudio.").to_string();
        }
    }

    fn choose_camera(&mut self, name: String) {
        self.direct_selected = false;
        self.direct_auto_accept = false;
        self.selected_camera = Some(name.clone());
        self.persist();
        self.status = format!("{}: {name}", t("fonte de vídeo atual"));
        // Escolher a fonte com a câmera desligada só guarda a
        // escolha, sem abrir captura nem chamar o celular.
        if self.camera_enabled {
            self.clear_camera_preview();
            self.camera_start_pending = true;
            self.spawn_scan(false, false, true);
        }
    }

    /// Endereço deste computador na rede local, para o QR e
    /// para digitar no celular. Socket UDP conectado não manda
    /// pacote, só pergunta ao sistema qual interface sairia.
    fn lan_ip() -> Option<String> {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect("8.8.8.8:80").ok()?;
        let ip = socket.local_addr().ok()?.ip();
        if ip.is_loopback() || ip.is_unspecified() {
            None
        } else {
            Some(ip.to_string())
        }
    }

    fn new_pairing_code() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let entropy = nanos ^ (std::process::id() as u64).rotate_left(23) ^ nanos.rotate_left(31);
        toma_core::direct_camera::pairing_code(entropy)
    }

    /// Botão Parear celular, idêntico à prévia aprovada: abre o
    /// painel com QR e código e começa a escutar a rede local.
    /// Reabrir o painel mantém o código enquanto o celular pode
    /// reconectar com ele; Novo código gira na hora.
    fn open_direct_pairing(&mut self) {
        if self.recorder.state == RecorderState::Recording {
            self.status = t("Pare a gravação para ligar ou desligar a câmera.").to_string();
            return;
        }
        self.direct_selected = true;
        self.camera_enabled = true;
        self.direct_auto_accept = true;
        self.direct_lan_ip = Self::lan_ip();
        if self.direct_receiver.is_none() {
            self.start_direct_receiver();
        }
        if self.direct_receiver.is_some() {
            self.direct_pairing_open = true;
            self.status = t("Esperando o celular conectar").to_string();
        }
        self.persist();
    }

    fn start_direct_receiver(&mut self) {
        // Com manter pareamento, o código vigente é o
        // guardado; sem ele, código novo a cada pareamento.
        let code = if self.direct_keep_pairing {
            self.direct_saved_code
                .clone()
                .filter(|code| valid_pairing_code(code))
                .unwrap_or_else(Self::new_pairing_code)
        } else {
            Self::new_pairing_code()
        };
        self.start_direct_receiver_with_code(&code, false);
    }

    /// Começa a escutar com um código dado. Só escutar, ao
    /// abrir pelo pareamento guardado, não fecha a captura
    /// do Windows nem limpa a prévia: a direta só assume
    /// quando o celular conectar e for aceito.
    fn start_direct_receiver_with_code(&mut self, code: &str, listen_only: bool) {
        if !listen_only {
            // A direta assume a prévia: captura do Windows
            // fecha, sem chamar o celular pelo caminho antigo.
            self.camera = None;
            self.camera_start_pending = false;
            self.clear_camera_preview();
        }
        match direct_camera::DirectCameraReceiver::start(&direct_camera::default_bind(), code) {
            Ok(receiver) => {
                log_line(&format!(
                    "câmera direta escutando na porta {}, esperando o celular",
                    receiver.local_addr().port()
                ));
                if self.direct_keep_pairing {
                    self.direct_saved_code = Some(receiver.code());
                }
                self.direct_receiver = Some(receiver);
                self.direct_seen = "waiting".to_string();
                if !listen_only && self.direct_lan_ip.is_none() {
                    self.error_banner = Some(
                        t("Endereço deste computador na rede local não encontrado. Conecte no Wi-Fi e tente de novo.")
                            .to_string(),
                    );
                }
            }
            Err(e) => {
                log_line(&format!("câmera direta não escutou: {e}"));
                self.error_banner = Some(
                    t("Não consegui escutar a rede local para a câmera direta. Confira o firewall do Windows e tente de novo.")
                        .to_string(),
                );
                self.status = t("Não consegui escutar a rede local para a câmera direta. Confira o firewall do Windows e tente de novo.").to_string();
            }
        }
    }

    /// Novo código: receptor recomeça com código girado, o
    /// velho não conecta mais. Com manter pareamento, o
    /// código novo é o que fica guardado e o nome do
    /// aparelho antigo sai, senão o código velho voltava na
    /// próxima abertura e girar não valia nada.
    fn rotate_direct_code(&mut self) {
        self.direct_receiver = None;
        self.direct_lan_ip = Self::lan_ip();
        if self.direct_keep_pairing {
            self.direct_saved_code = None;
            self.direct_saved_name = None;
        }
        self.start_direct_receiver();
        self.persist();
        self.status = t("Esperando o celular conectar").to_string();
    }

    /// Interruptor Manter pareamento com o celular. Ligar
    /// guarda o código vigente, ou gera um e já escuta, sem
    /// ligar a câmera do celular. Desligar apaga código e
    /// nome guardados e gira o código do receptor: o velho
    /// não reconecta mais, a sessão já pareada continua até
    /// cair ou ser esquecida.
    fn set_direct_keep_pairing(&mut self, keep: bool) {
        if keep == self.direct_keep_pairing {
            return;
        }
        self.direct_keep_pairing = keep;
        if keep {
            self.direct_auto_accept = true;
            self.direct_lan_ip = Self::lan_ip();
            match &self.direct_receiver {
                Some(receiver) => {
                    self.direct_saved_code = Some(receiver.code());
                }
                None => {
                    let code = self
                        .direct_saved_code
                        .clone()
                        .filter(|code| valid_pairing_code(code))
                        .unwrap_or_else(Self::new_pairing_code);
                    self.start_direct_receiver_with_code(&code, true);
                }
            }
            self.status =
                t("Pareamento guardado: o celular reconecta sem código novo ao abrir o Toma.")
                    .to_string();
            log_line("manter pareamento ligado, código guardado sem ir para o log");
        } else {
            self.direct_saved_code = None;
            self.direct_saved_name = None;
            self.direct_auto_accept = false;
            if let Some(receiver) = &self.direct_receiver {
                receiver.set_code(&Self::new_pairing_code());
            }
            self.status = t("Pareamento não será guardado: código novo gerado.").to_string();
            log_line("manter pareamento desligado, código guardado apagado e código girado");
        }
        self.persist();
    }

    /// Esquecer aparelho: apaga código e nome guardados,
    /// gira o código e derruba a sessão atual se houver. Com
    /// manter pareamento ainda ligado, o código novo fica
    /// guardado para o próximo pareamento; o aparelho
    /// esquecido não volta com o código velho.
    fn forget_direct_device(&mut self) {
        if self.recorder.state == RecorderState::Recording {
            self.status = t("Pare a gravação para ligar ou desligar a câmera.").to_string();
            return;
        }
        let code = Self::new_pairing_code();
        self.direct_saved_name = None;
        self.direct_saved_code = if self.direct_keep_pairing {
            Some(code.clone())
        } else {
            None
        };
        self.direct_auto_accept = self.direct_keep_pairing;
        match &self.direct_receiver {
            Some(receiver) => {
                receiver.set_code(&code);
                receiver.drop_session();
            }
            None => {
                self.direct_lan_ip = Self::lan_ip();
                self.start_direct_receiver_with_code(&code, true);
            }
        }
        self.direct_pairing_open = false;
        self.direct_seen = "waiting".to_string();
        self.clear_camera_preview();
        self.persist();
        self.status = t("Aparelho esquecido e código novo gerado. Pareie de novo para reconectar.")
            .to_string();
        log_line("aparelho esquecido, sessão derrubada e código girado");
    }

    fn stop_direct(&mut self) {
        if self.recorder.state == RecorderState::Recording {
            self.status = t("Pare a gravação para ligar ou desligar a câmera.").to_string();
            return;
        }
        if let Some(receiver) = &self.direct_receiver {
            receiver.stop_stream();
        }
        self.direct_pairing_open = false;
        self.direct_auto_accept = false;
        self.direct_seen = "stopped".to_string();
        self.camera_enabled = false;
        self.clear_camera_preview();
        self.persist();
        self.status = t("Câmera desligada. Gravar continua possível só com áudio.").to_string();
        log_line("câmera direta desligada a pedido");
    }

    /// Encerrar o Toma libera a câmera do celular na hora:
    /// STOP, receptor derrubado e socket fechado, sem
    /// depender do Drop da entidade no fim do processo.
    fn shutdown_direct(&mut self) {
        if let Some(receiver) = &self.direct_receiver {
            receiver.stop_stream();
        }
        self.direct_receiver = None;
        self.direct_seen = "stopped".to_string();
        log_line("câmera direta encerrada com o Toma, STOP enviado ao celular");
    }

    fn direct_status(&self) -> Option<direct_camera::DirectStatus> {
        self.direct_receiver.as_ref().map(|r| r.status())
    }

    fn direct_connected(&self) -> bool {
        matches!(
            self.direct_status(),
            Some(direct_camera::DirectStatus::Connected { .. })
        )
    }

    /// Vigia da câmera direta no relógio lento: conexão fecha o
    /// painel e mostra a fonte, queda some com o cartão e
    /// avisa, reconexão avisa e a imagem volta sem reiniciar.
    /// Durante a gravação a bomba segue no mesmo quadro, os
    /// duplicados do buraco contam no selo.
    fn poll_direct(&mut self) -> bool {
        let Some(receiver) = &self.direct_receiver else {
            return false;
        };
        let status = receiver.status();
        let slot = receiver.frame_slot();
        let mut dirty = false;
        match &status {
            direct_camera::DirectStatus::Connected {
                name,
                width,
                height,
                declared_fps,
                fixed_bitrate_warning,
                ..
            } => {
                if self.direct_selected || self.direct_pairing_open || self.direct_auto_accept {
                    if !self.direct_selected {
                        // Receptor só escutando aceitou a
                        // reconexão: a direta assume a prévia
                        // agora, captura do Windows fecha.
                        self.camera = None;
                        self.camera_start_pending = false;
                    }
                    self.direct_selected = true;
                    self.camera_enabled = true;
                    self.frame_size = (*width, *height);
                    self.preview_shared
                        .negotiated_fps_milli
                        .store((declared_fps * 1000.0) as u32, Ordering::Relaxed);
                    if let Ok(mut source) = self.preview_shared.source.lock() {
                        let same = source
                            .as_ref()
                            .map(|s| Arc::ptr_eq(s, &slot))
                            .unwrap_or(false);
                        if !same {
                            *source = Some(slot);
                        }
                    }
                }
                if !(self.direct_selected || self.direct_pairing_open || self.direct_auto_accept) {
                    // Celular conectou sem a câmera estar
                    // pedida nesta abertura: STOP na hora,
                    // nunca captura sem o Toma mostrando.
                    receiver.stop_stream();
                }
                if self.direct_seen != "connected" {
                    let reconnected = self.direct_seen == "disconnected";
                    self.direct_seen = "connected".to_string();
                    self.direct_pairing_open = false;
                    if self.direct_keep_pairing {
                        // Nome e código do aparelho que conectou
                        // ficam guardados; código não vai ao log.
                        self.direct_saved_code = Some(receiver.code());
                        self.direct_saved_name = clean_pairing_name(name);
                        self.persist();
                    }
                    let message = if reconnected {
                        format!("{}: {name}", t("Celular reconectou"))
                    } else {
                        format!("{name} · {}", t("Celular conectado pela rede local"))
                    };
                    log_line(&message);
                    self.status = message.clone();
                    if reconnected {
                        self.error_banner = Some(message);
                    }
                    dirty = true;
                }
                // Fixo alto que não cabe na rede: banner e
                // barra de estado uma vez por sequência, sem
                // trocar sozinho para adaptativo.
                if *fixed_bitrate_warning && !self.direct_fixed_warning_seen {
                    self.direct_fixed_warning_seen = true;
                    let message = t("O bitrate fixo pode não caber na rede: o fps entregue está bem abaixo do pedido. O Toma não troca sozinho para adaptativo.").to_string();
                    log_line(&message);
                    self.status = message.clone();
                    self.error_banner = Some(message);
                    dirty = true;
                } else if !*fixed_bitrate_warning {
                    self.direct_fixed_warning_seen = false;
                }
            }
            direct_camera::DirectStatus::Disconnected { name, reason, .. } => {
                self.direct_fixed_warning_seen = false;
                if self.direct_seen != "disconnected" {
                    self.direct_seen = "disconnected".to_string();
                    let message = format!(
                        "{name}: {} ({reason})",
                        t("A conexão com o celular caiu. Esperando ele voltar com o mesmo código.")
                    );
                    log_line(&message);
                    self.status = message.clone();
                    self.error_banner = Some(message);
                    dirty = true;
                }
            }
            direct_camera::DirectStatus::Stopped { name } => {
                self.direct_fixed_warning_seen = false;
                if self.direct_seen != "stopped" {
                    self.direct_seen = "stopped".to_string();
                    self.camera_enabled = false;
                    self.clear_camera_preview();
                    let message = format!(
                        "{name} · {}",
                        t("Câmera do celular desligada pelo computador")
                    );
                    log_line(&message);
                    self.status = message;
                    dirty = true;
                }
            }
            direct_camera::DirectStatus::Waiting => {
                if self.direct_seen.is_empty() {
                    self.direct_seen = "waiting".to_string();
                }
            }
        }
        dirty
    }

    /// Abre a aba Afinador: liga a cópia de amostras no Tank-G
    /// e a thread de detecção. Sem gravar e durante a gravação
    /// igual, a faixa não é tocada. Tank-G desconectado não
    /// alimenta nada e a aba mostra o aviso honesto.
    fn open_tuner(&mut self) {
        self.tuner_open = true;
        if let Some(capture) = &self.tank_capture {
            capture.set_tuner(true);
            if let Ok(mut source) = self.tuner_source.lock() {
                *source = Some(capture.tuner_handle());
            }
        }
        if !self.tuner_stop.load(Ordering::Relaxed) {
            return;
        }
        self.tuner_stop.store(false, Ordering::Relaxed);
        let stop = Arc::clone(&self.tuner_stop);
        let source = Arc::clone(&self.tuner_source);
        let reading = Arc::clone(&self.tuner_reading);
        let a4_shared = Arc::clone(&self.tuner_a4_shared);
        std::thread::Builder::new()
            .name("toma-afinador".to_string())
            .spawn(move || {
                let mut smoothed: Option<f32> = None;
                while !stop.load(Ordering::Relaxed) {
                    let a4 = a4_shared.load(Ordering::Relaxed) as i32;
                    let handle = source.lock().ok().and_then(|s| s.clone());
                    let detected = handle.and_then(|h| {
                        let (samples, rate) = h.snapshot(8192);
                        if rate == 0 || samples.len() < 4096 {
                            None
                        } else {
                            toma_core::tuner::detect_pitch(&samples, rate, a4 as f32)
                        }
                    });
                    match detected {
                        Some(mut found) => {
                            // Suaviza dentro da mesma nota para o
                            // cents não tremer; nota nova entra
                            // direto.
                            let freq = match smoothed {
                                Some(prev)
                                    if (1200.0 * (found.freq_hz / prev).log2()).abs() < 60.0 =>
                                {
                                    prev * 0.55 + found.freq_hz * 0.45
                                }
                                _ => found.freq_hz,
                            };
                            smoothed = Some(freq);
                            let midi_float = 69.0 + 12.0 * (freq / a4 as f32).log2();
                            found.freq_hz = freq;
                            found.midi = midi_float.round() as i32;
                            found.cents = (midi_float - found.midi as f32) * 100.0;
                            if let Ok(mut slot) = reading.lock() {
                                *slot = Some((found, Instant::now()));
                            }
                        }
                        None => {
                            smoothed = None;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(90));
                }
            })
            .ok();
    }

    fn close_tuner(&mut self) {
        self.tuner_open = false;
        self.tuner_stop.store(true, Ordering::Relaxed);
        if let Some(capture) = &self.tank_capture {
            capture.set_tuner(false);
        }
        if let Ok(mut source) = self.tuner_source.lock() {
            *source = None;
        }
        if let Ok(mut slot) = self.tuner_reading.lock() {
            *slot = None;
        }
    }

    /// Com o painel aberto, captura do Tank-G que reconecta
    /// volta a alimentar o afinador sozinha. A4 mudou, a
    /// thread recomeça com a referência nova.
    fn poll_tuner(&mut self) -> bool {
        if !self.tuner_open || self.tab != Tab::Tuner {
            return false;
        }
        // Captura que reconecta volta a alimentar sozinha.
        // Sem captura presente, a fonte limpa e a leitura some
        // em vez de congelar a última nota.
        if self.tank_capture.is_some() && self.tank_connected() {
            if let Some(capture) = &self.tank_capture {
                capture.set_tuner(true);
                if let Ok(mut source) = self.tuner_source.lock() {
                    *source = Some(capture.tuner_handle());
                }
            }
        } else {
            if let Ok(mut source) = self.tuner_source.lock() {
                *source = None;
            }
            if let Ok(mut slot) = self.tuner_reading.lock() {
                *slot = None;
            }
        }
        true
    }

    fn set_tuner_mode(&mut self, mode: usize) {
        self.tuner_mode = mode.min(7);
        self.persist();
    }

    fn set_tuner_string(&mut self, string: Option<usize>) {
        self.tuner_string = string.filter(|i| *i < 6);
        self.persist();
    }

    fn set_tuner_a4(&mut self, a4: i32) {
        self.tuner_a4 = a4.clamp(415, 466);
        self.tuner_a4_shared
            .store(self.tuner_a4 as u32, Ordering::Relaxed);
        self.persist();
    }

    fn camera_rows(&self, cx: &mut Context<Self>, compact: bool) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        // Câmera direta só aparece conectada, cartão idêntico
        // à prévia: ponto verde, nome do aparelho e rede local.
        if let Some(direct_camera::DirectStatus::Connected {
            name,
            stats,
            weak,
            codec,
            codec_fallback,
            bitrate_kbps,
            bitrate_mode,
            fixed_bitrate_warning,
            jitter_dropped,
            recovering,
            ..
        }) = self.direct_status()
        {
            let chosen = self.direct_selected;
            rows.push(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if chosen { AMBER } else { BORDER }))
                    .bg(rgb(if chosen { 0x2a2113 } else { CARD }))
                    .child(
                        div()
                            .w(px(8.))
                            .h(px(8.))
                            .rounded_full()
                            .bg(rgb(0x22c55e))
                            .flex_none(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().font_weight(FontWeight::BOLD).child(name))
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(11.))
                                    .child(t("Câmera direta · Wi-Fi · rede local").to_string()),
                            )
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(11.))
                                    .child(if codec.is_video_codec() {
                                        format!(
                                            "{} · {}",
                                            codec.label(),
                                            Self::direct_bitrate_label(bitrate_mode, bitrate_kbps)
                                        )
                                    } else {
                                        codec.label().to_string()
                                    }),
                            )
                            .when(codec_fallback, |d| {
                                d.child(
                                    div()
                                        .text_color(rgb(0xe8a33d))
                                        .text_size(px(11.))
                                        .child(
                                            t("H.265 não passou no teste do celular, usando H.264")
                                                .to_string(),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .text_color(rgb(if weak || fixed_bitrate_warning || recovering { 0xe8a33d } else { MUTED }))
                                    .text_size(px(11.))
                                    .child(if recovering {
                                        // Imagem travada em
                                        // recuperação automática:
                                        // aviso visível mesmo
                                        // gravando, a gravação não
                                        // para e a bomba duplica o
                                        // último quadro até a
                                        // imagem voltar.
                                        format!("{} · {} {} · {} {}", t("Imagem travada, recuperando automaticamente sem parar a gravação"), stats.unique, t("quadros recebidos"), stats.dropped + stats.stale_dropped + jitter_dropped, t("descartados"))
                                    } else if fixed_bitrate_warning {
                                        format!("{} · {} {} · {} {}", t("bitrate fixo pode não caber na rede"), stats.unique, t("quadros recebidos"), stats.dropped + stats.stale_dropped + jitter_dropped, t("descartados"))
                                    } else if weak && !bitrate_mode.is_fixed() {
                                        format!("{} · {} {} · {} {}", t("Rede fraca, taxa reduzida para manter a imagem"), stats.unique, t("quadros recebidos"), stats.dropped + stats.stale_dropped + jitter_dropped, t("descartados"))
                                    } else {
                                        format!("{} {} · {} {}", stats.unique, t("quadros recebidos"), stats.dropped + stats.stale_dropped + jitter_dropped, t("descartados"))
                                    }),
                            )
                            .when(!chosen, |d| {
                                d.child(
                                    div()
                                        .id("choose-direct-camera")
                                        .occlude()
                                        .px_2()
                                        .py_1()
                                        .rounded_md()
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(rgb(0x4a443e))
                                        .bg(rgb(BAR))
                                        .hover(|st| st.bg(rgb(0x3a342f)))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.guard("choose_direct", |a| {
                                                a.direct_selected = true;
                                                a.direct_auto_accept = true;
                                                a.camera_enabled = true;
                                                a.camera = None;
                                                a.persist();
                                                a.status = format!(
                                                    "{}: {}",
                                                    t("fonte de vídeo atual"),
                                                    t("Câmera direta do celular")
                                                );
                                            });
                                            cx.notify();
                                        }))
                                        .child(t("Definir como fonte de vídeo").to_string()),
                                )
                            }),
                    )
                    .into_any_element(),
            );
        }
        if self.cameras.is_empty() && rows.is_empty() {
            rows.push(
                div()
                    .text_color(rgb(MUTED))
                    .child(t("Nenhuma câmera conectada").to_string())
                    .into_any_element(),
            );
            return rows;
        }
        for (i, name) in self.cameras.iter().enumerate() {
            let chosen = !self.direct_selected
                && (self.selected_camera.as_deref() == Some(name.as_str())
                    || (self.selected_camera.is_none() && i == 0));
            let name_click = name.clone();
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if chosen { AMBER } else { BORDER }))
                    .bg(rgb(if chosen { 0x2a2113 } else { CARD }))
                    .child(div().font_weight(FontWeight::BOLD).child(name.clone()))
                    .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                        if chosen && !self.camera_enabled {
                            t("fonte escolhida, câmera desligada").to_string()
                        } else if chosen {
                            t("fonte de vídeo atual").to_string()
                        } else {
                            t("conectada").to_string()
                        },
                    ))
                    .when(!compact || !chosen, |d| {
                        d.child(
                            div()
                                .id(("choose-camera", i))
                                .occlude()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgb(0x4a443e))
                                .bg(rgb(BAR))
                                .hover(|st| st.bg(rgb(0x3a342f)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.choose_camera(name_click.clone());
                                    cx.notify();
                                }))
                                .child(t("Definir como fonte de vídeo").to_string()),
                        )
                    })
                    .into_any_element(),
            );
        }
        rows
    }

    fn tank_diagnostic(&self) -> String {
        match &self.tank_capture {
            Some(c) if self.capture_present(&self.tank_capture) => {
                let mode = if c.exclusive_active() {
                    t("exclusivo")
                } else {
                    t("compartilhado, o Windows pode reamostrar")
                };
                let noise = match c.noise_floor_db() {
                    Some(db) => format!("{db:.1} dBFS"),
                    None => t("meça o ruído ficando em silêncio por alguns segundos").to_string(),
                };
                let peak = match c.session_peak_db() {
                    Some(db) => format!("{db:.1} dB"),
                    None => t("silêncio").to_string(),
                };
                let volume = match c.endpoint_volume() {
                    Some(v) => format!("{} {:.0}%", t("volume de entrada do Windows"), v * 100.0),
                    None => String::new(),
                };
                let container = if c.container_bits() != c.bits_per_sample() {
                    format!(", contêiner de {} bits", c.container_bits())
                } else {
                    String::new()
                };
                let last_stop = match (c.last_stop_reason(), c.last_stop_age_secs()) {
                    (Some(reason), Some(age)) => format!(
                        " · {} {} {} {}: {reason}",
                        t("última parada"),
                        t("há"),
                        age,
                        t("segundos")
                    ),
                    (Some(reason), None) => format!(" · {}: {reason}", t("última parada")),
                    _ => String::new(),
                };
                format!(
                    "{} · {} · {} Hz, {} bits{}, {} canais · {} {} dB · {}: {} · {}: {} · {} · {}: {}{}",
                    c.device_name(),
                    mode,
                    c.sample_rate(),
                    c.bits_per_sample(),
                    container,
                    c.channels(),
                    t("Ganho"),
                    self.tank_gain_db,
                    t("ruído no silêncio"),
                    noise,
                    t("pico da sessão"),
                    peak,
                    format!("{volume} · {} descontinuidades", c.discontinuities()),
                    t("reconexões"),
                    c.reconnects(),
                    last_stop,
                )
            }
            _ => format!(
                "{}: {}",
                t("Tank-G detectado, sem captura"),
                self.tank_error
                    .clone()
                    .unwrap_or_else(|| t("abrindo").to_string())
            ),
        }
    }

    fn mixer_strip(
        &self,
        name: &str,
        detail: &str,
        capture: Option<&audio_win::LiveCapture>,
        slot: u32,
        cx: &mut Context<Self>,
    ) -> Div {
        // Medidor vertical em entidade própria, a zona alvo de
        // -12 a -6 dB é o texto abaixo.
        let _ = capture;
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(CARD))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(12.))
                    .child(name.to_string()),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .text_size(px(11.))
                    .child(detail.to_string()),
            )
            .child({
                // Medidor e fader lado a lado. O fader é uma
                // coluna de segmentos clicáveis e arrastáveis
                // pelo clique em cada altura, de -24 a +12 dB,
                // sincronizado com o ganho dos Ajustes.
                let gain_db = if slot == 0 {
                    self.tank_gain_db
                } else {
                    self.mic_gain_db
                };
                let mut fader = div().w(px(26.)).h(px(190.)).flex().flex_col().gap(px(2.));
                for seg in (0..12).rev() {
                    let seg_db = -24 + seg * 3;
                    let lit = gain_db >= seg_db;
                    fader = fader.child(
                        div()
                            .id(("fader", slot as usize * 100 + seg as usize))
                            .occlude()
                            .flex_1()
                            .w(px(26.))
                            .rounded_sm()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(if lit { AMBER } else { 0x35302b }))
                            .bg(rgb(if lit { AMBER } else { 0x292524 }))
                            .hover(|st| st.bg(rgb(0xfbbf24)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if slot == 0 {
                                    this.tank_gain_db = seg_db;
                                } else {
                                    this.mic_gain_db = seg_db;
                                }
                                this.apply_monitor();
                                this.persist();
                                cx.notify();
                            })),
                    );
                }
                div()
                    .flex()
                    .gap_2()
                    .items_start()
                    .child(if slot == 0 {
                        self.tank_meter.clone()
                    } else {
                        self.voice_meter.clone()
                    })
                    .child(fader)
            })
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .text_size(px(11.))
                    .child(format!(
                        "{} {} dB",
                        t("Ganho"),
                        if slot == 0 {
                            self.tank_gain_db
                        } else {
                            self.mic_gain_db
                        }
                    )),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .text_size(px(11.))
                    .child(t("pico alvo entre -12 e -6 dB").to_string()),
            )
            .child({
                let muted = if slot == 0 {
                    self.tank_muted
                } else {
                    self.voice_muted
                };
                div()
                    .id(("mute-toggle", slot as usize))
                    .occlude()
                    .w_full()
                    .text_center()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(if muted { RED } else { 0x4a443e }))
                    .bg(rgb(if muted { 0x450a0a } else { 0x2c2723 }))
                    .when(muted, |d| {
                        d.text_color(rgb(0xf87171)).font_weight(FontWeight::BOLD)
                    })
                    .hover(|st| st.bg(rgb(0x3a342f)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if slot == 0 {
                            this.tank_muted = !this.tank_muted;
                        } else {
                            this.voice_muted = !this.voice_muted;
                        }
                        this.apply_monitor();
                        cx.notify();
                    }))
                    .child(format!(
                        "{}: {}",
                        t("Mudo"),
                        t(if muted { "Ligado" } else { "Desligado" })
                    ))
            })
            .child({
                let on = if slot == 0 {
                    self.monitor_tank
                } else {
                    self.monitor_voice
                };
                div()
                    .id(("monitor-toggle", slot as usize))
                    .occlude()
                    .w_full()
                    .text_center()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(if on { AMBER } else { 0x4a443e }))
                    .bg(rgb(if on { 0x2a2113 } else { 0x2c2723 }))
                    .when(on, |d| {
                        d.text_color(rgb(0xfbbf24)).font_weight(FontWeight::BOLD)
                    })
                    .hover(|st| st.bg(rgb(0x3a342f)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.guard("monitor-toggle", |a| {
                            if slot == 0 {
                                a.monitor_tank = !a.monitor_tank;
                            } else {
                                a.monitor_voice = !a.monitor_voice;
                            }
                            a.apply_monitor_explicit();
                            a.persist();
                        });
                        cx.notify();
                    }))
                    .child(format!(
                        "{}: {}",
                        t("Retorno"),
                        t(if on { "Ligado" } else { "Desligado" })
                    ))
            })
            // Clareza de voz só na faixa da voz: interruptor e
            // intensidade lado a lado, sem apertar o mixer.
            .when(slot == 1, |d| {
                let on = self.voice_clarity;
                let percent = (self.voice_clarity_amount * 100.0).round() as i32;
                d.child(
                    div()
                        .flex()
                        .gap_1()
                        .w_full()
                        .child(
                            div()
                                .id("clarity-toggle")
                                .occlude()
                                .flex_1()
                                .min_w(px(0.))
                                .text_center()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgb(if on { AMBER } else { 0x4a443e }))
                                .bg(rgb(if on { 0x2a2113 } else { 0x2c2723 }))
                                .when(on, |d| {
                                    d.text_color(rgb(0xfbbf24)).font_weight(FontWeight::BOLD)
                                })
                                .hover(|st| st.bg(rgb(0x3a342f)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.guard("clarity-toggle", |a| {
                                        a.voice_clarity = !a.voice_clarity;
                                        a.apply_gains();
                                        a.persist();
                                    });
                                    cx.notify();
                                }))
                                .child(format!(
                                    "{}: {}",
                                    t("Clareza"),
                                    t(if on { "Ligado" } else { "Desligado" })
                                )),
                        )
                        .child(
                            div()
                                .id("clarity-amount")
                                .occlude()
                                .px_2()
                                .text_center()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgb(0x4a443e))
                                .bg(rgb(0x2c2723))
                                .hover(|st| st.bg(rgb(0x3a342f)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.guard("clarity-amount", |a| {
                                        a.voice_clarity_amount = if a.voice_clarity_amount >= 0.99 {
                                            0.4
                                        } else {
                                            (a.voice_clarity_amount + 0.2).min(1.0)
                                        };
                                        a.apply_gains();
                                        a.persist();
                                    });
                                    cx.notify();
                                }))
                                .child(format!("{percent}%")),
                        ),
                )
                .child(
                    div()
                        .id("clarity-model")
                        .occlude()
                        .w_full()
                        .text_center()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(0x4a443e))
                        .bg(rgb(0x2c2723))
                        .text_size(px(11.))
                        .hover(|st| st.bg(rgb(0x3a342f)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.guard("clarity-model", |a| {
                                a.voice_clarity_model = (a.voice_clarity_model + 1) % 2;
                                a.apply_gains();
                                a.persist();
                            });
                            cx.notify();
                        }))
                        .child(format!("{}: {}", t("Modelo"), self.clarity_model_label())),
                )
                .when(self.clarity_paused_by_broadcast(), |d| {
                    d.child(
                        div()
                            .text_color(rgb(0xfbbf24))
                            .text_size(px(10.))
                            .child(t("Broadcast já processa a voz, clareza pausada").to_string()),
                    )
                })
            })
    }

    /// Liga e desliga a saída do retorno conforme os
    /// interruptores das faixas. Só escuta, nunca altera a
    /// gravação nem o medidor.
    /// Ganho e mudo valem na captura de verdade, não só no
    /// desenho do fader. Ganho zero grava os bytes fiéis.
    fn apply_gains(&self) {
        if let Some(c) = &self.tank_capture {
            c.set_gain(self.tank_gain_db as f32, self.tank_muted);
            // Tank-G nunca recebe clareza, nem por engano.
            c.set_clarity(false, self.voice_clarity_amount, self.voice_clarity_model);
            // Compensação de afinação só na cópia de escuta
            // do retorno; a faixa gravada segue fiel.
            c.set_pitch(self.tank_pitch_semitones, self.tank_pitch_cents);
        }
        if let Some(c) = &self.mic_capture {
            c.set_gain(self.mic_gain_db as f32, self.voice_muted);
            c.set_clarity(
                self.clarity_effective(),
                self.voice_clarity_amount,
                self.voice_clarity_model,
            );
            // Voz nunca recebe compensação de afinação.
            c.set_pitch(0.0, 0);
        }
        if let Some(c) = &self.broadcast_capture {
            c.set_gain(self.mic_gain_db as f32, self.voice_muted);
            // Broadcast já vem processado: clareza não empilha.
            c.set_clarity(false, self.voice_clarity_amount, self.voice_clarity_model);
            c.set_pitch(0.0, 0);
        }
    }

    /// Clareza valendo de verdade agora: ligada e a voz não
    /// vindo do Broadcast. Com Broadcast ativo ela pausa
    /// sozinha e a tela avisa, em vez de empilhar dois
    /// isolamentos por IA na mesma voz.
    /// Rótulo sem ambiguidade da compensação: positivo é
    /// ouvir acima do tocado, negativo abaixo, zero é sem
    /// compensação. Guitarra meio tom abaixo para ouvir no
    /// padrão pede +1.
    fn pitch_label(&self) -> String {
        if toma_core::pitch_is_off(self.tank_pitch_semitones, self.tank_pitch_cents) {
            return t("0, sem compensação").to_string();
        }
        let semitones = format!("{:+.1}", self.tank_pitch_semitones).replace('.', ",");
        let cents = if self.tank_pitch_cents != 0 {
            format!(" {:+} cents", self.tank_pitch_cents)
        } else {
            String::new()
        };
        let direction = if self.tank_pitch_semitones > 0.0
            || (self.tank_pitch_semitones == 0.0 && self.tank_pitch_cents > 0)
        {
            t("acima do tocado")
        } else {
            t("abaixo do tocado")
        };
        format!("{semitones} {} {direction}{cents}", t("semitons"))
    }

    /// Abre o instalador já baixado e conferido, uma vez
    /// só, quando a atualização automática está ligada e
    /// não há gravação em andamento. Gravando, espera e
    /// avisa em vez de instalar no meio.
    fn install_update_if_ready(&mut self, reason: &str) -> bool {
        if !self.auto_update || self.update_install_started {
            return false;
        }
        let update::UpdatePhase::Ready { tag, path } = self.update.phase() else {
            return false;
        };
        if self.recorder.state == RecorderState::Recording {
            self.update_waiting_recording = true;
            self.status = format!(
                "{} {tag}: {}",
                t("Versão nova disponível"),
                t("espera a gravação parar para instalar, nunca no meio da gravação")
            );
            log_line(&format!(
                "atualização {tag} pronta gravando: instalação espera parar ou fechar"
            ));
            return false;
        }
        match update::open_installer(&path, update::installed_scope()) {
            Ok(()) => {
                self.update_install_started = true;
                self.update_waiting_recording = false;
                self.status = format!("{} {tag}", t("Instalando a atualização"));
                log_line(&format!(
                    "atualização {tag}: instalador aberto ({reason}), mesmo escopo da instalação"
                ));
                true
            }
            Err(message) => {
                self.error_banner = Some(message.clone());
                log_line(&format!(
                    "atualização {tag} não abriu o instalador: {message}"
                ));
                false
            }
        }
    }

    /// Progresso e avisos da atualização na barra de estado,
    /// e a instalação que esperava a gravação parar.
    fn poll_update(&mut self) -> bool {
        let phase = self.update.phase();
        let seen = format!("{phase:?}");
        let mut dirty = false;
        if seen != self.update_phase_seen {
            self.update_phase_seen = seen;
            dirty = true;
            match &phase {
                update::UpdatePhase::Checking => {
                    if self.auto_update {
                        self.status = t("Verificando atualização").to_string();
                    }
                }
                update::UpdatePhase::Downloading { tag, percent } => {
                    self.status = format!("{} {tag}: {percent}%", t("Baixando atualização"));
                }
                update::UpdatePhase::Ready { tag, .. } => {
                    if self.recorder.state == RecorderState::Recording {
                        self.update_waiting_recording = true;
                        self.status = format!(
                            "{} {tag}: {}",
                            t("Versão nova disponível"),
                            t("espera a gravação parar para instalar, nunca no meio da gravação")
                        );
                        log_line(&format!(
                            "atualização {tag} baixada e conferida gravando: espera parar ou fechar"
                        ));
                    } else if self.auto_update {
                        self.status = format!(
                            "{} {tag}: {}",
                            t("Versão nova disponível"),
                            t("instala ao fechar ou com um toque nos Ajustes")
                        );
                        log_line(&format!(
                            "atualização {tag} baixada e conferida: instala ao fechar ou com um toque"
                        ));
                    }
                }
                update::UpdatePhase::Failed { message } => {
                    if self.auto_update {
                        self.status = format!("{}: {message}", t("A atualização falhou"));
                        log_line(&format!("atualização automática falhou: {message}"));
                    }
                }
                update::UpdatePhase::UpToDate => {
                    if self.auto_update {
                        log_line("atualização automática: já está na versão mais nova");
                    }
                }
                _ => {}
            }
        }
        if self.update_waiting_recording && self.recorder.state != RecorderState::Recording {
            dirty |= self.install_update_if_ready("gravação parou");
        }
        dirty
    }

    fn clarity_effective(&self) -> bool {
        self.voice_clarity && !(self.broadcast_voice && self.broadcast_capture.is_some())
    }

    fn clarity_model_label(&self) -> &'static str {
        match self.voice_clarity_model {
            1 => t("RNNoise original"),
            _ => t("RNNoise Rust"),
        }
    }

    fn clarity_paused_by_broadcast(&self) -> bool {
        self.voice_clarity && self.broadcast_voice && self.broadcast_capture.is_some()
    }

    /// Clique explícito no retorno ou troca de saída: solta a
    /// trava de falha e tenta de novo. Varredura automática e
    /// volume não destravam, para erro não virar laço de
    /// tentativas a cada poucos segundos.
    fn apply_monitor_explicit(&mut self) {
        self.monitor_blocked = false;
        self.monitor_blocked_disconnect = false;
        self.apply_monitor();
    }

    /// Liga e desliga a saída do retorno conforme os
    /// interruptores das faixas. Nunca bloqueia quem chamou:
    /// abrir a saída roda em thread própria com prazo, o
    /// resultado volta por canal e `poll_monitor` aplica.
    /// Ligar e desligar durante a gravação só mexe na cópia
    /// de escuta, as faixas gravadas não passam por aqui.
    /// Pânico aqui vira monitor_error e aviso na tela, com o
    /// app e a gravação intactos.
    fn apply_monitor(&mut self) {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.reconcile_monitor()));
        if let Err(payload) = result {
            let message = format!(
                "pânico ao aplicar o retorno, retorno desligado e gravação intacta: {}",
                audio_win::panic_text(&payload)
            );
            log_line(&message);
            self.monitor_opening = None;
            self.monitor_opening_device = None;
            self.monitor_opening_since = None;
            self.monitor_output = None;
            self.monitor_output_device = None;
            self.monitor_blocked = true;
            self.monitor_error = Some(message.clone());
            self.error_banner = Some(format!("{}: {message}", t("Retorno")));
        }
    }

    fn reconcile_monitor(&mut self) {
        self.apply_gains();
        let wanted = self.monitor_tank || self.monitor_voice;
        if !wanted {
            self.set_monitor_flags(false);
            if self.monitor_output.is_some() {
                // Descartar não espera a thread: o fechamento
                // roda fora da interface.
                self.monitor_output = None;
                self.monitor_output_device = None;
                log_line("retorno desligado");
            }
            // Abertura em andamento fica para o poll descartar
            // quando voltar, ou reaproveitar se ligar de novo
            // na mesma saída antes disso.
            self.monitor_error = None;
            self.monitor_blocked = false;
            self.monitor_blocked_disconnect = false;
            return;
        }
        if self.monitor_output.is_some() {
            if self.monitor_output_device == Some(self.selected_output_device.clone()) {
                self.set_monitor_flags(true);
                return;
            }
            // Trocou de saída com o retorno ligado: fecha a
            // antiga sem travar e abre a nova em seguida.
            self.set_monitor_flags(false);
            self.monitor_output = None;
            self.monitor_output_device = None;
        }
        if self.monitor_opening.is_some() {
            self.set_monitor_flags(false);
            return;
        }
        if self.monitor_blocked {
            self.set_monitor_flags(false);
            return;
        }
        self.set_monitor_flags(false);
        let device = self.selected_output_device.clone();
        let (tx, rx) = mpsc::channel::<Result<audio_win::MonitorOutput, String>>();
        self.monitor_opening = Some(rx);
        self.monitor_opening_device = Some(device.clone());
        self.monitor_opening_since = Some(Instant::now());
        self.monitor_error = None;
        let spawned = std::thread::Builder::new()
            .name("toma-abrir-retorno".to_string())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    audio_win::start_monitor_output(device.as_deref(), log_line)
                }))
                .unwrap_or_else(|payload| {
                    Err(format!(
                        "pânico ao abrir o retorno, gravação intacta: {}",
                        audio_win::panic_text(&payload)
                    ))
                });
                // Se a tela desistiu desta abertura, o
                // resultado cai aqui e a saída aberta é
                // descartada nesta thread, sem travar ninguém.
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            self.monitor_opening = None;
            self.monitor_opening_device = None;
            self.monitor_opening_since = None;
            self.monitor_blocked = true;
            let message = format!("criar thread de abertura do retorno: {e}");
            log_line(&format!("retorno falhou: {message}"));
            self.monitor_error = Some(message.clone());
            self.error_banner = Some(format!("{}: {message}", t("Retorno")));
        }
    }

    /// Aplica o resultado da abertura assíncrona e o erro de
    /// uma saída que parou no meio, inclusive durante a
    /// gravação. Erro vira monitor_error, aviso na tela e
    /// trava de nova tentativa automática.
    fn poll_monitor(&mut self) -> bool {
        let mut dirty = false;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.poll_monitor_inner(&mut dirty)
        }));
        if let Err(payload) = result {
            let message = format!(
                "pânico ao conferir o retorno, retorno desligado e gravação intacta: {}",
                audio_win::panic_text(&payload)
            );
            log_line(&message);
            self.monitor_opening = None;
            self.monitor_opening_device = None;
            self.monitor_opening_since = None;
            self.monitor_output = None;
            self.monitor_output_device = None;
            self.monitor_blocked = true;
            self.monitor_error = Some(message.clone());
            self.error_banner = Some(format!("{}: {message}", t("Retorno")));
            return true;
        }
        dirty
    }

    fn poll_monitor_inner(&mut self, dirty: &mut bool) {
        if self
            .monitor_retry_at
            .map(|at| Instant::now() >= at)
            .unwrap_or(false)
            && (self.monitor_tank || self.monitor_voice)
            && self.monitor_output.is_none()
            && self.monitor_opening.is_none()
        {
            self.monitor_retry_at = None;
            self.monitor_blocked = false;
            self.status = t("Retorno reconectando sem parar a gravação").to_string();
            self.apply_monitor();
            *dirty = true;
        }
        if let Some(output) = &self.monitor_output {
            if let Some(error) = output.error() {
                log_line(&format!("retorno parou: {error}"));
                self.set_monitor_flags(false);
                self.monitor_output = None;
                self.monitor_output_device = None;
                if toma_core::monitor_error_is_device_invalidated(&error)
                    && self.monitor_retry_attempts < 5
                {
                    self.monitor_retry_attempts += 1;
                    let delay =
                        Duration::from_millis(500 * (1 << (self.monitor_retry_attempts - 1)));
                    self.monitor_retry_at = Some(Instant::now() + delay);
                    self.monitor_blocked = true;
                    self.monitor_error = None;
                    self.status = t("Retorno reconectando sem parar a gravação").to_string();
                } else {
                    self.monitor_blocked = true;
                    self.monitor_error = Some(error.clone());
                    self.error_banner = Some(format!("{}: {}", t("Retorno"), t("a saída de áudio foi invalidada pelo Windows e não voltou. A gravação continua.")));
                }
                *dirty = true;
                return;
            }
        }
        let Some(rx) = &self.monitor_opening else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(output)) => {
                self.monitor_opening = None;
                self.monitor_opening_since = None;
                let requested = self.monitor_opening_device.take();
                let wanted = self.monitor_tank || self.monitor_voice;
                *dirty = true;
                if !wanted || requested != Some(self.selected_output_device.clone()) {
                    // Desligou ou trocou de saída enquanto
                    // abria: descarta sem travar e reconcilia
                    // para o pedido atual.
                    drop(output);
                    log_line("retorno aberto descartado, pedido mudou durante a abertura");
                    self.apply_monitor();
                    return;
                }
                log_line(&format!(
                    "retorno ligado em {} a {} Hz, {} canais. Só a cópia de escuta converte para a taxa da saída, a gravação continua nativa.",
                    output.device_name(),
                    output.sample_rate(),
                    output.channels()
                ));
                self.monitor_output = Some(output);
                self.monitor_output_device = requested;
                self.monitor_error = None;
                self.monitor_blocked = false;
                self.monitor_retry_attempts = 0;
                self.monitor_retry_at = None;
                self.set_monitor_flags(true);
            }
            Ok(Err(error)) => {
                self.monitor_opening = None;
                self.monitor_opening_since = None;
                let requested = self.monitor_opening_device.take();
                let wanted = self.monitor_tank || self.monitor_voice;
                *dirty = true;
                if !wanted || requested != Some(self.selected_output_device.clone()) {
                    log_line(&format!(
                        "abertura antiga do retorno falhou e foi descartada: {error}"
                    ));
                    self.apply_monitor();
                    return;
                }
                log_line(&format!("retorno falhou: {error}"));
                self.set_monitor_flags(false);
                self.monitor_blocked = true;
                if toma_core::monitor_error_is_device_invalidated(&error)
                    && self.monitor_retry_attempts < 5
                {
                    self.monitor_retry_attempts += 1;
                    self.monitor_retry_at = Some(
                        Instant::now()
                            + Duration::from_millis(500 * (1 << (self.monitor_retry_attempts - 1))),
                    );
                    self.monitor_error = None;
                    self.status = t("Retorno reconectando sem parar a gravação").to_string();
                } else {
                    self.monitor_error = Some(error.clone());
                    self.error_banner = Some(format!("{}: {error}", t("Retorno")));
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                // A abertura já tem prazo de 5 segundos na
                // thread. Se nem o resultado voltar em 8, a
                // tela desiste desta abertura com erro
                // visível em vez de esperar para sempre.
                let expired = self
                    .monitor_opening_since
                    .map(|since| since.elapsed() > Duration::from_secs(8))
                    .unwrap_or(false);
                if expired {
                    self.monitor_opening = None;
                    self.monitor_opening_device = None;
                    self.monitor_opening_since = None;
                    self.set_monitor_flags(false);
                    self.monitor_blocked = true;
                    let message =
                        "a abertura do retorno não respondeu e foi cancelada. A gravação continua, desligue e ligue o retorno para tentar de novo."
                            .to_string();
                    log_line(&format!("retorno falhou: {message}"));
                    self.monitor_error = Some(message.clone());
                    self.error_banner = Some(format!("{}: {message}", t("Retorno")));
                    *dirty = true;
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.monitor_opening = None;
                self.monitor_opening_device = None;
                self.monitor_opening_since = None;
                self.set_monitor_flags(false);
                self.monitor_blocked = true;
                let message = "a thread de abertura do retorno morreu".to_string();
                log_line(&format!("retorno falhou: {message}"));
                self.monitor_error = Some(message.clone());
                self.error_banner = Some(format!("{}: {message}", t("Retorno")));
                *dirty = true;
            }
        }
    }

    /// Interruptores da cópia de escuta nas capturas. Só
    /// ligados com a saída aberta de verdade: sem saída,
    /// nenhuma amostra entra nos anéis e a gravação segue
    /// exatamente igual.
    fn set_monitor_flags(&self, output_open: bool) {
        if let Some(c) = &self.tank_capture {
            c.set_monitor(0, output_open && self.monitor_tank, self.monitor_volume);
        }
        // A voz do retorno é a que está no mixer: Broadcast se
        // ligado, senão o AM8 cru. Nunca os dois somados.
        let voice_on_broadcast = self.broadcast_voice && self.broadcast_capture.is_some();
        if let Some(c) = &self.mic_capture {
            c.set_monitor(
                1,
                output_open && self.monitor_voice && !voice_on_broadcast,
                self.monitor_volume,
            );
        }
        if let Some(c) = &self.broadcast_capture {
            c.set_monitor(
                1,
                output_open && self.monitor_voice && voice_on_broadcast,
                self.monitor_volume,
            );
        }
    }

    fn monitor_diagnostic(&self) -> String {
        if self.monitor_opening.is_some() {
            return format!("{}: {}", t("Retorno"), t("Abrindo o retorno"));
        }
        match &self.monitor_output {
            Some(o) => format!(
                "{}: {} · {} Hz, {} canais · {}",
                t("Retorno"),
                o.device_name(),
                o.sample_rate(),
                o.channels(),
                t("só a escuta converte para a taxa da saída, a gravação continua nativa")
            ),
            None => match &self.monitor_error {
                Some(e) => format!("{}: {e}", t("Retorno")),
                None => format!("{}: {}", t("Retorno"), t("Desligado")),
            },
        }
    }

    fn menu_dropdown(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(menu) = self.open_menu else {
            return Vec::new();
        };
        let recording = self.recorder.state == RecorderState::Recording;
        let items: Vec<(&str, u8)> = match menu {
            0 => vec![
                (t("Abrir pasta"), 0),
                (t("Biblioteca"), 3),
                (t("Fechar o Toma"), 1),
            ],
            1 => vec![
                (if recording { t("Parar") } else { t("Gravar") }, 2),
                (t("Biblioteca"), 3),
            ],
            2 => vec![(t("Ajustes de áudio"), 4), (t("Ajustes de vídeo"), 5)],
            3 => vec![
                (t("Tela cheia"), 6),
                (t("Gravar"), 7),
                (t("Afinador"), 11),
                (t("Biblioteca"), 3),
                (t("Ajustes"), 8),
            ],
            _ => vec![(t("Sobre o Toma"), 9), (t("Verificar atualização"), 10)],
        };
        let left = [64., 128., 204., 262., 316.][menu.min(4)];
        let mut panel = div()
            .absolute()
            .top(px(34.))
            .left(px(left))
            .w(px(240.))
            .occlude()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x44403c))
            .bg(rgb(0x211d1a))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .font_weight(FontWeight::BOLD)
                            .child(
                                [
                                    t("Arquivo"),
                                    t("Gravação"),
                                    t("Fontes"),
                                    t("Exibir"),
                                    t("Ajuda"),
                                ][menu.min(4)]
                                .to_string(),
                            ),
                    )
                    .child(
                        div()
                            .id("menu-close")
                            .occlude()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(0x44403c)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_menu = None;
                                cx.notify();
                            }))
                            .child("✕"),
                    ),
            );
        for (i, (label, action)) in items.into_iter().enumerate() {
            panel = panel.child(
                div()
                    .id(("menu-item", menu * 10 + i))
                    .occlude()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x2c2723)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_menu = None;
                        match action {
                            0 => this.open_recordings_folder(),
                            1 => window.remove_window(),
                            2 => this.request_record(),
                            3 => this.switch_tab(Tab::Library),
                            4 => {
                                this.switch_tab(Tab::Settings);
                                this.settings_category = 1;
                            }
                            5 => {
                                this.switch_tab(Tab::Settings);
                                this.settings_category = 0;
                            }
                            6 => window.toggle_fullscreen(),
                            7 => this.switch_tab(Tab::Record),
                            8 => this.switch_tab(Tab::Settings),
                            9 => this.about_open = true,
                            11 => this.switch_tab(Tab::Tuner),
                            _ => {
                                this.switch_tab(Tab::Settings);
                                this.settings_category = 4;
                                update::start(Arc::clone(&this.update));
                            }
                        }
                        cx.notify();
                    }))
                    .child(label.to_string()),
            );
        }
        vec![
            div()
                .id("menu-catcher")
                .absolute()
                .inset_0()
                .occlude()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_menu = None;
                    cx.notify();
                }))
                .into_any_element(),
            panel.into_any_element(),
        ]
    }

    fn spawn_scan(&mut self, force_tank: bool, force_voice: bool, force_camera: bool) {
        self.spawn_scan_inner(force_tank, force_voice, force_camera, false);
    }

    /// Botão Atualizar fontes, no painel de fontes e no
    /// mixer: reenumera guitarra, voz, Broadcast, saída e
    /// câmera na hora, mesmo com captura viva, para revalidar
    /// presença. Captura saudável não é derrubada nem
    /// reaberta, só abre o que falta, e a barra de estado
    /// mostra o que foi achado quando a varredura voltar.
    /// Sem travar a interface: tudo em thread própria.
    fn refresh_sources(&mut self) {
        self.status = format!("{}…", t("Atualizando fontes"));
        self.spawn_scan_inner(false, false, false, true);
    }

    fn spawn_scan_inner(
        &mut self,
        force_tank: bool,
        force_voice: bool,
        force_camera: bool,
        manual_refresh: bool,
    ) {
        // Fila única: varredura em andamento nunca ganha uma
        // concorrente trocando o canal de resposta no meio.
        // Pedido novo coalesce: manual tem prioridade e roda
        // logo que a atual voltar, comum idem sem duplicar.
        if self.scan_in_flight {
            if manual_refresh {
                self.refresh_queued = true;
            } else {
                self.scan_queued = true;
            }
            return;
        }
        if force_camera {
            self.camera_start_pending = false;
        }
        self.scan_in_flight = true;
        self.scan_manual = manual_refresh;
        // Durante a gravação a varredura só enumera: nenhuma
        // captura nova abre no meio e nenhuma faixa é tocada.
        // Quem mantém a faixa é o supervisor da captura, e a
        // limpeza de fonte ausente espera parar de gravar.
        let recording = self.recorder.state == RecorderState::Recording;
        let need_tank = !recording && (force_tank || self.tank_capture.is_none());
        let need_voice = !recording && (force_voice || self.mic_capture.is_none());
        let need_broadcast = !recording && self.broadcast_capture.is_none();
        let need_camera = !recording
            && self.camera_enabled
            && !self.direct_selected
            && (force_camera || self.camera.is_none());
        let selected_camera = self.selected_camera.clone();
        let selected_tank = self.selected_tank_device.clone();
        let selected_voice = self.selected_voice_device.clone();
        let exclusive = self.tank_exclusive;
        let mic_exclusive = self.mic_exclusive;
        let (tx, rx) = mpsc::channel::<Devices>();
        self.devices_rx = Some(rx);
        std::thread::Builder::new()
            .name("toma-fontes".to_string())
            .spawn(move || {
                let devices = scan_devices(
                    need_tank,
                    need_voice,
                    need_broadcast,
                    need_camera,
                    &selected_tank,
                    &selected_voice,
                    &selected_camera,
                    exclusive,
                    mic_exclusive,
                    manual_refresh,
                );
                let _ = tx.send(devices);
            })
            .ok();
    }

    fn device_present(&self, name: &str) -> bool {
        self.audio_devices
            .iter()
            .any(|d| d.active && d.name == name)
    }

    /// Captura presente de verdade: dispositivo na enumeração
    /// ativa mais recente, não só captura viva. Era o erro da
    /// fonte desconectada que ficava no mixer: o supervisor
    /// fica reconectando com o pedal fora e a captura existe,
    /// mas o dispositivo sumiu da enumeração. Durante a
    /// gravação a faixa se mantém mesmo ausente, com o aviso
    /// de reconexão, e enumeração inconclusiva por falha de
    /// COM mantém o que estava.
    fn capture_present(&self, capture: &Option<audio_win::LiveCapture>) -> bool {
        let Some(capture) = capture else {
            return false;
        };
        self.recorder.state == RecorderState::Recording
            || self.audio_enum_failed
            || !self.devices_loaded
            || self.device_present(&capture.device_name())
    }

    fn tank_connected(&self) -> bool {
        self.capture_present(&self.tank_capture)
            || self
                .audio_devices
                .iter()
                .any(|d| d.active && classify_capture_device(&d.name) == CaptureRole::TankG)
            || self
                .selected_tank_device
                .as_ref()
                .map(|n| self.device_present(n))
                .unwrap_or(false)
    }

    fn voice_connected(&self) -> bool {
        self.capture_present(&self.mic_capture)
            || self.capture_present(&self.broadcast_capture)
            || self
                .selected_voice_device
                .as_ref()
                .map(|n| self.device_present(n))
                .unwrap_or(false)
            || self.audio_devices.iter().any(|d| {
                d.active
                    && matches!(
                        classify_capture_device(&d.name),
                        CaptureRole::Voice | CaptureRole::BroadcastVoice
                    )
            })
    }

    fn broadcast_connected(&self) -> bool {
        self.capture_present(&self.broadcast_capture)
            || self.audio_devices.iter().any(|d| {
                d.active && classify_capture_device(&d.name) == CaptureRole::BroadcastVoice
            })
    }

    fn audio_status(&self) -> String {
        let tank = match &self.tank_capture {
            Some(c) if self.capture_present(&self.tank_capture) && c.exclusive_active() => {
                format!(
                    "Tank-G: {} · {} {} Hz, {} bits",
                    c.device_name(),
                    t("exclusivo"),
                    c.sample_rate(),
                    c.bits_per_sample()
                )
            }
            Some(c) if self.capture_present(&self.tank_capture) => format!(
                "Tank-G: {} · {} {} Hz, {} bits",
                c.device_name(),
                t("compartilhado, o Windows pode reamostrar"),
                c.sample_rate(),
                c.bits_per_sample()
            ),
            _ if self.tank_connected() => format!(
                "{}: {}",
                t("Tank-G detectado, sem captura"),
                self.tank_error
                    .clone()
                    .unwrap_or_else(|| t("abrindo").to_string())
            ),
            _ => t("Tank-G não conectado. Conecte o pedal para afinar.").to_string(),
        };
        let voice = match &self.mic_capture {
            Some(c) if self.capture_present(&self.mic_capture) => {
                format!("{}: {}", t("voz"), c.device_name())
            }
            _ => format!("{}: {}", t("voz"), t("nenhuma")),
        };
        format!("{tank} · {voice}")
    }

    /// Vigia de captura parada. A thread de captura se
    /// reconecta sozinha em até poucos segundos, inclusive
    /// durante a gravação, preenchendo o buraco da faixa com
    /// silêncio e sem tocar nas outras. Aqui a tela só avisa
    /// uma vez por parada e uma vez por reconexão, com o
    /// motivo em linguagem simples. Captura cuja thread
    /// morreu de vez, pânico, é derrubada e reaberta pela
    /// varredura fora de gravação.
    fn poll_captures(&mut self) -> bool {
        let mut dirty = false;
        let recording = self.recorder.state == RecorderState::Recording;
        for (slot, capture, label) in [
            (0usize, &self.tank_capture, "Tank-G"),
            (1, &self.mic_capture, "voz"),
            (2, &self.broadcast_capture, "NVIDIA Broadcast"),
        ] {
            let Some(capture) = capture else { continue };
            if capture.stops() > self.capture_stops_seen[slot] {
                self.capture_stops_seen[slot] = capture.stops();
                let reason = capture
                    .last_stop_reason()
                    .unwrap_or_else(|| t("captura parada, reconectando").to_string());
                let message = format!(
                    "{label}: {}, {reason}",
                    t("parou de capturar, reconectando sem perder as outras faixas")
                );
                log_line(&message);
                // Invalidação repetida não vira banner a cada
                // reconexão: um aviso por minuto por fonte, o
                // resto fica no log e no diagnóstico.
                let show = self.capture_notice_at[slot]
                    .map(|at| at.elapsed() > Duration::from_secs(60))
                    .unwrap_or(true);
                if show {
                    self.capture_notice_at[slot] = Some(std::time::Instant::now());
                    self.capture_notice_pending[slot] = true;
                    self.capture_notice_since[slot] = Some(std::time::Instant::now());
                    self.capture_notice_message[slot] = Some(message.clone());
                    // Queda que volta em segundos é só barra
                    // de estado. Banner só se passar de 4 s
                    // sem reconectar, conferido abaixo: era
                    // banner repetido gravando por queda de
                    // 2 s do Tank-G que já tinha voltado.
                    self.status = message;
                }
                dirty = true;
            }
            if capture.reconnects() > self.capture_reconnects_seen[slot] {
                self.capture_reconnects_seen[slot] = capture.reconnects();
                let mode = if capture.exclusive_active() {
                    t("exclusivo").to_string()
                } else {
                    t("compartilhado, o Windows pode reamostrar").to_string()
                };
                let message = format!(
                    "{label}: {} · {mode} · {} Hz, {} bits",
                    t("captura reconectou"),
                    capture.sample_rate(),
                    capture.bits_per_sample()
                );
                log_line(&message);
                if self.capture_notice_pending[slot] {
                    self.capture_notice_pending[slot] = false;
                    self.capture_notice_since[slot] = None;
                    self.capture_notice_message[slot] = None;
                    self.status = message;
                }
                dirty = true;
            }
        }
        for slot in 0..3 {
            if self.capture_notice_pending[slot] {
                let still_down = [
                    &self.tank_capture,
                    &self.mic_capture,
                    &self.broadcast_capture,
                ][slot]
                    .as_ref()
                    .map(|c| c.reconnecting())
                    .unwrap_or(false);
                let long_enough = self.capture_notice_since[slot]
                    .map(|at| at.elapsed() > Duration::from_secs(4))
                    .unwrap_or(false);
                if still_down && long_enough {
                    if let Some(message) = self.capture_notice_message[slot].take() {
                        self.error_banner = Some(message);
                        dirty = true;
                    }
                }
            }
        }
        // Thread morta de vez, sem supervisor: só então derruba
        // e reabre pela varredura. Reconectando não derruba.
        let mut stalls: Vec<(usize, String, String)> = Vec::new();
        for (slot, capture, label) in [
            (0usize, &self.tank_capture, "Tank-G"),
            (1, &self.mic_capture, "voz"),
            (2, &self.broadcast_capture, "NVIDIA Broadcast"),
        ] {
            if let Some(capture) = capture {
                if !capture.reconnecting() {
                    if let Some(reason) = capture.stall_reason() {
                        stalls.push((
                            slot,
                            label.to_string(),
                            format!("{} ({})", reason, capture.device_name()),
                        ));
                    }
                }
            }
        }
        if stalls.is_empty() || recording {
            return dirty;
        }
        let mut force_tank = false;
        let mut force_voice = false;
        for (slot, label, reason) in &stalls {
            let message = format!("{label}: {}, {reason}", t("captura parada, reconectando"));
            log_line(&message);
            self.status = message.clone();
            self.error_banner = Some(message.clone());
            match slot {
                0 => {
                    force_tank = true;
                    self.tank_capture = None;
                    self.tank_error = Some(message);
                    if let Ok(mut source) = self.tank_meter_source.lock() {
                        *source = None;
                    }
                }
                1 => {
                    force_voice = true;
                    self.mic_capture = None;
                    self.voice_error = Some(message);
                    if self.broadcast_capture.is_none() {
                        if let Ok(mut source) = self.voice_meter_source.lock() {
                            *source = None;
                        }
                    }
                }
                _ => {
                    self.broadcast_capture = None;
                }
            }
        }
        self.apply_monitor();
        self.spawn_scan(force_tank, force_voice, false);
        true
    }

    /// Resumo curto do botão Atualizar fontes para a barra de
    /// estado: contagem e nomes do que a enumeração achou, ou
    /// a falha de enumeração nomeada, sem fingir lista vazia.
    fn refresh_summary(&self) -> String {
        let section = |label: &str, names: Vec<String>, failed: bool| {
            if failed {
                format!("{label}: {}", t("enumeração falhou, mantive o que estava"))
            } else if names.is_empty() {
                format!("{label}: {}", t("nenhuma"))
            } else {
                format!("{label}: {} ({})", names.len(), names.join(", "))
            }
        };
        let inputs: Vec<String> = self
            .audio_devices
            .iter()
            .filter(|d| d.active)
            .map(|d| d.name.clone())
            .collect();
        let outputs: Vec<String> = self
            .render_devices
            .iter()
            .filter(|d| d.active)
            .map(|d| d.name.clone())
            .collect();
        let mut cameras = self.cameras.clone();
        if let Some(direct_camera::DirectStatus::Connected { name, .. }) = self.direct_status() {
            cameras.push(name);
        }
        format!(
            "{} · {} · {} · {}",
            t("Fontes atualizadas"),
            section(t("entradas"), inputs, self.audio_enum_failed),
            section(t("saídas"), outputs, self.render_enum_failed),
            section(t("câmeras"), cameras, self.camera_enum_failed),
        )
    }

    fn poll_devices(&mut self) -> bool {
        let mut dirty = false;
        if let Some(rx) = &self.devices_rx {
            if let Ok(d) = rx.try_recv() {
                // Nada mudou, nada redesenha: reenumeração
                // periódica idêntica não reconstrói painel,
                // botão focado nem cartão. Só lista, captura,
                // erro ou aviso novo marcam sujo.
                let before_lists = (
                    self.audio_devices
                        .iter()
                        .map(|x| (x.name.clone(), x.active))
                        .collect::<Vec<_>>(),
                    self.render_devices
                        .iter()
                        .map(|x| (x.name.clone(), x.active))
                        .collect::<Vec<_>>(),
                    self.cameras.clone(),
                    self.audio_enum_failed,
                    self.render_enum_failed,
                    self.camera_enum_failed,
                    self.tank_capture.is_some(),
                    self.mic_capture.is_some(),
                    self.broadcast_capture.is_some(),
                    self.camera.is_some(),
                    self.tank_error.clone(),
                    self.voice_error.clone(),
                );
                self.scan_in_flight = false;
                self.scan_manual = false;
                let recording = self.recorder.state == RecorderState::Recording;
                let was_loaded = self.devices_loaded;
                let mut disconnect_notices: Vec<String> = Vec::new();
                let mut connect_notices: Vec<String> = Vec::new();
                let mut camera_needs_rescan = false;
                // Enumeração inconclusiva por falha de COM:
                // mantém lista e captura, nomeado nas bandeiras.
                // Lista conclusiva vazia é nenhum dispositivo.
                self.audio_enum_failed = d.audio_devices.is_none();
                self.render_enum_failed = d.render_devices.is_none();
                self.camera_enum_failed = d.cameras.is_none();
                if self.audio_enum_failed || self.render_enum_failed || self.camera_enum_failed {
                    log_line(
                        "enumeração de fontes falhou no COM, inconclusiva: mantive o que estava",
                    );
                }
                // Fonte desconectada some sozinha, na raiz: fora
                // de gravação, dispositivo ausente da enumeração
                // ativa derruba a captura mesmo com o supervisor
                // reconectando para sempre, que era o Tank-G
                // fantasma no mixer. Durante a gravação mantém a
                // faixa e o aviso de reconexão, sem perder as
                // outras, e a limpeza espera parar.
                if !recording {
                    if let Some(list) = &d.audio_devices {
                        let active: Vec<&str> = list
                            .iter()
                            .filter(|x| x.active)
                            .map(|x| x.name.as_str())
                            .collect();
                        if let Some(c) = &self.tank_capture {
                            if !active.iter().any(|n| *n == c.device_name()) {
                                disconnect_notices.push(format!(
                                    "{} {}",
                                    c.device_name(),
                                    t("desconectou")
                                ));
                                c.set_tuner(false);
                                self.tank_capture = None;
                                self.tank_error = None;
                                if let Ok(mut source) = self.tuner_source.lock() {
                                    *source = None;
                                }
                                if let Ok(mut slot) = self.tuner_reading.lock() {
                                    *slot = None;
                                }
                            }
                        }
                        if let Some(c) = &self.mic_capture {
                            if !active.iter().any(|n| *n == c.device_name()) {
                                disconnect_notices.push(format!(
                                    "{} {}",
                                    c.device_name(),
                                    t("desconectou")
                                ));
                                self.mic_capture = None;
                                self.voice_error = None;
                            }
                        }
                        if let Some(c) = &self.broadcast_capture {
                            if !active.iter().any(|n| *n == c.device_name()) {
                                disconnect_notices.push(format!(
                                    "{} {}",
                                    c.device_name(),
                                    t("desconectou")
                                ));
                                self.broadcast_capture = None;
                            }
                        }
                    }
                }
                // Reconectou: a varredura reabriu e volta sozinho
                // com aviso. A primeira carga não avisa.
                if was_loaded && self.tank_capture.is_none() {
                    if let Some(c) = &d.tank {
                        connect_notices.push(format!("{} {}", c.device_name(), t("conectou")));
                    }
                }
                if was_loaded && self.mic_capture.is_none() {
                    if let Some(c) = &d.mic {
                        connect_notices.push(format!("{} {}", c.device_name(), t("conectou")));
                    }
                }
                if was_loaded && self.broadcast_capture.is_none() {
                    if let Some(c) = &d.broadcast {
                        connect_notices.push(format!("{} {}", c.device_name(), t("conectou")));
                    }
                }
                if d.tank.is_some() {
                    self.tank_capture = d.tank;
                    self.tank_error = None;
                } else if d.tank_error.is_some() {
                    self.tank_error = d.tank_error;
                }
                if d.mic.is_some() {
                    self.mic_capture = d.mic;
                    self.voice_error = None;
                } else if d.voice_error.is_some() {
                    self.voice_error = d.voice_error;
                }
                if d.broadcast.is_some() {
                    self.broadcast_capture = d.broadcast;
                }
                if was_loaded && self.camera.is_none() {
                    if let Some(camera) = &d.camera {
                        connect_notices.push(format!("{} {}", camera.device_name(), t("conectou")));
                    }
                }
                if d.camera.is_some() && self.camera_enabled && !self.direct_selected {
                    self.camera = d.camera;
                }
                // Câmera desconectada fora de gravação: some,
                // avisa com o nome e outra conectada assume.
                // Com a câmera desligada a escolha fica guardada
                // para quando ela voltar, o cartão some da lista.
                if !recording && self.camera_enabled && !self.direct_selected {
                    if let Some(list) = &d.cameras {
                        let capture_name =
                            self.camera.as_ref().map(|c| c.device_name().to_string());
                        let selected_absent = self
                            .selected_camera
                            .as_ref()
                            .map(|n| !list.iter().any(|c| c == n))
                            .unwrap_or(false);
                        let capture_absent = capture_name
                            .as_ref()
                            .map(|n| !list.iter().any(|c| c == n))
                            .unwrap_or(false);
                        if selected_absent || capture_absent {
                            let name = if capture_absent {
                                capture_name.clone().unwrap_or_default()
                            } else {
                                self.selected_camera.clone().unwrap_or_default()
                            };
                            let mut notice = format!("{name} {}", t("desconectou"));
                            if capture_absent && !list.is_empty() {
                                notice =
                                    format!("{notice}, {}", t("usando outra câmera conectada"));
                                camera_needs_rescan = true;
                            }
                            disconnect_notices.push(notice);
                            if selected_absent {
                                self.selected_camera = None;
                                self.persist();
                            }
                            if capture_absent {
                                self.clear_camera_preview();
                            }
                        }
                    }
                }
                // Lista inconclusiva não apaga a anterior.
                if let Some(list) = d.audio_devices {
                    self.audio_devices = list;
                }
                let render_conclusive = d.render_devices.is_some();
                if let Some(list) = d.render_devices {
                    self.render_devices = list;
                }
                if let Some(list) = d.cameras {
                    self.cameras = list;
                }
                // Saída do retorno desconectou: fecha sem
                // travar, avisa com o nome e não tenta abrir a
                // cada varredura. Quando a saída voltar, a trava
                // solta e o retorno religa sozinho com aviso.
                // Enumeração inconclusiva não derruba a saída.
                if render_conclusive {
                    if let Some(output) = &self.monitor_output {
                        if !self
                            .render_devices
                            .iter()
                            .any(|x| x.active && x.name == output.device_name())
                        {
                            let message = format!("{} {}", output.device_name(), t("desconectou"));
                            log_line(&format!("retorno parou: {message}"));
                            disconnect_notices.push(message.clone());
                            self.set_monitor_flags(false);
                            self.monitor_output = None;
                            self.monitor_output_device = None;
                            self.monitor_blocked = true;
                            self.monitor_blocked_disconnect = true;
                            self.monitor_error = Some(message);
                        }
                    }
                    if self.monitor_blocked_disconnect {
                        let back_name = match &self.selected_output_device {
                            Some(name) => self
                                .render_devices
                                .iter()
                                .find(|x| x.active && &x.name == name)
                                .map(|x| x.name.clone()),
                            None => self
                                .render_devices
                                .iter()
                                .find(|x| x.active)
                                .map(|x| x.name.clone()),
                        };
                        if let Some(name) = back_name {
                            self.monitor_blocked = false;
                            self.monitor_blocked_disconnect = false;
                            self.monitor_error = None;
                            if self.monitor_tank || self.monitor_voice {
                                connect_notices.push(format!("{name} {}", t("conectou")));
                            }
                        }
                    }
                }
                // Liga prévia e medidores nas fontes novas. Com
                // a direta escolhida, a prévia é do receptor.
                if !self.direct_selected {
                    if let Some(camera) = &self.camera {
                        let (w, h, fps) = camera.negotiated();
                        self.frame_size = (w, h);
                        self.preview_shared
                            .negotiated_fps_milli
                            .store((fps * 1000.0) as u32, Ordering::Relaxed);
                        if let Ok(mut source) = self.preview_shared.source.lock() {
                            *source = Some(camera.frame_slot());
                        }
                    }
                }
                if let Ok(mut slot) = self.tank_meter_source.lock() {
                    *slot = self.tank_capture.as_ref().map(|c| c.peak_handle());
                }
                if let Ok(mut slot) = self.voice_meter_source.lock() {
                    *slot = self
                        .mic_capture
                        .as_ref()
                        .or(self.broadcast_capture.as_ref())
                        .map(|c| c.peak_handle());
                }
                self.apply_monitor();
                self.devices_loaded = true;
                // Avisos na barra de estado com o nome do
                // dispositivo. Desconexão também vira banner,
                // para não ficar aviso velho de reconectando.
                if !disconnect_notices.is_empty() {
                    let message = disconnect_notices.join(" · ");
                    log_line(&message);
                    self.error_banner = Some(message);
                }
                let notices: Vec<String> = disconnect_notices
                    .into_iter()
                    .chain(connect_notices)
                    .collect();
                if d.manual_refresh {
                    let summary = self.refresh_summary();
                    self.status = if notices.is_empty() {
                        summary
                    } else {
                        format!("{summary} · {}", notices.join(" · "))
                    };
                    log_line(&self.status.clone());
                } else if !notices.is_empty() {
                    self.status = notices.join(" · ");
                }
                if self.tab == Tab::Library {
                    self.refresh_library();
                }
                let after_lists = (
                    self.audio_devices
                        .iter()
                        .map(|x| (x.name.clone(), x.active))
                        .collect::<Vec<_>>(),
                    self.render_devices
                        .iter()
                        .map(|x| (x.name.clone(), x.active))
                        .collect::<Vec<_>>(),
                    self.cameras.clone(),
                    self.audio_enum_failed,
                    self.render_enum_failed,
                    self.camera_enum_failed,
                    self.tank_capture.is_some(),
                    self.mic_capture.is_some(),
                    self.broadcast_capture.is_some(),
                    self.camera.is_some(),
                    self.tank_error.clone(),
                    self.voice_error.clone(),
                );
                if before_lists != after_lists
                    || !notices.is_empty()
                    || d.manual_refresh
                    || !was_loaded
                {
                    dirty = true;
                }
                if self.refresh_queued {
                    self.refresh_queued = false;
                    self.refresh_sources();
                } else if self.scan_queued {
                    self.scan_queued = false;
                    self.spawn_scan(false, false, false);
                } else if camera_needs_rescan {
                    self.spawn_scan(false, false, true);
                }
            }
        }
        if self.camera_start_pending
            && self.camera_enabled
            && !self.direct_selected
            && self.camera.is_none()
            && !self.scan_in_flight
        {
            self.spawn_scan(false, false, true);
        }
        // Revarredura periódica fora de gravação: conectou,
        // aparece sozinho; desconectou, some com aviso.
        if self.devices_loaded
            && !self.scan_in_flight
            && self.tick_count % 30 == 0
            && self.recorder.state != RecorderState::Recording
        {
            self.spawn_scan(false, false, false);
        }
        dirty
    }

    /// Diagnóstico de vídeo com taxas reais: negociada, entregue
    /// pela câmera, mostrada na prévia e únicos contra duplicados
    /// da gravação. É a prova no PC dele, sem número inventado.
    /// Rótulo do modo de bitrate da câmera direta, com o
    /// valor que vale agora: escada no adaptativo, escolha
    /// do celular no fixo.
    fn direct_bitrate_label(
        mode: toma_core::direct_camera::BitrateMode,
        bitrate_kbps: u32,
    ) -> String {
        let value = if bitrate_kbps >= 1000 {
            format!("{:.1} Mbps", bitrate_kbps as f64 / 1000.0)
        } else {
            format!("{bitrate_kbps} kbps")
        };
        match mode {
            toma_core::direct_camera::BitrateMode::Adaptive => {
                format!("{} · {value}", t("bitrate adaptativo"))
            }
            toma_core::direct_camera::BitrateMode::Fixed { .. } => {
                format!("{} · {value}", t("bitrate fixo"))
            }
        }
    }

    fn video_diagnostic(&self) -> String {
        if self.direct_selected {
            let estado = match self.direct_status() {
                Some(direct_camera::DirectStatus::Connected {
                    name,
                    stats,
                    weak,
                    level,
                    bytes_received,
                    delivered_fps,
                    delivered_mbps,
                    decode_errors,
                    frame_age_ms,
                    codec,
                    codec_fallback,
                    bitrate_kbps,
                    bitrate_mode,
                    fixed_bitrate_warning,
                    jitter_dropped,
                    recovering,
                    ..
                }) => {
                    // Codec em uso sempre nomeado, junto do
                    // bitrate. No fixo não há nível de escada:
                    // o modo e o valor tomam o lugar dele. Na
                    // reserva JPEG o nível continua sendo fps
                    // e tamanho.
                    let taxa = if codec.is_video_codec() {
                        if bitrate_mode.is_fixed() {
                            format!(
                                "{} · {}",
                                codec.label(),
                                Self::direct_bitrate_label(bitrate_mode, bitrate_kbps)
                            )
                        } else {
                            format!(
                                "{} · {} · nível {level}",
                                codec.label(),
                                Self::direct_bitrate_label(bitrate_mode, bitrate_kbps)
                            )
                        }
                    } else {
                        format!("{} · nível {level}", codec.label())
                    };
                    let mut avisos: Vec<&str> = Vec::new();
                    if recovering {
                        avisos.push(t(
                            "Imagem travada, recuperando automaticamente sem parar a gravação",
                        ));
                    }
                    if codec_fallback {
                        avisos.push(t("H.265 não passou no teste do celular, usando H.264"));
                    }
                    if fixed_bitrate_warning {
                        avisos.push(t("bitrate fixo pode não caber na rede"));
                    } else if weak && !bitrate_mode.is_fixed() {
                        avisos.push(t("Rede fraca, taxa reduzida para manter a imagem"));
                    }
                    let aviso = if avisos.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", avisos.join(" · "))
                    };
                    format!("{name} · {} · {} {} · {} {} · {jitter_dropped} {} · {taxa} · {delivered_fps:.1} fps · {delivered_mbps:.1} Mbps · {} KB · {} {} · {} {}{aviso}", t("Celular conectado pela rede local"), stats.unique, t("quadros recebidos"), stats.dropped + stats.stale_dropped + jitter_dropped, t("descartados"), t("descartados por jitter"), bytes_received / 1024, decode_errors, t("erros de decodificação"), frame_age_ms.map(|ms| format!("{ms} ms")).unwrap_or_else(|| t("nenhum quadro ainda").to_string()), t("desde o último quadro"))
                }
                Some(direct_camera::DirectStatus::Disconnected { reason, .. }) => {
                    format!("{} ({reason})", t("A conexão com o celular caiu. Esperando ele voltar com o mesmo código."))
                }
                Some(direct_camera::DirectStatus::Stopped { name }) => {
                    format!(
                        "{name} · {}",
                        t("Câmera do celular desligada pelo computador")
                    )
                }
                _ => t("Esperando o celular conectar").to_string(),
            };
            let negotiated = PreviewShared::fps(&self.preview_shared.negotiated_fps_milli);
            let camera = PreviewShared::fps(&self.preview_shared.camera_fps_milli);
            let preview = PreviewShared::fps(&self.preview_shared.preview_fps_milli);
            return format!(
                "{} · {estado} · {}x{} · {} {negotiated:.1} fps · {} {camera:.1} fps · {} {preview:.1} fps",
                t("Câmera direta do celular"),
                self.frame_size.0,
                self.frame_size.1,
                t("Fonte de vídeo"),
                t("câmera"),
                t("prévia"),
            );
        }
        if !self.camera_enabled {
            return t("Câmera desligada. Nenhuma captura aberta, o celular não é chamado.")
                .to_string();
        }
        let negotiated = PreviewShared::fps(&self.preview_shared.negotiated_fps_milli);
        let camera = PreviewShared::fps(&self.preview_shared.camera_fps_milli);
        let preview = PreviewShared::fps(&self.preview_shared.preview_fps_milli);
        let unique = self.preview_shared.rec_unique.load(Ordering::Relaxed);
        let duplicated = self.preview_shared.rec_duplicated.load(Ordering::Relaxed);
        let dropped = self.preview_shared.rec_dropped.load(Ordering::Relaxed);
        format!(
            "{}x{} · {} {negotiated:.1} fps · {} {camera:.1} fps · {} {preview:.1} fps · {} {unique} {} · {duplicated} {} · {dropped} {}",
            self.frame_size.0,
            self.frame_size.1,
            t("Fonte de vídeo"),
            t("câmera"),
            t("prévia"),
            t("gravação"),
            t("quadros únicos"),
            t("duplicados"),
            t("descartados"),
        )
    }

    fn refresh_library(&mut self) {
        let dir = self.recordings_path();
        let mut items = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.to_lowercase().ends_with(".mkv") || name.to_lowercase().ends_with(".mp4") {
                    let meta = e.metadata().ok();
                    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                    let modified = meta
                        .and_then(|m| m.modified().ok())
                        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let cache_key = format!("{name}:{modified}:{size}");
                    let (duration, tracks) = match self.probe_cache.get(&cache_key) {
                        Some(hit) => hit.clone(),
                        None => {
                            let probed = probe_mkv(&e.path());
                            // Teto duro do cache da biblioteca:
                            // sem ele cada arquivo novo ficava
                            // para sempre na memória.
                            if self.probe_cache.len() >= 200 {
                                self.probe_cache.clear();
                            }
                            self.probe_cache.insert(cache_key, probed.clone());
                            probed
                        }
                    };
                    items.push(LibraryItem {
                        name,
                        size: format!("{:.1} MB", size as f64 / 1_000_000.0),
                        date: format_date(modified),
                        modified,
                        duration,
                        tracks,
                    });
                }
            }
        }
        items.sort_by_key(|i| i.modified);
        if self.library_newest {
            items.reverse();
        }
        self.library = items;
    }

    fn confirm_name_prompt(&mut self) {
        if let Some((path, text, _)) = self.name_prompt.clone() {
            match toma_core::validate_file_stem(&text) {
                Err(_) => {
                    self.name_prompt = Some((path, text, t("Nome inválido").to_string()));
                }
                Ok(stem) => {
                    let dest = path.with_file_name(format!("{stem}.mkv"));
                    if dest != path && dest.exists() {
                        self.name_prompt = Some((
                            path,
                            text,
                            t("Já existe um arquivo com esse nome").to_string(),
                        ));
                    } else if let Err(e) = std::fs::rename(&path, &dest) {
                        self.name_prompt = Some((path, text, format!("{e}")));
                    } else {
                        self.status = format!("salvo {}", dest.display());
                        self.name_prompt = None;
                        self.text_focus = 0;
                        self.refresh_library();
                    }
                }
            }
        }
    }

    fn library_path(&self, name: &str) -> PathBuf {
        self.recordings_path().join(name)
    }

    fn open_library_file(&mut self, name: &str) {
        let path = self.library_path(name);
        open_with_default_player(&path);
        self.status = format!("{}: {name}", t("Abrir"));
    }

    fn rename_library_file(&mut self) {
        if let Some((old, text, _)) = self.rename_target.clone() {
            match toma_core::validate_file_stem(&text) {
                Err(_) => {
                    self.rename_target = Some((old, text, t("Nome inválido").to_string()));
                }
                Ok(stem) => {
                    let new_name = format!("{stem}.mkv");
                    let dest = self.library_path(&new_name);
                    if new_name != old && dest.exists() {
                        self.rename_target = Some((
                            old,
                            text,
                            t("Já existe um arquivo com esse nome").to_string(),
                        ));
                    } else if let Err(e) = std::fs::rename(self.library_path(&old), &dest) {
                        self.rename_target = Some((old, text, format!("{e}")));
                    } else {
                        self.rename_target = None;
                        self.text_focus = 0;
                        self.library_selected = Some(new_name);
                        self.refresh_library();
                    }
                }
            }
        }
    }

    /// Abre o painel de clareza da gravação escolhida, lendo
    /// as faixas pelo nome que o arquivo guardou.
    fn open_library_clarity(&mut self, name: &str) {
        let path = self.library_path(name);
        let (probe, track, error) = match record::find_ffmpeg() {
            None => (None, 0, t("ffmpeg.exe não encontrado ao lado do Toma. Extraia o zip inteiro e abra o Toma de dentro da pasta.").to_string()),
            Some(ffmpeg) => match library_clarity::probe_file(&ffmpeg, &path) {
                Ok(probe) => {
                    let track = library_clarity::default_voice_track(&probe.audio);
                    (Some(probe), track, String::new())
                }
                Err(e) => (None, 0, e),
            },
        };
        self.clarity_target = Some(ClarityPanel {
            name: name.to_string(),
            probe,
            track,
            error,
            result: String::new(),
            job: None,
        });
    }

    fn start_library_clarity(&mut self) {
        let Some(panel) = &self.clarity_target else {
            return;
        };
        if panel.job.is_some() {
            return;
        }
        let Some(probe) = panel.probe.clone() else {
            return;
        };
        let Some(track) = probe.audio.get(panel.track).cloned() else {
            return;
        };
        let Some(ffmpeg) = record::find_ffmpeg() else {
            if let Some(panel) = &mut self.clarity_target {
                panel.error = t("ffmpeg.exe não encontrado ao lado do Toma. Extraia o zip inteiro e abra o Toma de dentro da pasta.").to_string();
            }
            return;
        };
        let model = toma_core::VoiceClarityModel::from_index(self.voice_clarity_model);
        let model_label = self.clarity_model_label();
        let base_title = if track.title.is_empty() {
            t("voz").to_string()
        } else {
            track.title.clone()
        };
        let title = format!("{} ({}, {})", base_title, t("clareza de voz"), model_label);
        let req = library_clarity::JobRequest {
            ffmpeg,
            input: self.library_path(&panel.name),
            probe,
            track,
            model,
            amount: self.voice_clarity_amount,
            two_passes: self.library_clarity_two_pass,
            title,
            stages: [
                t("Extraindo a faixa de voz").to_string(),
                t("Aplicando a clareza de voz").to_string(),
                t("Escrevendo o áudio processado").to_string(),
                t("Remontando o arquivo, copiando o resto").to_string(),
            ],
        };
        let shared = library_clarity::JobShared::new();
        let job_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("toma-clareza-biblioteca".to_string())
            .spawn(move || library_clarity::run_job(req, job_shared))
            .ok();
        if let Some(panel) = &mut self.clarity_target {
            panel.error = String::new();
            panel.result = String::new();
            panel.job = Some(shared);
        }
        self.persist();
    }

    fn poll_library_clarity(&mut self) -> bool {
        let Some(panel) = &self.clarity_target else {
            return false;
        };
        let Some(job) = &panel.job else {
            return false;
        };
        let done = job.done.lock().ok().and_then(|mut d| d.take());
        match done {
            None => true,
            Some(Ok(path)) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if let Some(panel) = &mut self.clarity_target {
                    panel.job = None;
                    panel.result = format!("{}: {name}", t("Arquivo novo criado"));
                }
                self.library_selected = Some(name);
                self.status = t("Clareza de voz aplicada, original intacto").to_string();
                self.refresh_library();
                true
            }
            Some(Err(e)) => {
                if let Some(panel) = &mut self.clarity_target {
                    panel.job = None;
                    panel.error = if e == "cancelado" {
                        t("Cancelado, nenhum arquivo novo foi criado").to_string()
                    } else {
                        e
                    };
                }
                true
            }
        }
    }

    fn open_split_tracks(&mut self, name: &str) {
        let path = self.library_path(name);
        let (probe, selected, error) = match record::find_ffmpeg() {
            None => (None, Vec::new(), t("ffmpeg.exe não encontrado ao lado do Toma. Extraia o zip inteiro e abra o Toma de dentro da pasta.").to_string()),
            Some(ffmpeg) => match library_clarity::probe_file(&ffmpeg, &path) {
                Ok(probe) => {
                    let selected = vec![true; probe.audio.len()];
                    (Some(probe), selected, String::new())
                }
                Err(e) => (None, Vec::new(), e),
            },
        };
        let out_dir = if self.split_folder.is_empty() {
            self.folder_path.clone()
        } else {
            self.split_folder.clone()
        };
        self.split_target = Some(SplitPanel {
            name: name.to_string(),
            probe,
            selected,
            format: self.split_format,
            out_dir,
            error,
            result: String::new(),
            job: None,
        });
    }

    fn choose_split_folder(&mut self) {
        if self.split_folder_pick.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.split_folder_pick = Some(rx);
        let titulo = t("Escolha a pasta de saída").to_string();
        let inicial = self
            .split_target
            .as_ref()
            .map(|panel| panel.out_dir.clone())
            .filter(|dir| !dir.is_empty())
            .or_else(|| {
                if self.split_folder.is_empty() {
                    None
                } else {
                    Some(self.split_folder.clone())
                }
            })
            .unwrap_or_else(|| self.folder_path.clone());
        std::thread::Builder::new()
            .name("toma-pasta-faixas".to_string())
            .spawn(move || {
                let picked =
                    std::panic::catch_unwind(|| windows::escolher_pasta(&titulo, Some(&inicial)))
                        .unwrap_or(None);
                let _ = tx.send(picked);
            })
            .ok();
    }

    fn poll_split_folder_pick(&mut self) -> bool {
        let Some(rx) = &self.split_folder_pick else {
            return false;
        };
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.split_folder_pick = None;
                self.split_folder = path.clone();
                if let Some(panel) = &mut self.split_target {
                    panel.out_dir = path;
                }
                self.persist();
                true
            }
            Ok(None) => {
                self.split_folder_pick = None;
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.split_folder_pick = None;
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    fn start_split_tracks(&mut self) {
        let Some(panel) = &self.split_target else {
            return;
        };
        if panel.job.is_some() {
            return;
        }
        let Some(probe) = &panel.probe else { return };
        let tracks: Vec<library_clarity::AudioTrack> = probe
            .audio
            .iter()
            .enumerate()
            .filter(|(i, _)| panel.selected.get(*i).copied().unwrap_or(false))
            .map(|(_, track)| track.clone())
            .collect();
        if tracks.is_empty() {
            if let Some(panel) = &mut self.split_target {
                panel.error = t("Escolha pelo menos uma faixa").to_string();
            }
            return;
        }
        let Some(ffmpeg) = record::find_ffmpeg() else {
            if let Some(panel) = &mut self.split_target {
                panel.error = t("ffmpeg.exe não encontrado ao lado do Toma. Extraia o zip inteiro e abra o Toma de dentro da pasta.").to_string();
            }
            return;
        };
        self.split_format = panel.format;
        self.split_folder = panel.out_dir.clone();
        let req = library_clarity::SplitRequest {
            ffmpeg,
            input: self.library_path(&panel.name),
            tracks,
            format: panel.format,
            out_dir: PathBuf::from(&panel.out_dir),
            stage: t("Separando faixa").to_string(),
        };
        let shared = library_clarity::JobShared::new();
        let job_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("toma-separar-faixas".to_string())
            .spawn(move || library_clarity::run_split_job(req, job_shared))
            .ok();
        if let Some(panel) = &mut self.split_target {
            panel.error = String::new();
            panel.result = String::new();
            panel.job = Some(shared);
        }
        self.persist();
    }

    fn poll_split_tracks(&mut self) -> bool {
        let Some(panel) = &self.split_target else {
            return false;
        };
        let Some(job) = &panel.job else {
            return false;
        };
        let done = job.done.lock().ok().and_then(|mut d| d.take());
        match done {
            None => true,
            Some(Ok(dir)) => {
                if let Some(panel) = &mut self.split_target {
                    panel.job = None;
                    panel.result = format!("{}: {}", t("Faixas separadas em"), dir.display());
                }
                self.status = t("Faixas separadas, original intacto").to_string();
                true
            }
            Some(Err(e)) => {
                if let Some(panel) = &mut self.split_target {
                    panel.job = None;
                    panel.error = if e == "cancelado" {
                        t("Cancelado").to_string()
                    } else {
                        e
                    };
                }
                true
            }
        }
    }

    fn next_recording_name(&self) -> String {
        if self.file_naming == 1 {
            let dir = self.recordings_path();
            let mut maior: u64 = 0;
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if let Some(rest) = name
                        .strip_prefix("toma_")
                        .and_then(|r| r.strip_suffix(".mkv"))
                    {
                        if let Ok(n) = rest.parse::<u64>() {
                            maior = maior.max(n);
                        }
                    }
                }
            }
            format!("toma_{:03}.mkv", maior + 1)
        } else {
            // Tomada numerada no nome: sessões de várias
            // tomadas ficam ordenadas e a boa ganha -boa.
            let stem = timestamp_name().trim_end_matches(".mkv").to_string();
            format!("{stem}-tomada-{:02}.mkv", self.take_number.max(1))
        }
    }

    /// Pedido de gravar vindo do botão, do atalho ou do
    /// pedal: com contagem ligada, conta em voz de clique só
    /// no retorno e grava ao zerar. Clique de novo cancela.
    /// A contagem nunca entra nas faixas: ela acontece antes
    /// de qualquer captura de gravação abrir.
    fn request_record(&mut self) {
        if self.recorder.state == RecorderState::Recording {
            self.stop_recording();
            return;
        }
        if self.countdown_until.is_some() {
            self.countdown_until = None;
            self.status = t("Contagem regressiva").to_string();
            return;
        }
        if self.countdown_secs > 0 {
            self.countdown_until =
                Some(Instant::now() + Duration::from_secs(self.countdown_secs as u64));
            self.countdown_last_click = -1;
            self.status = format!(
                "{} {} · {}",
                t("Gravando em"),
                self.countdown_secs,
                t("clique de novo para cancelar a contagem")
            );
            return;
        }
        self.start_recording();
    }

    fn set_metronome(&mut self, on: bool) {
        self.metronome_stop.store(true, Ordering::SeqCst);
        self.metronome_on = on;
        if !on {
            return;
        }
        // Clique só existe no retorno: ligar o metrônomo abre
        // a saída de escuta se ela estiver fechada, sem ligar
        // retorno de faixa nenhuma.
        if self.monitor_output.is_none() && self.monitor_opening.is_none() {
            self.apply_monitor_explicit();
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.metronome_stop = Arc::clone(&stop);
        let bpm = self.metronome_bpm.clamp(30, 240) as u64;
        std::thread::Builder::new()
            .name("toma-metronomo".to_string())
            .spawn(move || {
                let interval = Duration::from_millis(60_000 / bpm.max(1));
                let mut beat: u64 = 0;
                let mut next = Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    let now = Instant::now();
                    if now < next {
                        std::thread::sleep((next - now).min(Duration::from_millis(20)));
                        continue;
                    }
                    audio_win::play_monitor_click(beat % 4 == 0);
                    beat += 1;
                    next += interval;
                    if next < Instant::now() {
                        next = Instant::now() + interval;
                    }
                }
            })
            .ok();
    }

    fn add_marker(&mut self) {
        if self.recorder.state != RecorderState::Recording {
            return;
        }
        let Some(started) = self.rec_started else {
            return;
        };
        let ms = started.elapsed().as_millis() as u64;
        let title = format!("{} {}", t("Marcador"), self.markers.len() + 1);
        self.markers.push((ms, title));
        self.status = format!(
            "{} {} · {}",
            t("Marcador"),
            self.markers.len(),
            t("marcadores viram capítulos no MKV")
        );
    }

    fn mark_good_take(&mut self) {
        let Some(path) = self.last_recording.clone() else {
            self.status = t("Grave uma tomada primeiro para marcar como boa.").to_string();
            return;
        };
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if stem.ends_with("-boa") {
            self.status = format!("{}: {}", t("tomada boa marcada"), path.display());
            return;
        }
        let good = path.with_file_name(format!("{stem}-boa.mkv"));
        match std::fs::rename(&path, &good) {
            Ok(()) => {
                self.last_recording = Some(good.clone());
                self.status = format!("{}: {}", t("tomada boa marcada"), good.display());
                log_line(&format!("tomada boa marcada: {}", good.display()));
                self.refresh_library();
            }
            Err(e) => {
                self.error_banner = Some(format!("não consegui marcar a tomada boa: {e}"));
            }
        }
    }

    fn measure_calibration(&mut self) {
        // Pico da sessão da captura do Tank-G e ruído de fundo
        // medidos na captura real; o conselho vem do núcleo.
        let (peak, noise) = match &self.tank_capture {
            Some(c) => (
                c.session_peak_db().unwrap_or(f32::NEG_INFINITY),
                c.noise_floor_db().unwrap_or(f32::NEG_INFINITY),
            ),
            None => (f32::NEG_INFINITY, f32::NEG_INFINITY),
        };
        let advice = toma_core::studio::gain_advice(peak, noise);
        use toma_core::studio::GainStatus;
        self.calibration_result = match advice.status {
            GainStatus::NoSignal => {
                t("Nenhum sinal medido. Confira o Tank-G conectado e toque de novo.").to_string()
            }
            GainStatus::Clipping => {
                t("Está clipando. Abaixe o ganho antes do Toma e meça de novo.").to_string()
            }
            GainStatus::Ok => t("Nível bom, dentro da zona alvo. Não mexa no ganho.").to_string(),
            GainStatus::TooHot => format!(
                "{} {:.0} {}",
                t("Abaixe o ganho em cerca de"),
                advice.adjust_db.abs(),
                t("dB antes do Toma, no pedal ou na entrada do Windows.")
            ),
            GainStatus::TooQuiet => format!(
                "{} {:.0} {}",
                t("Suba o ganho em cerca de"),
                advice.adjust_db.abs(),
                t("dB antes do Toma, no pedal ou na entrada do Windows.")
            ),
        };
        if peak.is_finite() {
            self.calibration_result = format!(
                "{} ({} {:.1} dB)",
                self.calibration_result,
                t("Medir pico agora"),
                peak
            );
        }
    }

    fn start_export(&mut self, name: &str) {
        if self.export_job.is_some() {
            return;
        }
        let input = self.library_path(name);
        let stem = name.trim_end_matches(".mkv").to_string();
        let output = self.recordings_path().join(format!("{stem}-postar.mp4"));
        let vertical = self.export_vertical;
        let cut = self.export_cut_silence;
        let shared: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
        self.export_job = Some(Arc::clone(&shared));
        self.export_target = Some(name.to_string());
        self.status = format!("{}: {}", t("Exportando"), output.display());
        std::thread::Builder::new()
            .name("toma-exportar".to_string())
            .spawn(move || {
                let result = (|| -> Result<String, String> {
                    let ffmpeg = record::find_ffmpeg()
                        .ok_or_else(|| "ffmpeg não encontrado ao lado do Toma".to_string())?;
                    let args = toma_core::studio::export_mp4_args(
                        &input.to_string_lossy(),
                        &output.to_string_lossy(),
                        vertical,
                        cut,
                    );
                    let mut cmd = std::process::Command::new(ffmpeg);
                    cmd.args(&args);
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        cmd.creation_flags(0x0800_0000);
                    }
                    let out = cmd.output().map_err(|e| format!("exportar: {e}"))?;
                    if !out.status.success() {
                        let tail: String = String::from_utf8_lossy(&out.stderr)
                            .lines()
                            .last()
                            .unwrap_or("ffmpeg recusou a exportação")
                            .to_string();
                        return Err(tail);
                    }
                    let size = std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
                    if size == 0 {
                        return Err("exportação vazia, nada foi salvo".to_string());
                    }
                    Ok(format!("{} ({size} bytes)", output.display()))
                })();
                if let Ok(mut slot) = shared.lock() {
                    *slot = Some(result);
                }
            })
            .ok();
    }

    fn choose_backup_folder(&mut self) {
        if self.split_folder_pick.is_some() || self.backup_job.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.split_folder_pick = Some(rx);
        self.backup_after_pick = true;
        let titulo = t("Cópia de segurança conferida").to_string();
        let inicial = if self.split_folder.is_empty() {
            self.folder_path.clone()
        } else {
            self.split_folder.clone()
        };
        std::thread::Builder::new()
            .name("toma-copia-pasta".to_string())
            .spawn(move || {
                let picked =
                    std::panic::catch_unwind(|| windows::escolher_pasta(&titulo, Some(&inicial)))
                        .unwrap_or(None);
                let _ = tx.send(picked);
            })
            .ok();
    }

    fn start_backup(&mut self) {
        if self.backup_job.is_some() {
            return;
        }
        let source = self.recordings_path();
        let shared: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
        self.backup_job = Some(Arc::clone(&shared));
        self.backup_status = format!("{}…", t("Cópia de segurança conferida"));
        let pick = self.split_folder.clone();
        std::thread::Builder::new()
            .name("toma-copia".to_string())
            .spawn(move || {
                let result = (|| -> Result<String, String> {
                    if pick.trim().is_empty() {
                        return Err(
                            "escolha a pasta de destino em Separar faixas ou nos Ajustes de arquivo antes da cópia"
                                .to_string(),
                        );
                    }
                    let dest_root = PathBuf::from(&pick).join("Toma-copia-conferida");
                    std::fs::create_dir_all(&dest_root)
                        .map_err(|e| format!("criar pasta da cópia: {e}"))?;
                    let mut entries: Vec<(String, u64, String)> = Vec::new();
                    let read = std::fs::read_dir(&source)
                        .map_err(|e| format!("ler gravações: {e}"))?;
                    for entry in read.flatten() {
                        let path = entry.path();
                        if !path.is_file() {
                            continue;
                        }
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name == "toma.log" || name.starts_with('.') {
                            continue;
                        }
                        let data = std::fs::read(&path)
                            .map_err(|e| format!("ler {name}: {e}"))?;
                        let hash = toma_core::studio::sha256_hex(&data);
                        let target = dest_root.join(&name);
                        std::fs::write(&target, &data)
                            .map_err(|e| format!("copiar {name}: {e}"))?;
                        let copied = std::fs::read(&target)
                            .map_err(|e| format!("relêr {name}: {e}"))?;
                        let copied_hash = toma_core::studio::sha256_hex(&copied);
                        if copied_hash != hash {
                            return Err(format!(
                                "conferência falhou em {name}: a cópia não bate com a origem"
                            ));
                        }
                        entries.push((name, data.len() as u64, hash));
                    }
                    entries.sort();
                    let manifest = toma_core::studio::backup_manifest(&entries);
                    std::fs::write(dest_root.join("conferencia.sha256.txt"), manifest)
                        .map_err(|e| format!("gravar conferência: {e}"))?;
                    Ok(format!(
                        "{}: {} {} · {}",
                        dest_root.display(),
                        entries.len(),
                        "arquivos",
                        dest_root.display()
                    ))
                })();
                if let Ok(mut slot) = shared.lock() {
                    *slot = Some(result);
                }
            })
            .ok();
    }

    fn apply_global_hotkey(&mut self) {
        if !self.global_hotkey_on {
            windows::remover_atalho_global();
            return;
        }
        match toma_core::studio::parse_hotkey(&self.global_hotkey) {
            Some(hotkey) => {
                if let Err(e) =
                    windows::registrar_atalho_global(hotkey.modifiers(), hotkey.vk_code())
                {
                    self.error_banner = Some(format!(
                        "{} ({e})",
                        t("A tecla global já está em uso por outro programa. Escolha outra.")
                    ));
                    self.global_hotkey_on = false;
                }
            }
            None => {
                self.error_banner = Some(
                    t("A tecla global já está em uso por outro programa. Escolha outra.")
                        .to_string(),
                );
                self.global_hotkey_on = false;
            }
        }
    }

    /// Relógio da rodada 1.6.0 no tique lento: contagem,
    /// atalho global, exportação e cópia conferida.
    fn poll_studio(&mut self) -> bool {
        let mut dirty = false;
        if self.backup_after_pick {
            if let Some(rx) = &self.split_folder_pick {
                if let Ok(picked) = rx.try_recv() {
                    self.split_folder_pick = None;
                    self.backup_after_pick = false;
                    if let Some(path) = picked {
                        self.split_folder = path;
                        self.persist();
                        self.start_backup();
                    }
                    dirty = true;
                }
            }
        }
        if let Some(until) = self.countdown_until {
            let remaining = until.saturating_duration_since(Instant::now());
            let secs_left =
                remaining.as_secs() as i64 + if remaining.subsec_millis() > 0 { 1 } else { 0 };
            if secs_left != self.countdown_last_click && secs_left > 0 {
                self.countdown_last_click = secs_left;
                audio_win::play_monitor_click(secs_left == 1);
                self.status = format!(
                    "{} {} · {}",
                    t("Gravando em"),
                    secs_left,
                    t("clique de novo para cancelar a contagem")
                );
                dirty = true;
            }
            if Instant::now() >= until {
                self.countdown_until = None;
                self.start_recording();
                dirty = true;
            }
        }
        if self.global_hotkey_on && windows::atalho_global_pressionado() {
            self.request_record();
            dirty = true;
        }
        if let Some(job) = &self.export_job {
            let done = job.lock().ok().and_then(|mut slot| slot.take());
            if let Some(result) = done {
                self.export_job = None;
                match result {
                    Ok(path) => {
                        self.status = format!("{}: {}", t("exportado e conferido"), path);
                        self.refresh_library();
                    }
                    Err(e) => {
                        self.error_banner = Some(e);
                    }
                }
                dirty = true;
            }
        }
        if let Some(job) = &self.backup_job {
            let done = job.lock().ok().and_then(|mut slot| slot.take());
            if let Some(result) = done {
                self.backup_job = None;
                match result {
                    Ok(text) => {
                        self.backup_status = format!("{} · {}", t("cópia conferida pronta"), text);
                        self.status = self.backup_status.clone();
                    }
                    Err(e) => {
                        self.backup_status = e.clone();
                        self.error_banner = Some(e);
                    }
                }
                dirty = true;
            }
        }
        dirty
    }

    fn start_recording(&mut self) {
        // Conferência antes: falha vira mensagem visível e log,
        // o botão volta ao estado pronto, nunca fecha mudo.
        let has_audio = self.tank_capture.is_some()
            || self.mic_capture.is_some()
            || self.broadcast_capture.is_some();
        // Gravar sempre os quadros que a câmera entregar,
        // mesmo escuros. O aviso de sem imagem nunca bloqueia.
        let has_video = if self.direct_selected {
            self.direct_connected()
        } else {
            self.camera.is_some()
        };
        if self.direct_selected && !has_video {
            self.error_banner = Some(
                t("A conexão com o celular caiu. Esperando ele voltar com o mesmo código.")
                    .to_string(),
            );
        }
        let (w, h) = self.frame_size;
        if let Err(message) = toma_core::validate_recording(
            has_video,
            has_audio,
            record::find_ffmpeg().is_some(),
            w,
            h,
        ) {
            log_line(&format!("gravar recusado: {message}"));
            self.error_banner = Some(message.to_string());
            self.status = message.to_string();
            return;
        }
        // Captura morta ou travada não grava silêncio fingindo
        // faixa: a vigia derruba, reconecta e avisa, e a
        // gravação espera o próximo clique.
        let stalled = [
            &self.tank_capture,
            &self.mic_capture,
            &self.broadcast_capture,
        ]
        .iter()
        .any(|c| {
            c.as_ref()
                .map(|capture| capture.stall_reason().is_some())
                .unwrap_or(false)
        });
        if stalled {
            self.poll_captures();
            self.status =
                t("Captura parada, reconectando. Tente gravar de novo em instantes.").to_string();
            return;
        }
        let dir = self.recordings_path();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            let message = format!(
                "não consegui criar a pasta de gravações {}: {e}",
                dir.display()
            );
            log_line(&message);
            self.error_banner = Some(message.clone());
            self.status = message;
            return;
        }
        let stamp = timestamp_name().trim_end_matches(".mkv").to_string();
        let temp = dir.join(format!(".{stamp}-temp"));
        if let Err(e) = std::fs::create_dir_all(&temp) {
            let message = format!("não consegui criar a pasta temporária: {e}");
            log_line(&message);
            self.error_banner = Some(message.clone());
            self.status = message;
            return;
        }
        let log = log_path();
        // Vídeo primeiro: se o ffmpeg recusar, nada de áudio
        // gravando sozinho sem o usuário saber.
        self.apply_gains();
        if has_video {
            let quality = toma_core::QUALITIES[self.quality.min(6)];
            let (rw, rh) = toma_core::recording_size(w, h, quality);
            self.rec_fps = quality.fps;
            let chosen = record::ENCODERS[self.encoder.min(7)];
            let chosen_failed = self
                .encoder_ok
                .lock()
                .map(|v| v[self.encoder.min(7)] == Some(false))
                .unwrap_or(false);
            let effective = if chosen_failed {
                chosen.fallback
            } else {
                self.encoder.min(7)
            };
            if chosen_failed {
                let message = format!(
                    "{} {} {} {}",
                    chosen.label,
                    t("não respondeu neste computador. A gravação usa"),
                    record::ENCODERS[effective].label,
                    t("por programa e avisa aqui.")
                );
                self.error_banner = Some(message.clone());
                log_line(&message);
            }
            let (encoder_name, encoder_label) = (
                record::ENCODERS[effective].ffmpeg_name,
                record::ENCODERS[effective].label,
            );
            if let Ok(mut label) = self.preview_shared.encoder_label.lock() {
                *label = encoder_label.to_string();
            }
            match record::VideoPipe::start(
                rw,
                rh,
                quality.fps,
                encoder_name,
                &temp.join("video.mkv"),
                Some(&log),
            ) {
                Ok(mut pipe) => {
                    // Bomba na taxa escolhida, em thread própria,
                    // sem copiar o quadro inteiro: câmera, prévia
                    // e bomba dividem o mesmo Arc. Sequência nova
                    // conta único, sequência repetida conta
                    // duplicado, fila cheia conta descartado. É a
                    // prova contra o arquivo dele de 196 quadros
                    // com só 158 únicos em 6,53 s.
                    for counter in [
                        &self.preview_shared.rec_written,
                        &self.preview_shared.rec_unique,
                        &self.preview_shared.rec_duplicated,
                        &self.preview_shared.rec_dropped,
                    ] {
                        counter.store(0, Ordering::Relaxed);
                    }
                    self.preview_shared.recording.store(true, Ordering::Relaxed);
                    let slot = if self.direct_selected {
                        self.direct_receiver.as_ref().map(|r| r.frame_slot())
                    } else {
                        self.camera.as_ref().map(|c| c.frame_slot())
                    };
                    let shared = Arc::clone(&self.preview_shared);
                    let fps = quality.fps as u64;
                    let stop = Arc::new(AtomicBool::new(false));
                    let thread_stop = Arc::clone(&stop);
                    let handle = std::thread::Builder::new()
                        .name("toma-quadros".to_string())
                        .spawn(move || {
                            let started = std::time::Instant::now();
                            let mut stats = toma_core::FrameStats::default();
                            let mut last_seq: u64 = 0;
                            let mut last_frame: Option<Arc<Vec<u8>>> = None;
                            let mut last_scaled_seq: u64 = 0;
                            let mut fit_x_map: Vec<usize> = Vec::new();
                            while !thread_stop.load(Ordering::SeqCst) {
                                let deadline =
                                    started + Duration::from_millis(stats.written * 1000 / fps);
                                let now = std::time::Instant::now();
                                if deadline > now {
                                    std::thread::sleep(deadline - now);
                                }
                                let frame = slot.as_ref().and_then(|s| s.latest());
                                if let Some(frame) = frame.filter(|f| {
                                    f.pixels.len() >= (f.width as usize) * (f.height as usize) * 4
                                }) {
                                    if frame.seq != last_seq {
                                        last_seq = frame.seq;
                                        stats.unique += 1;
                                        if frame.width == pipe.width && frame.height == pipe.height
                                        {
                                            last_frame = Some(Arc::clone(&frame.pixels));
                                        } else if frame.seq != last_scaled_seq {
                                            last_scaled_seq = frame.seq;
                                            // Tamanho exato do tubo,
                                            // sempre: trocar a
                                            // qualidade do celular
                                            // gravando muda o quadro
                                            // que chega, e quadro de
                                            // outro tamanho no
                                            // rawvideo dessincroniza
                                            // o ffmpeg e derruba a
                                            // gravação.
                                            let mut scaled = Vec::new();
                                            toma_core::fit_bgra_exact_into(
                                                &frame.pixels,
                                                frame.width,
                                                frame.height,
                                                pipe.width,
                                                pipe.height,
                                                &mut scaled,
                                                &mut fit_x_map,
                                            );
                                            last_frame = Some(Arc::new(scaled));
                                        }
                                    } else {
                                        stats.duplicated += 1;
                                    }
                                }
                                if let Some(pixels) = &last_frame {
                                    if pipe.write_frame(Arc::clone(pixels)) {
                                        stats.written += 1;
                                    } else {
                                        stats.dropped += 1;
                                        stats.written += 1;
                                    }
                                    shared.rec_written.store(stats.written, Ordering::Relaxed);
                                    shared.rec_unique.store(stats.unique, Ordering::Relaxed);
                                    shared
                                        .rec_duplicated
                                        .store(stats.duplicated, Ordering::Relaxed);
                                    shared.rec_dropped.store(stats.dropped, Ordering::Relaxed);
                                } else {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                            }
                            (pipe, stats)
                        })
                        .expect("thread de quadros");
                    self.video_pump = Some((stop, handle));
                }
                Err(e) => {
                    log_line(&format!("gravar recusado no vídeo: {e}"));
                    self.error_banner = Some(e.clone());
                    self.status = e;
                    return;
                }
            }
        }
        let mut audios: Vec<record::MuxAudio> = Vec::new();
        if let Some(c) = &self.tank_capture {
            let path = temp.join("tank-g.wav");
            c.set_recording(Some(path.clone()));
            audios.push(record::MuxAudio {
                path,
                title: c.device_name().to_string(),
                role: record::AudioRole::Tank,
            });
        }
        if self.broadcast_voice {
            if let Some(c) = &self.broadcast_capture {
                let path = temp.join("voz-broadcast.wav");
                c.set_recording(Some(path.clone()));
                audios.push(record::MuxAudio {
                    path,
                    title: c.device_name().to_string(),
                    role: record::AudioRole::VoiceBroadcast,
                });
            }
        }
        if self.record_raw_voice || !self.broadcast_voice {
            if let Some(c) = &self.mic_capture {
                let path = temp.join("am8-cru.wav");
                c.set_recording(Some(path.clone()));
                audios.push(record::MuxAudio {
                    path,
                    title: c.device_name().to_string(),
                    role: record::AudioRole::VoiceRaw,
                });
            }
        }
        self.rec_audio = audios;
        self.rec_dir = Some(temp);
        self.markers.clear();
        self.rec_started = Some(Instant::now());
        self.error_banner = None;
        self.recorder.apply(RecorderEvent::Start);
        self.status = if has_video {
            format!("gravando em {}", dir.display())
        } else {
            format!(
                "{} · {}",
                t("Gravando só com áudio, câmera desligada"),
                dir.display()
            )
        };
        log_line(&format!("gravação começou em {}", dir.display()));
    }

    fn stop_recording(&mut self) {
        self.recorder.apply(RecorderEvent::Stop);
        for c in [
            &self.tank_capture,
            &self.mic_capture,
            &self.broadcast_capture,
        ] {
            if let Some(c) = c {
                c.set_recording(None);
                if !c.wait_recording_closed(Duration::from_secs(3)) {
                    log_line(&format!(
                        "faixa {} demorou para fechar, mux pode ler parcial",
                        c.device_name()
                    ));
                }
                if let Some(error) = c.error() {
                    log_line(&format!("erro de captura {}: {error}", c.device_name()));
                }
            }
        }
        let mut video_error: Option<String> = None;
        if let Some((stop, handle)) = self.video_pump.take() {
            stop.store(true, Ordering::SeqCst);
            match handle.join() {
                Ok((pipe, stats)) => {
                    let seconds = stats.written as f64 / self.rec_fps.max(1) as f64;
                    log_line(&format!(
                        "vídeo: {} quadros escritos a {} por segundo, {} únicos ({:.1} únicos por segundo), {} duplicados, {} descartados, cerca de {:.2} s. Câmera entregou {:.1} fps, prévia mostrou {:.1} fps.",
                        stats.written,
                        self.rec_fps,
                        stats.unique,
                        stats.unique_per_second(seconds),
                        stats.duplicated,
                        stats.dropped,
                        seconds,
                        PreviewShared::fps(&self.preview_shared.camera_fps_milli),
                        PreviewShared::fps(&self.preview_shared.preview_fps_milli),
                    ));
                    self.preview_shared
                        .recording
                        .store(false, Ordering::Relaxed);
                    if let Err(e) = pipe.finish() {
                        log_line(&format!("vídeo: {e}"));
                        video_error = Some(e);
                    }
                }
                Err(_) => {
                    video_error = Some("thread de vídeo morreu ao parar".to_string());
                }
            }
        }
        if let Some(temp) = self.rec_dir.take() {
            let out = self.recordings_path().join(self.next_recording_name());
            let video = temp.join("video.mkv");
            let audios = std::mem::take(&mut self.rec_audio);
            match record::mux_mkv(
                &video,
                &audios,
                &out,
                Some(&log_path()),
                self.mix_cleanup,
                // Clareza só na cópia da voz crua da mistura.
                // Com Broadcast na gravação o plano do mux
                // pausa a clareza sozinho, sem empilhar.
                if self.voice_clarity {
                    Some((
                        self.voice_clarity_amount,
                        toma_core::VoiceClarityModel::from_index(self.voice_clarity_model),
                    ))
                } else {
                    None
                },
                // Compensação só na cópia do Tank-G da
                // mistura; em 0 nem entra no mux e a faixa
                // separada continua fiel em qualquer valor.
                if toma_core::pitch_is_off(self.tank_pitch_semitones, self.tank_pitch_cents) {
                    None
                } else {
                    Some((self.tank_pitch_semitones, self.tank_pitch_cents))
                },
            ) {
                Ok(()) => {
                    // Marcadores viram capítulos no MKV por
                    // remux sem reencodar; falha aqui não perde
                    // a gravação, só avisa e mantém o arquivo.
                    if !self.markers.is_empty() {
                        let duration_ms = self
                            .rec_started
                            .map(|at| at.elapsed().as_millis() as u64)
                            .unwrap_or(0);
                        let chapters: Vec<toma_core::studio::Chapter> = self
                            .markers
                            .iter()
                            .map(|(ms, title)| toma_core::studio::Chapter {
                                start_ms: *ms,
                                title: title.clone(),
                            })
                            .collect();
                        let meta =
                            toma_core::studio::chapters_to_ffmetadata(&chapters, duration_ms);
                        if let Err(e) = apply_chapters(&out, &meta) {
                            log_line(&format!("capítulos não entraram: {e}"));
                            self.error_banner = Some(format!("Gravação salva sem capítulos: {e}"));
                        } else {
                            log_line(&format!(
                                "{} marcadores viraram capítulos em {}",
                                chapters.len(),
                                out.display()
                            ));
                        }
                    }
                    self.last_recording = Some(out.clone());
                    self.take_number = self.take_number.saturating_add(1).max(1);
                    self.status = format!("salvo {}", out.display());
                    if self.ask_name {
                        let stem = out
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        self.text_cursor = stem.len();
                        self.text_anchor = if stem.is_empty() { None } else { Some(0) };
                        self.name_prompt = Some((out.clone(), stem, String::new()));
                        self.text_focus = 3;
                    }
                    log_line(&format!("salvo {}", out.display()));
                    let _ = std::fs::remove_dir_all(&temp);
                    if let Some(e) = video_error {
                        self.error_banner = Some(format!(
                            "O vídeo falhou ({e}), mas o áudio foi salvo em {}",
                            out.display()
                        ));
                    }
                }
                Err(e) => {
                    // Parcial preservada: temporários ficam na
                    // pasta e a mensagem diz onde.
                    log_line(&format!(
                        "mux falhou, temporários em {}: {e}",
                        temp.display()
                    ));
                    self.error_banner = Some(format!(
                        "{e} Gravação parcial preservada em {}",
                        temp.display()
                    ));
                    self.status = format!("mux falhou, temporários em {}", temp.display());
                }
            }
        }
        // Botão sempre volta ao estado pronto.
        self.recorder.apply(RecorderEvent::Finished);
        if self.recorder.state != RecorderState::Idle {
            self.recorder = Recorder::new();
        }
        self.refresh_library();
        // Fonte que desconectou durante a gravação foi mantida
        // na faixa até aqui: revalida agora e some com aviso
        // se continuar ausente, ou reabre se já voltou.
        if self.scan_manual {
            self.scan_queued = true;
        } else {
            self.spawn_scan(false, false, false);
        }
    }

    fn choice_row(
        &self,
        id: &'static str,
        label: &str,
        value: String,
        cx: &mut Context<Self>,
        apply: impl Fn(&mut Self) + 'static,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_4()
            .py_2()
            .border_b_1()
            .border_color(rgb(0x2e2a26))
            .child(
                div()
                    .w(px(200.))
                    .flex_none()
                    .text_color(rgb(MUTED))
                    .child(label.to_string()),
            )
            .child(
                div()
                    .id(id)
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(0x4a443e))
                    .bg(rgb(BAR))
                    .hover(|s| s.bg(rgb(0x3a342f)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.guard(id, |a| apply(a));
                        this.persist();
                        cx.notify();
                    }))
                    .child(value),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .text_size(px(11.))
                    .child(t("Clique para alternar").to_string()),
            )
    }

    fn toggle_row(
        &self,
        id: &'static str,
        label: &str,
        on: bool,
        cx: &mut Context<Self>,
        apply: impl Fn(&mut Self) + 'static,
    ) -> Div {
        self.choice_row(
            id,
            label,
            t(if on { "Ligado" } else { "Desligado" }).to_string(),
            cx,
            apply,
        )
    }

    fn encoder_label(&self) -> String {
        let info = record::ENCODERS[self.encoder.min(7)];
        if info.hardware {
            info.label.to_string()
        } else if self.encoder == 3 {
            t("Codificador por programa, x265").to_string()
        } else {
            t("Codificador por programa, x264").to_string()
        }
    }

    /// Seleção automática ao abrir, quando os testes reais
    /// terminam: sem escolha manual, fica o melhor que
    /// funcionar neste computador. Escolha manual guardada é
    /// respeitada quando ainda funciona; quando não existe
    /// neste computador, troca sozinho para o melhor
    /// disponível e avisa na barra de estado, sem travar a
    /// gravação, que usa a reserva por programa até lá.
    fn poll_encoder_auto(&mut self) -> bool {
        if self.encoder_auto_done {
            return false;
        }
        let available = match self.encoder_ok.lock() {
            Ok(v) => *v,
            Err(_) => return false,
        };
        if available.iter().any(|v| v.is_none()) {
            return false;
        }
        self.encoder_auto_done = true;
        let best = record::best_encoder(&available);
        if self.encoder_manual && available[self.encoder.min(7)] == Some(true) {
            return false;
        }
        if best == self.encoder {
            return false;
        }
        let previous = record::ENCODERS[self.encoder.min(7)].label;
        self.encoder = best;
        self.encoder_manual = false;
        if let Ok(mut label) = self.preview_shared.encoder_label.lock() {
            *label = record::ENCODERS[best].label.to_string();
        }
        self.status = format!(
            "{} {} {} {}",
            previous,
            t("não está disponível neste computador. Codificador escolhido automaticamente:"),
            record::ENCODERS[best].label,
            t("Troque nos Ajustes de vídeo quando quiser.")
        );
        log_line(&self.status.clone());
        self.persist();
        true
    }

    /// Seletor só com o que funciona neste computador:
    /// hardware que não respondeu não aparece na volta.
    /// Enquanto testa, só por programa e o já escolhido.
    fn cycle_encoder(&mut self) {
        let available = self.encoder_ok.lock().map(|v| *v).unwrap_or([None; 8]);
        for step in 1..=8 {
            let next = (self.encoder + step) % 8;
            if available[next] == Some(true) {
                self.encoder = next;
                break;
            }
        }
        self.encoder_manual = true;
        self.encoder_auto_done = true;
        if let Ok(mut label) = self.preview_shared.encoder_label.lock() {
            *label = record::ENCODERS[self.encoder].label.to_string();
        }
        self.persist();
    }

    fn quality_label(&self) -> String {
        if self.quality == 4 {
            t("Original da câmera, 30 fps").to_string()
        } else if self.quality == 0 {
            format!("1080p30, {}", t("alta"))
        } else {
            toma_core::quality_label(self.quality).to_string()
        }
    }

    fn cycle_quality(&mut self) {
        self.quality = (self.quality + 1) % 7;
        self.persist();
    }

    /// Pasta pelo seletor do Windows, sem cmd, valendo para a
    /// próxima gravação e guardada entre aberturas.
    fn choose_folder(&mut self) {
        // Seletor em thread própria, nunca modal dentro do
        // clique: o laço de mensagens do diálogo reentrava na
        // interface com a entidade emprestada e derrubava o
        // app. O resultado volta por canal e o relógio lento
        // aplica na entidade principal.
        if self.folder_pick.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.folder_pick = Some(rx);
        let titulo = t("Escolha a pasta das gravações").to_string();
        let inicial = self.folder_path.clone();
        std::thread::Builder::new()
            .name("toma-pasta".to_string())
            .spawn(move || {
                let picked =
                    std::panic::catch_unwind(|| windows::escolher_pasta(&titulo, Some(&inicial)))
                        .unwrap_or(None);
                let _ = tx.send(picked);
            })
            .ok();
    }

    fn poll_folder_pick(&mut self) -> bool {
        let Some(rx) = &self.folder_pick else {
            return false;
        };
        match rx.try_recv() {
            Ok(Some(path)) => {
                self.folder_pick = None;
                self.folder_path = path.clone();
                self.folder_edit = path;
                let _ = std::fs::create_dir_all(self.recordings_path());
                self.persist();
                self.refresh_library();
                self.status = format!("{}: {}", t("Pasta escolhida"), self.folder_path);
                true
            }
            Ok(None) => {
                self.folder_pick = None;
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.folder_pick = None;
                log_line("seletor de pasta falhou, caminho manual continua disponível");
                self.error_banner = Some(t("O seletor de pasta falhou, mas o Toma continua aberto. Digite o caminho no campo da pasta.").to_string());
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    fn apply_folder_edit(&mut self) {
        let path = self.folder_edit.trim().to_string();
        if path.is_empty() {
            return;
        }
        self.folder_path = path;
        let _ = std::fs::create_dir_all(self.recordings_path());
        self.persist();
        self.refresh_library();
        self.status = format!("{}: {}", t("Pasta escolhida"), self.folder_path);
    }

    /// Aba Afinador própria, no estilo aprovado grafite e
    /// âmbar: modo cromático ou afinação específica igual ao
    /// Tonka, corda alvo tocando nela ou automática, desvio em
    /// cents contra a corda alvo, agulha de -50 a +50 com zona
    /// verde e Afinado dentro de 5 cents. Abrir a aba liga a
    /// detecção e sair desliga, sem gravar e durante a
    /// gravação sem tocar nas faixas.
    fn tuner_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let fresh = self
            .tuner_reading
            .lock()
            .ok()
            .and_then(|slot| *slot)
            .filter(|(_, at)| at.elapsed() < Duration::from_millis(700));
        let connected = self.tank_capture.is_some() && self.tank_connected();
        let reconnecting = connected
            && self
                .tank_capture
                .as_ref()
                .map(|c| c.reconnecting())
                .unwrap_or(false);
        let mode_labels = [
            t("Cromático"),
            t("Violão padrão"),
            t("Meio tom abaixo"),
            t("Um tom abaixo"),
            t("Drop D"),
            t("DADGAD"),
            t("Open G"),
            t("Guitarra padrão"),
        ];
        let tuning = if self.tuner_mode >= 1 && self.tuner_mode <= 7 {
            Some(&toma_core::tuner::TUNINGS[self.tuner_mode - 1])
        } else {
            None
        };
        let assessed = match (tuning, fresh) {
            (Some(tuning), Some((reading, _))) => Some(toma_core::tuner::assess_tuning(
                tuning,
                reading.freq_hz,
                self.tuner_string,
                self.tuner_a4 as f32,
            )),
            _ => None,
        };
        let (big_text, sub_text, cents, freq_text, state_text, state_color) = match fresh {
            Some((reading, _)) => {
                let (name, octave) = toma_core::tuner::note_name(reading.midi);
                let (big, sub, cents, in_tune) = match (tuning, assessed) {
                    (Some(_), Some(target)) => (
                        target.target_label.to_string(),
                        format!(
                            "{}: {} · {}: {}{}",
                            t("Corda alvo"),
                            target.target_label,
                            t("nota detectada"),
                            name,
                            octave
                        ),
                        target.cents,
                        target.in_tune(),
                    ),
                    _ => (
                        format!("{name}{octave}"),
                        t("Afinador cromático").to_string(),
                        reading.cents,
                        reading.in_tune(),
                    ),
                };
                let state = if in_tune {
                    t("Afinado").to_string()
                } else if cents < 0.0 {
                    t("grave").to_string()
                } else {
                    t("agudo").to_string()
                };
                (
                    big,
                    sub,
                    Some(cents),
                    format!("{} {:.1} Hz", t("Frequência"), reading.freq_hz),
                    state,
                    if in_tune { 0x4ade80 } else { 0xfbbf24 },
                )
            }
            None => {
                let big = match (tuning, self.tuner_string) {
                    (Some(tuning), Some(index)) => tuning.strings_label[index].to_string(),
                    _ => "—".to_string(),
                };
                let sub = match tuning {
                    Some(_) if self.tuner_string.is_none() => {
                        format!("{}: {}", t("Corda alvo"), t("Automática"))
                    }
                    Some(_) => t("Corda alvo").to_string(),
                    None => t("Afinador cromático").to_string(),
                };
                let state = if !connected {
                    t("Tank-G não conectado. Conecte o pedal para afinar.").to_string()
                } else if reconnecting {
                    t("Tank-G reconectando. Conecte o pedal para afinar.").to_string()
                } else {
                    t("Toque uma corda").to_string()
                };
                (big, sub, None, String::new(), state, MUTED)
            }
        };
        let needle_x = cents
            .map(|c| (c.clamp(-50.0, 50.0) + 50.0) / 100.0 * 520.0)
            .unwrap_or(260.0);
        let cents_text = cents.map(|c| format!("{c:+.0} cents")).unwrap_or_default();
        // Chips de modo: cromático e as sete afinações, com
        // quebra de linha para nenhum idioma cortar.
        let mut mode_chips: Vec<AnyElement> = Vec::new();
        for (index, label) in mode_labels.iter().enumerate() {
            let active = self.tuner_mode == index;
            mode_chips.push(
                div()
                    .id(("tuner-mode", index))
                    .occlude()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .text_center()
                    .border_1()
                    .border_color(rgb(if active { AMBER } else { 0x4a443e }))
                    .bg(rgb(if active { AMBER } else { BAR }))
                    .when(active, |d| {
                        d.text_color(rgb(0x1c1005)).font_weight(FontWeight::BOLD)
                    })
                    .hover(|st| st.bg(rgb(0x3a342f)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.guard("tuner-mode", |a| a.set_tuner_mode(index));
                        cx.notify();
                    }))
                    .child(label.to_string())
                    .into_any_element(),
            );
        }
        // Cordas da afinação escolhida, da grave para a aguda,
        // com Automática na frente. Tocar numa corda fixa o
        // alvo nela; a automática detectada ganha destaque
        // verde quando a leitura chega.
        let mut string_chips: Vec<AnyElement> = Vec::new();
        if let Some(tuning) = tuning {
            let auto_active = self.tuner_string.is_none();
            string_chips.push(
                div()
                    .id("tuner-string-auto")
                    .occlude()
                    .flex_1()
                    .min_w(px(96.))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .text_center()
                    .border_1()
                    .border_color(rgb(if auto_active { AMBER } else { 0x4a443e }))
                    .bg(rgb(if auto_active { 0x2a2113 } else { BAR }))
                    .when(auto_active, |d| {
                        d.text_color(rgb(0xfbbf24)).font_weight(FontWeight::BOLD)
                    })
                    .hover(|st| st.bg(rgb(0x3a342f)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.guard("tuner-string", |a| a.set_tuner_string(None));
                        cx.notify();
                    }))
                    .child(t("Automática").to_string())
                    .into_any_element(),
            );
            for index in 0..6 {
                let selected = self.tuner_string == Some(index);
                let detected = auto_active && assessed.map(|a| a.string_index) == Some(index);
                let label = tuning.strings_label[index];
                let freq =
                    toma_core::tuner::midi_freq(tuning.strings_midi[index], self.tuner_a4 as f32);
                string_chips.push(
                    div()
                        .id(("tuner-string", index))
                        .occlude()
                        .flex_1()
                        .min_w(px(96.))
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(if selected {
                            AMBER
                        } else if detected {
                            0x22c55e
                        } else {
                            0x4a443e
                        }))
                        .bg(rgb(if selected {
                            AMBER
                        } else if detected {
                            0x14261a
                        } else {
                            BAR
                        }))
                        .hover(|st| st.bg(rgb(0x3a342f)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.guard("tuner-string", |a| a.set_tuner_string(Some(index)));
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::BOLD)
                                        .text_size(px(16.))
                                        .when(selected, |d| d.text_color(rgb(0x1c1005)))
                                        .child(format!("{} · {label}", 6 - index)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(if selected { 0x1c1005 } else { MUTED }))
                                        .child(format!("{freq:.1} Hz")),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }
        let a4 = self.tuner_a4;
        let a4_button = |id: &'static str, label: String| {
            div()
                .id(id)
                .occlude()
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(rgb(0x4a443e))
                .bg(rgb(BAR))
                .hover(|st| st.bg(rgb(0x3a342f)))
                .child(label)
        };
        div()
            .id("tuner-scroll")
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .p_4()
            .bg(rgb(CENTER))
            .child(
                div()
                    .w_full()
                    .max_w(px(880.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(CARD))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::BOLD)
                                    .child(t("Afinador").to_string()),
                            )
                            .child(
                                div().text_color(rgb(MUTED)).child(format!(
                                    "{}: {}",
                                    t("Afinação"),
                                    mode_labels[self.tuner_mode.min(7)]
                                )),
                            ),
                    )
                    .child(div().flex().flex_wrap().gap_2().children(mode_chips))
                    .when(tuning.is_some(), |d| {
                        d.child(div().flex().flex_wrap().gap_2().children(string_chips))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(72.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(state_color))
                                    .child(big_text),
                            )
                            .child(div().text_color(rgb(MUTED)).child(sub_text))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgb(state_color))
                                            .text_color(rgb(state_color))
                                            .font_weight(FontWeight::BOLD)
                                            .child(state_text),
                                    )
                                    .when(!cents_text.is_empty(), |d| {
                                        d.child(div().text_size(px(16.)).child(cents_text))
                                    })
                                    .when(!freq_text.is_empty(), |d| {
                                        d.child(div().text_color(rgb(MUTED)).child(freq_text))
                                    }),
                            )
                            .child(
                                div()
                                    .relative()
                                    .w(px(520.))
                                    .max_w(px(520.))
                                    .h(px(30.))
                                    .rounded_md()
                                    .bg(rgb(0x0c0a09))
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(234.))
                                            .top(px(0.))
                                            .w(px(52.))
                                            .h(px(28.))
                                            .bg(gpui::rgba(0x22c55e33)),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(259.))
                                            .top(px(0.))
                                            .w(px(2.))
                                            .h(px(28.))
                                            .bg(rgb(0x4ade80)),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .left(px(needle_x - 2.0))
                                            .top(px(2.))
                                            .w(px(4.))
                                            .h(px(24.))
                                            .rounded_md()
                                            .bg(rgb(state_color)),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(520.))
                                    .flex()
                                    .justify_between()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(11.))
                                    .child(div().child("-50"))
                                    .child(div().child("0"))
                                    .child(div().child("+50")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(a4_button("tuner-a4-down", "−".to_string()).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.guard("tuner_a4", |a| a.set_tuner_a4(a4 - 1));
                                    cx.notify();
                                }),
                            ))
                            .child(div().child(format!("{}: {} Hz", t("Referência A4"), a4)))
                            .child(a4_button("tuner-a4-up", "+".to_string()).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.guard("tuner_a4", |a| a.set_tuner_a4(a4 + 1));
                                    cx.notify();
                                }),
                            ))
                            .child(a4_button("tuner-a4-reset", "440".to_string()).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.guard("tuner_a4", |a| a.set_tuner_a4(440));
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .text_center()
                            .child(t("Toque uma corda por vez. No modo por afinação, a agulha mostra o desvio contra a corda alvo, escolhida por você ou detectada sozinha.").to_string()),
                    )
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .text_center()
                            .child(t("Uma corda por vez, lendo a entrada do Tank-G. Funciona sem gravar e durante a gravação, sem tocar nas faixas.").to_string()),
                    ),
            )
            .into_any_element()
    }

    fn record_screen(&self, cx: &mut Context<Self>) -> Div {
        let recording = self.recorder.state == RecorderState::Recording;
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .min_h(px(0.))
            // Fontes à esquerda.
            .child(
                div()
                    .id("sources-scroll")
                    .w(px(228.))
                    .flex_none()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_r_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(t("Fontes de vídeo").to_uppercase()))
                    .child(
                        div().id("toggle-camera").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(if self.camera_enabled { BORDER } else { AMBER }))
                            .bg(rgb(if self.camera_enabled { BAR } else { 0x2a2113 }))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = !this.camera_enabled;
                                this.guard("toggle_camera", |a| a.set_camera_enabled(next));
                                cx.notify();
                            }))
                            .child(if self.camera_enabled {
                                t("Desligar câmera").to_string()
                            } else {
                                t("Ligar câmera").to_string()
                            }),
                    )
                    .children(self.camera_rows(cx, true))
                    .child(
                        div().id("pair-phone").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(AMBER)).bg(rgb(0x2a2113))
                            .text_color(rgb(0xfbbf24))
                            .hover(|st| st.bg(rgb(0x3a2a13)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("pair_phone", |a| a.open_direct_pairing());
                                cx.notify();
                            }))
                            .child(t("Parear celular").to_string()),
                    )
                    .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                        t("Só aparece fonte conectada. Desconectou, o cartão some e a barra de estado avisa.").to_string(),
                    ))
                    .child(
                        div().id("refresh-sources-panel").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                            .text_center()
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("refresh_sources", |a| a.refresh_sources());
                                cx.notify();
                            }))
                            .child(if self.scan_manual {
                                format!("{}…", t("Atualizando fontes"))
                            } else {
                                t("Atualizar fontes").to_string()
                            }),
                    )
                    .child(div().text_color(rgb(MUTED)).mt_2().child(t("Codificador").to_string()))
                    .child(
                        div().id("left-encoder").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("cycle_encoder", |a| a.cycle_encoder());
                                cx.notify();
                            }))
                            .child(self.encoder_label()),
                    )
                    .child(div().text_color(rgb(MUTED)).mt_2().child(t("Qualidade").to_string()))
                    .child(
                        div().id("left-quality").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("cycle_quality", |a| a.cycle_quality());
                                cx.notify();
                            }))
                            .child(self.quality_label()),
                    )
                    .child(div().text_color(rgb(MUTED)).mt_2().child(t("Pasta das gravações").to_string()))
                    .child(
                        div().id("left-folder").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("choose_folder", |a| a.choose_folder());
                                cx.notify();
                            }))
                            .child(div().min_w(px(0.)).child(self.folder_path.clone())),
                    )
                    .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(self.video_diagnostic())),
            )
            // Prévia central ocupando o espaço, sem limite 16:9.
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_3()
                    .bg(rgb(CENTER))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .overflow_hidden()
                            .relative()
                            .rounded_md()
                            // Sem moldura na área inteira: a
                            // moldura e o fundo preto acompanham
                            // o retângulo da imagem na proporção
                            // real da fonte, pintados no canvas
                            // da prévia. Borda mantida na cor do
                            // painel para a geometria não mudar.
                            .border_1()
                            .border_color(rgb(CENTER))
                            .bg(rgb(CENTER))
                            .flex()
                            .child(preview_element(&self.preview_shared))
                            .when(!self.camera_enabled, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .justify_center()
                                        .gap_3()
                                        .p_4()
                                        .bg(rgb(0x000000))
                                        .child(div().font_weight(FontWeight::BOLD).text_size(px(18.)).child(t("Câmera desligada").to_string()))
                                        .child(div().text_color(rgb(MUTED)).text_center().child(t("O Toma não está chamando o celular. Ligue a câmera quando quiser imagem, ou grave só com áudio.").to_string()))
                                        .child(
                                            div().id("preview-turn-camera-on").occlude().px_4().py_2().rounded_md().cursor_pointer()
                                                .bg(rgb(AMBER)).text_color(rgb(0x1c1005)).font_weight(FontWeight::BOLD)
                                                .hover(|st| st.bg(rgb(0xfbbf24)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.guard("toggle_camera", |a| a.set_camera_enabled(true));
                                                    cx.notify();
                                                }))
                                                .child(t("Ligar câmera").to_string()),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .min_w(px(0.))
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .id("rec")
                                    .px_5()
                                    .py_2()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .bg(rgb(RED))
                                    .text_color(rgb(0xffffff))
                                    .font_weight(FontWeight::BOLD)
                                    .hover(|s| s.bg(rgb(0xef4444)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        // Pânico aqui vira mensagem e
                                        // log, nunca fecha o app mudo.
                                        let result = std::panic::catch_unwind(
                                            std::panic::AssertUnwindSafe(|| {
                                                this.request_record();
                                            }));
                                        if result.is_err() {
                                            log_line("pânico capturado ao gravar ou parar, app continua aberto");
                                            this.error_banner = Some(
                                                "Algo falhou ao gravar, mas o Toma continua aberto. Veja o log em Vídeos/Toma/toma.log".to_string());
                                            this.recorder = Recorder::new();
                                            this.video_pump = None;
                                        }
                                        cx.notify();
                                    }))
                                    .child(if recording { format!("■ {}", t("Parar")) } else { format!("● {}", t("Gravar")) }),
                            )
                            .child(div().text_size(px(24.)).font_weight(FontWeight::BOLD).child(self.recorder.clock()))
                            .child(div().flex_1().flex().flex_col().min_w(px(0.)).child(div().min_w(px(0.)).text_color(rgb(MUTED)).child(self.next_recording_name())).child(div().text_color(rgb(MUTED)).child(t("faixa 1 mistura, demais faixas com o nome de cada dispositivo").to_string()))),
                    )
                    .child(self.studio_transport(cx)),
            )
            // Mixer vertical à direita.
            .child(
                div()
                    .w(px(252.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_l_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .child(
                        div().flex().items_center().gap_2()
                            .child(div().flex_1().min_w(px(0.)).text_size(px(11.)).text_color(rgb(MUTED)).child(t("Mixer de áudio").to_uppercase()))
                            .child(
                                div().id("open-audio-settings").px_2().py_1().rounded_md().cursor_pointer()
                                    .border_1().border_color(rgb(0x4a443e)).bg(rgb(0x2c2723))
                                    .hover(|s| s.bg(rgb(0x3a342f)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.switch_tab(Tab::Settings);
                                        this.settings_category = 1;
                                        cx.notify();
                                    }))
                                    .child(t("Ajustes de áudio").to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .when(self.tank_connected(), |d| d.child(self.mixer_strip("Tank-G", t("guitarra"), self.tank_capture.as_ref(), 0, cx)))
                            .when(self.voice_connected(), |d| d.child(self.mixer_strip("fifine AM8", t("voz"), self.mic_capture.as_ref().or(self.broadcast_capture.as_ref()), 1, cx))),
                    )
                    .when(!self.tank_connected() && !self.voice_connected(), |d| d.child(div().text_color(rgb(MUTED)).child(t("Nenhum dispositivo de áudio conectado").to_string())))
                    .when(self.tank_connected(), |d| d.child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(self.tank_diagnostic())))
                    .when(self.broadcast_connected(), |d| d.child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(t("Voz NVIDIA Broadcast, só a voz, Tank-G nunca").to_string())))
                    .child(
                        div().id("open-tuner").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(AMBER)).bg(rgb(0x2a2113))
                            .text_color(rgb(0xfbbf24)).text_center().font_weight(FontWeight::BOLD)
                            .hover(|st| st.bg(rgb(0x3a2a13)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("open_tuner", |a| a.switch_tab(Tab::Tuner));
                                cx.notify();
                            }))
                            .child(t("Afinador").to_string()),
                    )
                    .child(
                        div().id("refresh-sources-mixer").occlude().p_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                            .text_center()
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("refresh_sources", |a| a.refresh_sources());
                                cx.notify();
                            }))
                            .child(if self.scan_manual {
                                format!("{}…", t("Atualizando fontes"))
                            } else {
                                t("Atualizar fontes").to_string()
                            }),
                    )
                    .child(self.monitor_footer(cx)),
            )
    }

    /// Linha do estúdio sob o transporte, na mesma linguagem
    /// visual: marcador e tomada durante a gravação, tomada
    /// boa e próxima depois, metrônomo e contagem sempre.
    /// Quebra de linha ligada para nenhum idioma cortar.
    fn studio_transport(&self, cx: &mut Context<Self>) -> Div {
        let recording = self.recorder.state == RecorderState::Recording;
        let counting = self.countdown_until.is_some();
        let btn = |id: &'static str, label: String, active: bool| {
            div()
                .id(id)
                .occlude()
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(rgb(if active { AMBER } else { 0x4a443e }))
                .bg(rgb(if active { 0x2a2113 } else { BAR }))
                .when(active, |d| {
                    d.text_color(rgb(0xfbbf24)).font_weight(FontWeight::BOLD)
                })
                .hover(|st| st.bg(rgb(0x3a342f)))
                .child(label)
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_color(rgb(MUTED)).child(format!(
                "{} {:02}",
                t("Tomada"),
                self.take_number
            )))
            .when(recording, |d| {
                d.child(
                    btn(
                        "studio-marker",
                        format!("{} ({})", t("Marcador"), self.markers.len()),
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.guard("add_marker", |a| a.add_marker());
                        cx.notify();
                    })),
                )
            })
            .when(!recording, |d| {
                d.child(
                    btn("studio-good", t("Marcar tomada boa").to_string(), false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.guard("mark_good", |a| a.mark_good_take());
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    btn("studio-next-take", t("Próxima tomada").to_string(), false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.take_number = this.take_number.saturating_add(1).max(1);
                            this.status = format!("{} {:02}", t("Tomada"), this.take_number);
                            cx.notify();
                        }),
                    ),
                )
            })
            .child(
                btn(
                    "studio-metronome",
                    format!("{} {} BPM", t("Metrônomo"), self.metronome_bpm),
                    self.metronome_on,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let on = !this.metronome_on;
                    this.guard("metronome", |a| a.set_metronome(on));
                    cx.notify();
                })),
            )
            .child(
                btn("studio-bpm-down", "-".to_string(), false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.metronome_bpm = (this.metronome_bpm - 5).clamp(30, 240);
                        if this.metronome_on {
                            this.set_metronome(true);
                        }
                        this.persist();
                        cx.notify();
                    },
                )),
            )
            .child(
                btn("studio-bpm-up", "+".to_string(), false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.metronome_bpm = (this.metronome_bpm + 5).clamp(30, 240);
                        if this.metronome_on {
                            this.set_metronome(true);
                        }
                        this.persist();
                        cx.notify();
                    },
                )),
            )
            .when(counting, |d| {
                d.child(
                    div()
                        .text_color(rgb(0xfbbf24))
                        .font_weight(FontWeight::BOLD)
                        .child(self.status.clone()),
                )
            })
    }

    fn monitor_footer(&self, cx: &mut Context<Self>) -> Div {
        // Só saída conectada aparece com nome: seleção
        // guardada de saída ausente mostra desconectada, sem
        // fingir que ela está aí. A escolha fica para quando
        // ela voltar e o retorno religar sozinho.
        let output_name = match &self.monitor_output {
            Some(output) => output.device_name().to_string(),
            None => match &self.selected_output_device {
                Some(name)
                    if self
                        .render_devices
                        .iter()
                        .any(|d| d.active && &d.name == name) =>
                {
                    name.clone()
                }
                Some(_) if self.devices_loaded && !self.render_enum_failed => {
                    t("saída desconectada").to_string()
                }
                Some(name) => name.clone(),
                None => t("Saída padrão do Windows").to_string(),
            },
        };
        div().flex().flex_col().gap_2()
            .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(t("Retorno, só escuta").to_uppercase()))
            .child(
                div().flex().items_center().gap_2()
                    .child(div().id("monitor-vol-down").occlude().px_2().py_1().rounded_md().cursor_pointer()
                        .border_1().border_color(rgb(0x4a443e)).bg(rgb(0x2c2723))
                        .hover(|st| st.bg(rgb(0x3a342f)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.guard("monitor-volume", |a| {
                                a.monitor_volume =
                                    toma_core::clamp_monitor_volume(a.monitor_volume - 0.1);
                                a.apply_monitor();
                            });
                            cx.notify();
                        }))
                        .child("-"))
                    .child(div().flex_1().min_w(px(0.)).text_center()
                        .child(format!("{} {}%", t("Volume do retorno"), (self.monitor_volume * 100.0).round() as i32)))
                    .child(div().id("monitor-vol-up").occlude().px_2().py_1().rounded_md().cursor_pointer()
                        .border_1().border_color(rgb(0x4a443e)).bg(rgb(0x2c2723))
                        .hover(|st| st.bg(rgb(0x3a342f)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.guard("monitor-volume", |a| {
                                a.monitor_volume =
                                    toma_core::clamp_monitor_volume(a.monitor_volume + 0.1);
                                a.apply_monitor();
                            });
                            cx.notify();
                        }))
                        .child("+")),
            )
            .child(
                div().id("monitor-output-cycle").occlude().px_2().py_1().rounded_md().cursor_pointer()
                    .border_1().border_color(rgb(0x4a443e)).bg(rgb(0x2c2723))
                    .hover(|st| st.bg(rgb(0x3a342f)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.guard("monitor-output", |a| {
                            // Alterna entre padrão e cada saída conectada.
                            let names: Vec<Option<String>> = std::iter::once(None)
                                .chain(a.render_devices.iter().filter(|d| d.active)
                                    .map(|d| Some(d.name.clone())))
                                .collect();
                            let current = names.iter().position(|n| *n == a.selected_output_device).unwrap_or(0);
                            a.selected_output_device = names[(current + 1) % names.len()].clone();
                            a.apply_monitor_explicit();
                            a.persist();
                        });
                        cx.notify();
                    }))
                    .child(format!("{}: {}", t("Saída do retorno"), output_name)),
            )
            .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(self.monitor_diagnostic()))
            .child(div().text_color(rgb(0xfbbf24)).text_size(px(11.)).child(
                t("Retorno pelo PC tem atraso. Caixa perto do microfone pode microfonar. Fone direto no Tank-G é o retorno sem atraso.").to_string()))
    }

    /// Dá foco de teclado de verdade ao campo: marca o
    /// campo ativo, põe o cursor no fim, seleciona tudo
    /// quando pedido e foca a raiz no GPUI, que é quem
    /// recebe o on_key_down.
    fn focus_text(&mut self, which: usize, len: usize, select_all: bool, window: &mut Window) {
        self.text_focus = which;
        self.text_cursor = len;
        self.text_anchor = if select_all && len > 0 { Some(0) } else { None };
        window.focus(&self.focus_handle);
    }

    /// Texto do campo com cursor visível e seleção pintada.
    fn text_field_view(&self, text: &str, focused: bool) -> Div {
        let mut view = div().flex().flex_wrap().items_center();
        if !focused {
            return view.child(if text.is_empty() {
                " ".to_string()
            } else {
                text.to_string()
            });
        }
        let cursor = self.text_cursor.min(text.len());
        let (sel_start, sel_end) = match self.text_anchor {
            Some(anchor) if anchor != cursor => (
                anchor.min(cursor).min(text.len()),
                anchor.max(cursor).min(text.len()),
            ),
            _ => (cursor, cursor),
        };
        let push = |view: Div, chunk: &str, selected: bool| {
            if chunk.is_empty() {
                view
            } else if selected {
                view.child(
                    div()
                        .bg(rgb(AMBER))
                        .text_color(rgb(0x1c1005))
                        .child(chunk.to_string()),
                )
            } else {
                view.child(chunk.to_string())
            }
        };
        view = push(view, &text[..sel_start], false);
        if sel_start == cursor {
            view = view.child(
                div()
                    .text_color(rgb(0xfbbf24))
                    .font_weight(FontWeight::BOLD)
                    .child("|"),
            );
        }
        view = push(view, &text[sel_start..sel_end], sel_end > sel_start);
        if sel_end == cursor && sel_start != cursor {
            view = view.child(
                div()
                    .text_color(rgb(0xfbbf24))
                    .font_weight(FontWeight::BOLD)
                    .child("|"),
            );
        }
        view = push(view, &text[sel_end..], false);
        view
    }

    fn overlay_panel(&self, title: String, body: Div, cx: &mut Context<Self>) -> AnyElement {
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x000000aa))
            .child(
                div()
                    .w(px(520.))
                    .max_w(px(660.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x44403c))
                    .bg(rgb(0x211d1a))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_size(px(16.))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id("overlay-close")
                                    .occlude()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .hover(|st| st.bg(rgb(0x44403c)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.direct_pairing_open = false;
                                        this.rename_target = None;
                                        this.delete_target = None;
                                        this.details_target = None;
                                        if let Some(panel) = &this.clarity_target {
                                            if let Some(job) = &panel.job {
                                                job.cancel.store(true, Ordering::Relaxed);
                                            }
                                        }
                                        this.clarity_target = None;
                                        if let Some(panel) = &this.split_target {
                                            if let Some(job) = &panel.job {
                                                job.cancel.store(true, Ordering::Relaxed);
                                            }
                                        }
                                        this.split_target = None;
                                        this.export_target = None;
                                        this.name_prompt = None;
                                        this.text_focus = 0;
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    )
                    .child(body),
            )
            .into_any_element()
    }

    fn overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = Vec::new();
        let action = |id: &'static str, label: String, primary: bool| {
            div()
                .id(id)
                .occlude()
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(rgb(0x4a443e))
                .bg(rgb(if primary { AMBER } else { BAR }))
                .when(primary, |d| {
                    d.text_color(rgb(0x1c1005)).font_weight(FontWeight::BOLD)
                })
                .hover(|st| st.bg(rgb(0x3a342f)))
                .child(label)
        };

        // Painel de pareamento idêntico à prévia aprovada:
        // QR, código grande, endereço, passos e Novo código.
        if self.direct_pairing_open {
            if let Some(receiver) = &self.direct_receiver {
                let code = receiver.code().to_string();
                let code_shown = format!("{} {}", &code[..3], &code[3..]);
                let port = receiver.local_addr().port();
                let addr = match &self.direct_lan_ip {
                    Some(ip) => format!("{ip} · {} {port}", t("porta")),
                    None => format!("{} {port}", t("porta")),
                };
                let payload = self
                    .direct_lan_ip
                    .as_deref()
                    .and_then(|ip| receiver.pairing_payload(ip));
                // QR em cache pela carga: gerar os módulos a
                // cada desenho do painel era trabalho repetido
                // idêntico enquanto o código não gira.
                let modules: Vec<bool> = payload
                    .as_deref()
                    .map(qr_modules_cached)
                    .unwrap_or_default();
                let side = (modules.len() as f64).sqrt() as usize;
                let qr_canvas = canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        if side == 0 {
                            return;
                        }
                        let quiet = 2usize;
                        let total = (side + quiet * 2) as f32;
                        let cell = f32::from(bounds.size.width) / total;
                        let ox = f32::from(bounds.origin.x);
                        let oy = f32::from(bounds.origin.y);
                        for y in 0..side {
                            for x in 0..side {
                                if modules[y * side + x] {
                                    window.paint_quad(gpui::fill(
                                        Bounds {
                                            origin: point(
                                                px(ox + (x + quiet) as f32 * cell),
                                                px(oy + (y + quiet) as f32 * cell),
                                            ),
                                            size: size(px(cell + 0.5), px(cell + 0.5)),
                                        },
                                        rgb(0x111111),
                                    ));
                                }
                            }
                        }
                    },
                )
                .w(px(150.))
                .h(px(150.));
                let waiting = match self.direct_status() {
                    Some(direct_camera::DirectStatus::Connected { name, .. }) => {
                        format!("{name} · {}", t("Celular conectado pela rede local"))
                    }
                    _ if self.direct_keep_pairing => {
                        t("Esperando o celular reconectar com o pareamento guardado.").to_string()
                    }
                    _ => t("Esperando o celular conectar. O código muda a cada pareamento.")
                        .to_string(),
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                        t("Sem conta, sem nuvem, só a rede local. Não depende da Câmera Virtual do Windows.").to_string(),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .p_2()
                                    .rounded_md()
                                    .bg(rgb(0xffffff))
                                    .flex_none()
                                    .child(qr_canvas),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .min_w(px(0.))
                                    .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                                        t("Código de pareamento").to_string(),
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(34.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(0xfbbf24))
                                            .child(code_shown),
                                    )
                                    .child(div().child(addr)),
                            ),
                    )
                    .child(div().child(format!("1. {}", t("Instale o app companheiro do Toma no celular."))))
                    .child(div().child(format!("2. {}", t("Conecte o celular na mesma rede Wi-Fi deste computador."))))
                    .child(div().child(format!("3. {}", t("Aponte para o código ou digite o código no companheiro."))))
                    .child(
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(rgb(BORDER))
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .child(waiting),
                    )
                    .child(self.toggle_row(
                        "pair-keep-pairing",
                        t("Manter pareamento com o celular"),
                        self.direct_keep_pairing,
                        cx,
                        |a| {
                            let keep = !a.direct_keep_pairing;
                            a.set_direct_keep_pairing(keep);
                        },
                    ))
                    .when(self.direct_keep_pairing, |d| {
                        d.child(
                            div()
                                .text_color(rgb(0xe8a33d))
                                .text_size(px(11.))
                                .child(t("Quem tiver o código guardado e estiver na mesma rede pode conectar a câmera ao Toma. Desligue ou esqueça o aparelho para girar o código.").to_string()),
                        )
                        .when_some(self.direct_saved_name.clone(), |d, name| {
                            d.child(
                                div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                                    format!("{}: {name}", t("Aparelho guardado")),
                                ),
                            )
                        })
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(action("pair-new-code", t("Novo código").to_string(), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.guard("pair_new_code", |a| a.rotate_direct_code());
                                    cx.notify();
                                }),
                            ))
                            .child(action("pair-stop-direct", t("Desligar câmera direta").to_string(), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.guard("stop_direct", |a| a.stop_direct());
                                    cx.notify();
                                }),
                            ))
                            .child(action("pair-forget-device", t("Esquecer aparelho").to_string(), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.guard("forget_device", |a| a.forget_direct_device());
                                    cx.notify();
                                }),
                            )),
                    );
                out.push(self.overlay_panel(t("Câmera direta do celular").to_string(), body, cx));
            }
        }
        if let Some((old, text, error)) = &self.rename_target {
            let body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().text_color(rgb(MUTED)).child(old.clone()))
                .child(
                    div()
                        .id("rename-field")
                        .occlude()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(AMBER))
                        .bg(rgb(BAR))
                        .cursor(CursorStyle::IBeam)
                        .on_click(cx.listener(|this, _, window, cx| {
                            let len = this.rename_target.as_ref().map(|r| r.1.len()).unwrap_or(0);
                            this.focus_text(2, len, false, window);
                            cx.notify();
                        }))
                        .child(self.text_field_view(text, self.text_focus == 2)),
                )
                .child(div().text_color(rgb(MUTED)).child(".mkv"))
                .when(!error.is_empty(), |d| {
                    d.child(div().text_color(rgb(0xf87171)).child(error.clone()))
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            action("rename-save", t("Salvar").to_string(), true).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.rename_library_file();
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            action("rename-cancel", t("Cancelar").to_string(), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.rename_target = None;
                                    this.text_focus = 0;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            out.push(self.overlay_panel(t("Renomear").to_string(), body, cx));
        }
        if let Some(name) = &self.delete_target {
            let name_del = name.clone();
            let body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().child(name.clone()))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            action("delete-confirm", t("Excluir").to_string(), true).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    let _ = std::fs::remove_file(this.library_path(&name_del));
                                    this.delete_target = None;
                                    this.refresh_library();
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            action("delete-cancel", t("Cancelar").to_string(), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.delete_target = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            out.push(self.overlay_panel(t("Confirmar exclusão").to_string(), body, cx));
        }
        if let Some(name) = &self.details_target {
            if let Some(item) = self.library.iter().find(|i| &i.name == name) {
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().child(item.name.clone()))
                    .child(div().text_color(rgb(MUTED)).child(format!(
                        "{}: {}",
                        t("Data"),
                        item.date
                    )))
                    .child(div().text_color(rgb(MUTED)).child(format!(
                        "{}: {}",
                        t("Duração"),
                        item.duration
                    )))
                    .child(div().text_color(rgb(MUTED)).child(format!(
                        "{}: {}",
                        t("Faixas"),
                        item.tracks
                    )))
                    .child(div().text_color(rgb(MUTED)).child(format!(
                        "{}: {}",
                        t("Tamanho"),
                        item.size
                    )))
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .child(self.library_path(&item.name).display().to_string()),
                    );
                out.push(self.overlay_panel(t("Detalhes").to_string(), body, cx));
            }
        }

        if let Some(panel) = &self.clarity_target {
            let running = panel.job.is_some();
            let (progress, stage) = match &panel.job {
                Some(job) => (
                    job.progress.lock().map(|p| *p).unwrap_or(0.0),
                    job.stage.lock().map(|s| s.clone()).unwrap_or_default(),
                ),
                None => (0.0, String::new()),
            };
            let track_label = panel
                .probe
                .as_ref()
                .and_then(|probe| probe.audio.get(panel.track))
                .map(|track| {
                    if track.title.is_empty() {
                        format!("{} {}", t("Faixa de áudio"), track.audio_index + 1)
                    } else {
                        track.title.clone()
                    }
                })
                .unwrap_or_else(|| t("Nenhuma faixa de áudio").to_string());
            let track_count = panel.probe.as_ref().map(|p| p.audio.len()).unwrap_or(0);
            let percent = (self.voice_clarity_amount * 100.0).round() as i32;
            let mut body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().text_color(rgb(MUTED)).child(panel.name.clone()))
                .child(div().text_color(rgb(MUTED)).child(
                    t("Gera um arquivo novo ao lado, com a faixa de voz processada em FLAC. Vídeo e demais faixas são copiados sem reencodar e o original fica intacto.").to_string(),
                ));
            if track_count > 1 {
                body = body.child(
                    action(
                        "clarity-track",
                        format!("{}: {}", t("Faixa de voz"), track_label),
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(panel) = &mut this.clarity_target {
                            if panel.job.is_none() {
                                if let Some(probe) = &panel.probe {
                                    if !probe.audio.is_empty() {
                                        panel.track = (panel.track + 1) % probe.audio.len();
                                    }
                                }
                            }
                        }
                        cx.notify();
                    })),
                );
            } else {
                body = body.child(div().child(format!("{}: {}", t("Faixa de voz"), track_label)));
            }
            body = body
                .child(
                    action(
                        "clarity-lib-model",
                        format!("{}: {}", t("Modelo"), self.clarity_model_label()),
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let running = this
                            .clarity_target
                            .as_ref()
                            .map(|p| p.job.is_some())
                            .unwrap_or(false);
                        if !running {
                            this.voice_clarity_model = (this.voice_clarity_model + 1) % 2;
                            this.persist();
                        }
                        cx.notify();
                    })),
                )
                .child(
                    action(
                        "clarity-lib-amount",
                        format!("{}: {}%", t("Intensidade da clareza"), percent),
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let running = this
                            .clarity_target
                            .as_ref()
                            .map(|p| p.job.is_some())
                            .unwrap_or(false);
                        if !running {
                            this.voice_clarity_amount = if this.voice_clarity_amount >= 0.99 {
                                0.2
                            } else {
                                (this.voice_clarity_amount + 0.2).min(1.0)
                            };
                            this.persist();
                        }
                        cx.notify();
                    })),
                )
                .child(
                    action(
                        "clarity-lib-two",
                        format!(
                            "{}: {}",
                            t("Duas passadas, isolamento mais forte"),
                            t(if self.library_clarity_two_pass {
                                "Ligado"
                            } else {
                                "Desligado"
                            })
                        ),
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let running = this
                            .clarity_target
                            .as_ref()
                            .map(|p| p.job.is_some())
                            .unwrap_or(false);
                        if !running {
                            this.library_clarity_two_pass = !this.library_clarity_two_pass;
                            this.persist();
                        }
                        cx.notify();
                    })),
                );
            if running {
                body = body
                    .child(div().text_color(rgb(MUTED)).child(format!(
                        "{} {}%",
                        stage,
                        (progress * 100.0).round() as i32
                    )))
                    .child(
                        div().w(px(440.)).h(px(8.)).rounded_md().bg(rgb(BAR)).child(
                            div()
                                .w(px((440.0 * progress.clamp(0.0, 1.0)).max(4.0)))
                                .h(px(8.))
                                .rounded_md()
                                .bg(rgb(AMBER)),
                        ),
                    )
                    .child(
                        action("clarity-lib-cancel", t("Cancelar").to_string(), false).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(panel) = &this.clarity_target {
                                    if let Some(job) = &panel.job {
                                        job.cancel.store(true, Ordering::Relaxed);
                                    }
                                }
                                cx.notify();
                            }),
                        ),
                    );
            } else {
                if !panel.error.is_empty() {
                    body = body.child(div().text_color(rgb(0xf87171)).child(panel.error.clone()));
                }
                if !panel.result.is_empty() {
                    body = body.child(div().text_color(rgb(0x4ade80)).child(panel.result.clone()));
                }
                let label = if panel.error.is_empty() {
                    t("Aplicar clareza de voz").to_string()
                } else {
                    t("Tentar de novo").to_string()
                };
                body = body.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            action("clarity-lib-apply", label, true).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.guard("library-clarity", |a| a.start_library_clarity());
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            action("clarity-lib-close", t("Fechar").to_string(), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.clarity_target = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            }
            out.push(self.overlay_panel(t("Aplicar clareza de voz").to_string(), body, cx));
        }

        if let Some(panel) = &self.split_target {
            let running = panel.job.is_some();
            let (progress, stage) = match &panel.job {
                Some(job) => (
                    job.progress.lock().map(|p| *p).unwrap_or(0.0),
                    job.stage.lock().map(|s| s.clone()).unwrap_or_default(),
                ),
                None => (0.0, String::new()),
            };
            let mut body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().text_color(rgb(MUTED)).child(panel.name.clone()))
                .child(div().text_color(rgb(MUTED)).child(
                    t("Um arquivo por faixa escolhida, nomeado com a gravação e o nome da faixa, sem sobrescrever. O original fica intacto.").to_string(),
                ));
            if let Some(probe) = &panel.probe {
                for (i, track) in probe.audio.iter().enumerate() {
                    let chosen = panel.selected.get(i).copied().unwrap_or(false);
                    let title = if track.title.is_empty() {
                        format!("{} {}", t("Faixa de áudio"), track.audio_index + 1)
                    } else {
                        track.title.clone()
                    };
                    body = body.child(
                        action(
                            "split-track",
                            format!("{} {}", if chosen { "☑" } else { "☐" }, title),
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(panel) = &mut this.split_target {
                                if panel.job.is_none() {
                                    if let Some(slot) = panel.selected.get_mut(i) {
                                        *slot = !*slot;
                                    }
                                }
                            }
                            cx.notify();
                        })),
                    );
                }
            }
            body = body
                .child(
                    action(
                        "split-format",
                        format!(
                            "{}: {}",
                            t("Formato"),
                            if panel.format == 1 { "WAV" } else { "FLAC" }
                        ),
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(panel) = &mut this.split_target {
                            if panel.job.is_none() {
                                panel.format = (panel.format + 1) % 2;
                                this.split_format = panel.format;
                            }
                        }
                        this.persist();
                        cx.notify();
                    })),
                )
                .child(
                    action(
                        "split-folder",
                        format!("{}: {}", t("Pasta de saída"), panel.out_dir),
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let running = this
                            .split_target
                            .as_ref()
                            .map(|p| p.job.is_some())
                            .unwrap_or(false);
                        if !running {
                            this.choose_split_folder();
                        }
                        cx.notify();
                    })),
                );
            if running {
                body = body
                    .child(div().text_color(rgb(MUTED)).child(format!(
                        "{} {}%",
                        stage,
                        (progress * 100.0).round() as i32
                    )))
                    .child(
                        div().w(px(440.)).h(px(8.)).rounded_md().bg(rgb(BAR)).child(
                            div()
                                .w(px((440.0 * progress.clamp(0.0, 1.0)).max(4.0)))
                                .h(px(8.))
                                .rounded_md()
                                .bg(rgb(AMBER)),
                        ),
                    )
                    .child(
                        action("split-cancel", t("Cancelar").to_string(), false).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(panel) = &this.split_target {
                                    if let Some(job) = &panel.job {
                                        job.cancel.store(true, Ordering::Relaxed);
                                    }
                                }
                                cx.notify();
                            }),
                        ),
                    );
            } else {
                if !panel.error.is_empty() {
                    body = body.child(div().text_color(rgb(0xf87171)).child(panel.error.clone()));
                }
                if !panel.result.is_empty() {
                    body = body.child(div().text_color(rgb(0x4ade80)).child(panel.result.clone()));
                }
                let label = if panel.error.is_empty() {
                    t("Separar faixas de áudio").to_string()
                } else {
                    t("Tentar de novo").to_string()
                };
                body = body.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(action("split-apply", label, true).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.guard("split-tracks", |a| a.start_split_tracks());
                                cx.notify();
                            },
                        )))
                        .child(
                            action("split-close", t("Fechar").to_string(), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.split_target = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            }
            out.push(self.overlay_panel(t("Separar faixas de áudio").to_string(), body, cx));
        }
        if let Some((path, text, error)) = &self.name_prompt {
            let _ = path;
            let body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .id("name-field")
                        .occlude()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(AMBER))
                        .bg(rgb(BAR))
                        .cursor(CursorStyle::IBeam)
                        .on_click(cx.listener(|this, _, window, cx| {
                            let len = this.name_prompt.as_ref().map(|r| r.1.len()).unwrap_or(0);
                            this.focus_text(3, len, false, window);
                            cx.notify();
                        }))
                        .child(self.text_field_view(text, self.text_focus == 3)),
                )
                .child(div().text_color(rgb(MUTED)).child(".mkv"))
                .when(!error.is_empty(), |d| {
                    d.child(div().text_color(rgb(0xf87171)).child(error.clone()))
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            action("name-save", t("Salvar com este nome").to_string(), true)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_name_prompt();
                                    cx.notify();
                                })),
                        )
                        .child(
                            action("name-keep", t("Manter nome automático").to_string(), false)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.name_prompt = None;
                                    this.text_focus = 0;
                                    cx.notify();
                                })),
                        ),
                );
            out.push(self.overlay_panel(t("Nome da gravação").to_string(), body, cx));
        }
        // Exportar pronto para postar: MP4 com corte de
        // silêncio e vertical, original intacto.
        if let Some(name) = self.export_target.clone() {
            let exporting = self.export_job.is_some();
            let body = div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().text_color(rgb(MUTED)).child(name.clone()))
                .child(div().text_color(rgb(MUTED)).child(
                    t("MP4 pronto para postar, com corte de silêncio e vertical quando escolhido. O original fica intacto.").to_string(),
                ))
                .child(self.toggle_row(
                    "export-cut",
                    t("Cortar silêncio"),
                    self.export_cut_silence,
                    cx,
                    |a| a.export_cut_silence = !a.export_cut_silence,
                ))
                .child(self.toggle_row(
                    "export-vertical",
                    t("Vertical 9:16"),
                    self.export_vertical,
                    cx,
                    |a| a.export_vertical = !a.export_vertical,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            action(
                                "export-run",
                                if exporting {
                                    format!("{}…", t("Exportando"))
                                } else {
                                    t("Exportar MP4").to_string()
                                },
                                true,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.export_job.is_none() {
                                    let name = name.clone();
                                    this.guard("export", |a| a.start_export(&name));
                                }
                                cx.notify();
                            })),
                        ),
                );
            out.push(self.overlay_panel(t("Exportar para postar").to_string(), body, cx));
        }
        out
    }

    fn library_screen(&self, cx: &mut Context<Self>) -> Div {
        let header = |label: &str| {
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(11.))
                .text_color(rgb(MUTED))
                .child(label.to_uppercase())
        };
        let query = self.library_search.to_lowercase();
        let mut screen = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(0x171412))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(19.))
                            .font_weight(FontWeight::BOLD)
                            .child(t("Biblioteca").to_string()),
                    )
                    .child(
                        div()
                            .id("lib-search")
                            .occlude()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(if self.text_focus == 1 {
                                AMBER
                            } else {
                                0x4a443e
                            }))
                            .bg(rgb(BAR))
                            .min_w(px(220.))
                            .cursor(CursorStyle::IBeam)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let len = this.library_search.len();
                                this.focus_text(1, len, false, window);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(format!("{}: ", t("Buscar pelo nome")))
                                    .child(self.text_field_view(
                                        &self.library_search.clone(),
                                        self.text_focus == 1,
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("lib-sort")
                            .occlude()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(0x4a443e))
                            .bg(rgb(BAR))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.library_newest = !this.library_newest;
                                this.refresh_library();
                                cx.notify();
                            }))
                            .child(format!(
                                "{}: {}",
                                t("Ordenar por data"),
                                t(if self.library_newest {
                                    "mais recente primeiro"
                                } else {
                                    "mais antigo primeiro"
                                })
                            )),
                    )
                    .child(
                        div()
                            .text_color(rgb(MUTED))
                            .text_size(px(11.))
                            .child(t("Clique duplo abre no player padrão").to_string()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(header(t("Arquivo")))
                    .child(header(t("Data")))
                    .child(header(t("Duração")))
                    .child(header(t("Faixas")))
                    .child(header(t("Tamanho")))
                    .child(div().w(px(660.)).flex_none()),
            );
        let mut shown = 0usize;
        for (i, item) in self.library.iter().enumerate() {
            if !query.is_empty() && !item.name.to_lowercase().contains(&query) {
                continue;
            }
            shown += 1;
            let name = item.name.clone();
            let name_open = item.name.clone();
            let name_folder = item.name.clone();
            let name_rename = item.name.clone();
            let name_delete = item.name.clone();
            let name_details = item.name.clone();
            let name_clarity = item.name.clone();
            let name_split = item.name.clone();
            let name_export = item.name.clone();
            let selected = self.library_selected.as_deref() == Some(item.name.as_str());
            let btn = |id: &'static str, label: &str| {
                div()
                    .id((id, i))
                    .occlude()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(0x4a443e))
                    .bg(rgb(BAR))
                    .hover(|st| st.bg(rgb(0x3a342f)))
                    .child(label.to_string())
            };
            screen = screen.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .when(selected, |d| d.bg(rgb(0x2a2113)))
                    .child(
                        div()
                            .id(("lib-row", i))
                            .occlude()
                            .flex_1()
                            .min_w(px(180.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                                this.library_selected = Some(name.clone());
                                if event.click_count() >= 2 {
                                    this.open_library_file(&name);
                                }
                                cx.notify();
                            }))
                            .child(item.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(rgb(MUTED))
                            .child(item.date.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(rgb(MUTED))
                            .child(item.duration.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(rgb(MUTED))
                            .child(item.tracks.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(rgb(MUTED))
                            .child(item.size.clone()),
                    )
                    .child(
                        div()
                            .w(px(660.))
                            .flex_none()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .child(btn("lib-open", t("Abrir")).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.open_library_file(&name_open);
                                    cx.notify();
                                },
                            )))
                            .child(
                                btn("lib-folder", t("Mostrar na pasta")).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        show_in_folder(&this.library_path(&name_folder));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(btn("lib-rename", t("Renomear")).on_click(cx.listener(
                                move |this, _, window, cx| {
                                    let stem = name_rename.trim_end_matches(".mkv").to_string();
                                    let len = stem.len();
                                    this.rename_target =
                                        Some((name_rename.clone(), stem, String::new()));
                                    this.focus_text(2, len, true, window);
                                    cx.notify();
                                },
                            )))
                            .child(btn("lib-details", t("Detalhes")).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.details_target = Some(name_details.clone());
                                    cx.notify();
                                },
                            )))
                            .child(btn("lib-clarity", t("Clareza")).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.guard("open-library-clarity", |a| {
                                        a.open_library_clarity(&name_clarity)
                                    });
                                    cx.notify();
                                },
                            )))
                            .child(btn("lib-split", t("Faixas")).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.guard("open-split-tracks", |a| {
                                        a.open_split_tracks(&name_split)
                                    });
                                    cx.notify();
                                },
                            )))
                            .child(btn("lib-export", t("Exportar para postar")).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.export_target = Some(name_export.clone());
                                    cx.notify();
                                }),
                            ))
                            .child(btn("lib-delete", t("Excluir")).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.delete_target = Some(name_delete.clone());
                                    cx.notify();
                                },
                            ))),
                    ),
            );
        }
        if shown == 0 {
            screen = screen.child(
                div()
                    .text_color(rgb(MUTED))
                    .child(t("Nenhuma gravação encontrada").to_string()),
            );
        }
        screen
    }

    fn audio_settings(&self, cx: &mut Context<Self>) -> Div {
        let mut content = div().flex().flex_col().child(
            div()
                .py_2()
                .font_weight(FontWeight::BOLD)
                .child(t("Dispositivos de captura conectados").to_string()),
        );
        if !self.audio_devices.iter().any(|d| d.active) {
            content = content.child(
                div()
                    .py_2()
                    .text_color(rgb(MUTED))
                    .child(t("Nenhum dispositivo de áudio conectado").to_string()),
            );
        }
        for (i, device) in self.audio_devices.iter().filter(|d| d.active).enumerate() {
            let name = device.name.clone();
            let name_voice = device.name.clone();
            let is_tank = self
                .tank_capture
                .as_ref()
                .map(|c| c.device_name() == device.name)
                .unwrap_or(false)
                || self.selected_tank_device.as_deref() == Some(device.name.as_str());
            let is_voice = self
                .mic_capture
                .as_ref()
                .map(|c| c.device_name() == device.name)
                .unwrap_or(false)
                || self.selected_voice_device.as_deref() == Some(device.name.as_str());
            content = content.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(0x2e2a26))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .flex()
                            .flex_col()
                            .child(div().child(device.name.clone()))
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(11.))
                                    .child(device.state_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(("use-tank", i))
                            .occlude()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(if is_tank { AMBER } else { 0x4a443e }))
                            .bg(rgb(if is_tank { 0x2a2113 } else { BAR }))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_tank_device = Some(name.clone());
                                this.tank_capture = None;
                                this.tank_error = None;
                                this.scan_in_flight = false;
                                this.spawn_scan(true, false, false);
                                cx.notify();
                            }))
                            .child(t("Definir como entrada de guitarra").to_string()),
                    )
                    .child(
                        div()
                            .id(("use-voice", i))
                            .occlude()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(if is_voice { AMBER } else { 0x4a443e }))
                            .bg(rgb(if is_voice { 0x2a2113 } else { BAR }))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_voice_device = Some(name_voice.clone());
                                this.mic_capture = None;
                                this.voice_error = None;
                                this.scan_in_flight = false;
                                this.spawn_scan(false, true, false);
                                cx.notify();
                            }))
                            .child(t("Definir como entrada de voz").to_string()),
                    ),
            );
        }
        if self.tank_connected() {
            content = content
                .child(
                    div()
                        .py_2()
                        .text_color(rgb(0x4ade80))
                        .child(self.tank_diagnostic()),
                )
                .when_some(
                    self.tank_capture
                        .as_ref()
                        .and_then(|c| c.fallback_reason().map(|r| r.to_string())),
                    |d, reason| d.child(div().py_2().text_color(rgb(0xfbbf24)).child(reason)),
                )
                .child(self.toggle_row(
                    "set-tank-exclusive",
                    t("Tank-G em modo exclusivo WASAPI"),
                    self.tank_exclusive,
                    cx,
                    |a| {
                        a.tank_exclusive = !a.tank_exclusive;
                        a.tank_capture = None;
                        a.scan_in_flight = false;
                        a.spawn_scan(true, false, false);
                    },
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_4()
                        .py_2()
                        .border_b_1()
                        .border_color(rgb(0x2e2a26))
                        .child(div().w(px(200.)).flex_none().text_color(rgb(MUTED)).child(t("Taxa do Tank-G").to_string()))
                        .child(div().child("44,1 kHz, 24 bits")),
                )
                .child(self.choice_row(
                    "set-tank-gain",
                    t("Ganho do Tank-G"),
                    format!("{} dB", self.tank_gain_db),
                    cx,
                    |a| {
                        a.tank_gain_db = if a.tank_gain_db >= 12 {
                            -12
                        } else {
                            a.tank_gain_db + 3
                        };
                        a.apply_gains();
                    },
                ))
                .child(self.choice_row(
                    "set-tank-pitch",
                    t("Compensação de afinação do Tank-G"),
                    self.pitch_label(),
                    cx,
                    |a| {
                        a.tank_pitch_semitones = if a.tank_pitch_semitones >= 2.0 {
                            -2.0
                        } else {
                            toma_core::clamp_pitch_semitones(a.tank_pitch_semitones + 0.5)
                        };
                        a.apply_gains();
                    },
                ))
                .child(self.choice_row(
                    "set-tank-pitch-cents",
                    t("Ajuste fino da compensação"),
                    format!("{:+} cents", self.tank_pitch_cents),
                    cx,
                    |a| {
                        a.tank_pitch_cents = if a.tank_pitch_cents >= 50 {
                            -50
                        } else {
                            toma_core::clamp_pitch_cents(a.tank_pitch_cents + 5)
                        };
                        a.apply_gains();
                    },
                ))
                .child(div().py_2().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    format!(
                        "{} {} {}",
                        t("Desloca o conjunto inteiro só na mistura e no retorno, a faixa separada do Tank-G continua fiel. Guitarra afinada meio tom abaixo, para ouvir no tom padrão, pede +1 semitom acima do tocado. Não corrige corda individual nem entonação."),
                        t("O retorno atrasa cerca de"),
                        format!(
                            "{} ms {}",
                            toma_core::pitch_latency_ms(44_100),
                            t("a mais com a compensação ligada; na mistura o atraso é compensado.")
                        )
                    ),
                ))
                .child(self.toggle_row(
                    "set-dry",
                    t("Gravar faixa seca do Tank-G"),
                    self.record_dry_tank,
                    cx,
                    |a| a.record_dry_tank = !a.record_dry_tank,
                ))
                .child(self.toggle_row(
                    "set-loopback",
                    t("Loopback do Tank-G"),
                    self.tank_loopback,
                    cx,
                    |a| a.tank_loopback = !a.tank_loopback,
                ))
                .child(
                    div()
                        .py_2()
                        .text_color(rgb(MUTED))
                        .text_size(px(11.))
                        .child(t("O loopback é estado do pedal e continua ao religar. Este interruptor é só preferência de gravação, quem muda o pedal é o Tonka.").to_string()),
                )
                .child(div().py_2().text_color(rgb(0xfbbf24)).text_size(px(11.)).child(
                    t("Para menos chiado: ganho do Toma em 0 dB, volume de entrada do Windows perto de 100 por cento e nível do pedal ou da guitarra até o pico ficar entre -12 e -6 dB. Subir ganho no app sobe o chiado junto.").to_string(),
                ))
                ;
        }
        if self.voice_connected() {
            content = content
                .when_some(
                    self.mic_capture
                        .as_ref()
                        .and_then(|c| c.fallback_reason().map(|r| r.to_string())),
                    |d, reason| d.child(div().py_2().text_color(rgb(0xfbbf24)).child(reason)),
                )
                .child(self.toggle_row(
                    "set-mic-exclusive",
                    t("Modo exclusivo do microfone"),
                    self.mic_exclusive,
                    cx,
                    |a| {
                        a.mic_exclusive = !a.mic_exclusive;
                        a.mic_capture = None;
                        a.scan_in_flight = false;
                        a.spawn_scan(false, true, false);
                    },
                ))
                .child(div().py_2().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    t("Desligado por padrão. Ligado, só o Toma usa o microfone: Discord, navegador e outros apps ficam sem microfone enquanto ele estiver aberto. Se o Windows recusar o exclusivo, a voz cai para o modo compartilhado e o motivo aparece aqui.").to_string(),
                ))
                .child(self.choice_row(
                    "set-mic-gain",
                    t("Ganho do microfone"),
                    format!("{} dB", self.mic_gain_db),
                    cx,
                    |a| {
                        a.mic_gain_db = if a.mic_gain_db >= 12 {
                            -12
                        } else {
                            a.mic_gain_db + 3
                        };
                        a.apply_gains();
                    },
                ))
                .child(self.toggle_row(
                    "set-raw-voice",
                    t("Gravar também a voz crua do AM8"),
                    self.record_raw_voice,
                    cx,
                    |a| a.record_raw_voice = !a.record_raw_voice,
                ))
                .child(self.toggle_row(
                    "set-voice-clarity",
                    t("Clareza de voz com isolamento por IA"),
                    self.voice_clarity,
                    cx,
                    |a| {
                        a.voice_clarity = !a.voice_clarity;
                        a.apply_gains();
                    },
                ))
                .child(self.choice_row(
                    "set-voice-clarity-amount",
                    t("Intensidade da clareza"),
                    format!("{}%", (self.voice_clarity_amount * 100.0).round() as i32),
                    cx,
                    |a| {
                        a.voice_clarity_amount = if a.voice_clarity_amount >= 0.99 {
                            0.4
                        } else {
                            (a.voice_clarity_amount + 0.2).min(1.0)
                        };
                        a.apply_gains();
                    },
                ))
                .child(self.choice_row(
                    "set-voice-clarity-model",
                    t("Modelo da clareza"),
                    self.clarity_model_label().to_string(),
                    cx,
                    |a| {
                        a.voice_clarity_model = (a.voice_clarity_model + 1) % 2;
                        a.apply_gains();
                    },
                ))
                .child(div().py_2().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    t("Os dois modelos são o mesmo algoritmo RNNoise, com pesos e implementação diferentes: a porta Rust e o código C original do FiltroVoz. Compare na sua voz e fique com o que isolar melhor.").to_string(),
                ))
                .child(div().py_2().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    t("Isola a voz do ruído do quarto na mistura e no retorno, com presença e compressor leve. A faixa crua continua intacta e o Tank-G nunca passa por aqui. O retorno da voz atrasa de 10 a 20 ms a mais com a clareza ligada.").to_string(),
                ))
                .when(self.clarity_paused_by_broadcast(), |d| {
                    d.child(div().py_2().text_color(rgb(0xfbbf24)).text_size(px(11.)).child(
                        t("A voz está vindo do NVIDIA Broadcast, que já processa e isola. A clareza fica pausada para não empilhar dois isolamentos na mesma voz.").to_string(),
                    ))
                })
                .child(self.toggle_row(
                    "set-mix-cleanup",
                    t("Limpeza leve só na voz da mistura"),
                    self.mix_cleanup,
                    cx,
                    |a| a.mix_cleanup = !a.mix_cleanup,
                ))
                .child(div().py_2().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    t("Desligada por padrão e só na voz da mistura, nunca no Tank-G. Com a clareza ligada ela não empilha.").to_string(),
                ));
        }
        if self.broadcast_connected() {
            content = content.child(self.toggle_row(
                "set-broadcast-voice",
                t("Voz pelo NVIDIA Broadcast"),
                self.broadcast_voice,
                cx,
                |a| a.broadcast_voice = !a.broadcast_voice,
            ));
        }
        // Retorno, sincronizado com o mixer.
        content = content
            .child(
                div()
                    .py_2()
                    .font_weight(FontWeight::BOLD)
                    .child(t("Retorno, só escuta").to_string()),
            )
            .child(self.toggle_row(
                "set-monitor-tank",
                t("Retorno do Tank-G"),
                self.monitor_tank,
                cx,
                |a| {
                    a.monitor_tank = !a.monitor_tank;
                    a.apply_monitor_explicit();
                },
            ))
            .child(self.toggle_row(
                "set-monitor-voice",
                t("Retorno da voz"),
                self.monitor_voice,
                cx,
                |a| {
                    a.monitor_voice = !a.monitor_voice;
                    a.apply_monitor_explicit();
                },
            ))
            .child(self.choice_row(
                "set-monitor-volume",
                t("Volume do retorno"),
                format!("{}%", (self.monitor_volume * 100.0).round() as i32),
                cx,
                |a| {
                    a.monitor_volume = if a.monitor_volume >= 1.0 {
                        0.1
                    } else {
                        toma_core::clamp_monitor_volume(a.monitor_volume + 0.1)
                    };
                    a.apply_monitor();
                },
            ))
            .child(
                div()
                    .py_2()
                    .text_color(rgb(MUTED))
                    .child(t("Dispositivos de saída conectados").to_string()),
            );
        if !self.render_devices.iter().any(|d| d.active) {
            content = content.child(
                div()
                    .py_2()
                    .text_color(rgb(MUTED))
                    .child(t("Nenhuma saída conectada, vale a padrão do Windows").to_string()),
            );
        }
        for (i, device) in self.render_devices.iter().filter(|d| d.active).enumerate() {
            let name = device.name.clone();
            let chosen = self.selected_output_device.as_deref() == Some(device.name.as_str());
            content = content.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(0x2e2a26))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.))
                            .flex()
                            .flex_col()
                            .child(div().child(device.name.clone()))
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .text_size(px(11.))
                                    .child(device.state_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(("use-output", i))
                            .occlude()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(if chosen { AMBER } else { 0x4a443e }))
                            .bg(rgb(if chosen { 0x2a2113 } else { BAR }))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.guard("use-output", |a| {
                                    a.selected_output_device = Some(name.clone());
                                    a.apply_monitor_explicit();
                                    a.persist();
                                });
                                cx.notify();
                            }))
                            .child(t("Definir como saída do retorno").to_string()),
                    ),
            );
        }
        content = content
            .child(div().py_2().text_color(rgb(MUTED)).child(self.monitor_diagnostic()))
            .child(div().py_2().text_color(rgb(0xfbbf24)).child(
                t("Retorno pelo PC tem atraso. Caixa perto do microfone pode microfonar. Fone direto no Tank-G é o retorno sem atraso.").to_string()))
            .when_some(self.monitor_error.clone(), |d, e| {
                d.child(div().py_2().text_color(rgb(0xf87171)).child(e))
            });
        if let Some(error) = &self.voice_error {
            content = content.child(
                div()
                    .py_2()
                    .text_color(rgb(0xf87171))
                    .child(format!("{}: {error}", t("Erro de captura da voz"))),
            );
        }
        content = content
            .child(
                div()
                    .py_2()
                    .font_weight(FontWeight::BOLD)
                    .child(t("Calibração guiada de ganho").to_string()),
            )
            .child(div().text_color(rgb(MUTED)).child(
                t("Toque o trecho mais forte por alguns segundos. O Toma mede o pico e diz quanto ajustar para a zona alvo entre -12 e -6 dB.").to_string(),
            ))
            .child(
                div()
                    .id("measure-calibration")
                    .occlude()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(AMBER))
                    .bg(rgb(0x2a2113))
                    .text_color(rgb(0xfbbf24))
                    .hover(|st| st.bg(rgb(0x3a2a13)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.guard("calibration", |a| a.measure_calibration());
                        cx.notify();
                    }))
                    .child(t("Medir pico agora").to_string()),
            )
            .when(!self.calibration_result.is_empty(), |d| {
                d.child(
                    div()
                        .py_2()
                        .text_color(rgb(0x4ade80))
                        .child(self.calibration_result.clone()),
                )
            })
            .child(self.choice_row(
                "set-countdown",
                t("Contagem regressiva"),
                if self.countdown_secs == 0 {
                    t("Sem contagem").to_string()
                } else {
                    format!("{} s", self.countdown_secs)
                },
                cx,
                |a| {
                    a.countdown_secs = match a.countdown_secs {
                        0 => 3,
                        3 => 5,
                        5 => 10,
                        _ => 0,
                    }
                },
            ))
            .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                t("segundos antes de gravar, só no retorno, nunca gravado nas faixas").to_string(),
            ))
            .child(self.choice_row(
                "set-metronome-bpm",
                t("Metrônomo"),
                format!("{} BPM", self.metronome_bpm),
                cx,
                |a| {
                    a.metronome_bpm = if a.metronome_bpm >= 180 {
                        60
                    } else {
                        a.metronome_bpm + 10
                    };
                    if a.metronome_on {
                        a.set_metronome(true);
                    }
                },
            ))
            .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                t("Só no retorno, nunca gravado nas faixas. Ligue o retorno para ouvir o clique.").to_string(),
            ));
        content
    }

    fn language_update_settings(&self, cx: &mut Context<Self>) -> Div {
        let phase = self.update.phase();
        let mut content = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                self.choice_row(
                    "set-lang",
                    t("Idioma"),
                    match i18n::lang() {
                        i18n::Lang::Pt => "Português",
                        i18n::Lang::En => "English",
                        i18n::Lang::Es => "Español",
                    }
                    .to_string(),
                    cx,
                    |a| {
                        i18n::set_lang(i18n::next_lang());
                        a.tray_rebuild = true;
                    },
                ),
            )
            .child(self.toggle_row(
                "set-auto-update",
                t("Atualização automática"),
                self.auto_update,
                cx,
                |a| {
                    a.auto_update = !a.auto_update;
                    if a.auto_update && !update::instalado_pela_loja() {
                        log_line("atualização automática ligada: conferindo agora");
                        update::start(Arc::clone(&a.update));
                    }
                },
            ))
            .child(div().py_2().text_color(rgb(MUTED)).text_size(px(11.)).child(
                if update::instalado_pela_loja() {
                    t("Instalação da Microsoft Store: a atualização continua pela Loja, sem baixar instalador do GitHub.").to_string()
                } else {
                    t("Ligada, confere ao abrir e baixa sozinha a versão nova, com progresso aqui e na barra de estado. Instala ao fechar ou com um toque, nunca no meio de uma gravação: gravando, espera parar ou fechar e avisa. Desligada, fica a verificação manual abaixo.").to_string()
                },
            ))
            .child(
                div()
                    .py_2()
                    .font_weight(FontWeight::BOLD)
                    .child(t("Verificar atualização").to_string()),
            );
        content = match &phase {
            update::UpdatePhase::Idle => content.child(
                div()
                    .id("update-check")
                    .occlude()
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(AMBER))
                    .text_color(rgb(0x1c1005))
                    .font_weight(FontWeight::BOLD)
                    .hover(|st| st.bg(rgb(0xfbbf24)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        update::start(Arc::clone(&this.update));
                        cx.notify();
                    }))
                    .child(t("Verificar atualização").to_string()),
            ),
            update::UpdatePhase::Checking => content.child(
                div()
                    .text_color(rgb(MUTED))
                    .child(t("Verificando atualização").to_string()),
            ),
            update::UpdatePhase::UpToDate => content
                .child(
                    div()
                        .text_color(rgb(0x4ade80))
                        .child(t("Você já está na versão mais nova.").to_string()),
                )
                .child(
                    div()
                        .id("update-check-again")
                        .occlude()
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(0x4a443e))
                        .bg(rgb(BAR))
                        .hover(|st| st.bg(rgb(0x3a342f)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            update::start(Arc::clone(&this.update));
                            cx.notify();
                        }))
                        .child(t("Verificar atualização").to_string()),
                ),
            update::UpdatePhase::Downloading { tag, percent } => content
                .child(div().child(format!("{} {tag}: {percent}%", t("Baixando atualização"))))
                .child(
                    div()
                        .w_full()
                        .h(px(10.))
                        .rounded_full()
                        .bg(rgb(0x0c0a09))
                        .child(
                            div()
                                .h_full()
                                .w(px(4.2 * (*percent).min(100) as f32))
                                .rounded_full()
                                .bg(rgb(AMBER)),
                        ),
                ),
            update::UpdatePhase::Ready { tag, path } => {
                let path = path.clone();
                content
                    .child(div().text_color(rgb(0x4ade80)).child(format!(
                        "{} {tag}",
                        t("Versão nova disponível")
                    )))
                    .child(div().text_color(rgb(MUTED)).child(
                        if self.recorder.state == RecorderState::Recording {
                            t("Atualização baixada e conferida. Espera a gravação parar para instalar, nunca no meio da gravação.").to_string()
                        } else if self.auto_update {
                            t("Atualização baixada e conferida. Instala ao fechar o Toma ou agora com um toque, no mesmo escopo da instalação atual.").to_string()
                        } else {
                            t("Atualização baixada e conferida. Abra o instalador para concluir, no mesmo escopo da instalação atual.").to_string()
                        },
                    ))
                    .child(
                        div().id("update-open").occlude().px_4().py_2().rounded_md()
                            .cursor_pointer().bg(rgb(AMBER)).text_color(rgb(0x1c1005))
                            .font_weight(FontWeight::BOLD).hover(|st| st.bg(rgb(0xfbbf24)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(e) = update::open_installer(
                                    &path,
                                    update::installed_scope(),
                                ) {
                                    this.error_banner = Some(e);
                                }
                                cx.notify();
                            }))
                            .child(
                                if self.auto_update {
                                    t("Instalar agora").to_string()
                                } else {
                                    t("Abrir instalador baixado").to_string()
                                },
                            ),
                    )
            }
            update::UpdatePhase::StoreOpened => content
                .child(
                    div()
                        .text_color(rgb(0x4ade80))
                        .child(t("Instalado pela Microsoft Store: a atualização é pela loja, sem baixar instalador do GitHub. Abri a Microsoft Store para você atualizar por lá.").to_string()),
                )
                .child(
                    div()
                        .id("update-store-again")
                        .occlude()
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(0x4a443e))
                        .bg(rgb(BAR))
                        .hover(|st| st.bg(rgb(0x3a342f)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            update::start(Arc::clone(&this.update));
                            cx.notify();
                        }))
                        .child(t("Abrir a Microsoft Store").to_string()),
                ),
            update::UpdatePhase::Failed { message } => content
                .child(
                    div()
                        .text_color(rgb(0xf87171))
                        .child(format!("{}: {message}", t("A atualização falhou"))),
                )
                .child(
                    div()
                        .id("update-retry")
                        .occlude()
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgb(AMBER))
                        .text_color(rgb(0x1c1005))
                        .font_weight(FontWeight::BOLD)
                        .hover(|st| st.bg(rgb(0xfbbf24)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            update::start(Arc::clone(&this.update));
                            cx.notify();
                        }))
                        .child(t("Tentar de novo").to_string()),
                ),
        };
        content
            .child(div().py_2().text_color(rgb(MUTED)).child(if update::instalado_pela_loja() {
                format!(
                    "{} {}, {}",
                    t("Versão"),
                    toma_core::VERSION,
                    t("instalação da Microsoft Store")
                )
            } else {
                format!("{} {}", t("Versão"), toma_core::VERSION)
            }))
            .child(div().py_2().text_color(rgb(MUTED)).text_size(px(11.)).child(
                t("Clareza de voz RNNoise: porta Rust nnnoiseless e código C original do FiltroVoz, licença BSD-3-Clause.").to_string(),
            ))
            .child(div().mt_4().py_2().font_weight(FontWeight::BOLD).child(
                t("Apoie o Toma no Ko-fi").to_string(),
            ))
            .child(div().text_color(rgb(MUTED)).child(
                t("O Toma é gratuito, sem conta e sem telemetria. Se ele ajuda nas suas gravações, um café mantém o projeto andando.").to_string(),
            ))
            .child(
                div().id("kofi").occlude().px_4().py_2().rounded_md()
                    .cursor_pointer().bg(rgb(AMBER)).text_color(rgb(0x1c1005))
                    .font_weight(FontWeight::BOLD).hover(|st| st.bg(rgb(0xfbbf24)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !windows::abrir_no_sistema("https://ko-fi.com/harleynascimento") {
                            this.error_banner =
                                Some("https://ko-fi.com/harleynascimento".to_string());
                        }
                        cx.notify();
                    }))
                    .child(t("Apoie o Toma no Ko-fi").to_string()),
            )
    }

    fn settings_screen(&self, cx: &mut Context<Self>) -> Div {
        let categories = [
            t("Vídeo"),
            t("Áudio"),
            t("Arquivo"),
            t("Atalhos"),
            t("Idioma e atualização"),
        ];
        let mut cats = div()
            .w(px(190.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL));
        for (i, name) in categories.iter().enumerate() {
            let active = self.settings_category == i;
            cats = cats.child(
                div()
                    .id(("cat", i))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(rgb(AMBER))
                            .text_color(rgb(0x1c1005))
                            .font_weight(FontWeight::BOLD)
                    })
                    .when(!active, |d| {
                        d.text_color(rgb(MUTED))
                            .hover(|s| s.bg(rgb(0x2c2723)).text_color(rgb(TEXT)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings_category = i;
                        cx.notify();
                    }))
                    .child(name.to_string()),
            );
        }
        let namings = [t("Data e hora automáticas"), "toma_001, toma_002"];
        let shortcuts = ["Ctrl+R", "F9", "Ctrl+Shift+R"];
        let encoder_state = self.encoder_ok.lock().map(|v| *v).unwrap_or([None; 8]);
        let encoder_testing = encoder_state.iter().any(|v| v.is_none());
        let encoder_available: Vec<&str> = record::ENCODERS
            .iter()
            .enumerate()
            .filter(|(i, info)| info.hardware && encoder_state[*i] == Some(true))
            .map(|(_, info)| info.label)
            .collect();
        let content: Div = match self.settings_category {
            0 => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .py_2()
                        .font_weight(FontWeight::BOLD)
                        .child(t("Câmeras conectadas").to_string()),
                )
                .children(self.camera_rows(cx, false))
                .child(
                    div().id("set-pair-phone").occlude().px_3().py_2().rounded_md().cursor_pointer()
                        .border_1().border_color(rgb(AMBER)).bg(rgb(0x2a2113))
                        .text_color(rgb(0xfbbf24))
                        .hover(|st| st.bg(rgb(0x3a2a13)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.guard("pair_phone", |a| a.open_direct_pairing());
                            cx.notify();
                        }))
                        .child(t("Parear celular").to_string()),
                )
                .when(self.direct_receiver.is_some(), |d| {
                    d.child(
                        div().id("set-stop-direct").occlude().px_3().py_2().rounded_md().cursor_pointer()
                            .border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                            .hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.guard("stop_direct", |a| a.stop_direct());
                                cx.notify();
                            }))
                            .child(t("Desligar câmera direta").to_string()),
                    )
                })
                .child(div().text_color(rgb(MUTED)).child(
                    t("O celular precisa do app companheiro do Toma instalado, na mesma rede Wi-Fi deste computador.").to_string(),
                ))
                .child(self.toggle_row(
                    "set-keep-pairing",
                    t("Manter pareamento com o celular"),
                    self.direct_keep_pairing,
                    cx,
                    |a| {
                        let keep = !a.direct_keep_pairing;
                        a.set_direct_keep_pairing(keep);
                    },
                ))
                .when(self.direct_keep_pairing, |d| {
                    d.child(
                        div()
                            .text_color(rgb(0xe8a33d))
                            .text_size(px(11.))
                            .child(t("Quem tiver o código guardado e estiver na mesma rede pode conectar a câmera ao Toma. Desligue ou esqueça o aparelho para girar o código.").to_string()),
                    )
                    .when_some(self.direct_saved_name.clone(), |d, name| {
                        d.child(
                            div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                                format!("{}: {name}", t("Aparelho guardado")),
                            ),
                        )
                    })
                })
                .when(
                    self.direct_saved_code.is_some() || self.direct_receiver.is_some(),
                    |d| {
                        d.child(
                            div().id("set-forget-device").occlude().px_3().py_2().rounded_md().cursor_pointer()
                                .border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                                .hover(|st| st.bg(rgb(0x3a342f)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.guard("forget_device", |a| a.forget_direct_device());
                                    cx.notify();
                                }))
                                .child(t("Esquecer aparelho").to_string()),
                        )
                    },
                )
                .child(self.toggle_row(
                    "set-camera-enabled",
                    t("Câmera"),
                    self.camera_enabled,
                    cx,
                    |a| {
                        let next = !a.camera_enabled;
                        a.set_camera_enabled(next);
                    },
                ))
                .child(self.toggle_row(
                    "set-camera-on-launch",
                    t("Iniciar com a câmera ligada"),
                    self.camera_on_launch,
                    cx,
                    |a| a.camera_on_launch = !a.camera_on_launch,
                ))
                .child(div().text_color(rgb(MUTED)).child(
                    t("Desligada ao abrir por padrão, para não chamar o celular. Ligar aqui ou na prévia abre a captura na hora.").to_string(),
                ))
                .child(self.choice_row(
                    "set-encoder",
                    t("Codificador"),
                    self.encoder_label(),
                    cx,
                    |a| a.cycle_encoder(),
                ))
                .child(div().text_color(rgb(if encoder_testing {
                    MUTED
                } else if encoder_available.is_empty() {
                    0xfbbf24
                } else {
                    0x4ade80
                })).child(if encoder_testing {
                    t("Testando os codificadores por hardware neste computador").to_string()
                } else if encoder_available.is_empty() {
                    t("Nenhum codificador por hardware respondeu neste computador. A gravação usa x264 ou x265 por programa.").to_string()
                } else {
                    format!(
                        "{} {}",
                        t("Codificadores por hardware disponíveis:"),
                        encoder_available.join(", ")
                    )
                }))
                .child(self.choice_row(
                    "set-quality",
                    t("Qualidade"),
                    self.quality_label(),
                    cx,
                    |a| a.cycle_quality(),
                ))
                .child(div().text_color(rgb(MUTED)).child(
                    t("Qualidade vale para a próxima gravação, sem ampliar além do que a câmera entrega.").to_string(),
                ))
                .child(self.choice_row(
                    "set-guides",
                    t("Guias de enquadramento"),
                    [t("Sem guias"), t("Terços"), t("Área segura e centro")][self.guides.min(2)]
                        .to_string(),
                    cx,
                    |a| {
                        a.guides = (a.guides + 1) % 3;
                        a.preview_shared
                            .guides
                            .store(a.guides as u32, Ordering::Relaxed);
                    },
                ))
                .child(self.toggle_row(
                    "set-mirror",
                    t("Espelho só na prévia"),
                    self.mirror_preview,
                    cx,
                    |a| {
                        a.mirror_preview = !a.mirror_preview;
                        a.preview_shared
                            .mirror
                            .store(a.mirror_preview, Ordering::Relaxed);
                    },
                ))
                .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    t("Só na prévia, nunca gravado.").to_string(),
                ))
                .child(self.toggle_row(
                    "set-broadcast-cam",
                    t("Fundo virtual e enquadramento pelo Broadcast"),
                    self.broadcast_camera,
                    cx,
                    |a| {
                        if !a.broadcast_camera {
                            match a
                                .cameras
                                .iter()
                                .find(|c| c.to_lowercase().contains("broadcast"))
                                .cloned()
                            {
                                Some(name) => {
                                    a.broadcast_camera = true;
                                    a.camera_enabled = true;
                                    a.choose_camera(name);
                                }
                                None => {
                                    a.error_banner =
                                        Some(t("Nenhuma câmera conectada").to_string());
                                }
                            }
                        } else {
                            a.broadcast_camera = false;
                        }
                    },
                ))
                .child(div().py_2().font_weight(FontWeight::BOLD).child(t("Diagnóstico de vídeo").to_string()))
                .child(div().text_color(rgb(MUTED)).child(self.video_diagnostic()))
                .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    t("Se a câmera entregar menos que a taxa escolhida, os quadros repetidos aparecem aqui e no log, sem fingir taxa maior.").to_string(),
                )),
            1 => self.audio_settings(cx),
            2 => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().py_2().font_weight(FontWeight::BOLD).child(t("Pasta das gravações").to_string()))
                .child(
                    div()
                        .id("folder-edit")
                        .occlude()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(if self.text_focus == 4 { AMBER } else { 0x4a443e }))
                        .bg(rgb(BAR))
                        .cursor(CursorStyle::IBeam)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.folder_edit.is_empty() {
                                this.folder_edit = this.folder_path.clone();
                            }
                            let len = this.folder_edit.len();
                            this.focus_text(4, len, false, window);
                            cx.notify();
                        }))
                        .child(self.text_field_view(
                            &if self.folder_edit.is_empty() {
                                self.folder_path.clone()
                            } else {
                                self.folder_edit.clone()
                            },
                            self.text_focus == 4,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div().id("folder-choose").occlude().px_3().py_1().rounded_md()
                                .cursor_pointer().bg(rgb(AMBER)).text_color(rgb(0x1c1005))
                                .font_weight(FontWeight::BOLD)
                                .hover(|st| st.bg(rgb(0xfbbf24)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.guard("choose_folder", |a| a.choose_folder());
                                    cx.notify();
                                }))
                                .child(t("Escolher pasta").to_string()),
                        )
                        .child(
                            div().id("folder-save").occlude().px_3().py_1().rounded_md()
                                .cursor_pointer().border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                                .hover(|st| st.bg(rgb(0x3a342f)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.apply_folder_edit();
                                    this.text_focus = 0;
                                    cx.notify();
                                }))
                                .child(t("Salvar").to_string()),
                        )
                        .child(
                            div().id("folder-open").occlude().px_3().py_1().rounded_md()
                                .cursor_pointer().border_1().border_color(rgb(0x4a443e)).bg(rgb(BAR))
                                .hover(|st| st.bg(rgb(0x3a342f)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_recordings_folder();
                                    cx.notify();
                                }))
                                .child(t("Abrir pasta").to_string()),
                        ),
                )
                .child(self.choice_row(
                    "set-naming",
                    t("Nome do arquivo"),
                    namings[self.file_naming].to_string(),
                    cx,
                    |a| a.file_naming = (a.file_naming + 1) % 2,
                ))
                .child(self.toggle_row(
                    "set-ask-name",
                    t("Perguntar o nome ao parar a gravação"),
                    self.ask_name,
                    cx,
                    |a| a.ask_name = !a.ask_name,
                ))
                .child(self.toggle_row(
                    "set-save-settings",
                    t("Salvar configurações"),
                    self.save_settings,
                    cx,
                    |a| {
                        a.save_settings = !a.save_settings;
                        a.persist();
                    },
                ))
                .child(self.choice_row(
                    "set-restore-defaults",
                    t("Restaurar padrões"),
                    t("Restaurar padrões").to_string(),
                    cx,
                    |a| a.restore_defaults(),
                ))
                .child(
                    div()
                        .py_2()
                        .font_weight(FontWeight::BOLD)
                        .child(t("Cópia de segurança conferida").to_string()),
                )
                .child(div().text_color(rgb(MUTED)).child(
                    t("Copia as gravações para outra pasta e confere cada arquivo com SHA-256. Nada é apagado da origem.").to_string(),
                ))
                .child(
                    div()
                        .id("make-backup")
                        .occlude()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgb(AMBER))
                        .bg(rgb(0x2a2113))
                        .text_color(rgb(0xfbbf24))
                        .hover(|st| st.bg(rgb(0x3a2a13)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.guard("backup", |a| a.choose_backup_folder());
                            cx.notify();
                        }))
                        .child(t("Fazer cópia conferida").to_string()),
                )
                .when(!self.backup_status.is_empty(), |d| {
                    d.child(
                        div()
                            .py_2()
                            .text_color(rgb(MUTED))
                            .child(self.backup_status.clone()),
                    )
                })
                .child(
                    div()
                        .py_2()
                        .text_color(rgb(MUTED))
                        .child(t("Arquivo MKV com faixas separadas sem perda.").to_string()),
                ),
            3 => div()
                .flex()
                .flex_col()
                .child(self.choice_row(
                    "set-shortcut",
                    t("Gravar e parar"),
                    shortcuts[self.shortcut_record].to_string(),
                    cx,
                    |a| a.shortcut_record = (a.shortcut_record + 1) % 3,
                ))
                .child(self.toggle_row(
                    "set-fullscreen-launch",
                    t("Tela cheia ao abrir"),
                    self.fullscreen_on_launch,
                    cx,
                    |a| a.fullscreen_on_launch = !a.fullscreen_on_launch,
                ))
                .child(self.toggle_row(
                    "set-tray",
                    t("Fechar para a bandeja"),
                    self.close_to_tray,
                    cx,
                    |a| a.close_to_tray = !a.close_to_tray,
                ))
                .child(self.toggle_row(
                    "set-autostart",
                    t("Abrir com o Windows"),
                    self.launch_with_windows,
                    cx,
                    |a| {
                        let wanted = !a.launch_with_windows;
                        match windows::definir_autostart_com_opcoes(
                            wanted,
                            a.start_minimized_autostart,
                        ) {
                            Ok(()) => a.launch_with_windows = wanted,
                            Err(e) if e.starts_with(windows::ERRO_AUTOSTART_LOJA) => {
                                a.error_banner = Some(
                                    t("Na Microsoft Store, o início com o Windows é controlado pela tarefa de início do pacote. Abra as configurações de inicialização do Windows para ligar ou desligar.")
                                        .to_string(),
                                )
                            }
                            Err(e) => a.error_banner = Some(e),
                        }
                    },
                ))
                .child(self.toggle_row(
                    "set-start-minimized",
                    t("Iniciar minimizado só quando abrir com o Windows"),
                    self.start_minimized_autostart,
                    cx,
                    |a| {
                        a.start_minimized_autostart = !a.start_minimized_autostart;
                        if a.launch_with_windows {
                            if let Err(e) = windows::definir_autostart_com_opcoes(
                                true,
                                a.start_minimized_autostart,
                            ) {
                                a.error_banner = Some(e);
                            }
                        }
                    },
                ))
                .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(
                    t("Abrir pelo atalho continua abrindo normal. Minimizado vale só para o início automático.").to_string(),
                ))
                .when(windows::autostart_empacotado(), |d| {
                    d.child(div().text_color(rgb(0xe8a33d)).text_size(px(11.)).child(
                        t("Na Microsoft Store, o início com o Windows é controlado pela tarefa de início do pacote. Abra as configurações de inicialização do Windows para ligar ou desligar.").to_string(),
                    ))
                })
                .child(
                    div()
                        .py_2()
                        .font_weight(FontWeight::BOLD)
                        .child(t("Atalho global e pedal").to_string()),
                )
                .child(div().text_color(rgb(MUTED)).child(
                    t("Tecla global que grava e para mesmo com o Toma em segundo plano. Pedal que manda tecla usa a mesma tecla.").to_string(),
                ))
                .child(self.toggle_row(
                    "set-global-hotkey",
                    t("Atalho global e pedal"),
                    self.global_hotkey_on,
                    cx,
                    |a| {
                        a.global_hotkey_on = !a.global_hotkey_on;
                        a.apply_global_hotkey();
                    },
                ))
                .child(self.choice_row(
                    "set-global-key",
                    t("Tecla global"),
                    self.global_hotkey.clone(),
                    cx,
                    |a| {
                        let keys = ["F6", "F7", "F8", "F9", "F10", "F11", "F12"];
                        let pos = keys
                            .iter()
                            .position(|k| *k == a.global_hotkey)
                            .unwrap_or(2);
                        a.global_hotkey = keys[(pos + 1) % keys.len()].to_string();
                        if a.global_hotkey_on {
                            a.apply_global_hotkey();
                        }
                    },
                )),
            _ => self.language_update_settings(cx),
        };
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(0x171412))
            .child(
                div()
                    .text_size(px(19.))
                    .font_weight(FontWeight::BOLD)
                    .child(t("Ajustes").to_string()),
            )
            .child(
                div()
                    .flex()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .overflow_hidden()
                    .child(cats)
                    .child(
                        div()
                            .id("settings-scroll")
                            .flex_1()
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .px_4()
                            .bg(rgb(0x1e1a17))
                            .child(content),
                    ),
            )
    }
}

impl Render for Toma {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Foco inicial e ao abrir painel de texto: sem
        // elemento focado o GPUI não entrega tecla a
        // ninguém, e era isso que matava o renomear.
        if window.focused(cx).is_none() {
            window.focus(&self.focus_handle);
        }
        if self.fullscreen_pending {
            self.fullscreen_pending = false;
            if !window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        }
        // Fechar para a bandeja só quando a escolha está ligada:
        // esconde sem moldura e o ícone ou a segunda abertura
        // traz de volta, processo vivo. Desligado, fechar fecha
        // de verdade. Registrado uma vez só, e os dois
        // caminhos vão para o log: sumir sem linha no log é o
        // defeito que estamos caçando.
        if !self.should_close_registered {
            self.should_close_registered = true;
            let entity = cx.entity().downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                entity
                    .update(cx, |this, _| {
                        if this.close_to_tray && !this.quit_requested {
                            // Bandeja não é desculpa para o
                            // celular seguir capturando: fechar
                            // a janela desliga a câmera dele.
                            if this.recorder.state != RecorderState::Recording {
                                this.set_camera_enabled(false);
                            }
                            windows::esconder_janela();
                            log_line(
                                "fechar pedido: janela escondida na bandeja, processo continua vivo",
                            );
                            false
                        } else {
                            this.shutdown_direct();
                            this.install_update_if_ready("fechando o Toma");
                            marcar_motivo_saida(if this.quit_requested {
                                "fechar a janela depois de sair pedido"
                            } else {
                                "fechamento normal pela janela, fechar para a bandeja desligado"
                            });
                            true
                        }
                    })
                    .unwrap_or_else(|_| {
                        marcar_motivo_saida(
                            "fechar a janela com a entidade já encerrada, fechamento liberado",
                        );
                        true
                    })
            });
        }
        let screen = match self.tab {
            Tab::Record => self.record_screen(cx).into_any_element(),
            Tab::Tuner => self.tuner_screen(cx),
            Tab::Library => self.library_screen(cx).into_any_element(),
            Tab::Settings => self.settings_screen(cx).into_any_element(),
        };
        div()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .id("root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                if key == "escape" {
                    this.direct_pairing_open = false;
                    if this.tab == Tab::Tuner {
                        this.switch_tab(Tab::Record);
                    }
                    this.open_menu = None;
                    this.about_open = false;
                    this.rename_target = None;
                    this.delete_target = None;
                    this.details_target = None;
                    this.export_target = None;
                    this.name_prompt = None;
                    this.text_focus = 0;
                    this.text_anchor = None;
                    cx.notify();
                    return;
                }
                if this.text_focus == 0 {
                    let modifiers = event.keystroke.modifiers;
                    let wanted = match this.shortcut_record {
                        1 => key == "f9",
                        2 => key == "r" && modifiers.control && modifiers.shift,
                        _ => key == "r" && modifiers.control && !modifiers.shift,
                    };
                    if wanted {
                        this.request_record();
                        cx.notify();
                    }
                    if key == "m" && this.recorder.state == RecorderState::Recording {
                        this.add_marker();
                        cx.notify();
                    }
                    return;
                }
                // Edição de verdade no campo ativo: cursor,
                // seleção com Shift, Ctrl+A/C/X/V, setas,
                // Home/End, Delete e Backspace. Enter confirma.
                let modifiers = event.keystroke.modifiers;
                let mut cursor = this.text_cursor;
                let mut anchor = this.text_anchor;
                let mut confirm = false;
                let mut copied: Option<String> = None;
                let paste = if modifiers.control && key == "v" {
                    cx.read_from_clipboard()
                        .and_then(|item| item.text())
                        .map(|text| {
                            text.chars()
                                .filter(|c| !c.is_control())
                                .collect::<String>()
                        })
                } else {
                    None
                };
                {
                    let target: Option<&mut String> = match this.text_focus {
                        1 => Some(&mut this.library_search),
                        2 => this.rename_target.as_mut().map(|r| &mut r.1),
                        3 => this.name_prompt.as_mut().map(|r| &mut r.1),
                        4 => Some(&mut this.folder_edit),
                        _ => None,
                    };
                    if let Some(text) = target {
                        cursor = cursor.min(text.len());
                        while cursor > 0 && !text.is_char_boundary(cursor) {
                            cursor -= 1;
                        }
                        let selection = anchor
                            .filter(|a| *a != cursor)
                            .map(|a| (a.min(cursor).min(text.len()), a.max(cursor).min(text.len())));
                        let delete_selection = |text: &mut String,
                                                cursor: &mut usize,
                                                anchor: &mut Option<usize>|
                         -> bool {
                            if let Some(a) = *anchor {
                                if a != *cursor {
                                    let start = a.min(*cursor).min(text.len());
                                    let end = a.max(*cursor).min(text.len());
                                    text.replace_range(start..end, "");
                                    *cursor = start;
                                    *anchor = None;
                                    return true;
                                }
                            }
                            false
                        };
                        if key == "enter" {
                            confirm = true;
                        } else if modifiers.control && key == "a" {
                            anchor = Some(0);
                            cursor = text.len();
                        } else if modifiers.control && (key == "c" || key == "x") {
                            if let Some((start, end)) = selection {
                                copied = Some(text[start..end].to_string());
                                if key == "x" {
                                    delete_selection(text, &mut cursor, &mut anchor);
                                }
                            }
                        } else if let Some(pasted) = paste {
                            if !pasted.is_empty() {
                                delete_selection(text, &mut cursor, &mut anchor);
                                text.insert_str(cursor, &pasted);
                                cursor += pasted.len();
                                anchor = None;
                            }
                        } else if key == "backspace" {
                            if !delete_selection(text, &mut cursor, &mut anchor) && cursor > 0 {
                                let prev = text[..cursor]
                                    .char_indices()
                                    .next_back()
                                    .map(|(i, _)| i)
                                    .unwrap_or(0);
                                text.replace_range(prev..cursor, "");
                                cursor = prev;
                            }
                        } else if key == "delete" {
                            if !delete_selection(text, &mut cursor, &mut anchor)
                                && cursor < text.len()
                            {
                                let next = text[cursor..]
                                    .char_indices()
                                    .nth(1)
                                    .map(|(i, _)| cursor + i)
                                    .unwrap_or(text.len());
                                text.replace_range(cursor..next, "");
                            }
                        } else if key == "left" || key == "right" || key == "home" || key == "end" {
                            if modifiers.shift && anchor.is_none() {
                                anchor = Some(cursor);
                            }
                            cursor = match key {
                                "home" => 0,
                                "end" => text.len(),
                                "left" => {
                                    if !modifiers.shift {
                                        if let Some((start, _)) = selection {
                                            anchor = None;
                                            start
                                        } else {
                                            text[..cursor]
                                                .char_indices()
                                                .next_back()
                                                .map(|(i, _)| i)
                                                .unwrap_or(0)
                                        }
                                    } else {
                                        text[..cursor]
                                            .char_indices()
                                            .next_back()
                                            .map(|(i, _)| i)
                                            .unwrap_or(0)
                                    }
                                }
                                _ => {
                                    if !modifiers.shift {
                                        if let Some((_, end)) = selection {
                                            anchor = None;
                                            end
                                        } else {
                                            text[cursor..]
                                                .char_indices()
                                                .nth(1)
                                                .map(|(i, _)| cursor + i)
                                                .unwrap_or(text.len())
                                        }
                                    } else {
                                        text[cursor..]
                                            .char_indices()
                                            .nth(1)
                                            .map(|(i, _)| cursor + i)
                                            .unwrap_or(text.len())
                                    }
                                }
                            };
                            if !modifiers.shift {
                                anchor = None;
                            }
                        } else if !modifiers.control && !modifiers.alt {
                            if let Some(ch) = &event.keystroke.key_char {
                                if ch.chars().all(|c| !c.is_control()) {
                                    delete_selection(text, &mut cursor, &mut anchor);
                                    text.insert_str(cursor, ch);
                                    cursor += ch.len();
                                    anchor = None;
                                }
                            }
                        }
                    }
                }
                this.text_cursor = cursor;
                this.text_anchor = anchor;
                if let Some(copied) = copied {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied));
                }
                if confirm {
                    if this.text_focus == 2 { this.rename_library_file(); }
                    else if this.text_focus == 3 { this.confirm_name_prompt(); }
                    else if this.text_focus == 4 { this.apply_folder_edit(); this.text_focus = 0; }
                    else { this.text_focus = 0; }
                }
                cx.notify();
            }))
            // Menu superior.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_3()
                    .py_1()
                    .bg(rgb(BAR))
                    .border_b_1()
                    .border_color(rgb(0x0c0a09))
                    .child(div().font_weight(FontWeight::BOLD).text_size(px(15.)).mr_3().child("Toma."))
                    .child(self.menu_button("menu-file", t("Arquivo"), 0, cx))
                    .child(self.menu_button("menu-rec", t("Gravação"), 1, cx))
                    .child(self.menu_button("menu-sources", t("Fontes"), 2, cx))
                    .child(self.menu_button("menu-view", t("Exibir"), 3, cx))
                    .child(self.menu_button("menu-help", t("Ajuda"), 4, cx)),
            )
            // Barra de ferramentas com abas.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(rgb(0x201c19))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(self.tab_button("tab-record", t("Gravar"), Tab::Record, cx))
                    .child(self.tab_button("tab-tuner", t("Afinador"), Tab::Tuner, cx))
                    .child(self.tab_button("tab-library", t("Biblioteca"), Tab::Library, cx))
                    .child(self.tab_button("tab-settings", t("Ajustes"), Tab::Settings, cx))
                    .child(div().flex_1())
                    .child(div().text_color(rgb(MUTED)).child(["Ctrl+R", "F9", "Ctrl+Shift+R"][self.shortcut_record.min(2)]))
                    .child(
                        div()
                            .id("fullscreen")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(0x4a443e))
                            .bg(rgb(0x2c2723))
                            .hover(|s| s.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|_, _, window, _| {
                                window.toggle_fullscreen();
                            }))
                            .child(t("Tela cheia").to_string()),
                    )
                    .child(
                        div()
                            .id("open-folder")
                            .occlude()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgb(0x4a443e))
                            .bg(rgb(0x2c2723))
                            .hover(|s| s.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_recordings_folder();
                                cx.notify();
                            }))
                            .child(t("Abrir pasta").to_string()),
                    ),
            )
            .child(screen)
            .when_some(self.error_banner.clone(), |d, message| {
                d.child(
                    div().flex().items_center().gap_3().px_3().py_2()
                        .bg(rgb(0x450a0a)).border_t_1().border_color(rgb(RED))
                        .child(div().flex_1().min_w(px(0.)).child(message))
                        .child(div().id("error-close").occlude().px_2().py_1().rounded_md().cursor_pointer()
                            .hover(|st| st.bg(rgb(0x7f1d1d)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.error_banner = None;
                                cx.notify();
                            }))
                            .child("✕")),
                )
            })
            // Barra de estado honesta sobre a fase.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_3()
                    .py_1()
                    .bg(rgb(BAR))
                    .border_t_1()
                    .border_color(rgb(0x0c0a09))
                    .text_size(px(12.))
                    .child(div().text_color(rgb(0xfbbf24)).font_weight(FontWeight::BOLD).child(t("Pronto").to_string()))
                    .child(div().flex_1().min_w(px(0.)).child(
                        if !self.status.is_empty()
                            && (!self.devices_loaded
                                || self
                                    .status_until
                                    .map(|until| Instant::now() < until)
                                    .unwrap_or(false))
                        {
                            self.status.clone()
                        } else {
                            self.audio_status()
                        },
                    ))
                    .child(div().child(if self.camera_enabled {
                        format!(
                            "{} {:.1} fps",
                            t("câmera"),
                            PreviewShared::fps(&self.preview_shared.camera_fps_milli)
                        )
                    } else {
                        t("câmera desligada").to_string()
                    }))
                    .child(div().child("Tank-G 44,1 kHz, 24 bits"))
                    .child(div().child("MKV")),
            )
            .children(self.menu_dropdown(cx))
            .children(self.overlays(cx))
            // Painel sobreposto com X visível, padrão da família.
            .when(self.about_open, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(gpui::rgba(0x000000aa))
                        .child(
                            div()
                                .w(px(460.))
                                .flex()
                                .flex_col()
                                .gap_3()
                                .p_4()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(0x44403c))
                                .bg(rgb(0x211d1a))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .child(div().flex_1().font_weight(FontWeight::BOLD).text_size(px(16.)).child(t("Sobre o Toma").to_string()))
                                        .child(
                                            div()
                                                .id("about-close")
                                                .px_2()
                                                .py_1()
                                                .rounded_md()
                                                .cursor_pointer()
                                                .hover(|s| s.bg(rgb(0x44403c)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.about_open = false;
                                                    cx.notify();
                                                }))
                                                .child("✕"),
                                        ),
                                )
                                .child(div().child(t("Gravador focado, sem conta e sem telemetria. O Tank-G grava nativo em 44,1 kHz e 24 bits, sem reamostragem, para o USB soar o mais próximo possível da saída analógica.").to_string()))
                                .child(div().text_color(rgb(MUTED)).child(t("Arquivo MKV com faixas separadas sem perda.").to_string()))
                                .child(div().text_color(rgb(MUTED)).child(format!("{} {}", t("Versão"), toma_core::VERSION)))
                                .child(div().text_color(rgb(MUTED)).text_size(px(11.)).child(t("Clareza de voz RNNoise: porta Rust nnnoiseless e código C original do FiltroVoz, licença BSD-3-Clause.").to_string())),
                        ),
                )
            })
    }
}

fn main() {
    install_panic_hook();
    windows::instalar_log_de_sinal();
    log_line(&format!("Toma abriu, versão {}", toma_core::VERSION));
    windows::preparar_gpui_windows();
    if !windows::instancia_unica() {
        // Segunda abertura: a primeira instância fica com a
        // janela e recebe o sinal para trazer para frente.
        // Esta encerra com o motivo no log, nunca calada.
        marcar_motivo_saida("segunda instância, a primeira fica com a janela");
        log_line(&format!("Toma encerrou: {}", motivo_saida()));
        return;
    }
    let resultado = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Application::new().run(|cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Toma".into()),
                        ..Default::default()
                    }),
                    // Janela livre: maximizar e tela cheia liberados,
                    // exceção decidida em 2026-12-24. Sem tamanho
                    // máximo, só mínimo para nada cortar.
                    is_resizable: true,
                    window_min_size: Some(size(px(980.), px(620.))),
                    ..Default::default()
                },
                |_, cx| cx.new(Toma::new),
            )
            .expect("abrir a janela do Toma");
            // Minimizado só vale na abertura pelo início
            // automático com a opção ligada: atalho, menu
            // Iniciar e segunda abertura abrem normal.
            if windows::abertura_por_autostart() && windows::abertura_minimizada() {
                windows::esconder_janela();
                log_line("abertura pelo início automático minimizada para a bandeja");
            }
            // Janela destruída encerra de verdade: captura,
            // retorno e ffmpeg encerram com o processo. Esconder
            // para a bandeja não passa por aqui, a janela não é
            // destruída, só some.
            cx.on_window_closed(|cx| {
                marcar_motivo_saida("janela principal destruída, encerrando o Toma");
                // Janela morta com processo vivo foi o crash de
                // 2026-12-31: encerramento travado deixava o Toma
                // sem janela na bandeja. Prazo curto e saída
                // forçada registrada, nunca zumbi.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(3));
                    log_line("encerramento travou depois da janela destruída, saída forçada");
                    std::process::exit(0);
                });
                cx.quit();
            })
            .detach();
            cx.activate(true);
        })
    }));
    if resultado.is_err() {
        marcar_motivo_saida("pânico no laço principal, ver a linha de pânico acima");
    }
    log_line(&format!("Toma encerrou: {}", motivo_saida()));
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn manter_pareamento_ida_e_volta_na_config() {
        let mut cfg = Config::default();
        cfg.direct_keep_pairing = true;
        cfg.direct_pairing_code = Some("234567".to_string());
        cfg.direct_pairing_name = Some("Galaxy S25+".to_string());
        cfg.direct_camera = true;
        let text = config_to_text(&cfg);
        assert!(text.contains("direct_keep_pairing=1\n"));
        let loaded = parse_config(&text);
        assert!(loaded.direct_keep_pairing);
        assert_eq!(loaded.direct_pairing_code.as_deref(), Some("234567"));
        assert_eq!(loaded.direct_pairing_name.as_deref(), Some("Galaxy S25+"));
        assert!(loaded.direct_camera);
    }

    #[test]
    fn desligado_apaga_codigo_e_nome_guardados() {
        // Config antiga ou editada à mão com código guardado
        // e o interruptor desligado: leitura apaga e a
        // gravação seguinte não escreve o código de volta.
        let loaded = parse_config(
            "direct_keep_pairing=0\ndirect_pairing_code=234567\ndirect_pairing_name=Galaxy S25+\n",
        );
        assert!(!loaded.direct_keep_pairing);
        assert_eq!(loaded.direct_pairing_code, None);
        assert_eq!(loaded.direct_pairing_name, None);
        let text = config_to_text(&loaded);
        assert!(text.contains("direct_pairing_code=\n"), "{text}");
        assert!(!text.contains("234567"), "código apagado não volta: {text}");

        // Mesmo com os campos preenchidos na memória,
        // desligado grava vazio.
        let mut cfg = Config::default();
        cfg.direct_pairing_code = Some("234567".to_string());
        cfg.direct_pairing_name = Some("Galaxy S25+".to_string());
        let text = config_to_text(&cfg);
        assert!(!text.contains("234567"));
        assert!(!text.contains("Galaxy S25+"));
    }

    #[test]
    fn codigo_guardado_invalido_e_recusado() {
        for code in ["12345", "1234567", "abcdef", "23456a", ""] {
            let loaded = parse_config(&format!(
                "direct_keep_pairing=1\ndirect_pairing_code={code}\ndirect_pairing_name=Galaxy S25+\n"
            ));
            assert_eq!(loaded.direct_pairing_code, None, "código {code:?}");
            assert_eq!(
                loaded.direct_pairing_name, None,
                "nome sem código sai junto"
            );
        }
        assert!(valid_pairing_code("000000"));
        assert!(!valid_pairing_code("00000"));
        // Nome com controle é limpo e nome vazio vira nada.
        assert_eq!(
            clean_pairing_name("Galaxy\u{7} S25+").as_deref(),
            Some("Galaxy S25+")
        );
        assert_eq!(clean_pairing_name("   "), None);
    }

    #[test]
    fn compensacao_de_afinacao_ida_e_volta_na_config() {
        let mut cfg = Config::default();
        assert_eq!(cfg.tank_pitch_semitones, 0.0, "desligado em 0 por padrão");
        assert_eq!(cfg.tank_pitch_cents, 0);
        cfg.tank_pitch_semitones = 1.0;
        cfg.tank_pitch_cents = -15;
        let loaded = parse_config(&config_to_text(&cfg));
        assert_eq!(loaded.tank_pitch_semitones, 1.0);
        assert_eq!(loaded.tank_pitch_cents, -15);
        // Fora da faixa é preso no limite, nunca quebra.
        let loaded = parse_config("tank_pitch_semitones=9\ntank_pitch_cents=900\n");
        assert_eq!(loaded.tank_pitch_semitones, 2.0);
        assert_eq!(loaded.tank_pitch_cents, 50);
        let loaded = parse_config("tank_pitch_semitones=-9\ntank_pitch_cents=-900\n");
        assert_eq!(loaded.tank_pitch_semitones, -2.0);
        assert_eq!(loaded.tank_pitch_cents, -50);
    }

    #[test]
    fn atualizacao_automatica_ida_e_volta_na_config() {
        let mut cfg = Config::default();
        assert!(!cfg.auto_update, "desligada por padrão, manual como antes");
        cfg.auto_update = true;
        let loaded = parse_config(&config_to_text(&cfg));
        assert!(loaded.auto_update);
        let loaded = parse_config("auto_update=0\n");
        assert!(!loaded.auto_update);
    }

    #[test]
    fn config_antiga_sem_pareamento_guardado() {
        let loaded = parse_config("direct_camera=1\ncamera_on_launch=0\n");
        assert!(loaded.direct_camera);
        assert!(!loaded.direct_keep_pairing);
        assert_eq!(loaded.direct_pairing_code, None);
        assert_eq!(loaded.direct_pairing_name, None);
    }
}
