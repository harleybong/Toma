//! Instalador do Toma, idêntico à prévia aprovada em
//! 2026-12-24: painel lateral grafite e âmbar, boas-vindas com
//! idioma, escopo só para mim ou todos, pasta e atalhos,
//! progresso de verdade e conclusão, nos três idiomas.
//!
//! A carga completa viaja embutida e comprimida no instalador,
//! Toma.exe, ffmpeg.exe, licença, LEIA-ME e ícone, montada no
//! build a partir da pasta de carga. Sem carga embutida, usa os
//! arquivos ao lado dele. Escopo vale para pasta, atalhos,
//! desinstalador e atualização, sem duplicar instalação e sem
//! nenhum cmd.

#![cfg_attr(windows, windows_subsystem = "windows")]

use gpui::{
    div, prelude::*, px, relative, rgb, size, AnyElement, App, Application, Bounds, Context, Div,
    FontWeight, TitlebarOptions, Window, WindowBounds, WindowOptions,
};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use toma_core::InstallScope;

const BG: u32 = 0x1c1917;
const PANEL: u32 = 0x141110;
const BORDER: u32 = 0x35302b;
const TEXT: u32 = 0xe7e5e4;
const MUTED: u32 = 0xa8a29e;
const AMBER: u32 = 0xf59e0b;
const RED: u32 = 0xdc2626;

const PAYLOAD: &[(&str, &[u8])] = &[
    (
        "Toma.exe",
        include_bytes!(concat!(env!("OUT_DIR"), "/Toma.exe.gz")),
    ),
    (
        "ffmpeg.exe",
        include_bytes!(concat!(env!("OUT_DIR"), "/ffmpeg.exe.gz")),
    ),
    (
        "FFMPEG-LICENSE.txt",
        include_bytes!(concat!(env!("OUT_DIR"), "/FFMPEG-LICENSE.txt.gz")),
    ),
    (
        "NNNOISELESS-LICENSE.txt",
        include_bytes!(concat!(env!("OUT_DIR"), "/NNNOISELESS-LICENSE.txt.gz")),
    ),
    (
        "FILTROVOZ-LICENSE.txt",
        include_bytes!(concat!(env!("OUT_DIR"), "/FILTROVOZ-LICENSE.txt.gz")),
    ),
    (
        "LEIA-ME.txt",
        include_bytes!(concat!(env!("OUT_DIR"), "/LEIA-ME.txt.gz")),
    ),
    (
        "toma-icone.png",
        include_bytes!(concat!(env!("OUT_DIR"), "/toma-icone.png.gz")),
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Pt,
    En,
    Es,
}

fn system_lang() -> Lang {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        let lang_id = unsafe { GetUserDefaultUILanguage() } & 0x3ff;
        return match lang_id {
            0x16 => Lang::Pt,
            0x0a => Lang::Es,
            _ => Lang::En,
        };
    }
    #[cfg(not(windows))]
    Lang::Pt
}

/// (português, inglês, espanhol), chave é o português.
const TEXTS: &[(&str, &str, &str)] = &[
    ("Bem-vindo", "Welcome", "Bienvenido"),
    ("Para quem instalar?", "Install for whom?", "¿Para quién instalar?"),
    ("Onde instalar?", "Where to install?", "¿Dónde instalar?"),
    ("Instalar", "Install", "Instalar"),
    ("Concluir", "Finish", "Finalizar"),
    ("Gravador de vídeo e áudio, Tank-G em faixas separadas.", "Video and audio recorder, Tank-G on separate tracks.", "Grabador de vídeo y audio, Tank-G en pistas separadas."),
    ("Bem-vindo ao Toma", "Welcome to Toma", "Bienvenido a Toma"),
    ("Atualizar o Toma", "Update Toma", "Actualizar Toma"),
    ("Vídeo do S25+, Tank-G nativo em 44,1 kHz e 24 bits e fifine AM8, cada um na sua faixa, em MKV sem perda. Sem conta, sem telemetria.", "S25+ video, native Tank-G at 44.1 kHz and 24 bits and fifine AM8, each on its own track, in lossless MKV. No account, no telemetry.", "Vídeo del S25+, Tank-G nativo en 44,1 kHz y 24 bits y fifine AM8, cada uno en su pista, en MKV sin pérdida. Sin cuenta, sin telemetría."),
    ("Idioma", "Language", "Idioma"),
    ("Continuar", "Continue", "Continuar"),
    ("Voltar", "Back", "Volver"),
    ("Só para mim", "Only for me", "Solo para mí"),
    ("Sem pedir administrador. Pasta, atalhos e desinstalador só na sua conta.", "No administrator prompt. Folder, shortcuts and uninstaller only in your account.", "Sin pedir administrador. Carpeta, accesos directos y desinstalador solo en tu cuenta."),
    ("Todos os usuários", "All users", "Todos los usuarios"),
    ("Para todas as contas do computador. O Windows pede permissão de administrador.", "For every account on this computer. Windows asks for administrator permission.", "Para todas las cuentas de la computadora. Windows pide permiso de administrador."),
    ("O escopo veio da atualização e fica como está, para não duplicar a instalação.", "The scope came from the update and stays as it is, so the install is not duplicated.", "El alcance vino de la actualización y queda como está, para no duplicar la instalación."),
    ("Atalho na área de trabalho", "Desktop shortcut", "Acceso directo en el escritorio"),
    ("Atalho no menu Iniciar, pesquisável por gravador", "Start menu shortcut, searchable as recorder", "Acceso directo en el menú Inicio, buscable como grabador"),
    ("Instalando", "Installing", "Instalando"),
    ("Toma instalado", "Toma installed", "Toma instalado"),
    ("Não instalou", "Install failed", "No se instaló"),
    ("Instalado em", "Installed in", "Instalado en"),
    ("Abrir o Toma agora", "Open Toma now", "Abrir Toma ahora"),
    ("Fechar no meio da instalação?", "Close in the middle of the install?", "¿Cerrar en medio de la instalación?"),
    ("A instalação ainda está copiando arquivos. Fechar agora pode deixar o Toma incompleto.", "The install is still copying files. Closing now can leave Toma incomplete.", "La instalación todavía está copiando archivos. Cerrar ahora puede dejar Toma incompleto."),
    ("Fechar mesmo assim", "Close anyway", "Cerrar de todos modos"),
    ("Continuar instalando", "Keep installing", "Seguir instalando"),
    ("Desinstalar o Toma?", "Uninstall Toma?", "¿Desinstalar Toma?"),
    ("Remove o programa, os atalhos e o registro de desinstalação. Suas gravações ficam onde estão.", "Removes the program, shortcuts and uninstall entry. Your recordings stay where they are.", "Elimina el programa, los accesos directos y el registro de desinstalación. Tus grabaciones quedan donde están."),
    ("Desinstalar", "Uninstall", "Desinstalar"),
    ("Cancelar", "Cancel", "Cancelar"),
    ("Desinstalando", "Uninstalling", "Desinstalando"),
    ("Toma desinstalado", "Toma uninstalled", "Toma desinstalado"),
    ("Não desinstalou", "Uninstall failed", "No se desinstaló"),
    ("Preparando", "Preparing", "Preparando"),
    ("Copiando", "Copying", "Copiando"),
    ("Criando atalhos", "Creating shortcuts", "Creando accesos directos"),
    ("Registrando o desinstalador", "Registering the uninstaller", "Registrando el desinstalador"),
    ("Removendo a instalação anterior", "Removing the previous install", "Eliminando la instalación anterior"),
    ("Removendo arquivos", "Removing files", "Eliminando archivos"),
    ("O Toma.exe não está embutido nem ao lado do instalador. Baixe o instalador completo e tente de novo.", "Toma.exe is neither embedded nor beside the installer. Download the complete installer and try again.", "Toma.exe no está incrustado ni junto al instalador. Descarga el instalador completo e inténtalo de nuevo."),
    ("Instalar o Toma", "Install Toma", "Instalar Toma"),
    ("Versão", "Version", "Versión"),
    ("O Toma está aberto", "Toma is open", "Toma está abierto"),
    ("Para trocar os arquivos sem deixar o executável antigo, o Toma precisa fechar antes. Se estiver gravando, pare a gravação primeiro.", "To replace the files without leaving the old executable, Toma must close first. If you are recording, stop the recording first.", "Para cambiar los archivos sin dejar el ejecutable anterior, Toma debe cerrarse antes. Si estás grabando, detén la grabación primero."),
    ("Fechar o Toma e continuar", "Close Toma and continue", "Cerrar Toma y continuar"),
    ("O Toma está aberto. Feche o Toma e tente de novo, nada foi alterado.", "Toma is open. Close Toma and try again, nothing was changed.", "Toma está abierto. Cierra Toma e inténtalo de nuevo, nada cambió."),
    ("Versão instalada e conferida", "Installed version verified", "Versión instalada y verificada"),
    ("O executável instalado não confere com o instalador. Feche o Toma e instale de novo.", "The installed executable does not match the installer. Close Toma and install again.", "El ejecutable instalado no coincide con el instalador. Cierra Toma e instálalo de nuevo."),
    ("Desinstalar o Toma", "Uninstall Toma", "Desinstalar Toma"),
    ("Instalação existente encontrada", "Existing install found", "Instalación existente encontrada"),
    ("Atualizar para", "Update to", "Actualizar a"),
    ("Preserva configurações, gravações e o escopo já instalado.", "Keeps settings, recordings and the installed scope.", "Conserva ajustes, grabaciones y el alcance ya instalado."),
    ("Reparar", "Repair", "Reparar"),
    ("Reinstala os arquivos da versão atual preservando configurações e gravações.", "Reinstalls the current version files keeping settings and recordings.", "Reinstala los archivos de la versión actual conservando ajustes y grabaciones."),
    ("Versão instalada", "Installed version", "Versión instalada"),
    ("versão não registrada", "unregistered version", "versión no registrada"),
    ("O Windows não deu permissão de administrador. Nada foi alterado.", "Windows did not grant administrator permission. Nothing was changed.", "Windows no dio permiso de administrador. Nada cambió."),
    ("Conferência final: executável byte a byte, registro lido de volta e marcador de instalação gravado", "Final check: executable byte for byte, registry read back and install marker written", "Verificación final: ejecutable byte a byte, registro leído de vuelta y marcador de instalación guardado"),
    ("A instalação anterior no outro escopo não saiu; desinstale ela como administrador.", "The previous install in the other scope could not be removed; uninstall it as administrator.", "La instalación anterior en el otro alcance no se pudo eliminar; desinstálala como administrador."),
];

