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

#[cfg(windows)]
mod imp {
    use super::{JANELA, TRAZER_PARA_FRENTE, VISIBILIDADE_DESEJADA};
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
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn IsIconic(hwnd: Hwnd) -> i32;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn DwmSetWindowAttribute(hwnd: Hwnd, attr: u32, value: *const i32, size: u32) -> i32;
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
                return true;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let event_name = wide("Local\\TomaTrazerParaFrente");
                let event = OpenEventW(0x0002, 0, event_name.as_ptr());
                if event != 0 {
                    SetEvent(event);
                }
                return false;
            }
            let event_name = wide("Local\\TomaTrazerParaFrente");
            let event = CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr());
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

    extern "system" fn achar_janela(hwnd: Hwnd, _param: isize) -> i32 {
        unsafe {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == GetCurrentProcessId() && GetWindowTextLengthW(hwnd) > 0 {
                JANELA.store(hwnd, Ordering::SeqCst);
                return 0;
            }
            1
        }
    }

    fn janela() -> Hwnd {
        let cached = JANELA.load(Ordering::SeqCst);
        if cached != 0 {
            return cached;
        }
        unsafe {
            EnumWindows(achar_janela, 0);
        }
        JANELA.load(Ordering::SeqCst)
    }

    /// Esconde para a bandeja sem moldura: some da barra de
    /// tarefas, sem sombra e sem capturar clique.
    pub fn esconder_janela() {
        super::definir_visibilidade_desejada(false);
        let hwnd = janela();
        if hwnd != 0 {
            unsafe {
                let desligar: i32 = 1;
                DwmSetWindowAttribute(hwnd, 2, &desligar, 4);
                ShowWindow(hwnd, SW_HIDE);
            }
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
        }
    }

    /// Vigia do relógio lento: janela escondida de propósito que
    /// reapareceu sozinha volta a esconder na hora.
    pub fn vigia_visibilidade() {
        if !VISIBILIDADE_DESEJADA.load(Ordering::SeqCst) {
            let hwnd = janela();
            if hwnd != 0 && unsafe { IsWindowVisible(hwnd) } != 0 {
                esconder_janela();
            }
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
    instancia_unica, mostrar_janela, vigia_visibilidade,
};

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
