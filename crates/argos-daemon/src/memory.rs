//! Mémoire persistante de l'Assistant et des Agents (D23–D25) : un dossier Markdown par
//! agent, compatible Obsidian, versionné par un git local qui sert de journal
//! d'annulation.
//!
//! Mémoire par index : l'agent tient `about.md` (qui il est, ce qui est en cours) et
//! `notes/*.md` (un sujet par note, avec un en-tête `description`) ; le daemon en tire
//! `index.md` (une ligne par note), réécrit `state.md`, range le journal par mois
//! (`journal/AAAA-MM.md`) et dépose dans `inbox.md` les faits « à retenir » que l'agent
//! rangera dans ses notes. La session ne charge qu'un digest (D24).

use argos_core::AgentId;
use argos_core::protocol::{MemoryChange, MemoryIssue, MemoryNote, MemoryOverview};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Taille maximale du digest injecté au démarrage d'une session.
const DIGEST_LIMIT: usize = 12_000;
/// Lignes de fin de journal reprises dans le digest.
const JOURNAL_TAIL: usize = 20;
/// Taille au-delà de laquelle `about.md` est signalé trop long.
const ABOUT_LIMIT: usize = 1_500;
/// Taille au-delà de laquelle l'index est signalé trop long.
const INDEX_LIMIT: usize = 3_000;
/// Fin du digest quand il a été coupé.
const TRUNCATED: &str = "… (digest tronqué : lis le reste avec memory_read)";
/// Dernier digest remis à une session, pour la console ; hors git et hors miroir.
const LAST_DIGEST: &str = ".digest.md";

const ABOUT_TEMPLATE: &str = "# About\n\nQui je suis, comment je m'organise, ce qui est en cours. Court : le détail va dans notes/.\n";
const INDEX_HEADER: &str =
    "# Index\n\nTenu par Argos à partir des en-têtes des notes : une ligne par note.\n\n";
const INBOX_HEADER: &str = "# À ranger\n\nFaits à retenir, en attente d'être rangés dans une note. Vide ce fichier une fois rangés.\n\n";
/// L'ancien gabarit d'`index.md`, d'avant l'index tenu par Argos.
const OLD_INDEX_TEMPLATE: &str = "# Index\n\nL'essentiel à savoir à chaque réveil : qui je suis, comment je m'organise, ce qui est en cours. Court : les détails vont dans notes/.\n";

#[derive(Debug, Clone)]
pub struct Memory {
    root: PathBuf,
}

/// Une ligne trouvée par [`Memory::search`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Found {
    pub file: String,
    pub line: usize,
    pub text: String,
}

/// Une opération sur la mémoire d'un agent. Sérialisable : pour un agent placé sur un
/// autre nœud, elle part vers ce nœud, où vit sa mémoire (D23, D48).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MemoryOp {
    Ensure,
    WriteState {
        state: String,
    },
    Log {
        fact: String,
    },
    /// Fait « à retenir » : déposé dans `inbox.md` et noté au journal.
    Retain {
        fact: String,
    },
    Digest,
    List,
    Read {
        file: String,
    },
    Write {
        file: String,
        content: String,
        append: bool,
        /// Description d'une note, pour l'index.
        #[serde(default)]
        description: Option<String>,
    },
    Search {
        query: String,
    },
    /// Vue d'ensemble pour la console ; `workspace` sert à vérifier les chemins cités.
    Overview {
        #[serde(default)]
        workspace: Option<String>,
    },
    /// Historique git, restreint à un fichier si donné.
    History {
        #[serde(default)]
        file: Option<String>,
    },
    /// Détail d'une écriture.
    Diff {
        commit: String,
    },
    /// Paquet complet de la mémoire, pour un déplacement d'agent (D47).
    Export,
    /// Installe un paquet exporté ; une mémoire déjà là est d'abord mise de côté.
    Import {
        package: MemoryPackage,
    },
    /// Met la mémoire de côté (`memory-moved/`) : l'agent vit désormais ailleurs.
    Archive,
}

/// Une mémoire qui voyage : son historique git (`git bundle`, base64) quand il existe,
/// et toujours ses fichiers, pour la recréer sans git.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MemoryPackage {
    pub bundle: Option<String>,
    pub files: Vec<(String, String)>,
}