fn tr(lang: Lang, pt: &str) -> &str {
    for (p, en, es) in TEXTS {
        if *p == pt {
            return match lang {
                Lang::Pt => p,
                Lang::En => en,
                Lang::Es => es,
            };
        }
    }
    pt
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Welcome,
    Scope,
    Folder,
    Installing,
    Done,
    Uninstall,
    Uninstalling,
    Uninstalled,
}

#[derive(Clone)]
struct Progress {
    fraction: f32,
    label: String,
    done: bool,
    error: Option<String>,
    detail: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingClose {
    Install,
    Uninstall,
}

struct Args {
    scope: Option<InstallScope>,
    update: bool,
    uninstall: bool,
    quiet: bool,
    elevated: bool,
    desktop: bool,
    start_menu: bool,
    lang: Option<Lang>,
    cleanup: Option<(PathBuf, InstallScope, Option<PathBuf>)>,
    cleanup_folder: Option<PathBuf>,
}

fn parse_args() -> Args {
    let mut args = Args {
        scope: None,
        update: false,
        uninstall: false,
        quiet: false,
        elevated: false,
        desktop: true,
        start_menu: true,
        lang: None,
        cleanup: None,
        cleanup_folder: None,
    };
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < raw.len() {
        let arg = raw[i].as_str();
        match arg {
            "--scope=user" => args.scope = Some(InstallScope::CurrentUser),
            "--scope=all" => args.scope = Some(InstallScope::AllUsers),
            "--update" => args.update = true,
            "--uninstall" => args.uninstall = true,
            "--quiet" => args.quiet = true,
            "--elevated" => args.elevated = true,
            "--desktop=0" => args.desktop = false,
            "--startmenu=0" => args.start_menu = false,
            "--lang=pt" => args.lang = Some(Lang::Pt),
            "--lang=en" => args.lang = Some(Lang::En),
            "--lang=es" => args.lang = Some(Lang::Es),
            "--cleanup-folder" => {
                if i + 1 < raw.len() {
                    args.cleanup_folder = Some(PathBuf::from(&raw[i + 1]));
                    i += 1;
                }
            }
            "--cleanup" => {
                if i + 2 < raw.len() {
                    let scope = if raw[i + 2] == "all" {
                        InstallScope::AllUsers
                    } else {
                        InstallScope::CurrentUser
                    };
                    let dest = PathBuf::from(&raw[i + 1]);
                    let backup = raw.get(i + 3).map(PathBuf::from);
                    i += if backup.is_some() { 3 } else { 2 };
                    args.cleanup = Some((dest, scope, backup));
                }
            }
            _ => {}
        }
        i += 1;
    }
    args
}

struct Installer {
    step: Step,
    lang: Lang,
    launch_now: bool,
    confirm_close: bool,
    scope: InstallScope,
    scope_locked: bool,
    update: bool,
    elevated: bool,
    desktop_shortcut: bool,
    start_menu_shortcut: bool,
    confirm_running: Option<PendingClose>,
    existing: Option<(InstallScope, String)>,
    progress: Arc<Mutex<Progress>>,
}

impl Installer {
    fn new(args: &Args, cx: &mut Context<Self>) -> Self {
        let progress = Arc::new(Mutex::new(Progress {
            fraction: 0.0,
            label: String::new(),
            done: false,
            error: None,
            detail: None,
        }));
        // Progresso de verdade, vindo da thread que copia.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let keep = this
                .update(cx, |app, cx| {
                    let snapshot = app.progress.lock().map(|p| p.clone()).ok();
                    if let Some(snapshot) = snapshot {
                        if snapshot.done && app.step == Step::Installing {
                            app.step = Step::Done;
                        }
                        if snapshot.done && app.step == Step::Uninstalling {
                            app.step = Step::Uninstalled;
                        }
                    }
                    if matches!(app.step, Step::Installing | Step::Uninstalling) {
                        cx.notify();
                    }
                    !matches!(app.step, Step::Done | Step::Uninstalled)
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
        // Clique duplo no Toma-Desinstalador.exe, sem argumento:
        // detectando instalacao existente, abre direto a tela de
        // desinstalar com a opcao visivel, nunca o instalador comum.
        let detected = detect_installed_scope();
        let existing = detected.map(|scope| (scope, installed_version(scope)));
        let uninstall_mode = args.uninstall || (exe_is_uninstaller() && detected.is_some());
        Self {
            step: if uninstall_mode {
                Step::Uninstall
            } else {
                Step::Welcome
            },
            lang: args.lang.unwrap_or_else(system_lang),
            launch_now: true,
            confirm_close: false,
            scope: detected.or(args.scope).unwrap_or(InstallScope::CurrentUser),
            scope_locked: args.scope.is_some() || detected.is_some(),
            update: args.update,
            elevated: args.elevated,
            desktop_shortcut: match detected {
                Some(scope) => shortcut_paths(scope).0.exists(),
                None => args.desktop,
            },
            start_menu_shortcut: match detected {
                Some(scope) => shortcut_paths(scope).1.exists(),
                None => args.start_menu,
            },
            confirm_running: None,
            existing,
            progress,
        }
    }

    fn t(&self, pt: &str) -> String {
        tr(self.lang, pt).to_string()
    }

    fn folder(&self) -> String {
        folder_for(self.scope)
    }

    /// Escopo de todos os usuários exige token elevado de
    /// verdade. Sem ele, relança elevado uma única vez com as
    /// mesmas escolhas; o marcador --elevated impede laço, e
    /// permissão recusada para aqui com erro claro, sem tentar
    /// escrever em Program Files ou HKLM sem elevação.
    /// Retorna true quando o chamador deve parar.
    fn ensure_elevated(&mut self, cx: &mut Context<Self>, uninstall: bool) -> bool {
        if self.scope != InstallScope::AllUsers || is_elevated() {
            return false;
        }
        if !self.elevated {
            let mut extra = vec![
                "--scope=all".to_string(),
                "--elevated".to_string(),
                format!("--lang={}", lang_code(self.lang)),
            ];
            if uninstall {
                extra.push("--uninstall".to_string());
            } else {
                if self.update {
                    extra.push("--update".to_string());
                }
                if !self.desktop_shortcut {
                    extra.push("--desktop=0".to_string());
                }
                if !self.start_menu_shortcut {
                    extra.push("--startmenu=0".to_string());
                }
            }
            if relaunch_elevated(&extra) {
                cx.quit();
                return true;
            }
        }
        if let Ok(mut slot) = self.progress.lock() {
            slot.done = true;
            slot.fraction = 1.0;
            slot.error = Some(
                tr(
                    self.lang,
                    "O Windows não deu permissão de administrador. Nada foi alterado.",
                )
                .to_string(),
            );
        }
        self.step = if uninstall {
            Step::Uninstalled
        } else {
            Step::Done
        };
        cx.notify();
        true
    }

    fn spawn_work(
        &mut self,
        name: &str,
        work: impl FnOnce(&Arc<Mutex<Progress>>) -> Result<Option<String>, String> + Send + 'static,
    ) {
        let progress = Arc::clone(&self.progress);
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let result = work(&progress);
                if let Ok(mut slot) = progress.lock() {
                    slot.done = true;
                    slot.fraction = 1.0;
                    match result {
                        Ok(detail) => slot.detail = detail,
                        Err(e) => slot.error = Some(e),
                    }
                }
            })
            .ok();
    }

    fn start_install(&mut self, cx: &mut Context<Self>) {
        // Nunca instalar por cima com o Toma aberto: o Windows
        // trava o executavel em uso e a instalacao antiga fica.
        if toma_running() {
            self.confirm_running = Some(PendingClose::Install);
            cx.notify();
            return;
        }
        if self.ensure_elevated(cx, false) {
            return;
        }
        self.step = Step::Installing;
        let (scope, desktop, start_menu, lang) = (
            self.scope,
            self.desktop_shortcut,
            self.start_menu_shortcut,
            self.lang,
        );
        self.spawn_work("toma-instalar", move |progress| {
            do_install(scope, desktop, start_menu, lang, progress).map(Some)
        });
    }

    fn start_uninstall(&mut self, cx: &mut Context<Self>) {
        if toma_running() {
            self.confirm_running = Some(PendingClose::Uninstall);
            cx.notify();
            return;
        }
        if self.ensure_elevated(cx, true) {
            return;
        }
        self.step = Step::Uninstalling;
        let (scope, lang) = (self.scope, self.lang);
        self.spawn_work("toma-desinstalar", move |progress| {
            do_uninstall(scope, lang, progress).map(|()| None)
        });
    }
}

// ---------- Trabalho de instalar e desinstalar ----------

fn folder_for(scope: InstallScope) -> String {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| "AppData/Local".into());
    let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| "Program Files".into());
    scope.default_folder(&local, &program_files)
}

/// O arquivo aberto e o desinstalador instalado, pelo nome.
fn exe_is_uninstaller() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.file_stem().map(|n| n.to_string_lossy().to_lowercase()))
        .map(|name| name.contains("desinstalador") || name.contains("uninstall"))
        .unwrap_or(false)
}

