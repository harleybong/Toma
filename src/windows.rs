//! Padrões Windows provados nos apps irmãos de PC: instância
//! única que traz a janela existente para frente, janela
//! escondida na bandeja que nunca ressuscita com mudança de
//! tela, sem DirectComposition e sem moldura fantasma, nenhum
//! processo filho com janela de console.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

/// Visibilidade desejada da janela. A vigia reesconde qualquer
/// aparição sem pedido, para mudança de tela, sessão ou monitor
/// nunca ressuscitar janela escondida na bandeja.
pub static VISIBILIDADE_DESEJADA: AtomicBool = AtomicBool::new(true);
/// Segunda abertura pediu para trazer a janela para frente.
static TRAZER_PARA_FRENTE: AtomicBool = AtomicBool::new(false);
/// HWND da janela principal, achado uma vez pelo processo.
static JANELA: AtomicIsize = AtomicIsize::new(0);

pub fn definir_visibilidade_desejada(visivel: bool) {
    VISIBILIDADE_DESEJADA.store(visivel, Ordering::SeqCst);
}

pub fn visibilidade_desejada() -> bool {
    VISIBILIDADE_DESEJADA.load(Ordering::SeqCst)
}

/// Consome o pedido da segunda abertura, se houver.
pub fn pediu_para_frente() -> bool {
    TRAZER_PARA_FRENTE.swap(false, Ordering::SeqCst)
}

/// Sem DirectComposition, antes de criar a aplicação. Com ele a
/// janela escondida deixava moldura transparente com sombra
/// sobre a área de trabalho nos apps GPUI irmãos.
pub fn preparar_gpui_windows() {
    #[cfg(windows)]
    std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1");
}

/// Último reesconder da vigia, em milissegundos desde a
/// abertura do processo, para o log não virar enxurrada se
/// esconder falhar e a vigia tentar a cada 100 ms.
static ULTIMO_REESCONDER_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
static ABERTURA: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn ms_desde_abertura() -> u64 {
    ABERTURA
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// Log da janela sem depender do log do app: mesmo arquivo,
/// Vídeos/Toma/toma.log, com reserva ao lado do executável.
/// Nunca recebe código de pareamento nem dado da sessão.
pub fn log_janela(mensagem: &str) {
    let dir = std::env::var_os("USERPROFILE")
        .map(|home| std::path::PathBuf::from(home).join("Videos").join("Toma"))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()))
        });
    let Some(dir) = dir else { return };
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("toma.log"))
    {
        use std::io::Write;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(file, "[{secs}] {mensagem}");
    }
}

#[cfg(windows)]
mod imp {
    use super::{
        log_janela, ms_desde_abertura, JANELA, TRAZER_PARA_FRENTE, ULTIMO_REESCONDER_MS,
        VISIBILIDADE_DESEJADA,
    };
    use std::sync::atomic::Ordering;

