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

fn has_payload() -> bool {
    PAYLOAD.iter().all(|(_, data)| !data.is_empty())
}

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
    cleanup: Option<(PathBuf, InstallScope)>,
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
            "--cleanup" => {
                if i + 2 < raw.len() {
                    let scope = if raw[i + 2] == "all" {
                        InstallScope::AllUsers
                    } else {
                        InstallScope::CurrentUser
                    };
                    args.cleanup = Some((PathBuf::from(&raw[i + 1]), scope));
                    i += 2;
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

    fn start_install(&mut self, cx: &mut Context<Self>) {
        // Nunca instalar por cima com o Toma aberto: o Windows
        // trava o executavel em uso e a instalacao antiga fica.
        if toma_running() {
            self.confirm_running = Some(PendingClose::Install);
            cx.notify();
            return;
        }
        // Todos os usuários sem administrador: relança elevado
        // com as mesmas escolhas e fecha esta janela. Sem cmd.
        if self.scope == InstallScope::AllUsers && !is_admin() && !self.elevated {
            let mut extra = vec![
                "--scope=all".to_string(),
                "--elevated".to_string(),
                format!(
                    "--lang={}",
                    match self.lang {
                        Lang::Pt => "pt",
                        Lang::En => "en",
                        Lang::Es => "es",
                    }
                ),
            ];
            if self.update {
                extra.push("--update".to_string());
            }
            if !self.desktop_shortcut {
                extra.push("--desktop=0".to_string());
            }
            if !self.start_menu_shortcut {
                extra.push("--startmenu=0".to_string());
            }
            if relaunch_elevated(&extra) {
                cx.quit();
                return;
            }
        }
        self.step = Step::Installing;
        let progress = Arc::clone(&self.progress);
        let scope = self.scope;
        let desktop = self.desktop_shortcut;
        let start_menu = self.start_menu_shortcut;
        let lang = self.lang;
        std::thread::Builder::new()
            .name("toma-instalar".to_string())
            .spawn(move || {
                let result = do_install(scope, desktop, start_menu, lang, &progress);
                if let Ok(mut slot) = progress.lock() {
                    slot.done = true;
                    slot.fraction = 1.0;
                    match result {
                        Ok(detail) => slot.detail = Some(detail),
                        Err(e) => slot.error = Some(e),
                    }
                }
            })
            .ok();
    }

    fn start_uninstall(&mut self, cx: &mut Context<Self>) {
        if toma_running() {
            self.confirm_running = Some(PendingClose::Uninstall);
            cx.notify();
            return;
        }
        self.step = Step::Uninstalling;
        let progress = Arc::clone(&self.progress);
        let scope = self.scope;
        let lang = self.lang;
        std::thread::Builder::new()
            .name("toma-desinstalar".to_string())
            .spawn(move || {
                let result = do_uninstall(scope, lang, &progress);
                if let Ok(mut slot) = progress.lock() {
                    slot.done = true;
                    slot.fraction = 1.0;
                    slot.error = result.err();
                }
            })
            .ok();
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

fn is_admin() -> bool {
    #[cfg(windows)]
    {
        extern "system" {
            fn IsUserAnAdmin() -> i32;
        }
        unsafe { IsUserAnAdmin() != 0 }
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

/// Limpa autostart legado e apontando para pasta temporária ou
/// de download, mantendo só o da instalação atual.
fn clean_autostart(keep_folder: &str) {
    for hive_name in ["HKCU", "HKLM"] {
        let run = format!("{hive_name}\\Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        if let Some(out) = run_hidden("reg", &["query", &run]) {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let low = line.to_lowercase();
                let is_toma = low.contains("toma") || low.contains("mousefree");
                let legacy = low.contains("\\temp\\")
                    || low.contains("downloads")
                    || low.contains("mousefree");
                if is_toma && legacy && !low.contains(&keep_folder.to_lowercase()) {
                    if let Some(name) = line.split_whitespace().next() {
                        let _ = run_hidden("reg", &["delete", &run, "/v", name, "/f"]);
                    }
                }
            }
        }
    }
}

fn remove_scope_install(scope: InstallScope) -> Result<(), String> {
    let folder = PathBuf::from(folder_for(scope));
    let (desktop, start) = shortcut_paths(scope);
    let _ = std::fs::remove_file(&desktop);
    let _ = std::fs::remove_file(&start);
    let _ = run_hidden("reg", &["delete", &uninstall_key(scope), "/f"]);
    if folder.exists() {
        std::fs::remove_dir_all(&folder)
            .map_err(|e| format!("remover {}: {e}", folder.display()))?;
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
    // Sem duplicar: instalação no outro escopo sai antes, ou a
    // instalação para com motivo se não der para remover.
    let other = other_scope(scope);
    let other_folder = PathBuf::from(folder_for(other));
    if other_folder.join("Toma.exe").exists() {
        set_progress(
            progress,
            0.05,
            tr(lang, "Removendo a instalação anterior").to_string(),
        );
        remove_scope_install(other)?;
    }
    std::fs::create_dir_all(&dest).map_err(|e| format!("criar a pasta: {e}"))?;
    let here = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let total_compressed: u64 = PAYLOAD.iter().map(|(_, data)| data.len() as u64).sum();
    let mut done_compressed: u64 = 0;
    let mut installed_bytes: u64 = 0;
    for (name, data) in PAYLOAD {
        let label = format!("{} {name}", tr(lang, "Copiando"));
        let target = dest.join(name);
        if !data.is_empty() {
            let base = 0.08 + 0.72 * (done_compressed as f32 / total_compressed.max(1) as f32);
            let span = 0.72 * (data.len() as f32 / total_compressed.max(1) as f32);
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
            // Escreve ao lado e so troca no fim: falha no meio
            // nao deixa arquivo pela metade nem mistura versoes.
            let tmp = dest.join(format!("{name}.novo"));
            let mut file = std::fs::File::create(&tmp).map_err(|e| format!("criar {name}: {e}"))?;
            let written = std::io::copy(&mut decoder, &mut file)
                .map_err(|e| format!("copiar {name}: {e}"))?;
            file.flush().ok();
            drop(file);
            std::fs::rename(&tmp, &target).map_err(|e| format!("trocar {name} pelo novo: {e}"))?;
            installed_bytes += written;
            done_compressed += data.len() as u64;
        } else {
            // Sem carga embutida: arquivos ao lado do instalador.
            let source = here.join(name);
            if source.exists() {
                set_progress(progress, 0.4, label);
                let tmp = dest.join(format!("{name}.novo"));
                installed_bytes +=
                    std::fs::copy(&source, &tmp).map_err(|e| format!("copiar {name}: {e}"))?;
                std::fs::rename(&tmp, &target)
                    .map_err(|e| format!("trocar {name} pelo novo: {e}"))?;
            } else if *name == "Toma.exe" || *name == "ffmpeg.exe" {
                return Err(tr(
                    lang,
                    "O Toma.exe não está embutido nem ao lado do instalador. Baixe o instalador completo e tente de novo.",
                )
                .to_string());
            }
        }
    }
    // Desinstalador próprio na pasta, cópia deste instalador.
    let uninstaller = dest.join("Toma-Desinstalador.exe");
    if let Ok(exe) = std::env::current_exe() {
        if exe != uninstaller {
            let tmp = dest.join("Toma-Desinstalador.exe.novo");
            std::fs::copy(&exe, &tmp).map_err(|e| format!("copiar o desinstalador: {e}"))?;
            std::fs::rename(&tmp, &uninstaller)
                .map_err(|e| format!("trocar o desinstalador pelo novo: {e}"))?;
        }
    }
    set_progress(progress, 0.85, tr(lang, "Criando atalhos").to_string());
    let target = dest.join("Toma.exe");
    let (desktop_link, start_link) = shortcut_paths(scope);
    if desktop {
        make_shortcut(&desktop_link, &target)?;
    } else {
        let _ = std::fs::remove_file(&desktop_link);
    }
    if start_menu {
        make_shortcut(&start_link, &target)?;
    } else {
        let _ = std::fs::remove_file(&start_link);
    }
    set_progress(
        progress,
        0.93,
        tr(lang, "Registrando o desinstalador").to_string(),
    );
    let scope_arg = match scope {
        InstallScope::CurrentUser => "--scope=user",
        InstallScope::AllUsers => "--scope=all",
    };
    let key = uninstall_key(scope);
    let values: Vec<(&str, String)> = vec![
        ("DisplayName", "Toma".to_string()),
        ("DisplayVersion", toma_core::VERSION.to_string()),
        ("DisplayIcon", target.display().to_string()),
        ("InstallLocation", dest.display().to_string()),
        (
            "UninstallString",
            format!("\"{}\" --uninstall {scope_arg}", uninstaller.display()),
        ),
        (
            "QuietUninstallString",
            format!(
                "\"{}\" --uninstall --quiet {scope_arg}",
                uninstaller.display()
            ),
        ),
        ("EstimatedSize", (installed_bytes / 1024).to_string()),
    ];
    for (name, value) in values {
        let kind = if name == "EstimatedSize" {
            "REG_DWORD"
        } else {
            "REG_SZ"
        };
        if !reg_ok(&["add", &key, "/v", name, "/t", kind, "/d", &value, "/f"]) {
            return Err(format!("registrar {name} no desinstalador falhou"));
        }
    }
    for name in ["NoModify", "NoRepair"] {
        let _ = reg_ok(&["add", &key, "/v", name, "/t", "REG_DWORD", "/d", "1", "/f"]);
    }
    clean_autostart(&dest.display().to_string());
    // Conferencia final: o Toma.exe instalado tem que ser byte a
    // byte o da carga deste instalador, com hash e versao
    // mostrados na conclusao. Divergiu, a instalacao acusa.
    set_progress(progress, 0.97, tr(lang, "Preparando").to_string());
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
    let installed = std::fs::read(&target).map_err(|e| format!("ler o Toma.exe instalado: {e}"))?;
    if installed != expected {
        return Err(tr(
            lang,
            "O executável instalado não confere com o instalador. Feche o Toma e instale de novo.",
        )
        .to_string());
    }
    use sha2::Digest;
    let digest = sha2::Sha256::digest(&installed);
    let hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    // Registro de desinstalacao lido de volta: versao e comando.
    let registered = run_hidden("reg", &["query", &key])
        .map(|out| String::from_utf8_lossy(&out.stdout).to_string())
        .unwrap_or_default();
    if !registered.contains(toma_core::VERSION)
        || !registered.contains("--uninstall")
        || !registered.contains("Toma-Desinstalador.exe")
    {
        return Err("registrar o desinstalador nao conferiu na leitura de volta".to_string());
    }
    set_progress(progress, 1.0, tr(lang, "Concluir").to_string());
    Ok(format!(
        "{}: {} · SHA-256 {}…",
        tr(lang, "Versão instalada e conferida"),
        toma_core::VERSION,
        &hash[..16]
    ))
}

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
    let (desktop, start) = shortcut_paths(scope);
    let _ = std::fs::remove_file(&desktop);
    let _ = std::fs::remove_file(&start);
    let _ = run_hidden("reg", &["delete", &uninstall_key(scope), "/f"]);
    // Autostart apontando para esta pasta sai junto.
    for hive_name in ["HKCU", "HKLM"] {
        let run = format!("{hive_name}\\Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        if let Some(out) = run_hidden("reg", &["query", &run, "/v", "Toma"]) {
            let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
            if text.contains(&dest.display().to_string().to_lowercase()) {
                let _ = run_hidden("reg", &["delete", &run, "/v", "Toma", "/f"]);
            }
        }
    }
    set_progress(progress, 0.5, tr(lang, "Removendo arquivos").to_string());
    if dest.exists() {
        if let Ok(entries) = std::fs::read_dir(&dest) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .file_name()
                    .map(|n| n == "Toma-Desinstalador.exe")
                    .unwrap_or(false)
                {
                    continue;
                }
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
    // O desinstalador não apaga a si mesmo rodando: cópia
    // temporária termina o serviço depois que esta janela fechar.
    if let Ok(exe) = std::env::current_exe() {
        let temp =
            std::env::temp_dir().join(format!("Toma-desinstalar-{}.exe", std::process::id()));
        if std::fs::copy(&exe, &temp).is_ok() {
            let mut cmd = std::process::Command::new(&temp);
            no_window(&mut cmd);
            cmd.arg("--cleanup").arg(&dest).arg(match scope {
                InstallScope::CurrentUser => "user",
                InstallScope::AllUsers => "all",
            });
            let _ = cmd.spawn();
        }
    }
    set_progress(progress, 1.0, tr(lang, "Concluir").to_string());
    Ok(())
}

/// Limpeza final fora da pasta instalada, sem janela.
fn do_cleanup(dest: &PathBuf, scope: InstallScope) {
    std::thread::sleep(Duration::from_millis(900));
    for _ in 0..40 {
        if !dest.exists() || std::fs::remove_dir_all(dest).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let (desktop, start) = shortcut_paths(scope);
    let _ = std::fs::remove_file(&desktop);
    let _ = std::fs::remove_file(&start);
    let _ = run_hidden("reg", &["delete", &uninstall_key(scope), "/f"]);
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
    if let Some((dest, scope)) = &args.cleanup {
        do_cleanup(dest, *scope);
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
        let _ = close_toma();
        let _ = do_uninstall(scope, args.lang.unwrap_or_else(system_lang), &progress);
        return;
    }
    let _ = has_payload();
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