/// Escopo com instalacao existente: pasta do proprio
/// desinstalador primeiro, depois a pasta com Toma.exe.
fn detect_installed_scope() -> Option<InstallScope> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for scope in [InstallScope::CurrentUser, InstallScope::AllUsers] {
                if dir == PathBuf::from(folder_for(scope)).as_path() {
                    return Some(scope);
                }
            }
        }
    }
    for scope in [InstallScope::CurrentUser, InstallScope::AllUsers] {
        if PathBuf::from(folder_for(scope)).join("Toma.exe").exists() {
            return Some(scope);
        }
    }
    None
}

/// Versao registrada da instalacao existente, lida do registro
/// de desinstalacao. Sem registro, texto honesto na tela.
fn installed_version(scope: InstallScope) -> String {
    if let Some(out) = run_hidden(
        "reg",
        &["query", &uninstall_key(scope), "/v", "DisplayVersion"],
    ) {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if line.contains("DisplayVersion") {
                if let Some(version) = line.split_whitespace().last() {
                    if version
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_digit())
                        .unwrap_or(false)
                    {
                        return version.to_string();
                    }
                }
            }
        }
    }
    String::new()
}

/// Toma.exe rodando agora, pelo tasklist sem janela.
fn toma_running() -> bool {
    #[cfg(windows)]
    {
        if let Some(out) = run_hidden(
            "tasklist",
            &["/FI", "IMAGENAME eq Toma.exe", "/FO", "CSV", "/NH"],
        ) {
            return String::from_utf8_lossy(&out.stdout)
                .to_lowercase()
                .contains("\"toma.exe\"");
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Fecha o Toma com pedido gracioso e so depois forca, com
/// espera conferida. Retorna true se nao esta mais rodando.
fn close_toma() -> bool {
    #[cfg(windows)]
    {
        if !toma_running() {
            return true;
        }
        let _ = run_hidden("taskkill", &["/IM", "Toma.exe"]);
        for _ in 0..30 {
            if !toma_running() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = run_hidden("taskkill", &["/F", "/IM", "Toma.exe"]);
        for _ in 0..30 {
            if !toma_running() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        !toma_running()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn other_scope(scope: InstallScope) -> InstallScope {
    match scope {
        InstallScope::CurrentUser => InstallScope::AllUsers,
        InstallScope::AllUsers => InstallScope::CurrentUser,
    }
}

fn hive(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::CurrentUser => "HKCU",
        InstallScope::AllUsers => "HKLM",
    }
}

fn lang_code(lang: Lang) -> &'static str {
    match lang {
        Lang::Pt => "pt",
        Lang::En => "en",
        Lang::Es => "es",
    }
}

fn scope_name(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::CurrentUser => "user",
        InstallScope::AllUsers => "all",
    }
}

fn scope_arg(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::CurrentUser => "--scope=user",
        InstallScope::AllUsers => "--scope=all",
    }
}

fn uninstall_key(scope: InstallScope) -> String {
    format!(
        "{}\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Toma",
        hive(scope)
    )
}

fn set_progress(progress: &Arc<Mutex<Progress>>, fraction: f32, label: String) {
    if let Ok(mut slot) = progress.lock() {
        slot.fraction = fraction.clamp(0.0, 1.0);
        slot.label = label;
    }
}

fn no_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn run_hidden(program: &str, args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = std::process::Command::new(program);
    no_window(&mut cmd);
    cmd.args(args).output().ok()
}

fn reg_ok(args: &[&str]) -> bool {
    run_hidden("reg", args)
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// Elevação de verdade, lida do token do processo
/// (TokenElevation), não da associação a grupo: administrador
/// com token filtrado do UAC não está elevado.
fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetCurrentProcess() -> isize;
            fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
            fn GetTokenInformation(
                token: isize,
                class: u32,
                info: *mut u8,
                len: u32,
                returned: *mut u32,
            ) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }
        unsafe {
            let mut token: isize = 0;
            // TOKEN_QUERY = 0x0008, TokenElevation = 20.
            if OpenProcessToken(GetCurrentProcess(), 0x0008, &mut token) == 0 {
                return false;
            }
            let mut elevation: u32 = 0;
            let mut returned: u32 = 0;
            let ok = GetTokenInformation(
                token,
                20,
                &mut elevation as *mut u32 as *mut u8,
                4,
                &mut returned,
            ) != 0;
            CloseHandle(token);
            ok && elevation != 0
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn relaunch_elevated(extra: &[String]) -> bool {
    #[cfg(windows)]
    {
        extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                op: *const u16,
                file: *const u16,
                params: *const u16,
                dir: *const u16,
                show: i32,
            ) -> isize;
        }
        let wide =
            |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
        if let Ok(exe) = std::env::current_exe() {
            let op = wide("runas");
            let file = wide(&exe.display().to_string());
            let params = wide(&extra.join(" "));
            return unsafe {
                ShellExecuteW(
                    0,
                    op.as_ptr(),
                    file.as_ptr(),
                    params.as_ptr(),
                    std::ptr::null(),
                    5,
                ) > 32
            };
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = extra;
        false
    }
}

fn shortcut_paths(scope: InstallScope) -> (PathBuf, PathBuf) {
    let desktop = match scope {
        InstallScope::CurrentUser => {
            PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Desktop")
        }
        InstallScope::AllUsers => {
            PathBuf::from(std::env::var("PUBLIC").unwrap_or_default()).join("Desktop")
        }
    };
    let start_base = match scope {
        InstallScope::CurrentUser => std::env::var("APPDATA").unwrap_or_default(),
        InstallScope::AllUsers => std::env::var("ProgramData").unwrap_or_default(),
    };
    let start = PathBuf::from(start_base)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs");
    (desktop.join("Toma.lnk"), start.join("Toma.lnk"))
}

fn make_shortcut(link: &PathBuf, target: &PathBuf) -> Result<(), String> {
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("criar pasta do atalho: {e}"))?;
    }
    let esc = |path: &PathBuf| path.display().to_string().replace('\'', "''");
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.WorkingDirectory='{}';$s.Description='Toma, gravador de vídeo e áudio, recorder';$s.IconLocation='{}';$s.Save()",
        esc(link),
        esc(target),
        esc(&target.parent().map(|d| d.to_path_buf()).unwrap_or_default()),
        esc(target)
    );
    let out = run_hidden(
        "powershell",
        &["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script],
    )
    .ok_or("não consegui criar o atalho")?;
    if !out.status.success() || !link.exists() {
        return Err(format!("criar atalho {} falhou", link.display()));
    }
    Ok(())
}

fn run_key(hive_name: &str) -> String {
    format!("{hive_name}\\Software\\Microsoft\\Windows\\CurrentVersion\\Run")
}

fn startup_approved_key(hive_name: &str) -> String {
    format!(
        "{hive_name}\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run"
    )
}

/// Valores de uma chave lidos do `reg query`: nome, tipo e
/// valor. Linha de valor é indentada; a do caminho da chave
/// não. Valor pode ter espaços, nome e tipo não.
fn parse_reg_values(text: &str) -> Vec<(String, String, String)> {
    let mut values = Vec::new();
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) {
            continue;
        }
        let trimmed = line.trim_start();
        let mut parts = trimmed.split_whitespace();
        if let (Some(name), Some(kind)) = (parts.next(), parts.next()) {
            if kind.starts_with("REG_") {
                let after_name = trimmed[name.len()..].trim_start();
                let value = after_name[kind.len()..].trim().to_string();
                values.push((name.to_string(), kind.to_string(), value));
            }
        }
    }
    values
}

fn reg_query_values(key: &str) -> Option<Vec<(String, String, String)>> {
    let out = run_hidden("reg", &["query", key])?;
    if !out.status.success() {
        return None;
    }
    Some(parse_reg_values(&String::from_utf8_lossy(&out.stdout)))
}

