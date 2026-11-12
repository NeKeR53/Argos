//! Commande lancée sur ce nœud pour l'Assistant, qui vit sur un autre (D50). Le daemon
//! exécute et rend la sortie ; il ne juge pas la commande (D5). Ses seuls garde-fous sont
//! déterministes : réservé à l'Assistant, refusé si `[workers] access` de ce nœud ne
//! donne pas les droits de l'utilisateur, délai borné, sortie tronquée.

use crate::engine::Access;
use crate::supervisor::Supervisor;
use argos_core::{AgentId, Level};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};

/// Délai laissé à une commande quand l'Assistant n'en donne pas, et le plus long permis.
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const MAX_TIMEOUT_SECS: u64 = 600;
/// Octets gardés par flux : le début et la fin, le milieu est omis.
const KEPT: usize = 16 * 1024;
/// Attente d'un flux resté ouvert après la sortie de la commande (un process laissé en
/// arrière-plan le tient) : passé ce délai, on rend ce qui est arrivé.
const DRAIN: Duration = Duration::from_secs(2);

/// Ce que l'Assistant demande de lancer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exec {
    pub command: String,
    /// Répertoire de départ ; par défaut, le dossier personnel de l'utilisateur.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    pub timeout_secs: u64,
}

/// Ce qu'une commande a donné.
#[derive(Debug)]
pub struct Outcome {
    /// Code de sortie ; aucun quand elle a été tuée.
    pub code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
}

impl Outcome {
    /// Le compte rendu remis à l'Assistant. Un code de sortie non nul n'est pas une
    /// erreur de l'outil : c'est à lui de le lire.
    pub fn report(&self, node: &str, limit: Duration) -> String {
        let status = match (self.timed_out, self.code) {
            (true, _) => format!(
                "interrompue, délai de {} s dépassé (ses process ont été tués)",
                limit.as_secs()
            ),
            (false, Some(code)) => format!("code de sortie {code}"),
            (false, None) => "tuée par un signal".to_string(),
        };
        let mut report = format!(
            "Sur {node} : {status}, en {:.1} s.",
            self.elapsed.as_secs_f32()
        );
        if self.stdout.is_empty() && self.stderr.is_empty() {
            report.push_str(" Aucune sortie.");
        }
        for (name, content) in [("stdout", &self.stdout), ("stderr", &self.stderr)] {
            if !content.is_empty() {
                report.push_str(&format!("\n--- {name}\n{content}"));
            }
        }
        report
    }
}

/// Lance `request` sur ce nœud pour `caller` et rend le compte rendu.
pub async fn run_for(
    supervisor: &Supervisor,
    caller: &AgentId,
    request: &Exec,
) -> Result<String, String> {
    let node = supervisor.nodes().name().to_string();
    let level = supervisor
        .record(caller)
        .map_err(|error| format!("appelant inconnu sur {node} : {error}"))?
        .level;
    if level != Level::Assistant {
        return Err("seul l'Assistant lance une commande sur un nœud".into());
    }
    if supervisor.access() != Access::Full {
        return Err(format!(
            "le nœud {node} ne donne pas les droits de l'utilisateur ([workers] access) : commande refusée"
        ));
    }
    if request.command.trim().is_empty() {
        return Err("commande vide".into());
    }
    let limit = Duration::from_secs(request.timeout_secs.clamp(1, MAX_TIMEOUT_SECS));
    // Trace de ce qui a été lancé ici à la demande d'une autre machine.
    println!(
        "commande de l'Assistant sur {node} : {}",
        headline(&request.command)
    );
    let outcome = run(&request.command, request.cwd.as_deref(), limit).await?;
    Ok(outcome.report(&node, limit))
}

/// Première ligne d'une commande, bornée, pour le journal du daemon.
fn headline(command: &str) -> String {
    let line = command.trim().lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(160).collect();
    if short.len() < command.trim().len() {
        short.push('…');
    }
    short
}

/// Lance `command` dans le shell de connexion de l'utilisateur, comme il la taperait :
/// son profil donne le `PATH` (brew, cargo…).
pub async fn run(command: &str, cwd: Option<&Path>, limit: Duration) -> Result<Outcome, String> {
    let (shell, flags) = login_shell();
    run_in(&shell, flags, command, cwd, limit).await
}

