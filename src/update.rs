//! Atualização dentro do app, sem brigar com a origem.
//!
//! Instalação da Microsoft Store, com identidade de pacote,
//! atualiza pela Loja: abre a Microsoft Store e nunca baixa
//! instalador do GitHub por cima do pacote, igual ao Perin.
//! Fora da Loja, verifica a última release do GitHub
//! harleybong/toma, compara a versão, baixa o asset do
//! instalador de verdade com progresso, confere o tamanho e
//! abre o instalador baixado sem cmd, passando o escopo da
//! instalação atual para nunca duplicar nem trocar de escopo
//! em silêncio. Sem SDK pesado: usa o curl que já vem no
//! Windows, escondido, sem janela de console.

use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use toma_core::InstallScope;

#[derive(Clone, Debug, PartialEq)]
pub enum UpdatePhase {
    Idle,
    Checking,
    UpToDate,
    Downloading {
        tag: String,
        percent: u32,
    },
    Ready {
        tag: String,
        path: PathBuf,
    },
    /// Instalação da Microsoft Store: a Loja foi aberta e
    /// nada foi baixado do GitHub.
    StoreOpened,
    Failed {
        message: String,
    },
}

pub struct UpdateShared {
    pub phase: Mutex<UpdatePhase>,
}

impl UpdateShared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            phase: Mutex::new(UpdatePhase::Idle),
        })
    }
    pub fn phase(&self) -> UpdatePhase {
        self.phase
            .lock()
            .map(|p| p.clone())
            .unwrap_or(UpdatePhase::Idle)
    }
    fn set(&self, phase: UpdatePhase) {
        if let Ok(mut slot) = self.phase.lock() {
            *slot = phase;
        }
    }
}

fn no_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
}

/// Origem da instalação pelo código de
/// GetCurrentPackageFullName, do jeito que a Microsoft
/// documenta e igual ao Perin: sem buffer, 122
/// (ERROR_INSUFFICIENT_BUFFER) é processo com identidade de
/// pacote, 15700 (APPMODEL_ERROR_NO_PACKAGE) é processo sem
/// pacote e qualquer outro código é erro, nunca chute de sem
/// pacote. Fonte: Microsoft Learn, Detect package identity
/// and runtime context.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OrigemInstalacao {
    Pacote,
    SemPacote,
    Desconhecida(i32),
}

fn classificar_codigo_pacote(codigo: i32) -> OrigemInstalacao {
    match codigo {
        122 => OrigemInstalacao::Pacote,
        15700 => OrigemInstalacao::SemPacote,
        outro => OrigemInstalacao::Desconhecida(outro),
    }
}

pub fn origem_instalacao() -> OrigemInstalacao {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentPackageFullName(length: *mut u32, full_name: *mut u16) -> i32;
        }
        let mut tamanho = 0u32;
        let codigo = unsafe { GetCurrentPackageFullName(&mut tamanho, std::ptr::null_mut()) };
        classificar_codigo_pacote(codigo)
    }
    #[cfg(not(windows))]
    {
        OrigemInstalacao::SemPacote
    }
}

pub fn instalado_pela_loja() -> bool {
    origem_instalacao() == OrigemInstalacao::Pacote
}

fn curl_path() -> PathBuf {
    if let Ok(root) = std::env::var("SystemRoot") {
        let candidate = PathBuf::from(root).join("System32").join("curl.exe");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from("curl")
}

/// Escopo da instalação atual, pelo caminho do executável e,
/// fora da pasta instalada, pela pasta que existir. Atualizar
/// respeita este escopo.
pub fn installed_scope() -> InstallScope {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string().to_lowercase())
        .unwrap_or_default();
    if exe.contains("\\program files\\") || exe.contains("\\program files (x86)\\") {
        return InstallScope::AllUsers;
    }
    if exe.contains("\\appdata\\local\\programs\\toma\\") {
        return InstallScope::CurrentUser;
    }
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let program_files = std::env::var("ProgramFiles").unwrap_or_default();
    let user_installed = PathBuf::from(&local)
        .join("Programs")
        .join("Toma")
        .join("Toma.exe")
        .exists();
    let all_installed = PathBuf::from(&program_files)
        .join("Toma")
        .join("Toma.exe")
        .exists();
    if all_installed && !user_installed {
        InstallScope::AllUsers
    } else {
        InstallScope::CurrentUser
    }
}

pub fn scope_arg(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::CurrentUser => "--scope=user",
        InstallScope::AllUsers => "--scope=all",
    }
}