fn reg_value(key: &str, name: &str) -> Option<(String, String)> {
    let out = run_hidden("reg", &["query", key, "/v", name])?;
    if !out.status.success() {
        return None;
    }
    parse_reg_values(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .find(|(n, _, _)| n == name)
        .map(|(_, kind, value)| (kind, value))
}

/// Instantâneo de uma chave para restaurar se a instalação
/// falhar no meio. None é chave inexistente.
fn snapshot_key(key: &str) -> Option<Vec<(String, String, String)>> {
    reg_query_values(key)
}

fn restore_key(key: &str, snapshot: &Option<Vec<(String, String, String)>>) -> Vec<String> {
    let mut errors = Vec::new();
    let _ = run_hidden("reg", &["delete", key, "/f"]);
    if let Some(values) = snapshot {
        for (name, kind, value) in values {
            if !reg_ok(&["add", key, "/v", name, "/t", kind, "/d", value, "/f"]) {
                errors.push(format!("restaurar {name} em {key}"));
            }
        }
    }
    errors
}

/// Remove só a entrada do Toma, pelo nome exato, do Run e do
/// estado StartupApproved nos dois escopos. Entrada de outro
/// programa nunca é tocada.
fn remove_autostart() {
    for hive_name in ["HKCU", "HKLM"] {
        let _ = run_hidden("reg", &["delete", &run_key(hive_name), "/v", "Toma", "/f"]);
        let _ = run_hidden(
            "reg",
            &[
                "delete",
                &startup_approved_key(hive_name),
                "/v",
                "Toma",
                "/f",
            ],
        );
    }
}

type AutostartSnapshot = Vec<(String, Option<(String, String)>)>;

fn snapshot_autostart() -> AutostartSnapshot {
    let mut snapshot = Vec::new();
    for hive_name in ["HKCU", "HKLM"] {
        for key in [run_key(hive_name), startup_approved_key(hive_name)] {
            let value = reg_value(&key, "Toma");
            snapshot.push((key, value));
        }
    }
    snapshot
}

fn restore_autostart(snapshot: &AutostartSnapshot) {
    for (key, value) in snapshot {
        match value {
            Some((kind, data)) => {
                let _ = reg_ok(&["add", key, "/v", "Toma", "/t", kind, "/d", data, "/f"]);
            }
            None => {
                let _ = run_hidden("reg", &["delete", key, "/v", "Toma", "/f"]);
            }
        }
    }
}

/// Autostart do Toma depois de instalar: entrada apontando
/// para pasta temporária ou de download sai; entrada apontando
/// para Toma.exe de outra pasta (escopo anterior) é reapontada
/// para a instalação atual, preservando a escolha de abrir com
/// o Windows e o estado desativado do Gerenciador de Tarefas.
/// Só o nome exato Toma é olhado.
fn clean_autostart(keep_folder: &str) {
    let keep = keep_folder.to_lowercase();
    for hive_name in ["HKCU", "HKLM"] {
        let run = run_key(hive_name);
        let Some((_, value)) = reg_value(&run, "Toma") else {
            continue;
        };
        let low = value.to_lowercase();
        if !low.contains("toma.exe") {
            continue;
        }
        if low.contains("\\temp\\") || low.contains("downloads") {
            let _ = run_hidden("reg", &["delete", &run, "/v", "Toma", "/f"]);
            let _ = run_hidden(
                "reg",
                &[
                    "delete",
                    &startup_approved_key(hive_name),
                    "/v",
                    "Toma",
                    "/f",
                ],
            );
        } else if !low.contains(&keep) {
            let target = format!("\"{keep_folder}\\Toma.exe\"");
            let _ = reg_ok(&[
                "add", &run, "/v", "Toma", "/t", "REG_SZ", "/d", &target, "/f",
            ]);
        }
    }
}

fn remove_shortcuts(scope: InstallScope) {
    let (desktop, start) = shortcut_paths(scope);
    let _ = std::fs::remove_file(&desktop);
    let _ = std::fs::remove_file(&start);
}

/// Apaga a chave de desinstalação e confere que sumiu.
fn delete_uninstall_key(scope: InstallScope) -> bool {
    let key = uninstall_key(scope);
    let _ = run_hidden("reg", &["delete", &key, "/f"]);
    reg_query_values(&key).is_none()
}

/// Remove uma instalação inteira de um escopo. A pasta sai
/// primeiro: se ela não sair, o registro continua apontando
/// para programa existente, nunca para metade removida.
fn remove_scope_install(scope: InstallScope) -> Result<(), String> {
    let folder = PathBuf::from(folder_for(scope));
    if folder.exists() {
        std::fs::remove_dir_all(&folder)
            .map_err(|e| format!("remover {}: {e}", folder.display()))?;
    }
    remove_shortcuts(scope);
    // Autostart não é tocado aqui: quem chama ajusta a entrada
    // para a instalação nova logo depois, sem apagar a
    // preferência de abrir com o Windows.
    if !delete_uninstall_key(scope) {
        return Err(format!(
            "remover o registro de desinstalação de {} falhou",
            folder.display()
        ));
    }
    Ok(())
}

struct CountingReader<'a> {
    inner: &'a [u8],
    read: u64,
    total: u64,
    base: f32,
    span: f32,
    label: String,
    progress: Arc<Mutex<Progress>>,
}

impl Read for CountingReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        if self.total > 0 {
            let fraction = self.base + self.span * (self.read as f32 / self.total as f32);
            set_progress(&self.progress, fraction, self.label.clone());
        }
        Ok(n)
    }
}

/// Escritor que soma tamanho e SHA-256 do que passa, para
/// conferir o arquivo preparado contra a carga sem guardar a
/// carga inteira em memória.
struct HashWriter {
    file: std::fs::File,
    hasher: sha2::Sha256,
    written: u64,
}

impl Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        use sha2::Digest;
        let n = self.file.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

fn sha256_hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_of_file(path: &PathBuf) -> Result<(u64, String), String> {
    use sha2::Digest;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("abrir {}: {e}", path.display()))?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("ler {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        total += n as u64;
    }
    Ok((total, sha256_hex(&hasher.finalize())))
}

struct StagedFile {
    name: String,
    size: u64,
    sha256: String,
}

/// Confere o arquivo preparado relendo do disco: tamanho e
/// hash têm que ser os da carga que foi escrita.
fn verify_staged(staging: &PathBuf, staged: &StagedFile) -> Result<(), String> {
    let (size, hash) = sha256_of_file(&staging.join(&staged.name))?;
    if size != staged.size || hash != staged.sha256 {
        return Err(format!(
            "o arquivo preparado {} não confere com a carga",
            staged.name
        ));
    }
    Ok(())
}

fn write_staged(
    staging: &PathBuf,
    name: &str,
    source: &mut dyn Read,
) -> Result<StagedFile, String> {
    use sha2::Digest;
    let path = staging.join(name);
    let file = std::fs::File::create(&path).map_err(|e| format!("criar {name}: {e}"))?;
    let mut writer = HashWriter {
        file,
        hasher: sha2::Sha256::new(),
        written: 0,
    };
    std::io::copy(source, &mut writer).map_err(|e| format!("copiar {name}: {e}"))?;
    writer.flush().ok();
    let HashWriter {
        file,
        hasher,
        written,
    } = writer;
    drop(file);
    let staged = StagedFile {
        name: name.to_string(),
        size: written,
        sha256: sha256_hex(&hasher.finalize()),
    };
    verify_staged(staging, &staged)?;
    Ok(staged)
}

struct StagedInstall {
    files: Vec<StagedFile>,
    payload_bytes: u64,
    toma_sha256: String,
    installed_at_unix: u64,
}

/// Prepara todos os arquivos novos na pasta de staging ao lado
/// do destino e confere cada um contra a carga, sem tocar na
/// instalação atual. Inclui desinstalador e o marcador de
/// instalação que o app lê na abertura seguinte.
fn stage_install(
    staging: &PathBuf,
    scope: InstallScope,
    lang: Lang,
    progress: &Arc<Mutex<Progress>>,
) -> Result<StagedInstall, String> {
    let _ = std::fs::remove_dir_all(staging);
    std::fs::create_dir_all(staging).map_err(|e| format!("criar a pasta de preparo: {e}"))?;
    let here = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let total_compressed: u64 = PAYLOAD.iter().map(|(_, data)| data.len() as u64).sum();
    let mut done_compressed: u64 = 0;
    let mut payload_bytes: u64 = 0;
    let mut files = Vec::new();
    for (name, data) in PAYLOAD {
        let label = format!("{} {name}", tr(lang, "Copiando"));
        if !data.is_empty() {
            let base = 0.08 + 0.62 * (done_compressed as f32 / total_compressed.max(1) as f32);
            let span = 0.62 * (data.len() as f32 / total_compressed.max(1) as f32);
            let reader = CountingReader {
                inner: data,
                read: 0,
                total: data.len() as u64,
                base,
                span,
                label,
                progress: Arc::clone(progress),
            };
            let mut decoder = flate2::read::GzDecoder::new(reader);
            let staged = write_staged(staging, name, &mut decoder)?;
            payload_bytes += staged.size;
            files.push(staged);
            done_compressed += data.len() as u64;
        } else {
            // Sem carga embutida: arquivos ao lado do instalador.
            let source_path = here.join(name);
            if source_path.exists() {
                set_progress(progress, 0.4, label);
                let mut source = std::fs::File::open(&source_path)
                    .map_err(|e| format!("abrir {name} ao lado do instalador: {e}"))?;
                let staged = write_staged(staging, name, &mut source)?;
                payload_bytes += staged.size;
                files.push(staged);
            } else if *name == "Toma.exe" || *name == "ffmpeg.exe" {
                return Err(tr(
                    lang,
                    "O Toma.exe não está embutido nem ao lado do instalador. Baixe o instalador completo e tente de novo.",
                )
                .to_string());
            }
        }
    }
    // Desinstalador próprio, cópia deste instalador, também
    // preparado e conferido antes da troca.
    set_progress(progress, 0.74, tr(lang, "Preparando").to_string());
    let exe = std::env::current_exe().map_err(|e| format!("localizar o instalador: {e}"))?;
    let mut source = std::fs::File::open(&exe).map_err(|e| format!("abrir o instalador: {e}"))?;
    files.push(write_staged(
        staging,
        "Toma-Desinstalador.exe",
        &mut source,
    )?);
    let toma_sha256 = files
        .iter()
        .find(|f| f.name == "Toma.exe")
        .map(|f| f.sha256.clone())
        .ok_or("a carga não tem Toma.exe")?;
    let installed_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let marker = format!(
        "version={}\ninstalled_at_unix={}\nscope={}\ntoma_exe_sha256={}\nverified=byte-a-byte+registry-readback\n",
        toma_core::VERSION,
        installed_at_unix,
        scope_name(scope),
        toma_sha256
    );
    let mut marker_source = marker.as_bytes();
    files.push(write_staged(
        staging,
        "toma-instalado.txt",
        &mut marker_source,
    )?);
    Ok(StagedInstall {
        files,
        payload_bytes,
        toma_sha256,
        installed_at_unix,
    })
}

/// Troca os arquivos preparados pelos do destino, guardando
/// cada antigo na pasta de reserva. Falha no meio restaura os
/// antigos e apaga os novos já trocados. Retorna a lista de
/// erros da restauração, vazia quando ela foi completa; nesse
/// caso a reserva fica no lugar para recuperação manual.
fn commit_files(
    staging: &PathBuf,
    dest: &PathBuf,
    backup: &PathBuf,
    files: &[StagedFile],
) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("criar a pasta: {e}"))?;
    std::fs::create_dir_all(backup).map_err(|e| format!("criar a pasta de reserva: {e}"))?;
    let mut committed: Vec<&str> = Vec::new();
    let mut backed_up: Vec<&str> = Vec::new();
    for file in files {
        let target = dest.join(&file.name);
        let swap = (|| -> Result<(), String> {
            if target.exists() {
                std::fs::rename(&target, backup.join(&file.name))
                    .map_err(|e| format!("guardar o {} antigo: {e}", file.name))?;
                backed_up.push(&file.name);
            }
            std::fs::rename(staging.join(&file.name), &target)
                .map_err(|e| format!("trocar {} pelo novo: {e}", file.name))?;
            committed.push(&file.name);
            Ok(())
        })();
        if let Err(e) = swap {
            let errors = rollback_files(dest, backup, &committed, &backed_up);
            return Err(with_rollback_note(e, backup, &errors));
        }
    }
    Ok(())
}