#[cfg(unix)]
fn login_shell() -> (PathBuf, &'static [&'static str]) {
    let fallback = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/sh"
    };
    // Un service (launchd, systemd) n'a pas toujours `SHELL` ; les shells qui ne prennent
    // pas `-l -c` sont écartés.
    let shell = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|shell| {
            shell.is_file()
                && shell
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| {
                        ["sh", "bash", "zsh", "dash", "ksh", "fish"].contains(&name)
                    })
        })
        .unwrap_or_else(|| fallback.into());
    (shell, &["-l", "-c"])
}

#[cfg(windows)]
fn login_shell() -> (PathBuf, &'static [&'static str]) {
    (
        "powershell.exe".into(),
        &["-NoProfile", "-NonInteractive", "-Command"],
    )
}

/// Variables réservées au daemon (jeton des moteurs, jetons des canaux) : la commande
/// n'en hérite pas.
fn is_daemon_secret(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        name == "CLAUDE_CODE_OAUTH_TOKEN"
            || (name.starts_with("ARGOS_") && name.ends_with("_TOKEN"))
    })
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

async fn run_in(
    shell: &Path,
    flags: &[&str],
    command: &str,
    cwd: Option<&Path>,
    limit: Duration,
) -> Result<Outcome, String> {
    let cwd = match cwd {
        Some(dir) if dir.is_absolute() => dir.to_path_buf(),
        Some(dir) => return Err(format!("cwd : chemin absolu attendu ({})", dir.display())),
        None => home_dir().ok_or("dossier personnel introuvable : donne cwd")?,
    };
    if !cwd.is_dir() {
        return Err(format!("dossier introuvable : {}", cwd.display()));
    }
    let mut process = tokio::process::Command::new(shell);
    process
        .args(flags)
        .arg(command)
        .current_dir(&cwd)
        // Pas de terminal : une commande qui attend une saisie lit une fin de fichier.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (name, _) in std::env::vars_os() {
        if is_daemon_secret(&name) {
            process.env_remove(&name);
        }
    }
    // Groupe de process dédié : le délai dépassé tue aussi ce que la commande a lancé.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.as_std_mut().process_group(0);
    }
    let started = Instant::now();
    let mut child = process
        .spawn()
        .map_err(|error| format!("{} : {error}", shell.display()))?;
    #[cfg(unix)]
    let group = child.id().map(|id| id as i32);
    let stdout = Capture::start(child.stdout.take().expect("stdout est redirigé"));
    let stderr = Capture::start(child.stderr.take().expect("stderr est redirigé"));
    let (code, timed_out) = match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => (status.map_err(|error| error.to_string())?.code(), false),
        Err(_) => {
            #[cfg(unix)]
            if let Some(group) = group {
                // SAFETY: `group` est le groupe créé pour cet enfant, encore attendu ici.
                unsafe {
                    libc::killpg(group, libc::SIGKILL);
                }
            }
            let _ = child.kill().await;
            (None, true)
        }
    };
    let (stdout, stderr) = tokio::join!(stdout.finish(), stderr.finish());
    Ok(Outcome {
        code,
        timed_out,
        stdout,
        stderr,
        elapsed: started.elapsed(),
    })
}

/// Un flux de sortie lu au fil de l'eau, dont on garde le début et la fin.
struct Capture {
    kept: Arc<Mutex<Kept>>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Kept {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
}

impl Kept {
    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len();
        for &byte in bytes {
            if self.head.len() < KEPT / 2 {
                self.head.push(byte);
            } else {
                if self.tail.len() == KEPT / 2 {
                    self.tail.pop_front();
                }
                self.tail.push_back(byte);
            }
        }
    }

    fn text(&self) -> String {
        let omitted = self.total - self.head.len() - self.tail.len();
        let mut bytes = self.head.clone();
        if omitted > 0 {
            bytes.extend(format!("\n[… {omitted} octets omis …]\n").bytes());
        }
        bytes.extend(&self.tail);
        String::from_utf8_lossy(&bytes).trim_end().to_string()
    }
}