impl MemoryOp {
    /// L'opération modifie la mémoire.
    pub fn writes(&self) -> bool {
        matches!(
            self,
            MemoryOp::Ensure
                | MemoryOp::WriteState { .. }
                | MemoryOp::Log { .. }
                | MemoryOp::Retain { .. }
                | MemoryOp::Write { .. }
                | MemoryOp::Export
                | MemoryOp::Import { .. }
                | MemoryOp::Archive
        )
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum MemoryOutput {
    Done,
    Text(String),
    Files(Vec<String>),
    Found(Vec<Found>),
    Package(MemoryPackage),
    Overview(MemoryOverview),
    History(Vec<MemoryChange>),
}

impl Memory {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn dir(&self, agent: &AgentId) -> PathBuf {
        self.root.join(agent.as_str())
    }

    /// Crée le dossier mémoire d'un agent s'il n'existe pas encore, et fait passer une
    /// mémoire d'avant l'index à la forme actuelle.
    pub fn ensure(&self, agent: &AgentId) -> io::Result<()> {
        let dir = self.dir(agent);
        let fresh = !dir.join("index.md").exists();
        if fresh {
            fs::create_dir_all(dir.join("notes"))?;
            fs::create_dir_all(dir.join("journal"))?;
            fs::write(dir.join("about.md"), ABOUT_TEMPLATE)?;
            git(&dir, &["init", "-q"]);
        }
        let migrated = migrate(&dir)?;
        if fresh {
            commit(&dir, "mémoire créée");
        } else if migrated {
            commit(&dir, "mémoire passée à l'index");
        }
        Ok(())
    }

    /// Réécrit l'état structuré tenu par le daemon.
    pub fn write_state(&self, agent: &AgentId, state: &str) -> io::Result<()> {
        let dir = self.dir(agent);
        let path = dir.join("state.md");
        if fs::read_to_string(&path).ok().as_deref() == Some(state) {
            return Ok(());
        }
        fs::write(path, state)?;
        commit(&dir, "état mis à jour par Argos");
        Ok(())
    }

    /// Ajoute un fait daté au journal du mois, au nom du daemon.
    pub fn log(&self, agent: &AgentId, fact: &str) -> io::Result<()> {
        let dir = self.dir(agent);
        if !dir.exists() {
            return Ok(());
        }
        append_journal(&dir, &format!("- {} · {fact}", timestamp()))?;
        commit(&dir, "journal");
        Ok(())
    }

    /// Dépose un fait « à retenir » dans `inbox.md` et le note au journal.
    pub fn retain(&self, agent: &AgentId, fact: &str) -> io::Result<()> {
        let dir = self.dir(agent);
        let fact = fact.replace('\n', " ");
        let line = format!("- {} · {}", timestamp(), fact.trim());
        let inbox = dir.join("inbox.md");
        if !inbox.exists() {
            fs::write(&inbox, INBOX_HEADER)?;
        }
        let mut file = OpenOptions::new().append(true).open(&inbox)?;
        writeln!(file, "{line}")?;
        append_journal(
            &dir,
            &format!("- {} · à retenir : {}", timestamp(), fact.trim()),
        )?;
        commit(&dir, "à retenir");
        Ok(())
    }

    /// Ce que la session charge au démarrage : about, index, faits à ranger, état, fin
    /// du journal, signaux. Gardé dans `.digest.md` pour la console.
    pub fn digest(&self, agent: &AgentId) -> io::Result<String> {
        let dir = self.dir(agent);
        let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
        let index = read("index.md");
        let index_lines = index_entries(&index);
        let inbox = inbox_lines(&read("inbox.md"));
        let tail = journal_tail(&dir, JOURNAL_TAIL);
        let mut digest = format!(
            "## Ta mémoire ({})\n\n\
Tu tiens about.md (qui tu es, comment tu t'organises, ce qui est en cours ; court) et tes \
notes (un sujet par note, avec sa description). Argos en tire index.md, une ligne par note : \
lis une note avec memory_read quand sa ligne dit qu'elle sert.\n\n\
### about.md\n{}\n\n### index.md\n{}\n",
            dir.display(),
            read("about.md").trim(),
            if index_lines.is_empty() {
                "(aucune note)".to_string()
            } else {
                index_lines.join("\n")
            },
        );
        if !inbox.is_empty() {
            digest.push_str(&format!(
                "\n### À ranger (inbox.md, {} fait(s))\n{}\nRange ces faits dans tes notes (memory_write), puis vide inbox.md.\n",
                inbox.len(),
                inbox.join("\n")
            ));
        }
        digest.push_str(&format!(
            "\n### state.md\n{}\n\n### Fin du journal\n{}\n",
            read("state.md").trim(),
            if tail.is_empty() {
                "(vide)".to_string()
            } else {
                tail.join("\n")
            },
        ));
        let signals: Vec<String> = issues(&dir, None)
            .into_iter()
            .filter(|issue| issue.for_agent)
            .map(|issue| format!("- {}", issue.text))
            .collect();
        if !signals.is_empty() {
            digest.push_str(&format!("\n### Signaux\n{}\n", signals.join("\n")));
        }
        if digest.len() > DIGEST_LIMIT {
            let mut cut = DIGEST_LIMIT;
            while !digest.is_char_boundary(cut) {
                cut -= 1;
            }
            digest.truncate(cut);
            digest.push_str(&format!("\n{TRUNCATED}\n"));
        }
        let _ = fs::write(dir.join(LAST_DIGEST), &digest);
        Ok(digest)
    }

    /// Fichiers de la mémoire, chemins relatifs.
    pub fn list(&self, agent: &AgentId) -> io::Result<Vec<String>> {
        let dir = self.dir(agent);
        let mut files: Vec<String> = ["about.md", "index.md", "inbox.md", "state.md"]
            .into_iter()
            .filter(|name| dir.join(name).exists())
            .map(String::from)
            .collect();
        // Une mémoire d'avant l'index, pas encore passée par `ensure`.
        if dir.join("journal.md").exists() {
            files.push("journal.md".into());
        }
        files.extend(markdown_in(&dir, "journal"));
        files.extend(markdown_in(&dir, "notes"));
        Ok(files)
    }

    pub fn read(&self, agent: &AgentId, file: &str) -> Result<String, String> {
        let path = resolve(&self.dir(agent), file, true)?;
        fs::read_to_string(&path).map_err(|_| format!("« {file} » n'existe pas"))
    }

    /// Écrit un fichier de la mémoire et commit. Une note reçoit son en-tête
    /// (description, date) et l'index suit ; le journal ne se réécrit pas.
    pub fn write(
        &self,
        agent: &AgentId,
        file: &str,
        content: &str,
        append: bool,
        description: Option<&str>,
    ) -> Result<(), String> {
        let dir = self.dir(agent);
        let file = file.trim();
        let path = resolve(&dir, file, false)?;
        let said = |error: io::Error| error.to_string();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(said)?;
        }
        if file == "journal.md" {
            if !append {
                return Err(
                    "le journal ne se réécrit pas : ajoute à la fin (mode « append »)".into(),
                );
            }
            append_journal(&dir, content.trim_end()).map_err(said)?;
        } else if file.starts_with("notes/") {
            let (old, old_body) = match fs::read_to_string(&path) {
                Ok(text) => split_front(&text),
                Err(_) => (BTreeMap::new(), String::new()),
            };
            let (given, body) = split_front(content);
            let description = description
                .map(str::to_string)
                .or_else(|| given.get("description").cloned())
                .or_else(|| old.get("description").cloned())
                .map(|text| text.replace('\n', " ").trim().to_string())
                .filter(|text| !text.is_empty())
                .ok_or_else(|| {
                    format!(
                        "« {file} » refusé : une note exige sa description (paramètre description), une ligne qui dit ce qu'elle contient et quand l'ouvrir"
                    )
                })?;
            let body = if append && !old_body.trim().is_empty() {
                format!("{}\n{}", old_body.trim_end(), body.trim_end())
            } else {
                body.trim_end().to_string()
            };
            let today = &timestamp()[..10];
            fs::write(
                &path,
                format!("---\ndescription: {description}\nupdated: {today}\n---\n\n{body}\n"),
            )
            .map_err(said)?;
            rebuild_index(&dir).map_err(said)?;
        } else if append {
            let mut target = OpenOptions::new()
                .append(true)
                .create(true)
                .open(&path)
                .map_err(said)?;
            writeln!(target, "{}", content.trim_end()).map_err(said)?;
        } else {
            fs::write(&path, format!("{}\n", content.trim_end())).map_err(said)?;
        }
        commit(&dir, &format!("{file} écrit par l'agent"));
        Ok(())
    }

    /// Vue d'ensemble pour la console (D25).
    pub fn overview(
        &self,
        agent: &AgentId,
        workspace: Option<&Path>,
    ) -> io::Result<MemoryOverview> {
        let dir = self.dir(agent);
        if !dir.exists() {
            return Ok(MemoryOverview {
                dir: dir.display().to_string(),
                ..Default::default()
            });
        }
        let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
        let digest = fs::read_to_string(dir.join(LAST_DIGEST)).ok();
        let last_agent_write = history(&dir, None, 500)
            .into_iter()
            .find(|change| change.by_agent)
            .map(|change| change.date);
        Ok(MemoryOverview {
            dir: dir.display().to_string(),
            files: self.list(agent)?,
            notes: notes(&dir),
            digest_truncated: digest.as_deref().is_some_and(|d| d.contains(TRUNCATED)),
            digest,
            inbox: inbox_lines(&read("inbox.md")),
            issues: issues(&dir, workspace)
                .into_iter()
                .map(|issue| MemoryIssue {
                    file: issue.file,
                    text: issue.text,
                })
                .collect(),
            last_agent_write,
            about_chars: read("about.md").trim().chars().count(),
            index_chars: index_entries(&read("index.md")).join("\n").chars().count(),
        })
    }

    /// Historique git de la mémoire, des écritures les plus récentes aux plus anciennes.
    pub fn history(
        &self,
        agent: &AgentId,
        file: Option<&str>,
    ) -> Result<Vec<MemoryChange>, String> {
        let dir = self.dir(agent);
        if let Some(file) = file {
            resolve(&dir, file, true)?;
        }
        Ok(history(&dir, file, 200))
    }

    /// Détail d'une écriture : message, date et différences.
    pub fn diff(&self, agent: &AgentId, commit: &str) -> Result<String, String> {
        if commit.len() < 4 || commit.len() > 40 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("« {commit} » n'est pas une écriture"));
        }
        git_output(
            &self.dir(agent),
            &["show", "--no-color", "--format=%s%n%cI%n", commit],
        )
        .ok_or_else(|| format!("écriture {commit} introuvable"))
    }

    /// Applique une opération ; les erreurs sont des phrases pour l'agent.
    pub fn apply(&self, agent: &AgentId, op: MemoryOp) -> Result<MemoryOutput, String> {
        let said = |error: io::Error| error.to_string();
        Ok(match op {
            MemoryOp::Ensure => {
                self.ensure(agent).map_err(said)?;
                MemoryOutput::Done
            }
            MemoryOp::WriteState { state } => {
                self.write_state(agent, &state).map_err(said)?;
                MemoryOutput::Done
            }
            MemoryOp::Log { fact } => {
                self.log(agent, &fact).map_err(said)?;
                MemoryOutput::Done
            }
            MemoryOp::Retain { fact } => {
                self.ensure(agent).map_err(said)?;
                self.retain(agent, &fact).map_err(said)?;
                MemoryOutput::Done
            }
            MemoryOp::Digest => MemoryOutput::Text(self.digest(agent).map_err(said)?),
            MemoryOp::List => MemoryOutput::Files(self.list(agent).map_err(said)?),
            MemoryOp::Read { file } => MemoryOutput::Text(self.read(agent, &file)?),
            MemoryOp::Write {
                file,
                content,
                append,
                description,
            } => {
                self.write(agent, &file, &content, append, description.as_deref())?;
                MemoryOutput::Done
            }
            MemoryOp::Search { query } => {
                MemoryOutput::Found(self.search(agent, &query).map_err(said)?)
            }
            MemoryOp::Overview { workspace } => MemoryOutput::Overview(
                self.overview(agent, workspace.as_deref().map(Path::new))
                    .map_err(said)?,
            ),
            MemoryOp::History { file } => {
                MemoryOutput::History(self.history(agent, file.as_deref())?)
            }
            MemoryOp::Diff { commit } => MemoryOutput::Text(self.diff(agent, &commit)?),
            MemoryOp::Export => MemoryOutput::Package(self.export(agent).map_err(said)?),
            MemoryOp::Import { package } => {
                self.import(agent, &package).map_err(said)?;
                MemoryOutput::Done
            }
            MemoryOp::Archive => {
                self.archive(agent).map_err(said)?;
                MemoryOutput::Done
            }
        })
    }

    /// Agents dont ce dossier tient une mémoire.
    pub fn agents(&self) -> Vec<AgentId> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return vec![];
        };
        let mut agents: Vec<AgentId> = entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| self.root.join(name).join("index.md").exists())
            .map(AgentId::new)
            .collect();
        agents.sort();
        agents
    }

    /// Tous les fichiers de la mémoire d'un agent et leur contenu, pour son miroir.
    pub fn snapshot(&self, agent: &AgentId) -> io::Result<Vec<(String, String)>> {
        let dir = self.dir(agent);
        self.list(agent)?
            .into_iter()
            .map(|file| {
                let content = fs::read_to_string(dir.join(&file))?;
                Ok((file, content))
            })
            .collect()
    }

    /// Remplace le miroir de la mémoire d'un agent : copie conforme, sans historique
    /// git, les fichiers disparus sont retirés.
    pub fn mirror(&self, agent: &AgentId, files: &[(String, String)]) -> io::Result<()> {
        let dir = self.dir(agent);
        for (file, content) in files {
            let path = resolve_as(&dir, file, Access::Raw).map_err(io::Error::other)?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::read_to_string(&path).ok().as_deref() != Some(content) {
                fs::write(&path, content)?;
            }
        }
        for stale in self.list(agent)? {
            if !files.iter().any(|(file, _)| *file == stale) {
                fs::remove_file(dir.join(stale))?;
            }
        }
        Ok(())
    }

    /// Paquet de la mémoire d'un agent, après un dernier commit de ce qui traînait.
    pub fn export(&self, agent: &AgentId) -> io::Result<MemoryPackage> {
        self.ensure(agent)?;
        let dir = self.dir(agent);
        commit(&dir, "avant déplacement");
        let bundle = if dir.join(".git").is_dir() {
            let path = dir.join(".git").join("argos-move.bundle");
            let made = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["bundle", "create", "-q"])
                .arg(&path)
                .arg("--all")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            let data = made.then(|| fs::read(&path).ok()).flatten();
            let _ = fs::remove_file(&path);
            data.map(|data| BASE64.encode(data))
        } else {
            None
        };
        Ok(MemoryPackage {
            bundle,
            files: self.snapshot(agent)?,
        })
    }

    /// Installe un paquet : clone de son historique, ou ses fichiers dans un dépôt neuf
    /// si git manque ici ou si le paquet n'en a pas.
    pub fn import(&self, agent: &AgentId, package: &MemoryPackage) -> io::Result<()> {
        let dir = self.dir(agent);
        if dir.exists() {
            self.archive(agent)?;
        }
        fs::create_dir_all(&self.root)?;
        if let Some(bundle) = &package.bundle
            && let Ok(data) = BASE64.decode(bundle)
        {
            let path = self.root.join(format!(".{agent}.bundle"));
            fs::write(&path, data)?;
            let cloned = Command::new("git")
                .args(["clone", "-q"])
                .arg(&path)
                .arg(&dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
            let _ = fs::remove_file(&path);
            if cloned {
                // Le paquet n'est pas une origine à suivre : la mémoire vit ici désormais.
                git(&dir, &["remote", "remove", "origin"]);
                return Ok(());
            }
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(dir.join("notes"))?;
        self.mirror(agent, &package.files)?;
        git(&dir, &["init", "-q"]);
        commit(&dir, "mémoire arrivée sans historique");
        Ok(())
    }

    /// Met la mémoire de côté, à côté des mémoires actives : `memory-moved/<id>-<date>`.
    /// Rien n'est effacé ; elle ne compte plus parmi les mémoires de ce dossier.
    pub fn archive(&self, agent: &AgentId) -> io::Result<()> {
        let dir = self.dir(agent);
        if !dir.exists() {
            return Ok(());
        }
        let moved = self
            .root
            .parent()
            .unwrap_or(&self.root)
            .join("memory-moved");
        fs::create_dir_all(&moved)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0);
        let mut place = moved.join(format!("{agent}-{stamp}"));
        let mut n = 2;
        while place.exists() {
            place = moved.join(format!("{agent}-{stamp}-{n}"));
            n += 1;
        }
        fs::rename(&dir, place)
    }

    /// Lignes qui contiennent `query` (sans tenir compte de la casse).
    pub fn search(&self, agent: &AgentId, query: &str) -> io::Result<Vec<Found>> {
        let query = query.to_lowercase();
        let dir = self.dir(agent);
        let mut found = vec![];
        for file in self.list(agent)? {
            let content = fs::read_to_string(dir.join(&file)).unwrap_or_default();
            for (index, text) in content.lines().enumerate() {
                if text.to_lowercase().contains(&query) {
                    found.push(Found {
                        file: file.clone(),
                        line: index + 1,
                        text: text.into(),
                    });
                }
            }
        }
        Ok(found)
    }
}