fn rollback_files(
    dest: &PathBuf,
    backup: &PathBuf,
    committed: &[&str],
    backed_up: &[&str],
) -> Vec<String> {
    let mut errors = Vec::new();
    for name in committed.iter().rev() {
        if let Err(e) = std::fs::remove_file(dest.join(name)) {
            errors.push(format!("remover o {name} novo: {e}"));
        }
    }
    for name in backed_up.iter().rev() {
        if let Err(e) = std::fs::rename(backup.join(name), dest.join(name)) {
            errors.push(format!("restaurar o {name} antigo: {e}"));
        }
    }
    errors
}

fn with_rollback_note(error: String, backup: &PathBuf, rollback_errors: &[String]) -> String {
    if rollback_errors.is_empty() {
        format!("{error}. A instalação anterior foi restaurada.")
    } else {
        format!(
            "{error}. A restauração falhou em: {}. Os arquivos antigos estão em {}.",
            rollback_errors.join("; "),
            backup.display()
        )
    }
}

/// Atalhos guardados na reserva antes de sobrescrever, para
/// restaurar se algo depois falhar.
struct ShortcutBackup {
    desktop: Option<PathBuf>,
    start_menu: Option<PathBuf>,
}

fn backup_shortcuts(scope: InstallScope, backup: &PathBuf) -> ShortcutBackup {
    let (desktop, start) = shortcut_paths(scope);
    let _ = std::fs::create_dir_all(backup);
    let copy = |link: &PathBuf, name: &str| -> Option<PathBuf> {
        if link.exists() {
            let saved = backup.join(name);
            if std::fs::copy(link, &saved).is_ok() {
                return Some(saved);
            }
        }
        None
    };
    ShortcutBackup {
        desktop: copy(&desktop, "atalho-area-de-trabalho.lnk"),
        start_menu: copy(&start, "atalho-menu-iniciar.lnk"),
    }
}

fn restore_shortcuts(scope: InstallScope, saved: &ShortcutBackup) {
    let (desktop, start) = shortcut_paths(scope);
    for (link, copy) in [(&desktop, &saved.desktop), (&start, &saved.start_menu)] {
        match copy {
            Some(saved) => {
                let _ = std::fs::copy(saved, link);
            }
            None => {
                let _ = std::fs::remove_file(link);
            }
        }
    }
}

/// Instalação do outro escopo posta de lado durante a troca:
/// a pasta é renomeada para a reserva e só sai de verdade
/// depois do sucesso; falha renomeia de volta, com atalhos e
/// registro intactos.
enum OtherInstall {
    None,
    Aside {
        scope: InstallScope,
        aside: PathBuf,
    },
    /// Não deu para pôr de lado (outro volume ou sem
    /// permissão): remove depois do sucesso, com aviso se
    /// não sair.
    Pending(InstallScope),
}

fn other_aside(scope: InstallScope, backup: &PathBuf) -> OtherInstall {
    let other = other_scope(scope);
    let folder = PathBuf::from(folder_for(other));
    if !folder.join("Toma.exe").exists() {
        return OtherInstall::None;
    }
    let _ = std::fs::create_dir_all(backup);
    let aside = backup.join("outro-escopo");
    let _ = std::fs::remove_dir_all(&aside);
    if std::fs::rename(&folder, &aside).is_ok() {
        OtherInstall::Aside {
            scope: other,
            aside,
        }
    } else {
        OtherInstall::Pending(other)
    }
}