impl Capture {
    fn start(mut source: impl AsyncRead + Unpin + Send + 'static) -> Self {
        let kept = Arc::new(Mutex::new(Kept::default()));
        let sink = Arc::clone(&kept);
        let task = tokio::spawn(async move {
            let mut buffer = [0u8; 8192];
            while let Ok(read) = source.read(&mut buffer).await {
                if read == 0 {
                    break;
                }
                sink.lock()
                    .expect("verrou de sortie empoisonné")
                    .push(&buffer[..read]);
            }
        });
        Self { kept, task }
    }

    async fn finish(mut self) -> String {
        if tokio::time::timeout(DRAIN, &mut self.task).await.is_err() {
            self.task.abort();
        }
        self.kept
            .lock()
            .expect("verrou de sortie empoisonné")
            .text()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    async fn sh(command: &str, limit: Duration) -> Outcome {
        let cwd = std::env::temp_dir();
        run_in(Path::new("/bin/sh"), &["-c"], command, Some(&cwd), limit)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_command_gives_its_output_and_exit_code() {
        let outcome = sh(
            "echo bonjour; echo oups >&2; exit 3",
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(outcome.code, Some(3));
        assert!(!outcome.timed_out);
        assert_eq!(outcome.stdout, "bonjour");
        assert_eq!(outcome.stderr, "oups");
        let report = outcome.report("mac", Duration::from_secs(10));
        assert!(report.starts_with("Sur mac : code de sortie 3"), "{report}");
        assert!(report.contains("--- stdout\nbonjour") && report.contains("--- stderr\noups"));
    }

    #[tokio::test]
    async fn a_command_that_outlasts_its_delay_is_killed_with_its_children() {
        let marker = std::env::temp_dir().join(format!("argos-exec-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let command = format!("(sleep 2; touch {}) & sleep 30", marker.display());
        let outcome = sh(&command, Duration::from_millis(300)).await;
        assert!(outcome.timed_out && outcome.code.is_none());
        assert!(outcome.elapsed < Duration::from_secs(10));
        assert!(
            outcome
                .report("mac", Duration::from_secs(1))
                .contains("délai de 1 s dépassé")
        );
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!marker.exists(), "l'enfant en arrière-plan a survécu");
    }

    #[tokio::test]
    async fn a_background_process_holding_the_output_does_not_block() {
        let outcome = sh("sleep 20 & echo lancé", Duration::from_secs(15)).await;
        assert_eq!(outcome.code, Some(0));
        assert_eq!(outcome.stdout, "lancé");
        assert!(outcome.elapsed < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_long_output_keeps_its_start_and_its_end() {
        let outcome = sh(
            "echo début; head -c 100000 /dev/zero | tr '\\0' x; echo; echo fin",
            Duration::from_secs(10),
        )
        .await;
        assert!(outcome.stdout.starts_with("début"));
        assert!(outcome.stdout.ends_with("fin"));
        assert!(outcome.stdout.contains("octets omis"));
        assert!(outcome.stdout.len() < KEPT + 200);
    }

    #[tokio::test]
    async fn the_start_directory_must_exist_and_be_absolute() {
        let limit = Duration::from_secs(5);
        let relative = run_in(
            Path::new("/bin/sh"),
            &["-c"],
            "true",
            Some(Path::new("ici")),
            limit,
        );
        assert!(relative.await.unwrap_err().contains("chemin absolu"));
        let missing = Path::new("/dossier/qui/n/existe/pas");
        let absent = run_in(Path::new("/bin/sh"), &["-c"], "true", Some(missing), limit);
        assert!(absent.await.unwrap_err().contains("introuvable"));
    }

    #[test]
    fn the_daemon_secrets_are_named() {
        assert!(is_daemon_secret(OsStr::new("CLAUDE_CODE_OAUTH_TOKEN")));
        assert!(is_daemon_secret(OsStr::new("ARGOS_TELEGRAM_TOKEN")));
        assert!(!is_daemon_secret(OsStr::new("PATH")));
        assert!(!is_daemon_secret(OsStr::new("ARGOS_HOME")));
    }

    #[test]
    fn the_journal_line_is_one_short_line() {
        assert_eq!(headline("  uname -a\nrm x"), "uname -a…");
        assert_eq!(headline("ls"), "ls");
        assert_eq!(headline(&"a".repeat(500)).chars().count(), 161);
    }
}