/// Comment un chemin de la mémoire est demandé.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    /// Lecture : `journal.md` désigne le journal du mois.
    Read,
    /// Écriture par l'agent : about, inbox, notes, ajout au journal.
    Write,
    /// Copie conforme (miroir, paquet) : tout fichier de la mémoire, sous son nom.
    Raw,
}

/// Chemin d'un fichier de la mémoire : rien hors du dossier, et seulement ses fichiers.
fn resolve(dir: &Path, file: &str, reading: bool) -> Result<PathBuf, String> {
    resolve_as(
        dir,
        file,
        if reading { Access::Read } else { Access::Write },
    )
}

fn resolve_as(dir: &Path, file: &str, access: Access) -> Result<PathBuf, String> {
    let file = file.trim();
    let refused = |hint: &str| Err(format!("« {file} » refusé : {hint}"));
    let writable = "fichiers permis : about.md, inbox.md, journal.md (ajout), notes/<nom>.md";
    match file {
        "about.md" | "inbox.md" => Ok(dir.join(file)),
        "index.md" if access != Access::Write => Ok(dir.join(file)),
        "index.md" => refused(
            "index.md est tenu par Argos à partir des notes : écris une note avec sa description",
        ),
        "state.md" if access != Access::Write => Ok(dir.join(file)),
        "state.md" => refused("state.md est tenu par Argos"),
        "journal.md" if access == Access::Raw => Ok(dir.join(file)),
        "journal.md" if access == Access::Read && dir.join(file).exists() => Ok(dir.join(file)),
        "journal.md" => Ok(dir.join(current_journal())),
        _ => {
            if let Some(month) = file.strip_prefix("journal/") {
                if access == Access::Write {
                    return refused("le journal s'écrit par journal.md, en ajout");
                }
                return if is_month_file(month) {
                    Ok(dir.join(file))
                } else {
                    refused("le journal est rangé en journal/AAAA-MM.md")
                };
            }
            let note = file.strip_prefix("notes/").is_some_and(|name| {
                name.ends_with(".md")
                    && name.len() > 3
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
                    && !name.contains("..")
            });
            if note {
                Ok(dir.join(file))
            } else {
                refused(writable)
            }
        }
    }
}