fn restore_other(other: &OtherInstall) -> Vec<String> {
    match other {
        OtherInstall::Aside { scope, aside } => {
            let folder = PathBuf::from(folder_for(*scope));
            if aside.exists() && !folder.exists() {
                if let Err(e) = std::fs::rename(aside, &folder) {
                    return vec![format!(
                        "restaurar a instalação anterior em {}: {e}",
                        folder.display()
                    )];
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Depois do sucesso: a instalação do outro escopo sai. Se o
/// registro dela não sair, a pasta volta ao lugar para o
/// registro não apontar para o vazio, e o aviso vai na
/// conclusão. Retorna true quando sobrou instalação anterior.
fn finish_other(other: &OtherInstall) -> bool {
    match other {
        OtherInstall::None => false,
        OtherInstall::Pending(scope) => remove_scope_install(*scope).is_err(),
        OtherInstall::Aside { scope, aside } => {
            if delete_uninstall_key(*scope) {
                remove_shortcuts(*scope);
                let _ = std::fs::remove_dir_all(aside);
                false
            } else {
                restore_other(other);
                true
            }
        }
    }
}

fn do_install(
    scope: InstallScope,
    desktop: bool,
    start_menu: bool,
    lang: Lang,
    progress: &Arc<Mutex<Progress>>,
) -> Result<String, String> {
    // Trava final: com o Toma aberto nada e tocado, para nunca
    // manter o executavel antigo em silencio.
    if toma_running() {
        return Err(tr(
            lang,
            "O Toma está aberto. Feche o Toma e tente de novo, nada foi alterado.",
        )
        .to_string());
    }
    set_progress(progress, 0.02, tr(lang, "Preparando").to_string());
    let dest = PathBuf::from(folder_for(scope));
    let parent = dest
        .parent()
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| dest.clone());
    std::fs::create_dir_all(&parent).map_err(|e| format!("criar a pasta: {e}"))?;
    let pid = std::process::id();
    let staging = parent.join(format!(".Toma-staging-{pid}"));
    let backup = parent.join(format!(".Toma-backup-{pid}"));
    let dest_existed = dest.exists();
    // 1. Preparar e conferir tudo ao lado do destino. Falha
    // aqui não tocou na instalação atual.
    let staged = match stage_install(&staging, scope, lang, progress) {
        Ok(staged) => staged,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    // 2. Instalação do outro escopo posta de lado, atalhos e
    // registro fotografados, e só então a troca com reserva.
    set_progress(
        progress,
        0.78,
        tr(lang, "Removendo a instalação anterior").to_string(),
    );
    let _ = std::fs::remove_dir_all(&backup);
    let other = other_aside(scope, &backup);
    let key = uninstall_key(scope);
    let registry_before = snapshot_key(&key);
    let shortcuts_before = backup_shortcuts(scope, &backup);
    let names: Vec<&str> = staged.files.iter().map(|f| f.name.as_str()).collect();
    let backed_up: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| dest.join(name).exists())
        .collect();
    // Desfaz troca, atalhos, registro e outro escopo. Reserva
    // só é apagada quando a restauração foi completa.
    let rollback = |error: String, registry_touched: bool| -> String {
        let mut errors = rollback_files(&dest, &backup, &names, &backed_up);
        restore_shortcuts(scope, &shortcuts_before);
        if registry_touched {
            errors.extend(restore_key(&key, &registry_before));
        }
        errors.extend(restore_other(&other));
        let _ = std::fs::remove_dir_all(&staging);
        if errors.is_empty() {
            let _ = std::fs::remove_dir_all(&backup);
            if !dest_existed {
                let _ = std::fs::remove_dir(&dest);
            }
            format!("{error}. A instalação anterior foi restaurada.")
        } else {
            format!(
                "{error}. A restauração falhou em: {}. Os arquivos antigos estão em {}.",
                errors.join("; "),
                backup.display()
            )
        }
    };
    set_progress(progress, 0.82, tr(lang, "Instalando").to_string());
    if let Err(e) = commit_files(&staging, &dest, &backup, &staged.files) {
        // commit_files já restaurou os arquivos que trocou.
        restore_shortcuts(scope, &shortcuts_before);
        let mut errors = restore_other(&other);
        let _ = std::fs::remove_dir_all(&staging);
        if errors.is_empty() && !e.contains("restauração falhou") {
            let _ = std::fs::remove_dir_all(&backup);
            if !dest_existed {
                let _ = std::fs::remove_dir(&dest);
            }
            return Err(e);
        }
        errors.push(e);
        return Err(errors.join(". "));
    }
    // 3. Atalhos escolhidos. Desmarcar só apaga depois do
    // sucesso, para a restauração não precisar recriar nada.
    set_progress(progress, 0.88, tr(lang, "Criando atalhos").to_string());
    let target = dest.join("Toma.exe");
    let uninstaller = dest.join("Toma-Desinstalador.exe");
    let (desktop_link, start_link) = shortcut_paths(scope);
    for (wanted, link) in [(desktop, &desktop_link), (start_menu, &start_link)] {
        if wanted {
            if let Err(e) = make_shortcut(link, &target) {
                return Err(rollback(e, false));
            }
        }
    }
    // 4. Registro de desinstalação, com versão, instante e hash
    // do marcador também gravados nele para o app conferir.
    set_progress(
        progress,
        0.93,
        tr(lang, "Registrando o desinstalador").to_string(),
    );
    let values: Vec<(&str, String)> = vec![
        ("DisplayName", "Toma".to_string()),
        ("DisplayVersion", toma_core::VERSION.to_string()),
        ("DisplayIcon", target.display().to_string()),
        ("InstallLocation", dest.display().to_string()),
        (
            "UninstallString",
            format!(
                "\"{}\" --uninstall {}",
                uninstaller.display(),
                scope_arg(scope)
            ),
        ),
        (
            "QuietUninstallString",
            format!(
                "\"{}\" --uninstall --quiet {}",
                uninstaller.display(),
                scope_arg(scope)
            ),
        ),
        ("EstimatedSize", (staged.payload_bytes / 1024).to_string()),
        ("TomaInstalledAt", staged.installed_at_unix.to_string()),
        ("TomaExeSha256", staged.toma_sha256.clone()),
    ];
    for (name, value) in values {
        let kind = if name == "EstimatedSize" {
            "REG_DWORD"
        } else {
            "REG_SZ"
        };
        if !reg_ok(&["add", &key, "/v", name, "/t", kind, "/d", &value, "/f"]) {
            return Err(rollback(
                format!("registrar {name} no desinstalador falhou"),
                true,
            ));
        }
    }
    for name in ["NoModify", "NoRepair"] {
        let _ = reg_ok(&["add", &key, "/v", name, "/t", "REG_DWORD", "/d", "1", "/f"]);
    }
    // 5. Conferência final, ainda com a reserva no lugar: o
    // Toma.exe instalado byte a byte igual ao da carga, o
    // marcador lido de volta e o registro lido de volta.
    // Divergiu, restaura a instalação anterior inteira.
    set_progress(progress, 0.97, tr(lang, "Preparando").to_string());
    if let Err(e) = verify_install(&dest, &key, &staged, lang) {
        return Err(rollback(e, true));
    }
    // 6. Sucesso: atalhos desmarcados saem, autostart é
    // ajustado, o outro escopo sai e staging e reserva somem.
    if !desktop {
        let _ = std::fs::remove_file(&desktop_link);
    }
    if !start_menu {
        let _ = std::fs::remove_file(&start_link);
    }
    let other_left = finish_other(&other);
    clean_autostart(&dest.display().to_string());
    remove_folder_later(&staging);
    remove_folder_later(&backup);
    set_progress(progress, 1.0, tr(lang, "Concluir").to_string());
    let mut detail = format!(
        "{}: {} · SHA-256 {}… · {}",
        tr(lang, "Versão instalada e conferida"),
        toma_core::VERSION,
        &staged.toma_sha256[..16],
        tr(
            lang,
            "Conferência final: executável byte a byte, registro lido de volta e marcador de instalação gravado"
        )
    );
    if other_left {
        detail.push_str(&format!(
            " · {}",
            tr(
                lang,
                "A instalação anterior no outro escopo não saiu; desinstale ela como administrador."
            )
        ));
    }
    Ok(detail)
}

/// Conferência final da instalação: executável byte a byte
/// contra a carga, marcador e registro lidos de volta.
fn verify_install(
    dest: &PathBuf,
    key: &str,
    staged: &StagedInstall,
    lang: Lang,
) -> Result<(), String> {
    let here = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let expected: Vec<u8> = match PAYLOAD.iter().find(|(name, _)| *name == "Toma.exe") {
        Some((_, data)) if !data.is_empty() => {
            let mut decoder = flate2::read::GzDecoder::new(*data);
            let mut bytes = Vec::new();
            decoder
                .read_to_end(&mut bytes)
                .map_err(|e| format!("ler a carga do Toma.exe: {e}"))?;
            bytes
        }
        _ => std::fs::read(here.join("Toma.exe"))
            .map_err(|e| format!("ler o Toma.exe ao lado: {e}"))?,
    };
    let target = dest.join("Toma.exe");
    let installed = std::fs::read(&target).map_err(|e| format!("ler o Toma.exe instalado: {e}"))?;
    if installed != expected {
        return Err(tr(
            lang,
            "O executável instalado não confere com o instalador. Feche o Toma e instale de novo.",
        )
        .to_string());
    }
    let marker = std::fs::read_to_string(dest.join("toma-instalado.txt"))
        .map_err(|e| format!("ler o marcador de instalação: {e}"))?;
    if !marker.contains(&format!("version={}", toma_core::VERSION))
        || !marker.contains(&format!("toma_exe_sha256={}", staged.toma_sha256))
        || !marker.contains(&format!("installed_at_unix={}", staged.installed_at_unix))
    {
        return Err("o marcador de instalação não conferiu na leitura de volta".to_string());
    }
    let registered = run_hidden("reg", &["query", key])
        .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
        .unwrap_or_default();
    if !registered.contains(toma_core::VERSION)
        || !registered.contains("--uninstall")
        || !registered.contains("Toma-Desinstalador.exe")
        || !registered.contains(&staged.toma_sha256)
        || !registered.contains(&staged.installed_at_unix.to_string())
    {
        return Err("registrar o desinstalador nao conferiu na leitura de volta".to_string());
    }
    Ok(())
}

/// Desinstalação transacional: os arquivos saem para a reserva
/// ao lado antes de qualquer registro ou atalho ser tocado.
/// Falha no meio restaura arquivos, atalhos e autostart, e o
/// registro continua apontando para o programa inteiro. O
/// registro só é apagado pela limpeza final, depois que a
/// pasta e a reserva sumiram de verdade; se a limpeza não
/// conseguir, o registro fica e desinstalar de novo funciona.
fn do_uninstall(
    scope: InstallScope,
    lang: Lang,
    progress: &Arc<Mutex<Progress>>,
) -> Result<(), String> {
    if toma_running() {
        return Err(tr(
            lang,
            "O Toma está aberto. Feche o Toma e tente de novo, nada foi alterado.",
        )
        .to_string());
    }
    set_progress(progress, 0.1, tr(lang, "Removendo arquivos").to_string());
    let dest = PathBuf::from(folder_for(scope));
    let parent = dest
        .parent()
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| dest.clone());
    let backup = parent.join(format!(".Toma-backup-{}", std::process::id()));
    // Reserva de desinstalação anterior que não terminou é
    // arquivo do programa para sair junto, nunca dado do
    // usuário: gravações e configurações ficam fora da pasta.
    if let Ok(entries) = std::fs::read_dir(&parent) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".Toma-backup-") && entry.path() != backup {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&backup);
    std::fs::create_dir_all(&backup).map_err(|e| format!("criar a pasta de reserva: {e}"))?;
    // 1. Mover tudo, menos o desinstalador em execução, para a
    // reserva. Renomear é instantâneo e reversível.
    let mut moved: Vec<String> = Vec::new();
    if dest.exists() {
        let entries =
            std::fs::read_dir(&dest).map_err(|e| format!("ler {}: {e}", dest.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("ler {}: {e}", dest.display()))?;
            let name = entry.file_name().to_string_lossy().to_string();
            if name == "Toma-Desinstalador.exe" {
                continue;
            }
            if let Err(e) = std::fs::rename(entry.path(), backup.join(&name)) {
                let errors = restore_moved(&dest, &backup, &moved);
                let _ = std::fs::remove_dir_all(&backup);
                return Err(with_rollback_note(
                    format!("remover {name}: {e}"),
                    &backup,
                    &errors,
                ));
            }
            moved.push(name);
        }
    }
    let restore_all =
        |error: String, shortcuts: &ShortcutBackup, autostart: &AutostartSnapshot| -> String {
            restore_shortcuts(scope, shortcuts);
            restore_autostart(autostart);
            let errors = restore_moved(&dest, &backup, &moved);
            if errors.is_empty() {
                let _ = std::fs::remove_dir_all(&backup);
                format!("{error}. A instalação foi restaurada.")
            } else {
                format!(
                    "{error}. A restauração falhou em: {}. Os arquivos estão em {}.",
                    errors.join("; "),
                    backup.display()
                )
            }
        };
    // 2. Cópia temporária da limpeza pronta antes de tocar em
    // atalho, autostart ou registro.
    set_progress(progress, 0.5, tr(lang, "Removendo arquivos").to_string());
    let exe = std::env::current_exe().map_err(|e| format!("localizar o desinstalador: {e}"))?;
    let temp = std::env::temp_dir().join(format!("Toma-desinstalar-{}.exe", std::process::id()));
    let shortcuts_before = backup_shortcuts(scope, &backup);
    let autostart_before = snapshot_autostart();
    if let Err(e) = std::fs::copy(&exe, &temp) {
        return Err(restore_all(
            format!("preparar a limpeza final: {e}"),
            &shortcuts_before,
            &autostart_before,
        ));
    }
    // 3. Atalhos e autostart saem, fotografados para restaurar
    // se a limpeza não começar.
    remove_shortcuts(scope);
    remove_autostart();
    // 4. Limpeza final fora da pasta: apaga reserva, pasta com
    // o desinstalador e só então o registro.
    let mut cmd = std::process::Command::new(&temp);
    no_window(&mut cmd);
    cmd.arg("--cleanup")
        .arg(&dest)
        .arg(scope_name(scope))
        .arg(&backup);
    if let Err(e) = cmd.spawn() {
        let _ = std::fs::remove_file(&temp);
        return Err(restore_all(
            format!("começar a limpeza final: {e}"),
            &shortcuts_before,
            &autostart_before,
        ));
    }
    set_progress(progress, 1.0, tr(lang, "Concluir").to_string());
    Ok(())
}

fn restore_moved(dest: &PathBuf, backup: &PathBuf, moved: &[String]) -> Vec<String> {
    let mut errors = Vec::new();
    let _ = std::fs::create_dir_all(dest);
    for name in moved.iter().rev() {
        if let Err(e) = std::fs::rename(backup.join(name), dest.join(name)) {
            errors.push(format!("restaurar {name}: {e}"));
        }
    }
    errors
}

/// Limpeza final fora da pasta instalada, sem janela. Apaga a
/// reserva e a pasta; o registro de desinstalação só sai
/// depois que as duas sumiram, para nunca apontar para
/// programa removido pela metade. Se a pasta não sair, o
/// registro fica e a desinstalação pode ser repetida.
fn do_cleanup(dest: &PathBuf, scope: InstallScope, backup: Option<&PathBuf>) {
    std::thread::sleep(Duration::from_millis(900));
    let mut backup_gone = true;
    if let Some(backup) = backup {
        backup_gone = !backup.exists();
        for _ in 0..40 {
            if backup_gone {
                break;
            }
            backup_gone = std::fs::remove_dir_all(backup).is_ok() || !backup.exists();
            if !backup_gone {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
    let mut folder_gone = !dest.exists();
    for _ in 0..40 {
        if folder_gone {
            break;
        }
        folder_gone = std::fs::remove_dir_all(dest).is_ok() || !dest.exists();
        if !folder_gone {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    remove_shortcuts(scope);
    remove_autostart();
    if folder_gone && backup_gone {
        let _ = delete_uninstall_key(scope);
    }
}

/// Apaga uma pasta de preparo ou reserva. Se algo dentro
/// estiver em execução, como o desinstalador antigo de um
/// reparo rodando dele mesmo, uma cópia temporária termina o
/// serviço quando a janela fechar.
fn remove_folder_later(folder: &PathBuf) {
    if !folder.exists() || std::fs::remove_dir_all(folder).is_ok() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let temp = std::env::temp_dir().join(format!(
            "Toma-limpar-{}-{}.exe",
            std::process::id(),
            folder
                .file_name()
                .map(|n| n.to_string_lossy().replace('.', ""))
                .unwrap_or_default()
        ));
        if std::fs::copy(&exe, &temp).is_ok() {
            let mut cmd = std::process::Command::new(&temp);
            no_window(&mut cmd);
            cmd.arg("--cleanup-folder").arg(folder);
            let _ = cmd.spawn();
        }
    }
}

fn do_cleanup_folder(folder: &PathBuf) {
    std::thread::sleep(Duration::from_millis(900));
    for _ in 0..240 {
        if !folder.exists() || std::fs::remove_dir_all(folder).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

// ---------- Interface, idêntica à prévia aprovada ----------

impl Installer {
    fn side_panel(&self) -> Div {
        let steps = [
            self.t("Bem-vindo"),
            self.t("Para quem instalar?"),
            self.t("Onde instalar?"),
            self.t("Instalar"),
            self.t("Concluir"),
        ];
        let current = match self.step {
            Step::Welcome | Step::Uninstall => 0,
            Step::Scope => 1,
            Step::Folder => 2,
            Step::Installing | Step::Uninstalling => 3,
            Step::Done | Step::Uninstalled => 4,
        };
        let mut panel = div()
            .w(px(240.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_size(px(30.))
                    .font_weight(FontWeight::BOLD)
                    .child("Toma."),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child(self.t("Gravador de vídeo e áudio, Tank-G em faixas separadas.")),
            )
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .text_size(px(11.))
                    .child(format!("{} {}", self.t("Versão"), toma_core::VERSION)),
            );
        for (i, name) in steps.iter().enumerate() {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(10.))
                            .h(px(10.))
                            .rounded_full()
                            .bg(rgb(if i == current { AMBER } else { 0x44403c })),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_color(rgb(if i == current { TEXT } else { MUTED }))
                            .when(i == current, |d| d.font_weight(FontWeight::BOLD))
                            .child(name.clone()),
                    ),
            );
        }
        panel
    }

    fn scope_card(
        &self,
        title: String,
        detail: String,
        scope: InstallScope,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.scope == scope;
        let locked = self.scope_locked;
        div()
            .id(match scope {
                InstallScope::CurrentUser => "scope-user",
                InstallScope::AllUsers => "scope-all",
            })
            .flex()
            .flex_col()
            .gap_1()
            .p_4()
            .rounded_md()
            .when(!locked, |d| d.cursor_pointer())
            .border_1()
            .border_color(rgb(if active { AMBER } else { BORDER }))
            .bg(rgb(if active { 0x2a2113 } else { 0x211d1a }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.scope_locked {
                    this.scope = scope;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(16.))
                    .child(title),
            )
            .child(div().text_color(rgb(MUTED)).child(detail))
            .into_any_element()
    }

    fn primary_button(
        &self,
        id: &'static str,
        label: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_5()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .bg(rgb(AMBER))
            .text_color(rgb(0x1c1005))
            .font_weight(FontWeight::BOLD)
            .hover(|s| s.bg(rgb(0xfbbf24)))
            .on_click(cx.listener(|this, _, window, cx| {
                match this.step {
                    Step::Welcome => this.step = Step::Scope,
                    Step::Scope => this.step = Step::Folder,
                    Step::Folder => this.start_install(cx),
                    Step::Done => {
                        let failed = this
                            .progress
                            .lock()
                            .map(|p| p.error.is_some())
                            .unwrap_or(false);
                        if this.launch_now && !failed {
                            let target = PathBuf::from(this.folder()).join("Toma.exe");
                            let mut cmd = std::process::Command::new(&target);
                            no_window(&mut cmd);
                            if let Some(dir) = target.parent() {
                                cmd.current_dir(dir);
                            }
                            let _ = cmd.spawn();
                        }
                        window.remove_window();
                        cx.quit();
                        return;
                    }
                    Step::Uninstalled => {
                        window.remove_window();
                        cx.quit();
                        return;
                    }
                    _ => {}
                }
                cx.notify();
            }))
            .child(label)
            .into_any_element()
    }

    fn back_button(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("back")
            .px_4()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgb(0x4a443e))
            .bg(rgb(0x2c2723))
            .hover(|s| s.bg(rgb(0x3a342f)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.step = match this.step {
                    Step::Scope => Step::Welcome,
                    Step::Folder => Step::Scope,
                    other => other,
                };
                cx.notify();
            }))
            .child(self.t("Voltar"))
            .into_any_element()
    }

    fn lang_button(
        &self,
        id: &'static str,
        label: &'static str,
        lang: Lang,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.lang == lang;
        div()
            .id(id)
            .px_3()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgb(if active { AMBER } else { 0x4a443e }))
            .bg(rgb(if active { 0x2a2113 } else { 0x2c2723 }))
            .hover(|s| s.bg(rgb(0x3a342f)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.lang = lang;
                cx.notify();
            }))
            .child(label)
            .into_any_element()
    }

    fn check_row(
        &self,
        id: &'static str,
        label: String,
        checked: bool,
        cx: &mut Context<Self>,
        toggle: fn(&mut Self),
    ) -> AnyElement {
        div()
            .id(id)
            .cursor_pointer()
            .text_color(rgb(TEXT))
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(this);
                cx.notify();
            }))
            .child(format!("{} {label}", if checked { "☑" } else { "☐" }))
            .into_any_element()
    }

    fn content(&self, cx: &mut Context<Self>) -> Div {
        let base = div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .bg(rgb(BG));
        let progress = self.progress.lock().map(|p| p.clone()).unwrap_or(Progress {
            fraction: 0.0,
            label: String::new(),
            done: false,
            error: None,
            detail: None,
        });
        match self.step {
            Step::Welcome => base
                .child(
                    div()
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .child(self.t(if self.update {
                            "Atualizar o Toma"
                        } else {
                            "Bem-vindo ao Toma"
                        })),
                )
                .child(div().text_color(rgb(MUTED)).child(self.t("Vídeo do S25+, Tank-G nativo em 44,1 kHz e 24 bits e fifine AM8, cada um na sua faixa, em MKV sem perda. Sem conta, sem telemetria.")))
                .child(div().text_color(rgb(MUTED)).child(self.t("Idioma")))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(self.lang_button("lang-pt", "Português", Lang::Pt, cx))
                        .child(self.lang_button("lang-en", "English", Lang::En, cx))
                        .child(self.lang_button("lang-es", "Español", Lang::Es, cx)),
                )
                .when(self.existing.is_none(), |d| {
                    d.child(div().flex().child(self.primary_button("next-welcome", self.t("Continuar"), cx)))
                })
                .when_some(self.existing.clone(), |d, (_, version)| {
                    let version_label = if version.is_empty() { self.t("versão não registrada") } else { version };
                    d.child(div().flex().flex_col().gap_2().p_4().rounded_md().border_1().border_color(rgb(AMBER)).bg(rgb(0x2a2113))
                        .child(div().font_weight(FontWeight::BOLD).child(self.t("Instalação existente encontrada")))
                        .child(div().text_color(rgb(MUTED)).child(format!("{}: {} · {}", self.t("Versão instalada"), version_label, self.folder()))))
                    .child(div().flex().flex_wrap().gap_2()
                        .child(div().id("welcome-update").occlude().px_5().py_2().rounded_md().cursor_pointer().bg(rgb(AMBER)).text_color(rgb(0x1c1005)).font_weight(FontWeight::BOLD).hover(|st| st.bg(rgb(0xfbbf24)))
                            .on_click(cx.listener(|this, _, _, cx| { this.update = true; this.start_install(cx); cx.notify(); }))
                            .child(format!("{} {}", self.t("Atualizar para"), toma_core::VERSION)))
                        .child(div().id("welcome-repair").occlude().px_4().py_2().rounded_md().cursor_pointer().border_1().border_color(rgb(0x4a443e)).bg(rgb(0x2c2723)).hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| { this.update = false; this.start_install(cx); cx.notify(); }))
                            .child(self.t("Reparar")))
                        .child(div().id("welcome-uninstall").occlude().px_4().py_2().rounded_md().cursor_pointer().border_1().border_color(rgb(RED)).bg(rgb(0x2c2723)).hover(|st| st.bg(rgb(0x3a342f)))
                            .on_click(cx.listener(|this, _, _, cx| { this.step = Step::Uninstall; cx.notify(); }))
                            .child(self.t("Desinstalar"))))
                    .child(div().text_color(rgb(MUTED)).child(self.t("Preserva configurações, gravações e o escopo já instalado.")))
                    .child(div().text_color(rgb(MUTED)).child(self.t("Reinstala os arquivos da versão atual preservando configurações e gravações.")))
                }),
            Step::Scope => base
                .child(
                    div()
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .child(self.t("Para quem instalar?")),
                )
                .child(self.scope_card(
                    self.t("Só para mim"),
                    self.t("Sem pedir administrador. Pasta, atalhos e desinstalador só na sua conta."),
                    InstallScope::CurrentUser,
                    cx,
                ))
                .child(self.scope_card(
                    self.t("Todos os usuários"),
                    self.t("Para todas as contas do computador. O Windows pede permissão de administrador."),
                    InstallScope::AllUsers,
                    cx,
                ))
                .when(self.scope_locked, |d| {
                    d.child(
                        div()
                            .text_color(rgb(MUTED))
                            .child(self.t("O escopo veio da atualização e fica como está, para não duplicar a instalação.")),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.back_button(cx))
                        .child(self.primary_button("next-scope", self.t("Continuar"), cx)),
                ),
            Step::Folder => base
                .child(
                    div()
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .child(self.t("Onde instalar?")),
                )
                .child(
                    div()
                        .p_3()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(0x4a443e))
                        .bg(rgb(0x292524))
                        .child(div().min_w(px(0.)).child(self.folder())),
                )
                .child(self.check_row(
                    "chk-desktop",
                    self.t("Atalho na área de trabalho"),
                    self.desktop_shortcut,
                    cx,
                    |a| a.desktop_shortcut = !a.desktop_shortcut,
                ))
                .child(self.check_row(
                    "chk-start",
                    self.t("Atalho no menu Iniciar, pesquisável por gravador"),
                    self.start_menu_shortcut,
                    cx,
                    |a| a.start_menu_shortcut = !a.start_menu_shortcut,
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.back_button(cx))
                        .child(self.primary_button("install", self.t("Instalar"), cx)),
                ),
            Step::Installing | Step::Uninstalling => base
                .child(
                    div()
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .child(self.t(if self.step == Step::Installing {
                            "Instalando"
                        } else {
                            "Desinstalando"
                        })),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(12.))
                        .rounded_full()
                        .bg(rgb(0x0c0a09))
                        .child(
                            div()
                                .h_full()
                                .w(relative(progress.fraction.clamp(0.0, 1.0)))
                                .rounded_full()
                                .bg(rgb(AMBER)),
                        ),
                )
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .child(format!("{}% · {}", (progress.fraction * 100.0) as u32, progress.label)),
                ),
            Step::Done => base
                .child(
                    div()
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .child(self.t("Toma instalado")),
                )
                .child(div().text_color(rgb(MUTED)).child(match &progress.error {
                    Some(e) => format!("{}: {e}", self.t("Não instalou")),
                    None => format!("{} {}", self.t("Instalado em"), self.folder()),
                }))
                .when_some(progress.detail.clone(), |d, detail| {
                    d.child(div().text_color(rgb(0x4ade80)).child(detail))
                })
                .when(progress.error.is_none(), |d| {
                    d.child(self.check_row(
                        "chk-launch",
                        self.t("Abrir o Toma agora"),
                        self.launch_now,
                        cx,
                        |a| a.launch_now = !a.launch_now,
                    ))
                })
                .child(div().flex().child(self.primary_button("done", self.t("Concluir"), cx))),
            Step::Uninstall => base
                .child(
                    div()
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .child(self.t("Desinstalar o Toma?")),
                )
                .child(
                    div()
                        .text_color(rgb(MUTED))
                        .child(self.t("Remove o programa, os atalhos e o registro de desinstalação. Suas gravações ficam onde estão.")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            div()
                                .id("uninstall-yes")
                                .px_5()
                                .py_2()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgb(RED))
                                .text_color(rgb(0xffffff))
                                .font_weight(FontWeight::BOLD)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_uninstall(cx);
                                    cx.notify();
                                }))
                                .child(self.t("Desinstalar")),
                        )
                        .child(
                            div()
                                .id("uninstall-no")
                                .px_4()
                                .py_2()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgb(0x4a443e))
                                .bg(rgb(0x2c2723))
                                .hover(|s| s.bg(rgb(0x3a342f)))
                                .on_click(cx.listener(|_, _, window, cx| {
                                    window.remove_window();
                                    cx.quit();
                                }))
                                .child(self.t("Cancelar")),
                        ),
                ),
            Step::Uninstalled => base
                .child(
                    div()
                        .text_size(px(26.))
                        .font_weight(FontWeight::BOLD)
                        .child(self.t("Toma desinstalado")),
                )
                .child(div().text_color(rgb(MUTED)).child(match &progress.error {
                    Some(e) => format!("{}: {e}", self.t("Não desinstalou")),
                    None => self.t("Remove o programa, os atalhos e o registro de desinstalação. Suas gravações ficam onde estão."),
                }))
                .child(div().flex().child(self.primary_button("uninstalled-done", self.t("Concluir"), cx))),
        }
    }
}

