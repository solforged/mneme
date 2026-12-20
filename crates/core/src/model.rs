use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    Concept,
    Code,
    Cloze,
    Review,
}

impl CardKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Concept => "Concept",
            Self::Code => "Code",
            Self::Cloze => "Cloze",
            Self::Review => "Review",
        }
    }
}

impl FromStr for CardKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "concept" => Ok(Self::Concept),
            "code" => Ok(Self::Code),
            "cloze" => Ok(Self::Cloze),
            "review" => Ok(Self::Review),
            other => Err(format!(
                "invalid card kind '{other}' (expected concept, code, cloze, or review)"
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub kind: CardKind,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_lang: Option<String>,
    pub answer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub suspended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deck {
    pub schema: u32,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub cards: Vec<Card>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rating {
    Again,
    Hard,
    Good,
    Easy,
}

impl Rating {
    pub const ALL: [Rating; 4] = [Self::Again, Self::Hard, Self::Good, Self::Easy];

    pub fn grade(self) -> f64 {
        match self {
            Self::Again => 1.0,
            Self::Hard => 2.0,
            Self::Good => 3.0,
            Self::Easy => 4.0,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Again => 0,
            Self::Hard => 1,
            Self::Good => 2,
            Self::Easy => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Again => "Again",
            Self::Hard => "Hard",
            Self::Good => "Good",
            Self::Easy => "Easy",
        }
    }
}

impl fmt::Display for Rating {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl FromStr for Rating {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "1" | "again" => Ok(Self::Again),
            "2" | "hard" => Ok(Self::Hard),
            "3" | "good" => Ok(Self::Good),
            "4" | "easy" => Ok(Self::Easy),
            other => Err(format!(
                "invalid rating '{other}' (expected again/1, hard/2, good/3, or easy/4)"
            )),
        }
    }
}

/// Append-only event stored in `reviews/<host>-YYYY-MM.jsonl`.
///
/// Using an explicit `op` tag keeps the JSONL schema unambiguous for both Rust
/// and a future TypeScript Obsidian extension without ever mutating past lines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ReviewEvent {
    Review {
        schema: u32,
        card_id: String,
        ts: DateTime<Utc>,
        rating: Rating,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
        host: String,
    },
    Undo {
        schema: u32,
        card_id: String,
        ts: DateTime<Utc>,
        target_ts: DateTime<Utc>,
        host: String,
    },
}

impl ReviewEvent {
    pub fn card_id(&self) -> &str {
        match self {
            Self::Review { card_id, .. } | Self::Undo { card_id, .. } => card_id,
        }
    }

    pub fn ts(&self) -> DateTime<Utc> {
        match self {
            Self::Review { ts, .. } | Self::Undo { ts, .. } => *ts,
        }
    }

    pub fn schema(&self) -> u32 {
        match self {
            Self::Review { schema, .. } | Self::Undo { schema, .. } => *schema,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemoryParams {
    pub stability: f64,
    pub difficulty: f64,
    pub due: DateTime<Utc>,
    pub last_review: DateTime<Utc>,
    pub reps: u32,
    pub lapses: u32,
}

/// Memory state for a single card, derived purely by folding `ReviewEvent`s.
///
/// `New` carries no scheduling parameters so impossible states (such as a new
/// card with a stability value) are unrepresentable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum CardStage {
    #[default]
    New,
    Learning(MemoryParams),
    Review(MemoryParams),
    Relearning(MemoryParams),
}

impl CardStage {
    pub fn params(&self) -> Option<&MemoryParams> {
        match self {
            Self::New => None,
            Self::Learning(p) | Self::Review(p) | Self::Relearning(p) => Some(p),
        }
    }

    pub fn is_new(&self) -> bool {
        matches!(self, Self::New)
    }

    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        match self {
            Self::New => true,
            Self::Learning(p) | Self::Review(p) | Self::Relearning(p) => p.due <= now,
        }
    }

    pub fn is_mastered(&self) -> bool {
        matches!(self, Self::Review(p) if p.stability >= 21.0)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Learning(_) => "Learning",
            Self::Review(_) => "Review",
            Self::Relearning(_) => "Relearning",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Next,
    Todo,
    Waiting,
    Done,
    Cancelled,
}

impl TaskState {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Todo | Self::Next | Self::Waiting)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Todo => "TODO",
            Self::Next => "NEXT",
            Self::Waiting => "WAITING",
            Self::Done => "DONE",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn toggled(self) -> Self {
        if self.is_open() {
            Self::Done
        } else {
            Self::Todo
        }
    }

    pub fn cycled(self) -> Self {
        match self {
            Self::Todo => Self::Next,
            Self::Next => Self::Waiting,
            Self::Waiting => Self::Done,
            Self::Done => Self::Todo,
            Self::Cancelled => Self::Todo,
        }
    }
}

impl FromStr for TaskState {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "todo" => Ok(Self::Todo),
            "next" => Ok(Self::Next),
            "waiting" => Ok(Self::Waiting),
            "done" => Ok(Self::Done),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            other => Err(format!("invalid task state '{other}'")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Priority {
    A,
    B,
    C,
}

impl Priority {
    pub fn label(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub file: String,
    pub line: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub state: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub text: String,
    pub raw_line: String,
}

impl Task {
    pub fn location(&self) -> String {
        format!("{}:{}", self.file, self.line)
    }

    pub fn is_overdue(&self, today: NaiveDate) -> bool {
        self.state.is_open() && self.due.is_some_and(|d| d < today)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckStats {
    pub id: String,
    pub title: String,
    pub description: String,
    pub source: Option<String>,
    pub total: usize,
    pub active: usize,
    pub due_now: usize,
    pub new_cards: usize,
    pub learning: usize,
    pub mastered: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStatus {
    pub vault: String,
    pub decks: usize,
    pub cards_total: usize,
    pub cards_due: usize,
    pub cards_new: usize,
    pub cards_learning: usize,
    pub reviewed_today: usize,
    pub tasks_open: usize,
    pub tasks_next: usize,
    pub tasks_overdue: usize,
}