/// Pasta das configurações, a mesma do config.txt
/// (%APPDATA%\Toma no Windows), para o marcador de
/// atualização morar ao lado delas e sobreviver à troca do
/// executável pelo instalador.
fn pasta_config() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".config")
        });
    base.join("Toma")
}

fn caminho_marcador_em(pasta: &std::path::Path) -> PathBuf {
    pasta.join("atualizacao-pendente.txt")
}

fn gravar_marcador_em(pasta: &std::path::Path, versao_alvo: &str, instalador: &PathBuf) {
    let _ = std::fs::create_dir_all(pasta);
    let texto = format!("versao={versao_alvo}\ncaminho={}\n", instalador.display());
    let _ = std::fs::write(caminho_marcador_em(pasta), texto);
}

fn ler_marcador_em(pasta: &std::path::Path) -> Option<(String, PathBuf)> {
    let texto = std::fs::read_to_string(caminho_marcador_em(pasta)).ok()?;
    let mut versao = None;
    let mut caminho = None;
    for linha in texto.lines() {
        if let Some(valor) = linha.strip_prefix("versao=") {
            versao = Some(valor.trim().to_string());
        } else if let Some(valor) = linha.strip_prefix("caminho=") {
            caminho = Some(PathBuf::from(valor.trim()));
        }
    }
    match (versao, caminho) {
        (Some(versao), Some(caminho)) if !versao.is_empty() => Some((versao, caminho)),
        _ => None,
    }
}

/// Resultado da conferência do marcador na abertura seguinte
/// à abertura do instalador.
#[derive(Clone, Debug, PartialEq)]
pub enum ConfirmacaoAtualizacao {
    /// A versão atual alcançou a alvo: atualização entrou.
    Confirmada { versao_alvo: String },
    /// Instalador foi aberto mas a versão atual ainda é a
    /// antiga: cancelado, recusado ou não concluiu. O
    /// caminho do instalador já baixado volta junto para a
    /// tela oferecer abrir de novo sem baixar outra vez.
    AindaNao {
        versao_alvo: String,
        caminho: PathBuf,
    },
}

fn confirmar_em(pasta: &std::path::Path, versao_atual: &str) -> Option<ConfirmacaoAtualizacao> {
    let marcador = caminho_marcador_em(pasta);
    if !marcador.exists() {
        return None;
    }
    let lido = ler_marcador_em(pasta);
    // Marcador é de uma abertura só: limpa sempre, confirmada
    // ou não, para a tela avisar uma vez e não a cada
    // abertura. Marcador ilegível também sai e não vira
    // aviso inventado.
    let _ = std::fs::remove_file(&marcador);
    let (versao_alvo, caminho) = lido?;
    if toma_core::version_is_newer(&versao_alvo, versao_atual) {
        Some(ConfirmacaoAtualizacao::AindaNao {
            versao_alvo,
            caminho,
        })
    } else {
        Some(ConfirmacaoAtualizacao::Confirmada { versao_alvo })
    }
}

/// Na abertura do app, confere se a atualização cujo
/// instalador foi aberto na sessão anterior entrou de
/// verdade: compara a versão atual com a alvo do marcador,
/// limpa o marcador e devolve o resultado para a tela
/// avisar. Sem marcador, None e nada a avisar.
pub fn confirmar_atualizacao_pendente(versao_atual: &str) -> Option<ConfirmacaoAtualizacao> {
    confirmar_em(&pasta_config(), versao_atual)
}

/// Versão embutida no nome do asset, Toma-1.6.0-instalador.exe,
/// para a assinatura antiga de open_installer ainda gravar o
/// marcador. Nome fora do padrão devolve None.
fn versao_do_nome_instalador(path: &PathBuf) -> Option<String> {
    let nome = path.file_name()?.to_string_lossy().to_string();
    let resto = nome.strip_prefix("Toma-")?;
    let versao = resto.split('-').next()?;
    let partes: Vec<&str> = versao.split('.').collect();
    if partes.len() == 3 && partes.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
        Some(versao.to_string())
    } else {
        None
    }
}