/// `AAAA-MM.md`.
fn is_month_file(name: &str) -> bool {
    let bytes = name.as_bytes();
    name.len() == 10
        && name.ends_with(".md")
        && bytes[4] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
}

/// Le journal du mois en cours, relatif au dossier.
fn current_journal() -> String {
    format!("journal/{}.md", &timestamp()[..7])
}

/// Ajoute des lignes au journal du mois.
fn append_journal(dir: &Path, lines: &str) -> io::Result<()> {
    let path = dir.join(current_journal());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if !path.exists() {
        fs::write(&path, format!("# Journal {}\n\n", &timestamp()[..7]))?;
    }
    let mut journal = OpenOptions::new().append(true).open(&path)?;
    writeln!(journal, "{lines}")
}

/// Les dernières entrées du journal, mois précédents compris.
fn journal_tail(dir: &Path, count: usize) -> Vec<String> {
    let mut files: Vec<PathBuf> = markdown_in(dir, "journal")
        .into_iter()
        .map(|file| dir.join(file))
        .collect();
    if dir.join("journal.md").exists() {
        files.insert(0, dir.join("journal.md"));
    }
    let mut tail: Vec<String> = vec![];
    for file in files.iter().rev() {
        let text = fs::read_to_string(file).unwrap_or_default();
        let mut lines: Vec<String> = text
            .lines()
            .filter(|line| line.starts_with("- "))
            .map(String::from)
            .collect();
        lines.append(&mut tail);
        tail = lines;
        if tail.len() >= count {
            break;
        }
    }
    tail.split_off(tail.len().saturating_sub(count))
}

/// Les fichiers `.md` d'un sous-dossier, chemins relatifs triés.
fn markdown_in(dir: &Path, sub: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir.join(sub)) else {
        return vec![];
    };
    let mut files: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".md"))
        .map(|name| format!("{sub}/{name}"))
        .collect();
    files.sort();
    files
}

