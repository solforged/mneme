mod tui;

use chrono::Utc;
use clap::{Args, Parser, Subcommand, ValueEnum};
use mneme_core::{
    Card, CardKind, Deck, FsrsConfig, Rating, SCHEMA_VERSION, TaskState, VaultStore,
    default_host_name, default_vault_dir, format_duration, preview_intervals, replay_events,
};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Parser, Debug)]
#[command(
    name = "mneme",
    version,
    about = "Spaced repetition and org-style task manager for OKF wikis with a Tern TUI"
)]
struct Cli {
    /// Override wiki vault directory (default: $MEMORY_DIR or ~/wiki)
    #[arg(long, global = true)]
    dir: Option<PathBuf>,

    /// Override host name written to append-only review logs
    #[arg(long, global = true)]
    host: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum StartTab {
    Drill,
    Decks,
    Tasks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum TaskFilterArg {
    Open,
    All,
    Todo,
    Next,
    Waiting,
    Done,
    Cancelled,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Launch the interactive Tern Surface Protocol TUI (default)
    Tui {
        #[arg(long, value_enum, default_value_t = StartTab::Drill)]
        tab: StartTab,
        #[arg(long)]
        deck: Option<String>,
    },
    /// Show due card and open task counts
    Status {
        #[arg(long)]
        json: bool,
    },
    /// List decks with due, new, learning, and mastered counts
    Decks {
        #[arg(long)]
        json: bool,
    },
    /// List due cards in priority order
    Due {
        #[arg(long)]
        deck: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Record a review rating for one card (appends to reviews/<host>-YYYY-MM.jsonl)
    Review {
        card_id: String,
        rating: Rating,
        #[arg(long)]
        elapsed_ms: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// Create or manage decks
    Deck {
        #[command(subcommand)]
        action: DeckAction,
    },
    /// Add or inspect drill cards
    Card {
        #[command(subcommand)]
        action: CardAction,
    },
    /// List org-style tasks parsed from wiki Markdown files
    Tasks {
        #[arg(long, value_enum, default_value_t = TaskFilterArg::Open)]
        state: TaskFilterArg,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Toggle or cycle a task's checkbox/org state in place
    Task {
        #[command(subcommand)]
        action: TaskAction,
    },
    /// Validate all deck schemas, card IDs, and review event logs
    Validate {
        #[arg(long)]
        json: bool,
    },
    /// Install mneme into ~/.local/bin and link its Tern plugin
    Install {
        /// Path to the plugin/mneme directory (defaults to repo-relative discovery)
        #[arg(long)]
        plugin_dir: Option<PathBuf>,
        /// Skip calling `tern plugin link`
        #[arg(long)]
        no_plugin: bool,
    },
}

#[derive(Subcommand, Debug)]
enum DeckAction {
    /// Create an empty deck JSON file under decks/<id>.json
    Init {
        id: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long)]
        source: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum CardAction {
    /// Add a new validated card to an existing deck
    Add(AddCardArgs),
}

#[derive(Args, Debug)]
struct AddCardArgs {
    #[arg(long)]
    deck: String,
    /// Card slug (prefixed with `<deck>/` automatically if no `/` is present)
    #[arg(long)]
    id: String,
    #[arg(long, default_value = "concept")]
    kind: CardKind,
    #[arg(long)]
    prompt: String,
    #[arg(long)]
    answer: String,
    #[arg(long)]
    code: Option<String>,
    #[arg(long)]
    code_lang: Option<String>,
    #[arg(long)]
    notes: Option<String>,
    #[arg(long)]
    source: Option<String>,
    #[arg(long = "tag")]
    tags: Vec<String>,
}

#[derive(Subcommand, Debug)]
enum TaskAction {
    /// Toggle a task between open and done (`path/to/file.md:LINE`)
    Toggle { location: String },
    /// Cycle a task through TODO -> NEXT -> WAITING -> DONE (`path/to/file.md:LINE`)
    Cycle { location: String },
    /// Explicitly set a task's state (`path/to/file.md:LINE`)
    Set { location: String, state: TaskState },
}

fn main() {
    if let Err(err) = run() {
        eprintln!("mneme: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let vault = cli.dir.unwrap_or_else(default_vault_dir);
    let host = cli.host.unwrap_or_else(default_host_name);
    let store = VaultStore::new(vault, host);
    let cfg = FsrsConfig::default();
    let now = Utc::now();

    match cli.command.unwrap_or(Commands::Tui {
        tab: StartTab::Drill,
        deck: None,
    }) {
        Commands::Tui { tab, deck } => tui::run_tui(store, tab, deck),
        Commands::Status { json } => {
            let status = store.status(now, &cfg)?;
            if json {
                println!("{}", serde_json::to_string(&status)?);
            } else {
                println!("Vault:          {}", status.vault);
                println!(
                    "Cards:          {} due ({} new, {} learning) / {} active across {} deck(s)",
                    status.cards_due,
                    status.cards_new,
                    status.cards_learning,
                    status.cards_total,
                    status.decks
                );
                println!("Reviewed today: {}", status.reviewed_today);
                println!(
                    "Tasks:          {} open ({} NEXT, {} overdue)",
                    status.tasks_open, status.tasks_next, status.tasks_overdue
                );
            }
            Ok(())
        }
        Commands::Decks { json } => {
            let decks = store.load_decks()?;
            let events = store.load_events()?;
            let states = replay_events(&events, &cfg);
            let stats = store.deck_stats(&decks, &states, now);
            if json {
                println!("{}", serde_json::to_string_pretty(&stats)?);
            } else if stats.is_empty() {
                println!("No decks found in {}", store.decks_dir().display());
            } else {
                println!(
                    "{:<20} {:>5} {:>5} {:>5} {:>8}  TITLE",
                    "DECK", "DUE", "NEW", "TOTAL", "MASTERED"
                );
                for d in stats {
                    println!(
                        "{:<20} {:>5} {:>5} {:>5} {:>8}  {}",
                        d.id, d.due_now, d.new_cards, d.active, d.mastered, d.title
                    );
                }
            }
            Ok(())
        }
        Commands::Due { deck, json } => {
            let decks = store.load_decks()?;
            let events = store.load_events()?;
            let states = replay_events(&events, &cfg);
            let due = store.due_cards(&decks, &states, deck.as_deref(), now);

            #[derive(Serialize)]
            struct DueOut<'a> {
                deck_id: &'a str,
                card_id: &'a str,
                kind: CardKind,
                stage: &'static str,
                prompt: &'a str,
                source: Option<&'a str>,
            }

            if json {
                let rows: Vec<DueOut<'_>> = due
                    .iter()
                    .map(|d| DueOut {
                        deck_id: &d.deck_id,
                        card_id: &d.card.id,
                        kind: d.card.kind,
                        stage: d.stage.label(),
                        prompt: &d.card.prompt,
                        source: d.card.source.as_deref(),
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if due.is_empty() {
                println!("No cards due right now.");
            } else {
                for item in due {
                    println!(
                        "[{}] {:<32} ({}) {}",
                        item.stage.label(),
                        item.card.id,
                        item.card.kind.label(),
                        item.card.prompt
                    );
                }
            }
            Ok(())
        }
        Commands::Review {
            card_id,
            rating,
            elapsed_ms,
            json,
        } => {
            let decks = store.load_decks()?;
            let exists = decks
                .iter()
                .any(|d| d.cards.iter().any(|c| c.id == card_id));
            if !exists {
                return Err(mneme_core::StoreError::CardNotFound(card_id).into());
            }
            let events_before = store.load_events()?;
            let states_before = replay_events(&events_before, &cfg);
            let prev = states_before.get(&card_id).copied().unwrap_or_default();
            let previews = preview_intervals(prev, now, &cfg);
            let next_dur = previews[rating.index()].1;

            let ev = store.record_review(&card_id, rating, elapsed_ms, now)?;
            if json {
                println!("{}", serde_json::to_string(&ev)?);
            } else {
                println!(
                    "Recorded {rating} for {card_id} — next due in {}",
                    format_duration(next_dur)
                );
            }
            Ok(())
        }
        Commands::Deck { action } => match action {
            DeckAction::Init {
                id,
                title,
                description,
                source,
            } => {
                let path = store.deck_path(&id);
                if path.exists() {
                    return Err(format!("deck already exists at {}", path.display()).into());
                }
                let deck = Deck {
                    schema: SCHEMA_VERSION,
                    id,
                    title,
                    description,
                    source,
                    cards: Vec::new(),
                };
                let saved = store.save_deck(&deck)?;
                println!("Created deck {}", saved.display());
                Ok(())
            }
        },
        Commands::Card { action } => match action {
            CardAction::Add(args) => {
                let full_id = if args.id.contains('/') {
                    args.id
                } else {
                    format!("{}/{}", args.deck, args.id)
                };
                let card = Card {
                    id: full_id.clone(),
                    kind: args.kind,
                    tags: args.tags,
                    source: args.source,
                    prompt: args.prompt,
                    code: args.code,
                    code_lang: args.code_lang,
                    answer: args.answer,
                    notes: args.notes,
                    created_at: now,
                    suspended: false,
                };
                let saved = store.upsert_card(&args.deck, card)?;
                println!("Added card {full_id} to {}", saved.display());
                Ok(())
            }
        },
        Commands::Tasks { state, tag, json } => {
            let mut tasks = store.load_tasks()?;
            tasks.retain(|t| match state {
                TaskFilterArg::Open => t.state.is_open(),
                TaskFilterArg::All => true,
                TaskFilterArg::Todo => t.state == TaskState::Todo,
                TaskFilterArg::Next => t.state == TaskState::Next,
                TaskFilterArg::Waiting => t.state == TaskState::Waiting,
                TaskFilterArg::Done => t.state == TaskState::Done,
                TaskFilterArg::Cancelled => t.state == TaskState::Cancelled,
            });
            if let Some(tag_filter) = tag.as_deref() {
                let needle = tag_filter.trim_start_matches('#').to_ascii_lowercase();
                tasks.retain(|t| t.tags.iter().any(|tg| tg == &needle));
            }
            tasks.sort_by(|a, b| {
                a.state
                    .cmp(&b.state)
                    .then_with(|| a.due.is_none().cmp(&b.due.is_none()))
                    .then_with(|| a.due.cmp(&b.due))
                    .then_with(|| a.priority.is_none().cmp(&b.priority.is_none()))
                    .then_with(|| a.priority.cmp(&b.priority))
                    .then_with(|| a.file.cmp(&b.file))
                    .then_with(|| a.line.cmp(&b.line))
            });

            if json {
                println!("{}", serde_json::to_string_pretty(&tasks)?);
            } else if tasks.is_empty() {
                println!("No matching tasks.");
            } else {
                for t in tasks {
                    let due = t
                        .due
                        .map(|d| format!(" @due({d})"))
                        .unwrap_or_default();
                    let prio = t
                        .priority
                        .map(|p| format!(" [#{}]", p.label()))
                        .unwrap_or_default();
                    println!(
                        "{:<9} {:<38} {}{}{}",
                        t.state.label(),
                        t.location(),
                        t.text,
                        due,
                        prio
                    );
                }
            }
            Ok(())
        }
        Commands::Task { action } => match action {
            TaskAction::Toggle { location } => mutate_task(&store, &location, |s| s.toggled()),
            TaskAction::Cycle { location } => mutate_task(&store, &location, |s| s.cycled()),
            TaskAction::Set { location, state } => mutate_task(&store, &location, |_| state),
        },
        Commands::Validate { json } => {
            let issues = store.validate()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&issues)?);
            } else if issues.is_empty() {
                println!("Mneme schema valid ({})", store.root().display());
            } else {
                for issue in &issues {
                    eprintln!("{}: {}", issue.path, issue.message);
                }
            }
            if !issues.is_empty() {
                std::process::exit(1);
            }
            Ok(())
        }
        Commands::Install {
            plugin_dir,
            no_plugin,
        } => install_self(plugin_dir, no_plugin),
    }
}

fn mutate_task(
    store: &VaultStore,
    location: &str,
    next_fn: impl FnOnce(TaskState) -> TaskState,
) -> Result<(), Box<dyn std::error::Error>> {
    let (file, line_str) = location
        .rsplit_once(':')
        .ok_or_else(|| format!("expected FILE:LINE, got '{location}'"))?;
    let line: usize = line_str
        .parse()
        .map_err(|_| format!("invalid line number '{line_str}'"))?;

    let tasks = store.load_tasks()?;
    let task = tasks
        .iter()
        .find(|t| t.file == file && t.line == line)
        .ok_or_else(|| format!("no task found at {location}"))?;
    let next_state = next_fn(task.state);
    store.set_task_state(task, next_state)?;
    println!("Updated {} -> {}", task.location(), next_state.label());
    Ok(())
}

fn install_self(
    plugin_dir: Option<PathBuf>,
    no_plugin: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let exe = std::env::current_exe()?;
    let bin_dir = dirs::home_dir()
        .ok_or("could not determine HOME directory")?
        .join(".local/bin");
    fs::create_dir_all(&bin_dir)?;
    let dest = bin_dir.join("mneme");
    let tmp = bin_dir.join(format!(".mneme.tmp.{}", std::process::id()));
    fs::copy(&exe, &tmp)?;
    fs::rename(&tmp, &dest)?;
    println!("Installed binary to {}", dest.display());

    if !no_plugin {
        let resolved_plugin = plugin_dir.or_else(|| discover_plugin_dir(&exe));
        if let Some(dir) = resolved_plugin {
            let status = Command::new("tern")
                .args(["plugin", "link"])
                .arg(&dir)
                .status();
            match status {
                Ok(s) if s.success() => {
                    println!("Linked Tern plugin from {}", dir.display());
                }
                Ok(s) => {
                    return Err(format!("`tern plugin link` exited with status {s}").into());
                }
                Err(e) => {
                    eprintln!("Warning: could not invoke `tern` to link plugin ({e})");
                }
            }
        } else {
            eprintln!(
                "Warning: plugin/mneme directory not found automatically; run `tern plugin link <path>` manually"
            );
        }
    }
    Ok(())
}

fn discover_plugin_dir(exe: &Path) -> Option<PathBuf> {
    if let Ok(cwd) = std::env::current_dir() {
        let cand = cwd.join("plugin/mneme");
        if cand.join("plugin.toml").is_file() {
            return Some(cand);
        }
    }
    let mut cur = exe.parent();
    while let Some(dir) = cur {
        let cand = dir.join("plugin/mneme");
        if cand.join("plugin.toml").is_file() {
            return Some(cand);
        }
        cur = dir.parent();
    }
    None
}