    type Hwnd = isize;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SW_HIDE: i32 = 0;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    extern "system" {
        fn CreateMutexW(attrs: *const u8, owner: i32, name: *const u16) -> isize;
        fn CreateEventW(attrs: *const u8, manual: i32, initial: i32, name: *const u16) -> isize;
        fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
        fn SetEvent(handle: isize) -> i32;
        fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
        fn GetLastError() -> u32;
        fn EnumWindows(cb: extern "system" fn(Hwnd, isize) -> i32, param: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
        fn GetCurrentProcessId() -> u32;
        fn IsWindow(hwnd: Hwnd) -> i32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn IsIconic(hwnd: Hwnd) -> i32;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowTextW(hwnd: Hwnd, text: *mut u16, max: i32) -> i32;
        fn DwmSetWindowAttribute(hwnd: Hwnd, attr: u32, value: *const i32, size: u32) -> i32;
        fn SetConsoleCtrlHandler(
            handler: extern "system" fn(u32) -> i32,
            add: i32,
        ) -> i32;
        fn ShellExecuteW(
            hwnd: Hwnd,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Instância única de verdade: mutex nomeado decide quem é a
    /// primeira, evento nomeado avisa a primeira para trazer a
    /// janela para frente. A segunda encerra sem janela duplicada.
    pub fn instancia_unica() -> bool {
        unsafe {
            let mutex_name = wide("Local\\TomaInstanciaUnica");
            let mutex = CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr());
            if mutex == 0 {
                log_janela(
                    "instância única: mutex não foi criado, seguindo como primeira instância",
                );
                return true;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                // A primeira pode ainda estar entre criar o
                // mutex e criar o evento: tenta por 1 s antes
                // de desistir, senão a segunda abertura some
                // calada e a janela escondida na bandeja nunca
                // volta, parecendo que o Toma fechou.
                let event_name = wide("Local\\TomaTrazerParaFrente");
                for _ in 0..20 {
                    let event = OpenEventW(0x0002, 0, event_name.as_ptr());
                    if event != 0 {
                        SetEvent(event);
                        log_janela(
                            "segunda instância: sinalizei a primeira para trazer a janela e vou encerrar esta",
                        );
                        return false;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                log_janela(
                    "segunda instância: evento da primeira não apareceu em 1 s, encerrando esta sem sinalizar",
                );
                return false;
            }
            let event_name = wide("Local\\TomaTrazerParaFrente");
            let event = CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr());
            if event == 0 {
                log_janela(
                    "instância única: evento de trazer para frente não foi criado, segunda abertura não vai sinalizar",
                );
            }
            if event != 0 {
                std::thread::Builder::new()
                    .name("toma-instancia".to_string())
                    .spawn(move || loop {
                        if WaitForSingleObject(event, u32::MAX) == 0 {
                            TRAZER_PARA_FRENTE.store(true, Ordering::SeqCst);
                        } else {
                            break;
                        }
                    })
                    .ok();
            }
            true
        }
    }

    /// A janela principal é a do processo com título exato
    /// Toma. Título qualquer pegava o seletor de pasta, a
    /// janela da bandeja ou outra janela auxiliar do mesmo
    /// processo se a primeira chamada caísse com uma delas
    /// aberta, e o HWND errado ficava guardado para sempre:
    /// esconder, mostrar e a vigia passavam a agir na janela
    /// errada e a principal sumia ou não voltava.
    fn titulo_e_toma(hwnd: Hwnd) -> bool {
        unsafe {
            let mut buffer = [0u16; 16];
            let len = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
            len == 4 && String::from_utf16_lossy(&buffer[..4]) == "Toma"
        }
    }

    extern "system" fn achar_janela(hwnd: Hwnd, _param: isize) -> i32 {
        unsafe {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == GetCurrentProcessId() && titulo_e_toma(hwnd) {
                JANELA.store(hwnd, Ordering::SeqCst);
                return 0;
            }
            1
        }
    }

    fn janela() -> Hwnd {
        let cached = JANELA.load(Ordering::SeqCst);
        // HWND guardado só vale se a janela ainda existe e
        // continua sendo a principal: janela destruída pode
        // ter o número reusado por outra janela do sistema.
        if cached != 0 && unsafe { IsWindow(cached) } != 0 && titulo_e_toma(cached) {
            return cached;
        }
        JANELA.store(0, Ordering::SeqCst);
        unsafe {
            EnumWindows(achar_janela, 0);
        }
        JANELA.load(Ordering::SeqCst)
    }

    /// Esconde para a bandeja sem moldura: some da barra de
    /// tarefas, sem sombra e sem capturar clique. Processo
    /// continua vivo, é só a janela que some.
    pub fn esconder_janela() {
        super::definir_visibilidade_desejada(false);
        let hwnd = janela();
        if hwnd != 0 {
            unsafe {
                let desligar: i32 = 1;
                DwmSetWindowAttribute(hwnd, 2, &desligar, 4);
                ShowWindow(hwnd, SW_HIDE);
            }
        } else {
            log_janela("esconder para a bandeja: janela principal não encontrada");
        }
    }

    pub fn mostrar_janela() {
        super::definir_visibilidade_desejada(true);
        let hwnd = janela();
        if hwnd != 0 {
            unsafe {
                let religar: i32 = 0;
                DwmSetWindowAttribute(hwnd, 2, &religar, 4);
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                } else {
                    ShowWindow(hwnd, SW_SHOW);
                }
                SetForegroundWindow(hwnd);
            }
        } else {
            log_janela("mostrar a janela: janela principal não encontrada");
        }
    }

    /// Vigia do relógio lento: janela escondida de propósito
    /// que reapareceu sozinha, mudança de tela ou de sessão,
    /// volta a esconder. Duas exceções que eram o Toma
    /// sumindo sozinho: janela minimizada nunca é escondida
    /// pela vigia, minimizar é pedido da pessoa e janela
    /// minimizada continua visível para o Windows, então a
    /// vigia antiga escondia a minimizada e ela sumia da
    /// barra de tarefas parecendo fechada; e janela que
    /// voltou em primeiro plano foi a pessoa que trouxe, pela
    /// barra de tarefas ou Alt+Tab, então a visibilidade
    /// desejada acompanha em vez de brigar com ela.
    pub fn vigia_visibilidade() {
        if VISIBILIDADE_DESEJADA.load(Ordering::SeqCst) {
            return;
        }
        let hwnd = janela();
        if hwnd == 0 {
            return;
        }
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return;
            }
            if GetForegroundWindow() == hwnd {
                super::definir_visibilidade_desejada(true);
                log_janela(
                    "vigia: janela voltou em primeiro plano, visibilidade desejada agora é visível",
                );
                return;
            }
        }
        let agora = ms_desde_abertura();
        let ultimo = ULTIMO_REESCONDER_MS.load(Ordering::SeqCst);
        if agora.saturating_sub(ultimo) >= 5_000 {
            ULTIMO_REESCONDER_MS.store(agora, Ordering::SeqCst);
            log_janela("vigia: janela escondida reapareceu sem pedido, escondendo de novo");
        }
        esconder_janela();
    }