/// Sépare l'en-tête `---` d'une note de son corps.
fn split_front(text: &str) -> (BTreeMap<String, String>, String) {
    let mut fields = BTreeMap::new();
    let Some(rest) = text.strip_prefix("---\n") else {
        return (fields, text.to_string());
    };
    let Some(end) = rest.find("\n---") else {
        return (fields, text.to_string());
    };
    for line in rest[..end].lines() {
        if let Some((key, value)) = line.split_once(':') {
            fields.insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    (fields, rest[end + 4..].trim_start_matches('\n').to_string())
}

/// Les notes, telles que l'index les présente.
fn notes(dir: &Path) -> Vec<MemoryNote> {
    markdown_in(dir, "notes")
        .into_iter()
        .map(|file| {
            let text = fs::read_to_string(dir.join(&file)).unwrap_or_default();
            let (fields, body) = split_front(&text);
            let stem = file
                .trim_start_matches("notes/")
                .trim_end_matches(".md")
                .to_string();
            let title = body
                .lines()
                .find_map(|line| line.strip_prefix("# "))
                .map(|title| title.trim().to_string())
                .filter(|title| !title.is_empty())
                .unwrap_or(stem);
            MemoryNote {
                title,
                description: fields.get("description").cloned().filter(|d| !d.is_empty()),
                updated: fields.get("updated").cloned(),
                chars: body.chars().count(),
                file,
            }
        })
        .collect()
}

/// Réécrit `index.md` à partir des en-têtes des notes. Mécanique : rien n'y est choisi
/// ni résumé.
fn rebuild_index(dir: &Path) -> io::Result<()> {
    let mut index = String::from(INDEX_HEADER);
    let notes = notes(dir);
    if notes.is_empty() {
        index.push_str("(aucune note)\n");
    }
    for note in notes {
        let description = note
            .description
            .unwrap_or_else(|| "(sans description)".into());
        index.push_str(&format!(
            "- [{}]({}) — {description}\n",
            note.title, note.file
        ));
    }
    let path = dir.join("index.md");
    if fs::read_to_string(&path).ok().as_deref() != Some(index.as_str()) {
        fs::write(path, index)?;
    }
    Ok(())
}

/// Les lignes de l'index (sans son en-tête).
fn index_entries(index: &str) -> Vec<String> {
    index
        .lines()
        .filter(|line| line.starts_with("- "))
        .map(String::from)
        .collect()
}

/// Les faits en attente dans `inbox.md`.
fn inbox_lines(inbox: &str) -> Vec<String> {
    inbox
        .lines()
        .filter(|line| line.starts_with("- "))
        .map(String::from)
        .collect()
}

/// Fait passer une mémoire d'avant l'index à la forme actuelle : l'ancien `index.md`
/// devient `about.md`, `journal.md` est rangé par mois, l'index est reconstruit.
/// Idempotent ; rend vrai si quelque chose a changé.
fn migrate(dir: &Path) -> io::Result<bool> {
    let mut changed = false;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        fs::write(&ignore, format!("{LAST_DIGEST}\n"))?;
        changed = true;
    }
    fs::create_dir_all(dir.join("notes"))?;
    let index = dir.join("index.md");
    let old_index = fs::read_to_string(&index).unwrap_or_default();
    if !dir.join("about.md").exists() {
        let kept = old_index.trim();
        let about = if kept.is_empty()
            || old_index == OLD_INDEX_TEMPLATE
            || old_index.starts_with(INDEX_HEADER.trim_end())
        {
            ABOUT_TEMPLATE.to_string()
        } else {
            format!("{kept}\n")
        };
        fs::write(dir.join("about.md"), about)?;
        changed = true;
    }
    let legacy = dir.join("journal.md");
    if legacy.exists() {
        let text = fs::read_to_string(&legacy)?;
        let mut months: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        let mut month = timestamp()[..7].to_string();
        for line in text.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            if let Some(date) = line.strip_prefix("- ")
                && date.len() >= 7
                && is_month_file(&format!("{}.md", &date[..7]))
            {
                month = date[..7].to_string();
            }
            months.entry(month.clone()).or_default().push(line);
        }
        fs::create_dir_all(dir.join("journal"))?;
        for (month, lines) in months {
            let path = dir.join("journal").join(format!("{month}.md"));
            let mut text =
                fs::read_to_string(&path).unwrap_or_else(|_| format!("# Journal {month}\n\n"));
            for line in lines {
                text.push_str(line);
                text.push('\n');
            }
            fs::write(path, text)?;
        }
        fs::remove_file(legacy)?;
        changed = true;
    }
    let before = fs::read_to_string(&index).ok();
    rebuild_index(dir)?;
    if fs::read_to_string(&index).ok() != before {
        changed = true;
    }
    Ok(changed)
}

/// Un écart relevé dans une mémoire ; `for_agent` : à lui signaler dans son digest.
struct Issue {
    file: Option<String>,
    text: String,
    for_agent: bool,
}

/// Les écarts relevés mécaniquement : rien n'y est jugé, seulement compté ou vérifié.
fn issues(dir: &Path, workspace: Option<&Path>) -> Vec<Issue> {
    let mut found = vec![];
    let mut push = |file: Option<&str>, text: String, for_agent: bool| {
        found.push(Issue {
            file: file.map(String::from),
            text,
            for_agent,
        })
    };
    let about = fs::read_to_string(dir.join("about.md")).unwrap_or_default();
    if about.trim().is_empty() || about == ABOUT_TEMPLATE {
        push(
            Some("about.md"),
            "about.md est vide : écris qui tu es, comment tu t'organises et ce qui est en cours"
                .into(),
            true,
        );
    } else if about.trim().chars().count() > ABOUT_LIMIT {
        push(
            Some("about.md"),
            format!(
                "about.md fait {} caractères (limite {ABOUT_LIMIT}) : passe le détail dans des notes",
                about.trim().chars().count()
            ),
            true,
        );
    }
    let index = fs::read_to_string(dir.join("index.md")).unwrap_or_default();
    let entries = index_entries(&index).join("\n");
    if entries.chars().count() > INDEX_LIMIT {
        push(
            Some("index.md"),
            format!(
                "l'index fait {} caractères (limite {INDEX_LIMIT}) : regroupe des notes",
                entries.chars().count()
            ),
            true,
        );
    }
    for line in index_entries(&index) {
        if let Some(start) = line.find("](")
            && let Some(end) = line[start + 2..].find(')')
        {
            let target = &line[start + 2..start + 2 + end];
            if !dir.join(target).exists() {
                push(
                    Some("index.md"),
                    format!("l'index pointe vers {target}, qui n'existe pas"),
                    false,
                );
            }
        }
    }
    let notes = notes(dir);
    for note in &notes {
        if note.description.is_none() {
            push(
                Some(&note.file),
                format!(
                    "{} n'a pas de description : l'index ne dit pas quand l'ouvrir",
                    note.file
                ),
                true,
            );
        }
    }
    let inbox = inbox_lines(&fs::read_to_string(dir.join("inbox.md")).unwrap_or_default());
    if !inbox.is_empty() {
        push(
            Some("inbox.md"),
            format!("{} fait(s) à ranger dans des notes", inbox.len()),
            false,
        );
    }
    if let Some(workspace) = workspace.filter(|path| path.is_dir()) {
        let mut cited = vec![("about.md".to_string(), about.clone())];
        for note in &notes {
            cited.push((
                note.file.clone(),
                fs::read_to_string(dir.join(&note.file)).unwrap_or_default(),
            ));
        }
        for (file, text) in cited {
            for path in cited_paths(&text) {
                let target = if let Some(home) = path.strip_prefix("~/") {
                    std::env::var_os("HOME")
                        .map_or_else(|| PathBuf::from(&path), |h| PathBuf::from(h).join(home))
                } else if path.starts_with('/') {
                    PathBuf::from(&path)
                } else {
                    workspace.join(&path)
                };
                // Un chemin de la mémoire elle-même (`notes/x.md`) n'est pas dans le workspace.
                if !target.exists() && !dir.join(&path).exists() {
                    push(
                        Some(&file),
                        format!("{file} cite `{path}`, introuvable"),
                        false,
                    );
                }
            }
        }
    }
    let changes = history(dir, None, 500);
    if !changes.is_empty() && !changes.iter().any(|change| change.by_agent) {
        push(
            None,
            "l'agent n'a jamais écrit dans sa mémoire".into(),
            false,
        );
    }
    found
}

