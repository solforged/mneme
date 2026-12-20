use crate::fsrs::{FsrsConfig, count_reviewed_on_day, replay_events};
use crate::model::{
    Card, CardStage, Deck, DeckStats, Rating, ReviewEvent, SCHEMA_VERSION, Task, TaskState,
    VaultStatus,
};
use crate::tasks::{TaskEditError, parse_tasks_from_str, set_task_state_in_str};
use chrono::{DateTime, Datelike, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use thiserror::Error;

const TASK_DIRS: [&str; 4] = ["investigations", "projects", "interests", "concepts"];

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("JSON parse error in {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("JSONL parse error in {path}:{line}: {source}")]
    Jsonl {
        path: PathBuf,
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("deck '{0}' not found")]
    DeckNotFound(String),
    #[error("card '{0}' not found")]
    CardNotFound(String),
    #[error("card '{0}' already exists in deck '{1}'")]
    DuplicateCard(String, String),
    #[error("invalid identifier '{0}' (expected lowercase letters, digits, '-', '_', or '/')")]
    InvalidId(String),
    #[error("task edit failed in {path}: {source}")]
    TaskEdit {
        path: PathBuf,
        #[source]
        source: TaskEditError,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ValidationIssue {
    pub path: String,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct DueCard {
    pub deck_id: String,
    pub deck_title: String,
    pub card: Card,
    pub stage: CardStage,
}

#[derive(Clone, Debug)]
pub struct VaultStore {
    root: PathBuf,
    host: String,
}

impl VaultStore {
    pub fn new(root: PathBuf, host: String) -> Self {
        Self { root, host }
    }

    pub fn from_env() -> Self {
        Self::new(default_vault_dir(), default_host_name())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn decks_dir(&self) -> PathBuf {
        self.root.join("decks")
    }

    pub fn reviews_dir(&self) -> PathBuf {
        self.root.join("reviews")
    }

    pub fn deck_path(&self, deck_id: &str) -> PathBuf {
        self.decks_dir().join(format!("{deck_id}.json"))
    }

    pub fn load_decks(&self) -> Result<Vec<Deck>, StoreError> {
        let dir = self.decks_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|source| StoreError::Io {
            path: dir.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| StoreError::Io {
                path: dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                paths.push(path);
            }
        }
        paths.sort();

        let mut decks = Vec::with_capacity(paths.len());
        for path in paths {
            let raw = fs::read_to_string(&path).map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
            let deck: Deck = serde_json::from_str(&raw).map_err(|source| StoreError::Json {
                path: path.clone(),
                source,
            })?;
            decks.push(deck);
        }
        Ok(decks)
    }

    pub fn save_deck(&self, deck: &Deck) -> Result<PathBuf, StoreError> {
        validate_slug(&deck.id)?;
        let dir = self.decks_dir();
        fs::create_dir_all(&dir).map_err(|source| StoreError::Io {
            path: dir.clone(),
            source,
        })?;
        let path = self.deck_path(&deck.id);
        let mut json = serde_json::to_string_pretty(deck).map_err(|source| StoreError::Json {
            path: path.clone(),
            source,
        })?;
        json.push('\n');
        write_atomic(&path, json.as_bytes())?;
        Ok(path)
    }

    pub fn upsert_card(&self, deck_id: &str, card: Card) -> Result<PathBuf, StoreError> {
        validate_slug(deck_id)?;
        validate_card_id(&card.id)?;
        let mut decks = self.load_decks()?;
        for d in &decks {
            if d.id != deck_id && d.cards.iter().any(|c| c.id == card.id) {
                return Err(StoreError::DuplicateCard(card.id, d.id.clone()));
            }
        }
        let deck = decks
            .iter_mut()
            .find(|d| d.id == deck_id)
            .ok_or_else(|| StoreError::DeckNotFound(deck_id.to_owned()))?;
        if deck.cards.iter().any(|c| c.id == card.id) {
            return Err(StoreError::DuplicateCard(card.id, deck.id.clone()));
        }
        deck.cards.push(card);
        self.save_deck(deck)
    }

    pub fn load_events(&self) -> Result<Vec<ReviewEvent>, StoreError> {
        let dir = self.reviews_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|source| StoreError::Io {
            path: dir.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| StoreError::Io {
                path: dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                paths.push(path);
            }
        }
        paths.sort();

        let mut events = Vec::new();
        for path in paths {
            let raw = fs::read_to_string(&path).map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
            for (idx, line) in raw.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let ev: ReviewEvent =
                    serde_json::from_str(trimmed).map_err(|source| StoreError::Jsonl {
                        path: path.clone(),
                        line: idx + 1,
                        source,
                    })?;
                events.push(ev);
            }
        }
        Ok(events)
    }

    /// Append one immutable review or undo event to this host's monthly JSONL file.
    pub fn append_event(&self, event: &ReviewEvent) -> Result<PathBuf, StoreError> {
        let dir = self.reviews_dir();
        fs::create_dir_all(&dir).map_err(|source| StoreError::Io {
            path: dir.clone(),
            source,
        })?;
        let ts = event.ts();
        let filename = format!("{}-{:04}-{:02}.jsonl", self.host, ts.year(), ts.month());
        let path = dir.join(filename);
        let mut line = serde_json::to_string(event).map_err(|source| StoreError::Json {
            path: path.clone(),
            source,
        })?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
        file.write_all(line.as_bytes())
            .map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
        file.flush().map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(path)
    }

    pub fn record_review(
        &self,
        card_id: &str,
        rating: Rating,
        elapsed_ms: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<ReviewEvent, StoreError> {
        let event = ReviewEvent::Review {
            schema: SCHEMA_VERSION,
            card_id: card_id.to_owned(),
            ts: now,
            rating,
            elapsed_ms,
            host: self.host.clone(),
        };
        self.append_event(&event)?;
        Ok(event)
    }

    pub fn record_undo(
        &self,
        card_id: &str,
        target_ts: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<ReviewEvent, StoreError> {
        let event = ReviewEvent::Undo {
            schema: SCHEMA_VERSION,
            card_id: card_id.to_owned(),
            ts: now,
            target_ts,
            host: self.host.clone(),
        };
        self.append_event(&event)?;
        Ok(event)
    }

    pub fn load_tasks(&self) -> Result<Vec<Task>, StoreError> {
        let mut files = Vec::new();
        let now_md = self.root.join("now.md");
        if now_md.is_file() {
            files.push(("now.md".to_owned(), now_md));
        }

        for subdir in TASK_DIRS {
            let dir = self.root.join(subdir);
            if !dir.is_dir() {
                continue;
            }
            let mut entries = Vec::new();
            for entry in fs::read_dir(&dir).map_err(|source| StoreError::Io {
                path: dir.clone(),
                source,
            })? {
                let entry = entry.map_err(|source| StoreError::Io {
                    path: dir.clone(),
                    source,
                })?;
                let path = entry.path();
                let name = entry.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if path.is_file() && name_str.ends_with(".md") && name_str != "index.md" {
                    entries.push((format!("{subdir}/{name_str}"), path));
                }
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            files.extend(entries);
        }

        let mut tasks = Vec::new();
        for (rel, path) in files {
            let raw = fs::read_to_string(&path).map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
            tasks.extend(parse_tasks_from_str(&rel, &raw));
        }
        Ok(tasks)
    }

    pub fn set_task_state(&self, task: &Task, new_state: TaskState) -> Result<(), StoreError> {
        let path = self.root.join(&task.file);
        let content = fs::read_to_string(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        let updated = set_task_state_in_str(&content, task.line, &task.raw_line, new_state)
            .map_err(|source| StoreError::TaskEdit {
                path: path.clone(),
                source,
            })?;
        write_atomic(&path, updated.as_bytes())
    }

    pub fn compute_states(
        &self,
        events: &[ReviewEvent],
        cfg: &FsrsConfig,
    ) -> BTreeMap<String, CardStage> {
        replay_events(events, cfg)
    }

    pub fn due_cards(
        &self,
        decks: &[Deck],
        states: &BTreeMap<String, CardStage>,
        deck_filter: Option<&str>,
        now: DateTime<Utc>,
    ) -> Vec<DueCard> {
        let mut queue = Vec::new();
        for deck in decks {
            if let Some(filter) = deck_filter
                && deck.id != filter
            {
                continue;
            }
            for card in &deck.cards {
                if card.suspended {
                    continue;
                }
                let stage = states.get(&card.id).copied().unwrap_or(CardStage::New);
                if stage.is_due(now) {
                    queue.push(DueCard {
                        deck_id: deck.id.clone(),
                        deck_title: deck.title.clone(),
                        card: card.clone(),
                        stage,
                    });
                }
            }
        }
        // Order: Learning/Relearning first (earliest due), then overdue Review cards, then New cards.
        queue.sort_by_key(|item| match item.stage {
            CardStage::Learning(p) | CardStage::Relearning(p) => (0u8, p.due.timestamp()),
            CardStage::Review(p) => (1u8, p.due.timestamp()),
            CardStage::New => (2u8, item.card.created_at.timestamp()),
        });
        queue
    }

    pub fn deck_stats(
        &self,
        decks: &[Deck],
        states: &BTreeMap<String, CardStage>,
        now: DateTime<Utc>,
    ) -> Vec<DeckStats> {
        decks
            .iter()
            .map(|deck| {
                let mut active = 0;
                let mut due_now = 0;
                let mut new_cards = 0;
                let mut learning = 0;
                let mut mastered = 0;
                for card in &deck.cards {
                    if card.suspended {
                        continue;
                    }
                    active += 1;
                    let stage = states.get(&card.id).copied().unwrap_or(CardStage::New);
                    if stage.is_due(now) {
                        due_now += 1;
                    }
                    match stage {
                        CardStage::New => new_cards += 1,
                        CardStage::Learning(_) | CardStage::Relearning(_) => learning += 1,
                        CardStage::Review(_) if stage.is_mastered() => mastered += 1,
                        CardStage::Review(_) => {}
                    }
                }
                DeckStats {
                    id: deck.id.clone(),
                    title: deck.title.clone(),
                    description: deck.description.clone(),
                    source: deck.source.clone(),
                    total: deck.cards.len(),
                    active,
                    due_now,
                    new_cards,
                    learning,
                    mastered,
                }
            })
            .collect()
    }

    pub fn status(&self, now: DateTime<Utc>, cfg: &FsrsConfig) -> Result<VaultStatus, StoreError> {
        let decks = self.load_decks()?;
        let events = self.load_events()?;
        let states = replay_events(&events, cfg);
        let stats = self.deck_stats(&decks, &states, now);
        let tasks = self.load_tasks()?;
        let today = now.date_naive();

        Ok(VaultStatus {
            vault: self.root.display().to_string(),
            decks: stats.len(),
            cards_total: stats.iter().map(|s| s.active).sum(),
            cards_due: stats.iter().map(|s| s.due_now).sum(),
            cards_new: stats.iter().map(|s| s.new_cards).sum(),
            cards_learning: stats.iter().map(|s| s.learning).sum(),
            reviewed_today: count_reviewed_on_day(&events, now, |_| true),
            tasks_open: tasks.iter().filter(|t| t.state.is_open()).count(),
            tasks_next: tasks.iter().filter(|t| t.state == TaskState::Next).count(),
            tasks_overdue: tasks.iter().filter(|t| t.is_overdue(today)).count(),
        })
    }

    pub fn validate(&self) -> Result<Vec<ValidationIssue>, StoreError> {
        let mut issues = Vec::new();
        let decks = self.load_decks()?;
        let mut seen_decks = HashSet::new();
        let mut seen_cards = HashSet::new();

        for deck in &decks {
            let rel = format!("decks/{}.json", deck.id);
            if deck.schema != SCHEMA_VERSION {
                issues.push(ValidationIssue {
                    path: rel.clone(),
                    message: format!("unsupported deck schema {}", deck.schema),
                });
            }
            if validate_slug(&deck.id).is_err() {
                issues.push(ValidationIssue {
                    path: rel.clone(),
                    message: format!("invalid deck id '{}'", deck.id),
                });
            }
            if !seen_decks.insert(deck.id.clone()) {
                issues.push(ValidationIssue {
                    path: rel.clone(),
                    message: format!("duplicate deck id '{}'", deck.id),
                });
            }
            for card in &deck.cards {
                if validate_card_id(&card.id).is_err() {
                    issues.push(ValidationIssue {
                        path: rel.clone(),
                        message: format!("invalid card id '{}'", card.id),
                    });
                }
                if !seen_cards.insert(card.id.clone()) {
                    issues.push(ValidationIssue {
                        path: rel.clone(),
                        message: format!("duplicate card id '{}'", card.id),
                    });
                }
                if card.prompt.trim().is_empty() {
                    issues.push(ValidationIssue {
                        path: rel.clone(),
                        message: format!("card '{}' has an empty prompt", card.id),
                    });
                }
                if card.answer.trim().is_empty() {
                    issues.push(ValidationIssue {
                        path: rel.clone(),
                        message: format!("card '{}' has an empty answer", card.id),
                    });
                }
            }
        }

        let events = self.load_events()?;
        for ev in &events {
            if ev.schema() != SCHEMA_VERSION {
                issues.push(ValidationIssue {
                    path: "reviews/".into(),
                    message: format!(
                        "unsupported review event schema {} for card '{}'",
                        ev.schema(),
                        ev.card_id()
                    ),
                });
            }
            if !seen_cards.contains(ev.card_id()) {
                issues.push(ValidationIssue {
                    path: "reviews/".into(),
                    message: format!("review event references unknown card '{}'", ev.card_id()),
                });
            }
        }

        Ok(issues)
    }
}

pub fn default_vault_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MEMORY_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("wiki")
}

pub fn default_host_name() -> String {
    if let Ok(h) = std::env::var("MNEME_HOST")
        && !h.trim().is_empty()
    {
        return sanitize_host(&h);
    }
    if let Ok(h) = fs::read_to_string("/etc/hostname")
        && !h.trim().is_empty()
    {
        return sanitize_host(&h);
    }
    if let Ok(h) = std::env::var("HOSTNAME")
        && !h.trim().is_empty()
    {
        return sanitize_host(&h);
    }
    "local".into()
}

fn sanitize_host(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .split('.')
        .next()
        .unwrap_or("local")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect::<String>()
        .to_ascii_lowercase();
    if clean.is_empty() {
        "local".into()
    } else {
        clean
    }
}

pub fn validate_slug(id: &str) -> Result<(), StoreError> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidId(id.to_owned()))
    }
}

pub fn validate_card_id(id: &str) -> Result<(), StoreError> {
    let valid = !id.is_empty()
        && !id.starts_with('/')
        && !id.ends_with('/')
        && id.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '/'
        });
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidId(id.to_owned()))
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mneme.tmp");
    let tmp = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|source| StoreError::Io {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CardKind;

    fn temp_vault(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mneme-test-{name}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trips_decks_reviews_undo_and_tasks() {
        let root = temp_vault("roundtrip");
        let store = VaultStore::new(root.clone(), "amarna".into());
        let now = DateTime::from_timestamp(1_766_200_000, 0).unwrap();

        let deck = Deck {
            schema: SCHEMA_VERSION,
            id: "nix-config".into(),
            title: "Nix config".into(),
            description: "Nix drills".into(),
            source: Some("projects/nix-config.md".into()),
            cards: vec![Card {
                id: "nix-config/inherit".into(),
                kind: CardKind::Concept,
                tags: vec!["nix".into()],
                source: None,
                prompt: "What does `inherit a b;` expand to?".into(),
                code: None,
                code_lang: None,
                answer: "`a = a; b = b;`".into(),
                notes: None,
                created_at: now,
                suspended: false,
            }],
        };
        store.save_deck(&deck).unwrap();

        fs::create_dir_all(root.join("investigations")).unwrap();
        fs::write(
            root.join("investigations/plan.md"),
            "# Plan\n\n- [ ] NEXT Drill nix deck #nix\n",
        )
        .unwrap();

        let cfg = FsrsConfig::default();
        let status_before = store.status(now, &cfg).unwrap();
        assert_eq!(status_before.cards_due, 1);
        assert_eq!(status_before.tasks_next, 1);

        let rev = store
            .record_review("nix-config/inherit", Rating::Good, Some(4000), now)
            .unwrap();
        let status_after = store.status(now, &cfg).unwrap();
        assert_eq!(status_after.cards_due, 0);
        assert_eq!(status_after.reviewed_today, 1);

        store
            .record_undo("nix-config/inherit", rev.ts(), now + chrono::Duration::seconds(5))
            .unwrap();
        let status_undone = store.status(now, &cfg).unwrap();
        assert_eq!(status_undone.cards_due, 1);
        assert_eq!(status_undone.reviewed_today, 0);

        let issues = store.validate().unwrap();
        assert!(issues.is_empty(), "unexpected validation issues: {issues:?}");

        let _ = fs::remove_dir_all(&root);
    }
}
