//! Padrões Windows provados nos apps irmãos de PC: instância
//! única que traz a janela existente para frente, janela
//! escondida na bandeja que nunca ressuscita com mudança de
//! tela, sem DirectComposition e sem moldura fantasma, nenhum
//! processo filho com janela de console.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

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

/// Abertura pelo início automático do Windows: a entrada do
/// registro grava `--autostart` e só ela, então abrir pelo
/// atalho nunca é confundido com abertura do login.
pub fn abertura_por_autostart() -> bool {
    std::env::args().any(|arg| arg == "--autostart")
}

/// Abertura pedindo para nascer minimizado, gravado só na
/// entrada de autostart quando a pessoa escolhe assim.
pub fn abertura_minimizada() -> bool {
    std::env::args().any(|arg| arg == "--minimized")
}

/// Prefixo do erro de autostart em instalação empacotada
/// (Microsoft Store), para a tela reconhecer e explicar sem
/// depender do texto inteiro.
pub const ERRO_AUTOSTART_LOJA: &str = "autostart-loja:";

/// Pressões do atalho global ainda não consumidas. Contador,
/// não booleano, para duas pisadas rápidas no pedal não
/// virarem uma só.
static ATALHO_PENDENTES: AtomicU32 = AtomicU32::new(0);

fn registrar_pressao_atalho() {
    let _ = ATALHO_PENDENTES.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
        Some(n.saturating_add(1).min(64))
    });
}