/// Chemins de fichiers cités entre accents graves : au moins un `/` et une extension.
fn cited_paths(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .filter(|token| {
            !token.is_empty()
                && token.len() < 200
                // Un chemin abrégé (`.../x.pdf`) ne se vérifie pas.
                && !token.starts_with("...")
                && !token.starts_with('…')
                && !token.contains(char::is_whitespace)
                && token.contains('/')
                && !token.contains("://")
                && token
                    .rsplit('/')
                    .next()
                    .is_some_and(|name| name.contains('.') && !name.starts_with('.'))
        })
        .map(String::from)
        .collect()
}

/// Historique git, des écritures les plus récentes aux plus anciennes.
fn history(dir: &Path, file: Option<&str>, limit: usize) -> Vec<MemoryChange> {
    let limit = format!("-n{limit}");
    let mut args = vec!["log", &limit, "--format=%x1e%H%x1f%cI%x1f%s", "--name-only"];
    if let Some(file) = file {
        args.push("--");
        args.push(file);
    }
    let Some(out) = git_output(dir, &args) else {
        return vec![];
    };
    out.split('\u{1e}')
        .filter_map(|record| {
            let mut lines = record.lines();
            let head = lines.next()?;
            let mut parts = head.split('\u{1f}');
            let commit = parts.next()?.to_string();
            let date = parts.next()?.to_string();
            let message = parts.next().unwrap_or_default().to_string();
            Some(MemoryChange {
                by_agent: message.contains("par l'agent"),
                files: lines
                    .filter(|line| !line.trim().is_empty())
                    .map(String::from)
                    .collect(),
                commit,
                date,
                message,
            })
        })
        .collect()
}

/// Sortie d'une commande git ; `None` si git manque ou échoue.
fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    if !dir.join(".git").exists() {
        return None;
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Commit de tout le dossier. Sans git installé, la mémoire marche sans historique.
fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(
        dir,
        &[
            "-c",
            "user.name=Argos",
            "-c",
            "user.email=argos@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            message,
        ],
    );
}