impl Render for Installer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // X no meio da instalação pede confirmação, fora dela
        // fecha direto.
        let entity = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            entity
                .update(cx, |this, cx| {
                    if matches!(this.step, Step::Installing | Step::Uninstalling)
                        && !this.confirm_close
                    {
                        this.confirm_close = true;
                        cx.notify();
                        false
                    } else {
                        true
                    }
                })
                .unwrap_or(true)
        });
        div()
            .size_full()
            .flex()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.))
            .relative()
            .child(self.side_panel())
            .child(self.content(cx))
            .when(self.confirm_running.is_some(), |d| {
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
                                .w(px(440.))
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
                                        .font_weight(FontWeight::BOLD)
                                        .text_size(px(16.))
                                        .child(self.t("O Toma está aberto")),
                                )
                                .child(
                                    div()
                                        .text_color(rgb(MUTED))
                                        .child(self.t("Para trocar os arquivos sem deixar o executável antigo, o Toma precisa fechar antes. Se estiver gravando, pare a gravação primeiro.")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            div()
                                                .id("close-toma-yes")
                                                .occlude()
                                                .px_4()
                                                .py_2()
                                                .rounded_md()
                                                .cursor_pointer()
                                                .bg(rgb(AMBER))
                                                .text_color(rgb(0x1c1005))
                                                .font_weight(FontWeight::BOLD)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let pending = this.confirm_running.take();
                                                    if close_toma() {
                                                        match pending {
                                                            Some(PendingClose::Install) => {
                                                                this.start_install(cx)
                                                            }
                                                            Some(PendingClose::Uninstall) => {
                                                                this.start_uninstall(cx)
                                                            }
                                                            None => {}
                                                        }
                                                    }
                                                    cx.notify();
                                                }))
                                                .child(self.t("Fechar o Toma e continuar")),
                                        )
                                        .child(
                                            div()
                                                .id("close-toma-no")
                                                .occlude()
                                                .px_4()
                                                .py_2()
                                                .rounded_md()
                                                .cursor_pointer()
                                                .border_1()
                                                .border_color(rgb(0x4a443e))
                                                .bg(rgb(0x2c2723))
                                                .hover(|st| st.bg(rgb(0x3a342f)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_running = None;
                                                    cx.notify();
                                                }))
                                                .child(self.t("Cancelar")),
                                        ),
                                ),
                        ),
                )
            })
            .when(self.confirm_close, |d| {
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
                                .w(px(420.))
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
                                        .font_weight(FontWeight::BOLD)
                                        .text_size(px(16.))
                                        .child(self.t("Fechar no meio da instalação?")),
                                )
                                .child(
                                    div()
                                        .text_color(rgb(MUTED))
                                        .child(self.t("A instalação ainda está copiando arquivos. Fechar agora pode deixar o Toma incompleto.")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            div()
                                                .id("confirm-close-yes")
                                                .occlude()
                                                .px_4()
                                                .py_2()
                                                .rounded_md()
                                                .cursor_pointer()
                                                .bg(rgb(RED))
                                                .text_color(rgb(0xffffff))
                                                .font_weight(FontWeight::BOLD)
                                                .on_click(cx.listener(|_, _, window, cx| {
                                                    window.remove_window();
                                                    cx.quit();
                                                }))
                                                .child(self.t("Fechar mesmo assim")),
                                        )
                                        .child(
                                            div()
                                                .id("confirm-close-no")
                                                .occlude()
                                                .px_4()
                                                .py_2()
                                                .rounded_md()
                                                .cursor_pointer()
                                                .border_1()
                                                .border_color(rgb(0x4a443e))
                                                .bg(rgb(0x2c2723))
                                                .hover(|st| st.bg(rgb(0x3a342f)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_close = false;
                                                    cx.notify();
                                                }))
                                                .child(self.t("Continuar instalando")),
                                        ),
                                ),
                        ),
                )
            })
    }
}