/// Abre o instalador baixado sem cmd, no mesmo escopo,
/// gravando antes o marcador pendente com a versão alvo e o
/// caminho: na abertura seguinte,
/// confirmar_atualizacao_pendente diz se entrou. Se o
/// instalador nem abrir, o marcador sai junto, porque nada
/// ficou pendente.
pub fn open_installer_com_versao(
    path: &PathBuf,
    scope: InstallScope,
    versao_alvo: &str,
) -> Result<(), String> {
    gravar_marcador_em(&pasta_config(), versao_alvo, path);
    let mut cmd = std::process::Command::new(path);
    no_window(&mut cmd);
    cmd.arg(scope_arg(scope)).arg("--update");
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    match cmd.spawn() {
        Ok(_) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(caminho_marcador_em(&pasta_config()));
            Err(format!("abrir o instalador baixado: {e}"))
        }
    }
}

/// Assinatura antiga: abre no mesmo escopo e, quando o nome
/// do arquivo traz a versão, grava o marcador do mesmo
/// jeito. A tela nova chama open_installer_com_versao com a
/// tag da release.
pub fn open_installer(path: &PathBuf, scope: InstallScope) -> Result<(), String> {
    match versao_do_nome_instalador(path) {
        Some(versao) => open_installer_com_versao(path, scope, &versao),
        None => {
            let mut cmd = std::process::Command::new(path);
            no_window(&mut cmd);
            cmd.arg(scope_arg(scope)).arg("--update");
            if let Some(dir) = path.parent() {
                cmd.current_dir(dir);
            }
            cmd.spawn()
                .map(|_| ())
                .map_err(|e| format!("abrir o instalador baixado: {e}"))
        }
    }
}