fn git(dir: &Path, args: &[&str]) {
    let _ = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Date et heure UTC, `AAAA-MM-JJ HH:MM`.
fn timestamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

/// Jours depuis 1970-01-01 → (année, mois, jour), algorithme de H. Hinnant.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory() -> (tempfile::TempDir, Memory, AgentId) {
        let root = tempfile::tempdir().unwrap();
        let memory = Memory::new(root.path());
        let agent = AgentId::new("a1");
        memory.ensure(&agent).unwrap();
        (root, memory, agent)
    }

    fn git_log(memory: &Memory, agent: &AgentId) -> String {
        let log = Command::new("git")
            .arg("-C")
            .arg(memory.dir(agent))
            .args(["log", "--format=%s"])
            .output()
            .unwrap();
        String::from_utf8(log.stdout).unwrap()
    }

    #[test]
    fn a_new_memory_has_its_files_and_history() {
        let (_root, memory, agent) = memory();
        assert_eq!(memory.list(&agent).unwrap(), vec!["about.md", "index.md"]);
        assert!(memory.dir(&agent).join(".git").exists());
        // Idempotent : un second appel ne réécrit rien.
        memory
            .write(&agent, "about.md", "Je suis Domotique.", false, None)
            .unwrap();
        memory.ensure(&agent).unwrap();
        assert_eq!(
            memory.read(&agent, "about.md").unwrap(),
            "Je suis Domotique.\n"
        );
    }

    #[test]
    fn the_agent_writes_only_inside_its_memory() {
        let (_root, memory, agent) = memory();
        memory
            .write(
                &agent,
                "notes/éclairage.md",
                "Philips Hue",
                false,
                Some("lampes"),
            )
            .unwrap();
        memory
            .write(&agent, "notes/éclairage.md", "3 pièces", true, None)
            .unwrap();
        let note = memory.read(&agent, "notes/éclairage.md").unwrap();
        assert!(
            note.starts_with("---\ndescription: lampes\nupdated: "),
            "{note}"
        );
        assert!(note.ends_with("\n\nPhilips Hue\n3 pièces\n"), "{note}");
        for refused in [
            "../x.md",
            "/etc/passwd",
            "notes/../../x.md",
            "notes/x.txt",
            "state.md",
            "index.md",
            "journal/2026-11.md",
            "autre.md",
        ] {
            assert!(
                memory
                    .write(&agent, refused, "x", false, Some("d"))
                    .is_err(),
                "{refused}"
            );
        }
        memory.write_state(&agent, "# État").unwrap();
        assert_eq!(memory.read(&agent, "state.md").unwrap(), "# État");
    }

    #[test]
    fn a_note_needs_a_description_and_the_index_follows() {
        let (_root, memory, agent) = memory();
        let refusal = memory
            .write(&agent, "notes/salon.md", "Pont Hue", false, None)
            .unwrap_err();
        assert!(refusal.contains("description"), "{refusal}");
        memory
            .write(
                &agent,
                "notes/salon.md",
                "# Le salon\n\nPont Hue",
                false,
                Some("matériel du salon, à ouvrir avant d'y toucher"),
            )
            .unwrap();
        // Une réécriture garde la description.
        memory
            .write(
                &agent,
                "notes/salon.md",
                "# Le salon\n\nPont Hue v2",
                false,
                None,
            )
            .unwrap();
        let index = memory.read(&agent, "index.md").unwrap();
        assert!(
            index.contains(
                "- [Le salon](notes/salon.md) — matériel du salon, à ouvrir avant d'y toucher"
            ),
            "{index}"
        );
        // Un en-tête fourni dans le contenu vaut description.
        memory
            .write(
                &agent,
                "notes/cuisine.md",
                "---\ndescription: four et hotte\n---\n\nFour Bosch",
                false,
                None,
            )
            .unwrap();
        let index = memory.read(&agent, "index.md").unwrap();
        assert!(
            index.contains("[cuisine](notes/cuisine.md) — four et hotte"),
            "{index}"
        );
        assert!(
            memory
                .read(&agent, "notes/cuisine.md")
                .unwrap()
                .ends_with("\n\nFour Bosch\n")
        );
    }

    #[test]
    fn the_journal_is_kept_by_month_and_never_rewritten() {
        let (_root, memory, agent) = memory();
        memory.log(&agent, "Agent créé").unwrap();
        memory
            .write(&agent, "journal.md", "- note de l'agent", true, None)
            .unwrap();
        assert!(
            memory
                .write(&agent, "journal.md", "x", false, None)
                .is_err()
        );
        let month = current_journal();
        assert!(memory.list(&agent).unwrap().contains(&month));
        let journal = memory.read(&agent, "journal.md").unwrap();
        assert_eq!(journal, memory.read(&agent, &month).unwrap());
        assert!(
            journal.contains("· Agent créé\n- note de l'agent\n"),
            "{journal}"
        );
    }

    #[test]
    fn an_old_memory_moves_to_the_index() {
        let root = tempfile::tempdir().unwrap();
        let memory = Memory::new(root.path());
        let agent = AgentId::new("ancien");
        let dir = memory.dir(&agent);
        fs::create_dir_all(dir.join("notes")).unwrap();
        fs::write(
            dir.join("index.md"),
            "# Index\n\nJe suis Maison, préférences : 19 °C.\n",
        )
        .unwrap();
        fs::write(
            dir.join("journal.md"),
            "# Journal\n\n- 2026-10-30 08:00 UTC · un\n- note sans date\n- 2026-11-02 09:00 UTC · deux\n",
        )
        .unwrap();
        fs::write(dir.join("notes/maison.md"), "Chaudière au sous-sol.\n").unwrap();
        git(&dir, &["init", "-q"]);
        commit(&dir, "ancienne mémoire");

        memory.ensure(&agent).unwrap();
        assert_eq!(
            memory.read(&agent, "about.md").unwrap(),
            "# Index\n\nJe suis Maison, préférences : 19 °C.\n"
        );
        assert_eq!(
            memory.read(&agent, "journal/2026-10.md").unwrap(),
            "# Journal 2026-10\n\n- 2026-10-30 08:00 UTC · un\n- note sans date\n"
        );
        assert!(
            memory
                .read(&agent, "journal/2026-11.md")
                .unwrap()
                .contains("· deux")
        );
        assert!(!dir.join("journal.md").exists());
        let index = memory.read(&agent, "index.md").unwrap();
        assert!(
            index.contains("- [maison](notes/maison.md) — (sans description)"),
            "{index}"
        );
        assert!(git_log(&memory, &agent).starts_with("mémoire passée à l'index"));
        // Une seconde fois, rien ne change.
        memory.ensure(&agent).unwrap();
        assert!(git_log(&memory, &agent).starts_with("mémoire passée à l'index"));
    }

    #[test]
    fn the_digest_holds_about_index_inbox_state_and_recent_journal() {
        let (_root, memory, agent) = memory();
        memory
            .write(&agent, "about.md", "Je gère la maison.", false, None)
            .unwrap();
        memory
            .write(
                &agent,
                "notes/salon.md",
                "Hue",
                false,
                Some("lampes du salon"),
            )
            .unwrap();
        memory
            .write_state(&agent, "Rôle : Agent « Domotique »")
            .unwrap();
        memory.retain(&agent, "l'utilisateur veut 19 °C").unwrap();
        for n in 0..30 {
            memory.log(&agent, &format!("fait {n}")).unwrap();
        }
        let digest = memory.digest(&agent).unwrap();
        assert!(digest.contains("Je gère la maison."));
        assert!(digest.contains("[salon](notes/salon.md) — lampes du salon"));
        assert!(!digest.contains("Hue"), "les notes se lisent à la demande");
        assert!(digest.contains("### À ranger (inbox.md, 1 fait(s))"));
        assert!(digest.contains("l'utilisateur veut 19 °C"));
        assert!(digest.contains("Rôle : Agent « Domotique »"));
        assert!(digest.contains("fait 29"));
        assert!(
            !digest.contains("fait 9\n"),
            "seule la fin du journal est reprise"
        );
        // Gardé pour la console.
        let overview = memory.overview(&agent, None).unwrap();
        assert_eq!(overview.digest.as_deref(), Some(digest.as_str()));
        assert!(!overview.digest_truncated);
        assert_eq!(overview.inbox.len(), 1);
        assert!(
            !memory
                .list(&agent)
                .unwrap()
                .contains(&LAST_DIGEST.to_string())
        );
    }

    #[test]
    fn the_digest_is_bounded_and_says_so() {
        let (_root, memory, agent) = memory();
        memory
            .write(&agent, "about.md", &"é".repeat(20_000), false, None)
            .unwrap();
        let digest = memory.digest(&agent).unwrap();
        assert!(digest.len() < DIGEST_LIMIT + 200);
        assert!(digest.contains("digest tronqué"));
        assert!(memory.overview(&agent, None).unwrap().digest_truncated);
    }

    #[test]
    fn issues_are_found_mechanically() {
        let (root, memory, agent) = memory();
        let workspace = root.path().join("ws");
        fs::create_dir_all(workspace.join("data")).unwrap();
        fs::write(workspace.join("data/ok.json"), "{}").unwrap();
        let dir = memory.dir(&agent);
        fs::write(dir.join("notes/brute.md"), "Écrite à la main.\n").unwrap();
        memory
            .write(
                &agent,
                "notes/fichiers.md",
                "Liste : `data/ok.json`, `data/perdu.json`, `https://x.fr/a.b`, `.../loin.pdf`, `notes/fichiers.md`",
                false,
                Some("où sont les données"),
            )
            .unwrap();
        let overview = memory.overview(&agent, Some(&workspace)).unwrap();
        let texts: Vec<&str> = overview.issues.iter().map(|i| i.text.as_str()).collect();
        assert!(
            texts.iter().any(|t| t.starts_with("about.md est vide")),
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("notes/brute.md n'a pas de description")),
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("`data/perdu.json`, introuvable")),
            "{texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("ok.json")
                || t.contains("x.fr")
                || t.contains("loin.pdf")
                || t.contains("`notes/")),
            "{texts:?}"
        );
        assert!(overview.last_agent_write.is_some());
        assert_eq!(overview.notes.len(), 2);

        // Une mémoire où l'agent n'a jamais écrit.
        let silent = AgentId::new("muet");
        memory.ensure(&silent).unwrap();
        memory.log(&silent, "mission reçue").unwrap();
        let overview = memory.overview(&silent, None).unwrap();
        assert!(overview.last_agent_write.is_none());
        assert!(
            overview
                .issues
                .iter()
                .any(|i| i.text.contains("jamais écrit")),
            "{:?}",
            overview.issues
        );
    }

    #[test]
    fn history_tells_argos_from_the_agent() {
        let (_root, memory, agent) = memory();
        memory
            .write(&agent, "about.md", "Je suis Courses.", false, None)
            .unwrap();
        memory.log(&agent, "mission reçue").unwrap();
        let changes = memory.history(&agent, None).unwrap();
        assert_eq!(changes[0].message, "journal");
        assert!(!changes[0].by_agent);
        assert!(changes[1].by_agent);
        assert_eq!(changes[1].files, vec!["about.md"]);
        let about = memory.history(&agent, Some("about.md")).unwrap();
        assert!(
            about
                .iter()
                .all(|c| c.files.contains(&"about.md".to_string()))
        );
        let diff = memory.diff(&agent, &changes[1].commit).unwrap();
        assert!(diff.contains("+Je suis Courses."), "{diff}");
        assert!(memory.diff(&agent, "HEAD; rm").is_err());
        assert!(memory.history(&agent, Some("../x")).is_err());
    }

    #[test]
    fn search_finds_lines_across_files() {
        let (_root, memory, agent) = memory();
        memory
            .write(
                &agent,
                "notes/matériel.md",
                "Pont Hue au salon",
                false,
                Some("matériel"),
            )
            .unwrap();
        memory.log(&agent, "ampoule du SALON changée").unwrap();
        let found = memory.search(&agent, "salon").unwrap();
        let files: Vec<&str> = found.iter().map(|f| f.file.as_str()).collect();
        assert_eq!(files, vec![current_journal().as_str(), "notes/matériel.md"]);
    }

    #[test]
    fn every_write_is_committed() {
        let (_root, memory, agent) = memory();
        memory.write(&agent, "about.md", "v2", false, None).unwrap();
        assert!(git_log(&memory, &agent).lines().count() >= 2);
    }

    #[test]
    fn a_mirror_is_an_exact_copy_without_history() {
        let (_root, memory, agent) = memory();
        memory
            .apply(
                &agent,
                MemoryOp::Write {
                    file: "notes/a.md".into(),
                    content: "A".into(),
                    append: false,
                    description: Some("la lettre A".into()),
                },
            )
            .unwrap();
        memory.log(&agent, "fait").unwrap();
        let snapshot = memory.snapshot(&agent).unwrap();
        let hub = tempfile::tempdir().unwrap();
        let mirror = Memory::new(hub.path());
        mirror.mirror(&agent, &snapshot).unwrap();
        assert_eq!(
            mirror.read(&agent, "notes/a.md").unwrap(),
            memory.read(&agent, "notes/a.md").unwrap()
        );
        assert_eq!(mirror.list(&agent).unwrap(), memory.list(&agent).unwrap());
        assert!(!mirror.dir(&agent).join(".git").exists());
        assert_eq!(mirror.agents(), vec![agent.clone()]);

        // Une note supprimée sur le nœud disparaît du miroir.
        let without: Vec<_> = snapshot
            .into_iter()
            .filter(|(file, _)| file != "notes/a.md")
            .collect();
        mirror.mirror(&agent, &without).unwrap();
        assert!(mirror.read(&agent, "notes/a.md").is_err());
        // Un chemin hors de la mémoire est refusé.
        assert!(
            mirror
                .mirror(&agent, &[("../x.md".into(), "x".into())])
                .is_err()
        );
    }

    #[test]
    fn writes_are_told_apart_from_reads() {
        assert!(MemoryOp::Log { fact: "x".into() }.writes());
        assert!(MemoryOp::Retain { fact: "x".into() }.writes());
        assert!(!MemoryOp::Digest.writes());
        assert!(!MemoryOp::Overview { workspace: None }.writes());
        assert!(
            !MemoryOp::Read {
                file: "index.md".into()
            }
            .writes()
        );
    }

    #[test]
    fn a_memory_moves_with_its_history_and_the_old_copy_is_set_aside() {
        let home = tempfile::tempdir().unwrap();
        let from = Memory::new(home.path().join("depart/memory"));
        let to = Memory::new(home.path().join("arrivee/memory"));
        let agent = AgentId::new("a1");
        from.ensure(&agent).unwrap();
        from.write(
            &agent,
            "notes/maison.md",
            "Thermostat à 19 °C.",
            false,
            Some("chauffage"),
        )
        .unwrap();
        let package = match from.apply(&agent, MemoryOp::Export).unwrap() {
            MemoryOutput::Package(package) => package,
            other => panic!("paquet attendu : {other:?}"),
        };
        assert!(package.bundle.is_some());
        // Une mémoire déjà là est mise de côté, pas écrasée.
        to.mirror(&agent, &[("index.md".into(), "miroir".into())])
            .unwrap();
        to.apply(&agent, MemoryOp::Import { package }).unwrap();
        assert!(
            to.read(&agent, "notes/maison.md")
                .unwrap()
                .ends_with("Thermostat à 19 °C.\n")
        );
        let log = git_log(&to, &agent);
        assert!(log.contains("notes/maison.md écrit par l'agent"), "{log}");
        assert!(log.contains("mémoire créée"), "{log}");
        assert!(to.dir(&agent).join("notes").is_dir());

        from.apply(&agent, MemoryOp::Archive).unwrap();
        assert!(from.agents().is_empty());
        let moved: Vec<_> = fs::read_dir(home.path().join("depart/memory-moved"))
            .unwrap()
            .collect();
        assert_eq!(moved.len(), 1);
        assert_eq!(
            fs::read_dir(home.path().join("arrivee/memory-moved"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn a_package_without_history_still_arrives() {
        let home = tempfile::tempdir().unwrap();
        let to = Memory::new(home.path().join("memory"));
        let agent = AgentId::new("a2");
        let package = MemoryPackage {
            bundle: None,
            files: vec![
                ("index.md".into(), "Je suis Courses.\n".into()),
                ("journal.md".into(), "# Journal\n".into()),
            ],
        };
        to.import(&agent, &package).unwrap();
        assert_eq!(to.list(&agent).unwrap(), ["index.md", "journal.md"]);
        assert!(to.dir(&agent).join(".git").exists());
        // Le réveil suivant la met à la forme actuelle.
        to.ensure(&agent).unwrap();
        assert_eq!(to.read(&agent, "about.md").unwrap(), "Je suis Courses.\n");
    }

    #[test]
    fn dates_are_converted_from_unix_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_751), (2026, 10, 25));
    }
}