fn main() {
    let args = parse_args();
    if let Some(folder) = &args.cleanup_folder {
        do_cleanup_folder(folder);
        return;
    }
    if let Some((dest, scope, backup)) = &args.cleanup {
        do_cleanup(dest, *scope, backup.as_ref());
        return;
    }
    if args.uninstall && args.quiet {
        let progress = Arc::new(Mutex::new(Progress {
            fraction: 0.0,
            label: String::new(),
            done: false,
            error: None,
            detail: None,
        }));
        let scope = args
            .scope
            .or_else(detect_installed_scope)
            .unwrap_or(InstallScope::CurrentUser);
        let lang = args.lang.unwrap_or_else(system_lang);
        // Todos os usuários sem elevação: relança elevado uma
        // única vez com os mesmos argumentos. Permissão
        // recusada sai com código de erro, nunca fingindo
        // sucesso.
        if scope == InstallScope::AllUsers && !is_elevated() {
            let relaunched = !args.elevated
                && relaunch_elevated(&[
                    "--uninstall".to_string(),
                    "--quiet".to_string(),
                    "--scope=all".to_string(),
                    "--elevated".to_string(),
                    format!("--lang={}", lang_code(lang)),
                ]);
            std::process::exit(if relaunched { 0 } else { 1 });
        }
        let _ = close_toma();
        let result = do_uninstall(scope, lang, &progress);
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    #[cfg(windows)]
    std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1");
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(860.), px(540.)), cx);
        let uninstall_title =
            args.uninstall || (exe_is_uninstaller() && detect_installed_scope().is_some());
        let title = tr(
            args.lang.unwrap_or_else(system_lang),
            if uninstall_title {
                "Desinstalar o Toma"
            } else {
                "Instalar o Toma"
            },
        )
        .to_string();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                is_resizable: true,
                window_min_size: Some(size(px(760.), px(480.))),
                ..Default::default()
            },
            |_, cx| cx.new(|cx| Installer::new(&args, cx)),
        )
        .expect("abrir o instalador do Toma");
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.activate(true);
    });
}