fn check_and_download(shared: &UpdateShared) -> Result<(), String> {
    shared.set(UpdatePhase::Checking);
    let mut cmd = std::process::Command::new(curl_path());
    no_window(&mut cmd);
    let out = cmd
        .args([
            "-sS",
            "--fail",
            "--max-time",
            "30",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: Toma",
            "https://api.github.com/repos/harleybong/toma/releases/latest",
        ])
        .output()
        .map_err(|e| format!("verificar a atualização: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        let detail = detail.trim();
        return Err(if detail.is_empty() {
            format!("o GitHub respondeu {}", out.status)
        } else {
            detail.to_string()
        });
    }
    let json = String::from_utf8_lossy(&out.stdout);
    let release = toma_core::parse_release_json(&json)?;
    if !toma_core::version_is_newer(&release.tag, toma_core::VERSION) {
        shared.set(UpdatePhase::UpToDate);
        return Ok(());
    }
    let dir = std::env::temp_dir().join("Toma-update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("criar a pasta de download: {e}"))?;
    let dest = dir.join(&release.installer_name);
    // Instalador já baixado e conferido de uma abertura
    // anterior, por exemplo fechou gravando e a instalação
    // esperou: reaproveita sem baixar de novo, conferindo
    // tamanho e MZ do mesmo jeito.
    if installer_confere(&dest, release.installer_size) {
        shared.set(UpdatePhase::Ready {
            tag: release.tag,
            path: dest,
        });
        return Ok(());
    }
    shared.set(UpdatePhase::Downloading {
        tag: release.tag.clone(),
        percent: 0,
    });
    let mut cmd = std::process::Command::new(curl_path());
    no_window(&mut cmd);
    let mut child = cmd
        .args([
            "-L",
            "--fail",
            "--max-time",
            "900",
            "--progress-bar",
            "-H",
            "User-Agent: Toma",
            "-o",
        ])
        .arg(&dest)
        .arg(&release.installer_url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("baixar a atualização: {e}"))?;
    if let Some(mut stderr) = child.stderr.take() {
        let mut buf = [0u8; 512];
        let mut tail = String::new();
        loop {
            match stderr.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    tail.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if tail.len() > 4096 {
                        tail = tail.split_off(tail.len() - 2048);
                    }
                    if let Some(pct) = parse_percent(&tail) {
                        shared.set(UpdatePhase::Downloading {
                            tag: release.tag.clone(),
                            percent: pct,
                        });
                    }
                }
                Err(_) => break,
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("baixar a atualização: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&dest);
        return Err(format!("o download parou com {status}"));
    }
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    if release.installer_size > 0 && size != release.installer_size {
        let _ = std::fs::remove_file(&dest);
        return Err(format!(
            "o instalador baixado veio incompleto, {size} de {} bytes",
            release.installer_size
        ));
    }
    if !installer_confere(&dest, release.installer_size) {
        let _ = std::fs::remove_file(&dest);
        return Err("o arquivo baixado não é o instalador do Toma".into());
    }
    shared.set(UpdatePhase::Ready {
        tag: release.tag,
        path: dest,
    });
    Ok(())
}

/// Tamanho exato do asset e começo MZ de executável, a
/// mesma conferência para download novo e reaproveitado.
fn installer_confere(path: &PathBuf, expected_size: u64) -> bool {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if size == 0 || (expected_size > 0 && size != expected_size) {
        return false;
    }
    let mut head = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map(|_| head == *b"MZ")
        .unwrap_or(false)
}

fn parse_percent(text: &str) -> Option<u32> {
    let idx = text.rfind('%')?;
    let before = &text[..idx];
    let digits: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    digits.parse::<f64>().ok().map(|v| v.round() as u32)
}

/// Começa verificar e baixar em thread própria. Chamar de novo
/// depois de erro é o tentar de novo, sem baixar o que já veio
/// conferido.
pub fn start(shared: Arc<UpdateShared>) {
    if matches!(
        shared.phase(),
        UpdatePhase::Checking | UpdatePhase::Downloading { .. }
    ) {
        return;
    }
    match origem_instalacao() {
        OrigemInstalacao::Pacote => {
            // Versão da Loja: atualização é da Loja. Abre a
            // Microsoft Store e não baixa instalador nenhum.
            #[cfg(windows)]
            crate::windows::abrir_no_sistema("ms-windows-store://home/");
            shared.set(UpdatePhase::StoreOpened);
            return;
        }
        OrigemInstalacao::Desconhecida(codigo) => {
            shared.set(UpdatePhase::Failed {
                message: format!(
                    "não consegui confirmar se esta instalação é da Microsoft Store (erro {codigo}). Nada foi baixado; tente de novo"
                ),
            });
            return;
        }
        OrigemInstalacao::SemPacote => {}
    }
    std::thread::Builder::new()
        .name("toma-update".to_string())
        .spawn(move || {
            if let Err(message) = check_and_download(&shared) {
                shared.set(UpdatePhase::Failed { message });
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instalador_reaproveitado_confere_tamanho_e_mz() {
        let dir = std::env::temp_dir().join(format!("toma-update-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("Toma-1.5.2-instalador.exe");
        std::fs::write(&path, b"MZconteudo").unwrap();
        assert!(installer_confere(&path, 10));
        assert!(
            !installer_confere(&path, 11),
            "tamanho diferente não reaproveita"
        );
        std::fs::write(&path, b"ZZconteudo").unwrap();
        assert!(!installer_confere(&path, 10), "sem MZ não é instalador");
        assert!(!installer_confere(&dir.join("nada.exe"), 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marcador_confirma_uma_vez_e_limpa() {
        let dir = std::env::temp_dir().join(format!("toma-marcador-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert_eq!(confirmar_em(&dir, "1.5.7"), None, "sem marcador, sem aviso");
        let instalador = dir.join("Toma-1.6.0-instalador.exe");
        gravar_marcador_em(&dir, "v1.6.0", &instalador);
        assert_eq!(
            confirmar_em(&dir, "1.6.0"),
            Some(ConfirmacaoAtualizacao::Confirmada {
                versao_alvo: "v1.6.0".to_string()
            })
        );
        assert_eq!(confirmar_em(&dir, "1.6.0"), None, "marcador era de uma vez");
        gravar_marcador_em(&dir, "v1.6.0", &instalador);
        assert_eq!(
            confirmar_em(&dir, "1.5.7"),
            Some(ConfirmacaoAtualizacao::AindaNao {
                versao_alvo: "v1.6.0".to_string(),
                caminho: instalador.clone(),
            })
        );
        assert_eq!(confirmar_em(&dir, "1.5.7"), None);
        std::fs::write(caminho_marcador_em(&dir), "lixo").unwrap();
        assert_eq!(
            confirmar_em(&dir, "1.5.7"),
            None,
            "ilegível não inventa aviso"
        );
        assert!(!caminho_marcador_em(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn versao_sai_do_nome_do_asset() {
        assert_eq!(
            versao_do_nome_instalador(&PathBuf::from("Toma-1.6.0-instalador.exe")).as_deref(),
            Some("1.6.0")
        );
        assert_eq!(versao_do_nome_instalador(&PathBuf::from("outro.exe")), None);
    }

    #[test]
    fn codigo_de_pacote_classifica_sem_chute() {
        assert_eq!(classificar_codigo_pacote(122), OrigemInstalacao::Pacote);
        assert_eq!(
            classificar_codigo_pacote(15700),
            OrigemInstalacao::SemPacote
        );
        assert_eq!(
            classificar_codigo_pacote(5),
            OrigemInstalacao::Desconhecida(5)
        );
    }
}