/// Consome uma pressão do atalho global, se houver. Quem
/// chama é o relógio da interface; a thread do atalho só
/// conta, nunca toca na interface.
pub fn atalho_global_pressionado() -> bool {
    ATALHO_PENDENTES
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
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
static ULTIMO_REESCONDER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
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
    rotacionar_log(&dir);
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

/// Rotação do log: acima de 1 MiB, o atual vira toma.log.1
/// (substituindo a reserva antiga) antes de anexar a linha
/// nova. O atual nunca é apagado sem reserva: se renomear
/// falhar, ele fica como está e o log só continua crescendo
/// até a próxima tentativa, em vez de sumir.
fn rotacionar_log(dir: &std::path::Path) {
    const LIMITE: u64 = 1024 * 1024;
    let atual = dir.join("toma.log");
    let tamanho = std::fs::metadata(&atual).map(|m| m.len()).unwrap_or(0);
    if tamanho <= LIMITE {
        return;
    }
    let reserva = dir.join("toma.log.1");
    // No Windows renomear por cima de arquivo existente
    // falha; a reserva antiga sai primeiro, o atual não.
    let _ = std::fs::remove_file(&reserva);
    let _ = std::fs::rename(&atual, &reserva);
}

/// Valor de uma consulta `reg query` para o tipo pedido,
/// por exemplo REG_SZ ou REG_BINARY. A saída do reg.exe é
/// `    Toma    REG_SZ    <valor>`; o valor é o resto da
/// linha depois do tipo, sem aparar o meio.
fn extrair_valor_reg(saida: &str, tipo: &str) -> Option<String> {
    for linha in saida.lines() {
        if let Some(pos) = linha.find(tipo) {
            let valor = linha[pos + tipo.len()..].trim();
            if !valor.is_empty() {
                return Some(valor.to_string());
            }
        }
    }
    None
}

/// StartupApproved\Run guarda REG_BINARY cujo primeiro byte
/// é 0x02 ligado e 0x03 desativado pelo Gerenciador de
/// Tarefas. Só 0x03 conta como desativado; qualquer outra
/// coisa não inventa estado.
fn startup_approved_desativado(hex: &str) -> bool {
    let limpo: String = hex.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    limpo.len() >= 2 && limpo[..2].eq_ignore_ascii_case("03")
}

/// O comando gravado na chave Run aponta para este
/// executável? Entrada velha de pasta temporária ou de outra
/// instalação não é autostart ligado de verdade. Comparação
/// sem caixa e com barra normalizada, caminho entre aspas ou
/// primeiro trecho até o espaço.
fn comando_aponta_para(comando: &str, exe: &std::path::Path) -> bool {
    let comando = comando.trim();
    let caminho = if let Some(resto) = comando.strip_prefix('"') {
        resto.split('"').next().unwrap_or("")
    } else {
        comando.split_whitespace().next().unwrap_or("")
    };
    let normalizar = |texto: &str| texto.replace('/', "\\").to_lowercase();
    !caminho.is_empty() && normalizar(caminho) == normalizar(&exe.display().to_string())
}

#[cfg(windows)]
mod imp {
    use super::{
        comando_aponta_para, extrair_valor_reg, log_janela, ms_desde_abertura,
        registrar_pressao_atalho, startup_approved_desativado, ERRO_AUTOSTART_LOJA, JANELA,
        TRAZER_PARA_FRENTE, ULTIMO_REESCONDER_MS, VISIBILIDADE_DESEJADA,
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
        fn AllowSetForegroundWindow(pid: u32) -> i32;
        fn BringWindowToTop(hwnd: Hwnd) -> i32;
        fn AttachThreadInput(attach: u32, attach_to: u32, attach_flag: i32) -> i32;
        fn GetCurrentThreadId() -> u32;
        fn FlashWindowEx(info: *const FlashWInfo) -> i32;
        fn RegisterHotKey(hwnd: Hwnd, id: i32, modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: Hwnd, id: i32) -> i32;
        fn GetMessageW(msg: *mut u8, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn PostThreadMessageW(thread_id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn GetCurrentPackageFullName(length: *mut u32, full_name: *mut u16) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, text: *mut u16, max: i32) -> i32;
        fn DwmSetWindowAttribute(hwnd: Hwnd, attr: u32, value: *const i32, size: u32) -> i32;
        fn SetConsoleCtrlHandler(handler: extern "system" fn(u32) -> i32, add: i32) -> i32;
        fn ShellExecuteW(
            hwnd: Hwnd,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }

    #[repr(C)]
    struct FlashWInfo {
        cb_size: u32,
        hwnd: Hwnd,
        flags: u32,
        count: u32,
        timeout: u32,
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
                        // Quem acabou de abrir tem o direito de
                        // primeiro plano e a primeira instância,
                        // escondida na bandeja, não: sem ceder
                        // esse direito, o SetForegroundWindow
                        // dela é recusado em silêncio e a janela
                        // só pisca na barra de tarefas.
                        // ASFW_ANY (0xFFFF_FFFF) cede para
                        // qualquer processo porque o PID da
                        // primeira não é conhecido aqui; a
                        // janela dela é a única que vai tentar
                        // na sequência do evento.
                        let cedeu = AllowSetForegroundWindow(0xFFFF_FFFF);
                        SetEvent(event);
                        log_janela(&format!(
                            "segunda instância: cedi o primeiro plano (AllowSetForegroundWindow={}), sinalizei a primeira e vou encerrar esta",
                            if cedeu != 0 { "ok" } else { "recusado" }
                        ));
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
        if hwnd == 0 {
            log_janela("mostrar a janela: janela principal não encontrada");
            return;
        }
        unsafe {
            let religar: i32 = 0;
            DwmSetWindowAttribute(hwnd, 2, &religar, 4);
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            BringWindowToTop(hwnd);
            // Primeiro plano de verdade, em escada: o pedido
            // direto primeiro (a segunda instância cedeu o
            // direito com AllowSetForegroundWindow); se o
            // Windows recusar, anexar a fila de entrada à
            // thread da janela em primeiro plano libera o
            // pedido, e desanexar logo em seguida devolve as
            // filas ao normal; se nem assim, piscar na barra
            // de tarefas até a pessoa clicar, nunca fingir
            // que trouxe. Sem HWND_TOPMOST: janela sempre no
            // topo é moldura fantasma esperando acontecer.
            let mut metodo = "direto";
            SetForegroundWindow(hwnd);
            if GetForegroundWindow() != hwnd {
                let frente = GetForegroundWindow();
                let mut thread_frente: u32 = 0;
                if frente != 0 {
                    GetWindowThreadProcessId(frente, &mut thread_frente);
                }
                let minha = GetCurrentThreadId();
                if thread_frente != 0
                    && thread_frente != minha
                    && AttachThreadInput(minha, thread_frente, 1) != 0
                {
                    metodo = "AttachThreadInput";
                    BringWindowToTop(hwnd);
                    SetForegroundWindow(hwnd);
                    AttachThreadInput(minha, thread_frente, 0);
                }
            }
            let veio = GetForegroundWindow() == hwnd;
            if !veio {
                metodo = "FlashWindowEx";
                // FLASHW_ALL | FLASHW_TIMERNOFG: pisca até
                // vir para o primeiro plano.
                let info = FlashWInfo {
                    cb_size: std::mem::size_of::<FlashWInfo>() as u32,
                    hwnd,
                    flags: 0x0000_0003 | 0x0000_000C,
                    count: 0,
                    timeout: 0,
                };
                FlashWindowEx(&info);
            }
            log_janela(&format!(
                "mostrar a janela: primeiro plano={}, método={metodo}",
                if veio { "sim" } else { "não, piscando" }
            ));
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

    /// Processo com identidade de pacote (MSIX da Microsoft
    /// Store), pelo mesmo código de GetCurrentPackageFullName
    /// que update.rs usa: 122 com buffer nulo é empacotado.
    pub fn autostart_empacotado() -> bool {
        let mut tamanho = 0u32;
        let codigo = unsafe { GetCurrentPackageFullName(&mut tamanho, std::ptr::null_mut()) };
        codigo == 122
    }

    fn valor_run() -> Option<String> {
        let out = reg(&["query", RUN_KEY, "/v", "Toma"])?;
        if !out.status.success() {
            return None;
        }
        extrair_valor_reg(&String::from_utf8_lossy(&out.stdout), "REG_SZ")
    }

    fn desativado_no_gerenciador() -> bool {
        match reg(&["query", STARTUP_APPROVED, "/v", "Toma"]) {
            Some(out) if out.status.success() => {
                extrair_valor_reg(&String::from_utf8_lossy(&out.stdout), "REG_BINARY")
                    .map(|hex| startup_approved_desativado(&hex))
                    .unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Estado real do início automático, não a intenção:
    /// entrada na chave Run apontando para este executável
    /// (entrada velha de pasta temporária ou de outra
    /// instalação não conta) e sem o desativado do
    /// Gerenciador de Tarefas em StartupApproved. Empacotado,
    /// a chave Run é virtualizada e não prova nada, então
    /// devolve falso em vez de fingir; quem explica é
    /// definir_autostart_com_opcoes, com o erro nomeado.
    pub fn autostart_ligado() -> bool {
        if autostart_empacotado() {
            return false;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        match valor_run() {
            Some(comando) => comando_aponta_para(&comando, &exe) && !desativado_no_gerenciador(),
            None => false,
        }
    }

    /// Abrir com o Windows valendo de verdade. O comando
    /// gravado leva `--autostart` sempre e `--minimized` só
    /// quando pedido, para iniciar minimizado ser só do
    /// autostart, nunca da abertura pelo atalho. Leitura de
    /// volta confere o valor exato gravado, não só conter o
    /// nome, e ligar limpa o desativado do Gerenciador de
    /// Tarefas; desligar remove Run e StartupApproved e
    /// confere que sumiu.
    ///
    /// Empacotado (MSIX): a tarefa declarada no manifesto é
    /// TomaStartup, mas ligar pela API WinRT StartupTask
    /// exige a feature ApplicationModel do crate windows,
    /// que o Cargo.toml não tem, e mexer nela não é desta
    /// frente. Fingir pela chave Run virtualizada seria
    /// mentir o estado, então o caminho escolhido é abrir
    /// Configurações, Aplicativos, Inicialização
    /// (ms-settings:startupapps), onde a pessoa liga a
    /// tarefa do pacote, e devolver o erro nomeado
    /// ERRO_AUTOSTART_LOJA para a tela explicar. Quando a
    /// feature entrar, esta função troca para a API sem
    /// mudar a assinatura.
    pub fn definir_autostart_com_opcoes(ligar: bool, minimizado: bool) -> Result<(), String> {
        if autostart_empacotado() {
            abrir_no_sistema("ms-settings:startupapps");
            return Err(format!(
                "{ERRO_AUTOSTART_LOJA} nesta instalação da Microsoft Store quem manda no início com o Windows é a tarefa do pacote: abri Configurações, Aplicativos, Inicialização para ligar ou desligar o Toma por lá"
            ));
        }
        if ligar {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut valor = format!("\"{}\" --autostart", exe.display());
            if minimizado {
                valor.push_str(" --minimized");
            }
            let out = reg(&[
                "add", RUN_KEY, "/v", "Toma", "/t", "REG_SZ", "/d", &valor, "/f",
            ])
            .ok_or("não consegui falar com o registro do Windows")?;
            if !out.status.success() {
                return Err("o Windows recusou gravar o início automático".into());
            }
            let _ = reg(&["delete", STARTUP_APPROVED, "/v", "Toma", "/f"]);
            match valor_run() {
                Some(lido) if lido == valor => {}
                Some(lido) => {
                    return Err(format!(
                        "o início automático não ficou como gravado: relido \"{lido}\""
                    ))
                }
                None => return Err("o início automático não ficou gravado".into()),
            }
            if desativado_no_gerenciador() {
                return Err(
                    "o início automático segue desativado pelo Gerenciador de Tarefas".into(),
                );
            }
        } else {
            let _ = reg(&["delete", RUN_KEY, "/v", "Toma", "/f"]);
            let _ = reg(&["delete", STARTUP_APPROVED, "/v", "Toma", "/f"]);
            if valor_run().is_some() {
                return Err("o início automático não saiu do registro".into());
            }
        }
        Ok(())
    }

    /// Assinatura antiga, para quem ainda chama sem a opção
    /// de minimizado. Liga sem `--minimized`; a tela nova
    /// chama definir_autostart_com_opcoes.
    #[allow(dead_code)]
    pub fn definir_autostart(ligar: bool) -> Result<(), String> {
        definir_autostart_com_opcoes(ligar, false)
    }

    struct AtalhoAtivo {
        modifiers: u32,
        vk: u32,
        thread_id: u32,
        thread: std::thread::JoinHandle<()>,
    }

    static ATALHO: std::sync::Mutex<Option<AtalhoAtivo>> = std::sync::Mutex::new(None);
    const MOD_NOREPEAT: u32 = 0x4000;
    const WM_HOTKEY: u32 = 0x0312;
    const WM_QUIT: u32 = 0x0012;
    const ERROR_HOTKEY_ALREADY_REGISTERED: u32 = 1409;

    fn parar_atalho(ativo: AtalhoAtivo) {
        unsafe {
            PostThreadMessageW(ativo.thread_id, WM_QUIT, 0, 0);
        }
        let _ = ativo.thread.join();
    }

    /// Atalho global (pedal, tecla de mídia, combinação) em
    /// thread própria com RegisterHotKey sem janela: HWND
    /// nulo entrega WM_HOTKEY na fila da thread, então não
    /// nasce janela visível nem oculta. MOD_NOREPEAT sempre:
    /// segurar a tecla é uma pressão só. Re-registrar a
    /// mesma combinação é sucesso sem trocar nada; combinação
    /// nova só aposenta a anterior depois de registrar, para
    /// erro não deixar a pessoa sem atalho nenhum. Tecla já
    /// tomada por outro programa devolve erro nomeado com o
    /// código 1409. modifiers e vk chegam prontos de quem
    /// chama (MOD_ALT 0x1, MOD_CONTROL 0x2, MOD_SHIFT 0x4,
    /// MOD_WIN 0x8, vk no código virtual do Windows).
    pub fn registrar_atalho_global(modifiers: u32, vk: u32) -> Result<(), String> {
        if vk == 0 {
            return Err("atalho global sem tecla (vk zero)".into());
        }
        let mut slot = ATALHO.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(atual) = slot.as_ref() {
            if atual.modifiers == modifiers && atual.vk == vk {
                return Ok(());
            }
        }
        let (tx, rx) = std::sync::mpsc::channel::<Result<u32, u32>>();
        let thread = std::thread::Builder::new()
            .name("toma-atalho".to_string())
            .spawn(move || unsafe {
                let registrado = RegisterHotKey(0, 1, modifiers | MOD_NOREPEAT, vk);
                if registrado == 0 {
                    let _ = tx.send(Err(GetLastError()));
                    return;
                }
                let _ = tx.send(Ok(GetCurrentThreadId()));
                // MSG do Windows cabe em 48 bytes; buffer
                // folgado e a mensagem lida no deslocamento
                // do campo message (depois do HWND), sem
                // depender de feature nova do crate windows.
                loop {
                    let mut msg = [0u8; 64];
                    let retorno = GetMessageW(msg.as_mut_ptr(), 0, 0, 0);
                    if retorno <= 0 {
                        break;
                    }
                    let mensagem = u32::from_ne_bytes([msg[8], msg[9], msg[10], msg[11]]);
                    if mensagem == WM_HOTKEY {
                        registrar_pressao_atalho();
                    }
                }
                UnregisterHotKey(0, 1);
            })
            .map_err(|e| format!("não consegui criar a thread do atalho global: {e}"))?;
        match rx.recv_timeout(std::time::Duration::from_secs(2)) {
            Ok(Ok(thread_id)) => {
                if let Some(anterior) = slot.take() {
                    parar_atalho(anterior);
                }
                *slot = Some(AtalhoAtivo {
                    modifiers,
                    vk,
                    thread_id,
                    thread,
                });
                log_janela(&format!(
                    "atalho global registrado: modifiers={modifiers:#x} vk={vk:#x}"
                ));
                Ok(())
            }
            Ok(Err(ERROR_HOTKEY_ALREADY_REGISTERED)) => {
                let _ = thread.join();
                Err(
                    "atalho global já está em uso por outro programa (erro 1409): escolha outra tecla ou combinação"
                        .into(),
                )
            }
            Ok(Err(codigo)) => {
                let _ = thread.join();
                Err(format!(
                    "o Windows recusou registrar o atalho global (erro {codigo})"
                ))
            }
            Err(_) => Err("o registro do atalho global não respondeu".into()),
        }
    }

    /// Remove o atalho global e encerra a thread dele.
    /// Chamar sem atalho registrado não faz nada.
    pub fn remover_atalho_global() {
        let mut slot = ATALHO.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ativo) = slot.take() {
            parar_atalho(ativo);
            log_janela("atalho global removido");
        }
    }
}

#[cfg(windows)]
pub use imp::{
    abrir_no_sistema, autostart_empacotado, autostart_ligado, definir_autostart,
    definir_autostart_com_opcoes, escolher_pasta, esconder_janela, instalar_log_de_sinal,
    instancia_unica, mostrar_janela, registrar_atalho_global, remover_atalho_global,
    vigia_visibilidade,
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
#[allow(dead_code)]
pub fn definir_autostart(_ligar: bool) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub fn autostart_ligado() -> bool {
    false
}
#[cfg(not(windows))]
pub fn autostart_empacotado() -> bool {
    false
}
#[cfg(not(windows))]
pub fn definir_autostart_com_opcoes(_ligar: bool, _minimizado: bool) -> Result<(), String> {
    Ok(())
}
#[cfg(not(windows))]
pub fn registrar_atalho_global(_modifiers: u32, _vk: u32) -> Result<(), String> {
    Err("atalho global só existe no Windows".into())
}
#[cfg(not(windows))]
pub fn remover_atalho_global() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reg_query_extrai_valor_exato() {
        let saida = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\r\n    Toma    REG_SZ    \"C:\\Program Files\\Toma\\Toma.exe\" --autostart --minimized\r\n";
        assert_eq!(
            extrair_valor_reg(saida, "REG_SZ").as_deref(),
            Some("\"C:\\Program Files\\Toma\\Toma.exe\" --autostart --minimized")
        );
        assert_eq!(extrair_valor_reg(saida, "REG_BINARY"), None);
    }

    #[test]
    fn startup_approved_so_03_desativa() {
        assert!(startup_approved_desativado("0300000000000000"));
        assert!(!startup_approved_desativado("0200000000000000"));
        assert!(!startup_approved_desativado(""));
        assert!(!startup_approved_desativado("lixo"));
    }

    #[test]
    fn comando_velho_nao_conta_como_ligado() {
        let exe = std::path::Path::new("C:\\Program Files\\Toma\\Toma.exe");
        assert!(comando_aponta_para(
            "\"C:\\Program Files\\Toma\\Toma.exe\" --autostart",
            exe
        ));
        assert!(comando_aponta_para(
            "\"c:/program files/toma/toma.exe\" --autostart --minimized",
            exe
        ));
        assert!(!comando_aponta_para(
            "\"C:\\Users\\x\\AppData\\Local\\Temp\\Toma.exe\" --autostart",
            exe
        ));
        assert!(!comando_aponta_para("", exe));
    }

    #[test]
    fn rotacao_guarda_reserva_e_nunca_apaga_sem_ela() {
        let dir = std::env::temp_dir().join(format!("toma-log-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("toma.log"), vec![b'x'; 1024 * 1024 + 1]).unwrap();
        std::fs::write(dir.join("toma.log.1"), b"reserva antiga").unwrap();
        rotacionar_log(&dir);
        assert!(!dir.join("toma.log").exists());
        assert_eq!(
            std::fs::metadata(dir.join("toma.log.1")).unwrap().len(),
            1024 * 1024 + 1
        );
        // Abaixo do limite não mexe em nada.
        std::fs::write(dir.join("toma.log"), b"curto").unwrap();
        rotacionar_log(&dir);
        assert_eq!(std::fs::read(dir.join("toma.log")).unwrap(), b"curto");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pressao_de_atalho_consome_uma_por_vez() {
        registrar_pressao_atalho();
        registrar_pressao_atalho();
        assert!(atalho_global_pressionado());
        assert!(atalho_global_pressionado());
        assert!(!atalho_global_pressionado());
    }
}