    extern "system" fn ao_receber_sinal(tipo: u32) -> i32 {
        // Só registra e devolve falso: quem encerra é o
        // comportamento padrão do Windows, mas nunca calado.
        let nome = match tipo {
            0 => "Ctrl+C",
            1 => "Ctrl+Break",
            2 => "fechar o console",
            5 => "logoff",
            6 => "desligar o Windows",
            _ => "sinal do sistema",
        };
        log_janela(&format!(
            "saída: sinal recebido ({nome}, código {tipo}), o Windows vai encerrar o Toma"
        ));
        0
    }

    /// Registra sinal do sistema no log de saída. App de
    /// janela sem console pode não receber Ctrl+C, mas
    /// logoff e desligamento passam por aqui quando há
    /// console associado; o resto dos caminhos de saída tem
    /// log próprio no app.
    pub fn instalar_log_de_sinal() {
        unsafe {
            SetConsoleCtrlHandler(ao_receber_sinal, 1);
        }
    }

    /// Abre endereço ou arquivo no programa padrão, sem cmd.
    pub fn abrir_no_sistema(alvo: &str) -> bool {
        unsafe {
            let op = wide("open");
            let file = wide(alvo);
            ShellExecuteW(
                0,
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOW,
            ) > 32
        }
    }

    /// Seletor de pasta moderno do Windows, o mesmo
    /// IFileOpenDialog com FOS_PICKFOLDERS do baixar do
    /// Chrome, sem cmd. Roda na thread própria de quem chama,
    /// com COM em apartamento único nela e sem janela dona:
    /// modal dentro do clique na thread da interface reentrava
    /// no GPUI e derrubava o app, mesmo com COM inicializado.
    /// O resultado volta por canal e o relógio lento aplica.
    /// Cancelar devolve None e não faz nada. A pasta inicial é
    /// a atual quando ela existe de verdade.
    pub fn escolher_pasta(titulo: &str, pasta_inicial: Option<&str>) -> Option<String> {
        use windows::core::PCWSTR;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{
            FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
            FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        };
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let resultado = (|| -> Option<String> {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let options = dialog.GetOptions().ok()?;
                dialog
                    .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                    .ok()?;
                let titulo_w = wide(titulo);
                let _ = dialog.SetTitle(PCWSTR(titulo_w.as_ptr()));
                if let Some(inicial) = pasta_inicial.filter(|p| std::path::Path::new(p).is_dir()) {
                    let inicial_w = wide(inicial);
                    if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                        PCWSTR(inicial_w.as_ptr()),
                        None,
                    ) {
                        let _ = dialog.SetFolder(&item);
                    }
                }
                // Cancelar é erro 0x800704C7 aqui: vira None,
                // igual a qualquer falha, e nada muda na tela.
                dialog.Show(None).ok()?;
                let item = dialog.GetResult().ok()?;
                let caminho = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let texto = caminho.to_string().ok();
                CoTaskMemFree(Some(caminho.0 as *const std::ffi::c_void));
                texto.filter(|t| !t.is_empty())
            })();
            if com.is_ok() {
                CoUninitialize();
            }
            resultado
        }
    }

    fn reg(args: &[&str]) -> Option<std::process::Output> {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("reg");
        cmd.args(args).creation_flags(CREATE_NO_WINDOW);
        cmd.output().ok()
    }

    const RUN_KEY: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const STARTUP_APPROVED: &str =
        "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

    /// Abrir com o Windows valendo de verdade, com leitura de
    /// volta e limpeza do estado desativado do Gerenciador de
    /// Tarefas.
    pub fn definir_autostart(ligar: bool) -> Result<(), String> {
        if ligar {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let valor = format!("\"{}\"", exe.display());
            let out = reg(&[
                "add", RUN_KEY, "/v", "Toma", "/t", "REG_SZ", "/d", &valor, "/f",
            ])
            .ok_or("não consegui falar com o registro do Windows")?;
            if !out.status.success() {
                return Err("o Windows recusou gravar o início automático".into());
            }
            let _ = reg(&["delete", STARTUP_APPROVED, "/v", "Toma", "/f"]);
            let leitura = reg(&["query", RUN_KEY, "/v", "Toma"])
                .ok_or("não consegui reler o início automático")?;
            if !String::from_utf8_lossy(&leitura.stdout).contains("Toma") {
                return Err("o início automático não ficou gravado".into());
            }
        } else {
            let _ = reg(&["delete", RUN_KEY, "/v", "Toma", "/f"]);
        }
        Ok(())
    }

    pub fn autostart_ligado() -> bool {
        match reg(&["query", RUN_KEY, "/v", "Toma"]) {
            Some(out) => out.status.success(),
            None => false,
        }
    }
}

#[cfg(windows)]
pub use imp::{
    abrir_no_sistema, autostart_ligado, definir_autostart, escolher_pasta, esconder_janela,
    instalar_log_de_sinal, instancia_unica, mostrar_janela, vigia_visibilidade,
};

#[cfg(not(windows))]
pub fn instalar_log_de_sinal() {}
#[cfg(not(windows))]
pub fn instancia_unica() -> bool {
    true
}
#[cfg(not(windows))]
pub fn esconder_janela() {
    definir_visibilidade_desejada(false);
}
#[cfg(not(windows))]
pub fn mostrar_janela() {
    definir_visibilidade_desejada(true);
}
#[cfg(not(windows))]
pub fn vigia_visibilidade() {}
#[cfg(not(windows))]
pub fn abrir_no_sistema(alvo: &str) -> bool {
    std::process::Command::new("xdg-open")
        .arg(alvo)
        .spawn()
        .is_ok()
}
#[cfg(not(windows))]
pub fn escolher_pasta(_titulo: &str, _pasta_inicial: Option<&str>) -> Option<String> {
    None
}
#[cfg(not(windows))]
pub fn definir_autostart(_ligar: bool) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub fn autostart_ligado() -> bool {
    false
}
