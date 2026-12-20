use crate::StartTab;
use chrono::{DateTime, Utc};
use mneme_core::{
    Card, CardStage, Deck, DeckStats, FsrsConfig, Rating, ReviewEvent, Task, TaskState,
    VaultStatus, VaultStore, format_duration, preview_intervals, replay_events,
    store::DueCard,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use tern_sdk::{
    Font, Input, Options, Session, SurfaceOptions, nodes, spans,
    ui::{
        self, BadgeSpec, Bound, Column, Extent, Node, StatItem, TableRow, Text, TextAlign,
        TextCell, Tone, View,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveTab {
    Drill,
    Decks,
    Tasks,
}

impl ActiveTab {
    fn id(self) -> &'static str {
        match self {
            Self::Drill => "drill",
            Self::Decks => "decks",
            Self::Tasks => "tasks",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "drill" => Some(Self::Drill),
            "decks" => Some(Self::Decks),
            "tasks" => Some(Self::Tasks),
            _ => None,
        }
    }

    fn from_start(start: StartTab) -> Self {
        match start {
            StartTab::Drill => Self::Drill,
            StartTab::Decks => Self::Decks,
            StartTab::Tasks => Self::Tasks,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Drill => Self::Decks,
            Self::Decks => Self::Tasks,
            Self::Tasks => Self::Drill,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Drill => Self::Tasks,
            Self::Decks => Self::Drill,
            Self::Tasks => Self::Decks,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskFilter {
    Open,
    Next,
    All,
    Done,
}

impl TaskFilter {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Next => "NEXT",
            Self::All => "All",
            Self::Done => "Done",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Open => Self::Next,
            Self::Next => Self::All,
            Self::All => Self::Done,
            Self::Done => Self::Open,
        }
    }

    fn matches(self, state: TaskState) -> bool {
        match self {
            Self::Open => state.is_open(),
            Self::Next => state == TaskState::Next,
            Self::All => true,
            Self::Done => !state.is_open(),
        }
    }
}

#[derive(Clone, Debug)]
enum Msg {
    SelectTab(String),
    RevealAnswer,
    Rate(Rating),
    SkipCard,
    UndoLast,
    ClearDeckFilter,
    SelectDeck(String),
    DrillDeck(String),
    SetTaskFilter(TaskFilter),
    SelectTask(String),
    ToggleTask(String),
    CycleTask(String),
    OpenSource(String),
    Reload,
}

struct LastReview {
    card_id: String,
    ts: DateTime<Utc>,
    rating: Rating,
}

struct AppState {
    store: VaultStore,
    cfg: FsrsConfig,
    tab: ActiveTab,
    deck_filter: Option<String>,
    decks: Vec<Deck>,
    events: Vec<ReviewEvent>,
    states: BTreeMap<String, CardStage>,
    deck_stats: Vec<DeckStats>,
    due_queue: Vec<DueCard>,
    tasks: Vec<Task>,
    status: VaultStatus,
    revealed: bool,
    card_shown_at: Instant,
    skipped_ids: Vec<String>,
    last_review: Option<LastReview>,
    selected_deck: Option<String>,
    task_filter: TaskFilter,
    selected_task: Option<String>,
    note: String,
}

impl AppState {
    fn load(
        store: VaultStore,
        tab: ActiveTab,
        deck_filter: Option<String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let cfg = FsrsConfig::default();
        let now = Utc::now();
        let decks = store.load_decks()?;
        let events = store.load_events()?;
        let states = replay_events(&events, &cfg);
        let deck_stats = store.deck_stats(&decks, &states, now);
        let due_queue = store.due_cards(&decks, &states, deck_filter.as_deref(), now);
        let mut tasks = store.load_tasks()?;
        sort_tasks(&mut tasks);
        let status = store.status(now, &cfg)?;

        let selected_deck = deck_filter
            .clone()
            .or_else(|| deck_stats.first().map(|d| d.id.clone()));
        let selected_task = tasks
            .iter()
            .find(|t| TaskFilter::Open.matches(t.state))
            .or_else(|| tasks.first())
            .map(Task::location);

        Ok(Self {
            store,
            cfg,
            tab,
            deck_filter,
            decks,
            events,
            states,
            deck_stats,
            due_queue,
            tasks,
            status,
            revealed: false,
            card_shown_at: Instant::now(),
            skipped_ids: Vec::new(),
            last_review: None,
            selected_deck,
            task_filter: TaskFilter::Open,
            selected_task,
            note: "Ready".into(),
        })
    }

    fn reload(&mut self) {
        let now = Utc::now();
        match (
            self.store.load_decks(),
            self.store.load_events(),
            self.store.load_tasks(),
        ) {
            (Ok(decks), Ok(events), Ok(mut tasks)) => {
                sort_tasks(&mut tasks);
                let states = replay_events(&events, &self.cfg);
                self.deck_stats = self.store.deck_stats(&decks, &states, now);
                self.due_queue =
                    self.store
                        .due_cards(&decks, &states, self.deck_filter.as_deref(), now);
                if let Ok(status) = self.store.status(now, &self.cfg) {
                    self.status = status;
                }
                self.decks = decks;
                self.events = events;
                self.states = states;
                self.tasks = tasks;
                self.ensure_valid_selections();
            }
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                self.note = format!("Reload failed: {e}");
            }
        }
    }

    fn ensure_valid_selections(&mut self) {
        if self
            .selected_deck
            .as_deref()
            .is_none_or(|id| !self.deck_stats.iter().any(|d| d.id == id))
        {
            self.selected_deck = self.deck_stats.first().map(|d| d.id.clone());
        }
        let filtered = self.filtered_tasks();
        if self
            .selected_task
            .as_deref()
            .is_none_or(|loc| !filtered.iter().any(|t| t.location() == loc))
        {
            self.selected_task = filtered.first().map(|t| t.location());
        }
    }

    fn current_due(&self) -> Option<&DueCard> {
        self.due_queue
            .iter()
            .find(|item| !self.skipped_ids.contains(&item.card.id))
            .or_else(|| self.due_queue.first())
    }

    fn filtered_tasks(&self) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|t| self.task_filter.matches(t.state))
            .collect()
    }

    fn selected_deck_stats(&self) -> Option<&DeckStats> {
        let id = self.selected_deck.as_deref()?;
        self.deck_stats.iter().find(|d| d.id == id)
    }

    fn selected_task_ref(&self) -> Option<&Task> {
        let loc = self.selected_task.as_deref()?;
        self.tasks.iter().find(|t| t.location() == loc)
    }

    fn move_selection(&mut self, delta: isize) {
        match self.tab {
            ActiveTab::Drill => {}
            ActiveTab::Decks => {
                if self.deck_stats.is_empty() {
                    return;
                }
                let cur = self
                    .selected_deck
                    .as_deref()
                    .and_then(|id| self.deck_stats.iter().position(|d| d.id == id))
                    .unwrap_or(0);
                let last = self.deck_stats.len() - 1;
                let next = cur.saturating_add_signed(delta).min(last);
                self.selected_deck = Some(self.deck_stats[next].id.clone());
            }
            ActiveTab::Tasks => {
                let list = self.filtered_tasks();
                if list.is_empty() {
                    return;
                }
                let cur = self
                    .selected_task
                    .as_deref()
                    .and_then(|loc| list.iter().position(|t| t.location() == loc))
                    .unwrap_or(0);
                let last = list.len() - 1;
                let next = cur.saturating_add_signed(delta).min(last);
                self.selected_task = Some(list[next].location());
            }
        }
    }

    fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::SelectTab(id) => {
                if let Some(tab) = ActiveTab::from_id(&id) {
                    self.tab = tab;
                }
            }
            Msg::RevealAnswer => {
                if self.current_due().is_some() {
                    self.revealed = true;
                }
            }
            Msg::Rate(rating) => {
                let Some(current) = self.current_due().cloned() else {
                    return;
                };
                let now = Utc::now();
                let elapsed_ms = self.card_shown_at.elapsed().as_millis() as u64;
                let previews = preview_intervals(current.stage, now, &self.cfg);
                let next_dur = previews[rating.index()].1;

                match self
                    .store
                    .record_review(&current.card.id, rating, Some(elapsed_ms), now)
                {
                    Ok(ev) => {
                        self.last_review = Some(LastReview {
                            card_id: current.card.id.clone(),
                            ts: ev.ts(),
                            rating,
                        });
                        self.skipped_ids.retain(|id| id != &current.card.id);
                        self.revealed = false;
                        self.card_shown_at = Instant::now();
                        self.reload();
                        self.note = format!(
                            "Rated {} ({}) — next in {}",
                            current.card.id,
                            rating.label(),
                            format_duration(next_dur)
                        );
                    }
                    Err(e) => {
                        self.note = format!("Failed to save review: {e}");
                    }
                }
            }
            Msg::SkipCard => {
                if let Some(current) = self.current_due().cloned() {
                    if !self.skipped_ids.contains(&current.card.id) {
                        self.skipped_ids.push(current.card.id.clone());
                    }
                    if self.skipped_ids.len() >= self.due_queue.len() {
                        self.skipped_ids.clear();
                    }
                    self.revealed = false;
                    self.card_shown_at = Instant::now();
                    self.note = format!("Skipped {}", current.card.id);
                }
            }
            Msg::UndoLast => {
                let Some(last) = self.last_review.take() else {
                    self.note = "Nothing to undo in this session".into();
                    return;
                };
                let now = Utc::now();
                match self.store.record_undo(&last.card_id, last.ts, now) {
                    Ok(_) => {
                        self.revealed = false;
                        self.card_shown_at = Instant::now();
                        self.reload();
                        self.note = format!("Undid {} ({})", last.card_id, last.rating.label());
                    }
                    Err(e) => {
                        self.note = format!("Undo failed: {e}");
                    }
                }
            }
            Msg::ClearDeckFilter => {
                self.deck_filter = None;
                self.skipped_ids.clear();
                self.revealed = false;
                self.card_shown_at = Instant::now();
                self.reload();
                self.note = "Drilling all decks".into();
            }
            Msg::SelectDeck(id) => {
                self.selected_deck = Some(id);
            }
            Msg::DrillDeck(id) => {
                self.deck_filter = Some(id.clone());
                self.selected_deck = Some(id.clone());
                self.skipped_ids.clear();
                self.revealed = false;
                self.card_shown_at = Instant::now();
                self.tab = ActiveTab::Drill;
                self.reload();
                self.note = format!("Drilling deck '{id}'");
            }
            Msg::SetTaskFilter(filter) => {
                self.task_filter = filter;
                self.ensure_valid_selections();
                self.note = format!("Showing {} tasks", filter.label());
            }
            Msg::SelectTask(loc) => {
                self.selected_task = Some(loc);
            }
            Msg::ToggleTask(loc) => {
                self.mutate_task_by_loc(&loc, TaskState::toggled);
            }
            Msg::CycleTask(loc) => {
                self.mutate_task_by_loc(&loc, TaskState::cycled);
            }
            Msg::OpenSource(target) => {
                self.open_in_tern(&target);
            }
            Msg::Reload => {
                self.reload();
                self.note = "Reloaded vault".into();
            }
        }
    }

    fn mutate_task_by_loc(&mut self, loc: &str, f: impl FnOnce(TaskState) -> TaskState) {
        let Some(task) = self.tasks.iter().find(|t| t.location() == loc).cloned() else {
            return;
        };
        let next_state = f(task.state);
        match self.store.set_task_state(&task, next_state) {
            Ok(()) => {
                self.reload();
                self.note = format!("{} -> {}", task.location(), next_state.label());
            }
            Err(e) => {
                self.note = format!("Task update failed: {e}");
            }
        }
    }

    fn open_in_tern(&mut self, spec: &str) {
        let resolved = resolve_source_path(self.store.root(), spec);
        match Command::new("tern")
            .args(["open", "--split", "right"])
            .arg(&resolved)
            .status()
        {
            Ok(s) if s.success() => {
                self.note = format!("Opened {resolved}");
            }
            Ok(s) => {
                self.note = format!("`tern open` exited with {s} ({resolved})");
            }
            Err(e) => {
                self.note = format!("Could not run `tern open`: {e}");
            }
        }
    }

    fn view(&self, plain: bool) -> View<Msg> {
        let main = nodes![
            self.head(),
            self.stats().key("stats"),
            self.nav(),
            self.body(plain),
        ];
        let dock = nodes![self.legend()];
        View::new().main(main).dock(dock)
    }

    fn head(&self) -> ui::Row<Msg> {
        let scope = self
            .deck_filter
            .as_deref()
            .map(|d| format!("deck: {d}"))
            .unwrap_or_else(|| self.store.root().display().to_string());

        let title = ui::text(spans![
            ui::span("Mneme").style("title"),
            " ",
            ui::span(scope).style("muted"),
        ])
        .key("title");

        let mut end_children: Vec<Node<Msg>> = Vec::new();
        if self.deck_filter.is_some() {
            end_children.push(
                ui::button("All decks")
                    .key("clear_filter")
                    .variant("quiet")
                    .size("sm")
                    .keys(["a"])
                    .on_click(Msg::ClearDeckFilter)
                    .into(),
            );
        }
        if self.last_review.is_some() {
            end_children.push(
                ui::button("Undo")
                    .key("undo")
                    .variant("quiet")
                    .size("sm")
                    .icon("undo")
                    .keys(["u"])
                    .on_click(Msg::UndoLast)
                    .into(),
            );
        }
        end_children.push(
            ui::button("Reload")
                .key("reload")
                .icon("repeat")
                .size("sm")
                .keys(["r"])
                .on_click(Msg::Reload)
                .into(),
        );

        ui::row()
            .key("head")
            .justify("between")
            .align("center")
            .child(title)
            .child(
                ui::row()
                    .key("end")
                    .gap("sm")
                    .align("center")
                    .children(end_children),
            )
    }

    fn stats(&self) -> ui::Stats<Msg> {
        let mut due_tile = StatItem::new("Due now", self.status.cards_due.to_string()).sub(
            format!(
                "{} new · {} learning",
                self.status.cards_new, self.status.cards_learning
            ),
        );
        if self.status.cards_due > 0 {
            due_tile = due_tile.tone(Tone::Accent);
        } else {
            due_tile = due_tile.tone(Tone::Success);
        }

        let mut today_tile =
            StatItem::new("Reviewed today", self.status.reviewed_today.to_string())
                .sub(format!("host: {}", self.store.host()));
        if self.status.reviewed_today > 0 {
            today_tile = today_tile.tone(Tone::Success);
        }

        let mut tasks_tile = StatItem::new("Open tasks", self.status.tasks_open.to_string()).sub(
            if self.status.tasks_overdue > 0 {
                format!(
                    "{} NEXT · {} overdue",
                    self.status.tasks_next, self.status.tasks_overdue
                )
            } else {
                format!("{} NEXT", self.status.tasks_next)
            },
        );
        if self.status.tasks_overdue > 0 {
            tasks_tile = tasks_tile.tone(Tone::Warning);
        } else if self.status.tasks_next > 0 {
            tasks_tile = tasks_tile.tone(Tone::Info);
        }

        let mastered: usize = self.deck_stats.iter().map(|d| d.mastered).sum();
        let mastery_tile =
            StatItem::new("Mastered", format!("{mastered}/{}", self.status.cards_total))
                .sub(format!("{} deck(s)", self.status.decks));

        ui::stats([due_tile, today_tile, tasks_tile, mastery_tile])
    }

    fn nav(&self) -> ui::Tabs<Msg> {
        let due_count = self.due_queue.len();
        let deck_count = self.deck_stats.len();
        let task_count = self.status.tasks_open;

        let drill_label = if due_count == 0 {
            spans!["Drill"]
        } else {
            spans!["Drill ", ui::span(due_count.to_string()).style("accent")]
        };
        let decks_label = spans!["Decks ", ui::span(deck_count.to_string()).style("muted")];
        let tasks_label = if task_count > 0 {
            spans!["Tasks ", ui::span(task_count.to_string()).style("accent")]
        } else {
            spans!["Tasks"]
        };

        // Include active tab and counts in the key so any tab-strip change
        // remounts `sf-tabs` cleanly; Tern 1.0.0's in-place `Op::Set` on
        // `tabs` duplicates multi-span tab labels.
        ui::tabs()
            .key(format!(
                "nav_{}_{due_count}_{deck_count}_{task_count}",
                self.tab.id()
            ))
            .active(self.tab.id())
            .on_select(|id| Msg::SelectTab(id.to_owned()))
            .tab("drill", drill_label)
            .tab("decks", decks_label)
            .tab("tasks", tasks_label)
    }

    fn body(&self, plain: bool) -> Node<Msg> {
        match self.tab {
            ActiveTab::Drill => self.drill_body(plain),
            ActiveTab::Decks => self.decks_body(plain),
            ActiveTab::Tasks => self.tasks_body(plain),
        }
    }

    fn drill_body(&self, plain: bool) -> Node<Msg> {
        let Some(due) = self.current_due() else {
            let next_due_msg = self.next_upcoming_due_message();
            let card = ui::card()
                .key("caught_up")
                .tone(Tone::Success)
                .head("All caught up")
                .meta(format!("{} reviewed today", self.status.reviewed_today))
                .child(ui::text(next_due_msg).key("msg"))
                .child(
                    ui::row()
                        .key("actions")
                        .gap("sm")
                        .child(
                            ui::button("Browse decks")
                                .key("go_decks")
                                .variant("quiet")
                                .on_click(Msg::SelectTab("decks".into())),
                        )
                        .child(
                            ui::button("Open tasks")
                                .key("go_tasks")
                                .variant("primary")
                                .on_click(Msg::SelectTab("tasks".into())),
                        ),
                );
            return card.into();
        };

        let card = &due.card;
        let now = Utc::now();
        let previews = preview_intervals(due.stage, now, &self.cfg);

        let mut badges = ui::row()
            .key("badges")
            .gap("sm")
            .align("center")
            .child(ui::badge(due.deck_title.clone()).tone(Tone::Accent))
            .child(ui::badge(card.kind.label()).tone(Tone::Info))
            .child(ui::badge(due.stage.label()).tone(stage_tone(due.stage)));
        for tag in &card.tags {
            badges = badges.child(ui::badge(format!("#{tag}")).tone(Tone::Neutral));
        }

        let mut prompt_card = ui::card()
            .key("prompt_card")
            .head(format!(
                "{}  ({} remaining)",
                card.id,
                self.due_queue.len()
            ))
            .meta(card.source.clone().unwrap_or_default())
            .child(badges)
            .child(ui::text(card.prompt.clone()).key("prompt"));

        if let Some(code) = &card.code {
            prompt_card = prompt_card.child(code_snippet_card(code, card.code_lang.as_deref()));
        }

        let mut col_children: Vec<Node<Msg>> = nodes![prompt_card];

        if self.revealed {
            let mut answer_card = ui::card()
                .key("answer_card")
                .tone(Tone::Success)
                .head("Answer")
                .child(ui::text(card.answer.clone()).key("answer_text"));
            if let Some(notes) = &card.notes {
                answer_card =
                    answer_card.child(ui::text(ui::span(notes).style("muted")).key("notes"));
            }

            let rate_row = ui::row()
                .key("rate_row")
                .gap("sm")
                .child(rating_button(
                    Rating::Again,
                    "1",
                    previews[0].1,
                    "danger",
                ))
                .child(rating_button(Rating::Hard, "2", previews[1].1, "quiet"))
                .child(rating_button(
                    Rating::Good,
                    "3",
                    previews[2].1,
                    "primary",
                ))
                .child(rating_button(Rating::Easy, "4", previews[3].1, "quiet"));
            answer_card = answer_card.child(rate_row);
            col_children.push(answer_card.into());
        } else {
            let mut action_row = ui::row()
                .key("reveal_row")
                .gap("sm")
                .child(
                    ui::button("Reveal answer")
                        .key("reveal")
                        .variant("primary")
                        .keys(["space", "enter"])
                        .on_click(Msg::RevealAnswer),
                )
                .child(
                    ui::button("Skip")
                        .key("skip")
                        .variant("quiet")
                        .keys(["s"])
                        .on_click(Msg::SkipCard),
                );
            if let Some(src) = &card.source {
                action_row = action_row.child(
                    ui::button("Open source")
                        .key("open_src")
                        .variant("quiet")
                        .icon("open")
                        .keys(["o"])
                        .on_click(Msg::OpenSource(src.clone())),
                );
            }
            col_children.push(action_row.into());
        }

        let main_col = ui::col()
            .key("drill_main")
            .gap("md")
            .grow(1.0)
            .basis(0.0)
            .children(col_children);

        let meta_card = self.card_meta_panel(card, due.stage);

        if plain {
            ui::col()
                .key("drill_view")
                .gap("md")
                .children(nodes![main_col, meta_card])
                .into()
        } else {
            ui::row()
                .key("drill_view")
                .align("stretch")
                .gap("lg")
                .children(nodes![
                    main_col,
                    meta_card
                        .key("card_meta")
                        .min(Bound::w(Extent::Ch(34.0)))
                        .max(Bound::w(Extent::Ch(42.0)))
                ])
                .into()
        }
    }

    fn card_meta_panel(&self, card: &Card, stage: CardStage) -> ui::Card<Msg> {
        let mut kv = ui::kv()
            .key("card_kv")
            .item("Stage", stage.label())
            .item("Kind", card.kind.label());

        if let Some(p) = stage.params() {
            kv = kv
                .item("Stability", mono(format!("{:.1} d", p.stability)))
                .item("Difficulty", mono(format!("{:.1} / 10", p.difficulty)))
                .item("Reviews", mono(p.reps.to_string()))
                .item("Lapses", mono(p.lapses.to_string()));
        }
        if let Some(src) = &card.source {
            kv = kv.item("Source", mono(src.clone()));
        }

        let mut panel = ui::card().head("Memory state").child(kv);
        if let Some(src) = &card.source {
            panel = panel.end(
                ui::button("Open")
                    .key("meta_open")
                    .variant("quiet")
                    .size("sm")
                    .icon("open")
                    .on_click(Msg::OpenSource(src.clone())),
            );
        }
        panel
    }

    fn decks_body(&self, plain: bool) -> Node<Msg> {
        let mut table = ui::table()
            .key("decks_table")
            .selectable(true)
            .empty("No decks yet — add decks/<topic>.json or run /socratic-tutor")
            .on_select(|id| Msg::SelectDeck(id.to_owned()))
            .on_activate(|id| Msg::DrillDeck(id.to_owned()))
            .col(Column::new("title", "Deck").grow(1.0).priority(6.0))
            .col(Column::new("due", "Due").align(TextAlign::End).priority(5.0))
            .col(Column::new("new", "New").align(TextAlign::End).priority(4.0))
            .col(
                Column::new("mastered", "Mastered")
                    .align(TextAlign::End)
                    .priority(3.0),
            )
            .col(
                Column::new("total", "Total")
                    .align(TextAlign::End)
                    .priority(2.0),
            );

        if let Some(sel) = &self.selected_deck {
            table = table.selected(sel.as_str());
        }

        for d in &self.deck_stats {
            let dot = if d.due_now > 0 {
                Tone::Accent
            } else {
                Tone::Success
            };
            let due_badge = BadgeSpec::new(d.due_now.to_string()).tone(if d.due_now > 0 {
                Tone::Accent
            } else {
                Tone::Neutral
            });
            table = table.row(
                TableRow::new(d.id.clone())
                    .cell("title", TextCell::new(d.title.clone()).dot(dot))
                    .cell("due", due_badge)
                    .cell("new", d.new_cards.to_string())
                    .cell("mastered", d.mastered.to_string())
                    .cell("total", d.active.to_string()),
            );
        }

        let mut parts: Vec<Node<Msg>> = nodes![
            ui::col()
                .key("decks_list")
                .gap("sm")
                .grow(1.0)
                .basis(0.0)
                .child(table)
        ];

        if let Some(d) = self.selected_deck_stats() {
            let mut detail = ui::card()
                .key("deck_detail")
                .head(d.title.clone())
                .meta(mono(format!("decks/{}.json", d.id)))
                .end(
                    ui::button("Drill deck")
                        .key("drill_btn")
                        .variant("primary")
                        .size("sm")
                        .keys(["enter"])
                        .on_click(Msg::DrillDeck(d.id.clone())),
                );
            if !d.description.is_empty() {
                detail = detail.child(ui::text(d.description.clone()).key("desc"));
            }
            let mut kv = ui::kv()
                .key("deck_kv")
                .item("Due now", mono(d.due_now.to_string()))
                .item("New", mono(d.new_cards.to_string()))
                .item("Learning", mono(d.learning.to_string()))
                .item("Mastered", mono(format!("{}/{}", d.mastered, d.active)));
            if let Some(src) = &d.source {
                kv = kv.item("Source", mono(src.clone()));
            }
            detail = detail.child(kv);
            parts.push(
                detail
                    .min(Bound::w(Extent::Ch(38.0)))
                    .max(Bound::w(Extent::Ch(48.0)))
                    .into(),
            );
        }

        if plain {
            ui::col().key("decks_view").gap("md").children(parts).into()
        } else {
            ui::row()
                .key("decks_view")
                .align("stretch")
                .gap("lg")
                .children(parts)
                .into()
        }
    }

    fn tasks_body(&self, plain: bool) -> Node<Msg> {
        let today = Utc::now().date_naive();
        let filtered = self.filtered_tasks();

        let filter_bar = ui::row()
            .key("task_filters")
            .gap("sm")
            .children(nodes![
                filter_button(TaskFilter::Open, self.task_filter),
                filter_button(TaskFilter::Next, self.task_filter),
                filter_button(TaskFilter::All, self.task_filter),
                filter_button(TaskFilter::Done, self.task_filter),
            ]);

        let mut table = ui::table()
            .key("tasks_table")
            .selectable(true)
            .empty("No matching tasks — add `- [ ]` items to roadmaps or now.md")
            .on_select(|id| Msg::SelectTask(id.to_owned()))
            .on_activate(|id| Msg::ToggleTask(id.to_owned()))
            .col(Column::new("state", "State").priority(5.0))
            .col(Column::new("text", "Task").grow(1.0).priority(6.0))
            .col(
                Column::new("due", "Due")
                    .mono(true)
                    .align(TextAlign::End)
                    .priority(4.0),
            )
            .col(
                Column::new("file", "Source")
                    .mono(true)
                    .align(TextAlign::End)
                    .priority(3.0),
            );

        if let Some(sel) = &self.selected_task {
            table = table.selected(sel.as_str());
        }

        for t in &filtered {
            let tone = task_tone(t.state, t.is_overdue(today));
            let due_str = t
                .due
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "—".into());
            table = table.row(
                TableRow::new(t.location())
                    .cell(
                        "state",
                        BadgeSpec::new(t.state.label()).tone(tone.clone()),
                    )
                    .cell("text", TextCell::new(t.text.clone()).dot(tone))
                    .cell("due", due_str)
                    .cell("file", t.file.clone()),
            );
        }

        let mut parts: Vec<Node<Msg>> = nodes![
            ui::col()
                .key("tasks_list")
                .gap("sm")
                .grow(1.0)
                .basis(0.0)
                .children(nodes![filter_bar, table])
        ];

        if let Some(t) = self.selected_task_ref() {
            let loc = t.location();
            let toggle_label = if t.state.is_open() {
                "Mark done"
            } else {
                "Reopen"
            };
            let mut kv = ui::kv()
                .key("task_kv")
                .item("State", t.state.label())
                .item("Location", mono(loc.clone()));
            if let Some(sec) = &t.section {
                kv = kv.item("Section", sec.clone());
            }
            if let Some(due) = t.due {
                let suffix = if t.is_overdue(today) {
                    " (overdue)"
                } else {
                    ""
                };
                kv = kv.item("Due", mono(format!("{due}{suffix}")));
            }
            if let Some(prio) = t.priority {
                kv = kv.item("Priority", mono(format!("[#{}]", prio.label())));
            }
            if !t.tags.is_empty() {
                let joined = t
                    .tags
                    .iter()
                    .map(|tg| format!("#{tg}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                kv = kv.item("Tags", mono(joined));
            }

            let buttons = ui::row()
                .key("task_btns")
                .gap("sm")
                .child(
                    ui::button(toggle_label)
                        .key("toggle")
                        .variant("primary")
                        .size("sm")
                        .keys(["space"])
                        .on_click(Msg::ToggleTask(loc.clone())),
                )
                .child(
                    ui::button("Cycle state")
                        .key("cycle")
                        .variant("quiet")
                        .size("sm")
                        .keys(["c"])
                        .on_click(Msg::CycleTask(loc.clone())),
                )
                .child(
                    ui::button("Open")
                        .key("open_task")
                        .variant("quiet")
                        .size("sm")
                        .icon("open")
                        .keys(["o"])
                        .on_click(Msg::OpenSource(loc)),
                );

            let detail = ui::card()
                .key("task_detail")
                .head("Task detail")
                .meta(t.file.clone())
                .child(ui::text(t.text.clone()).key("task_text"))
                .child(kv)
                .child(buttons);
            parts.push(
                detail
                    .min(Bound::w(Extent::Ch(38.0)))
                    .max(Bound::w(Extent::Ch(50.0)))
                    .into(),
            );
        }

        if plain {
            ui::col().key("tasks_view").gap("md").children(parts).into()
        } else {
            ui::row()
                .key("tasks_view")
                .align("stretch")
                .gap("lg")
                .children(parts)
                .into()
        }
    }

    fn legend(&self) -> ui::Row<Msg> {
        let key = |k: &str| ui::span(k).style("key");
        let muted = |t: &str| ui::span(t).style("muted");

        let keys = match self.tab {
            ActiveTab::Drill => {
                if self.revealed {
                    spans![
                        key("1"),
                        muted(" again  "),
                        key("2"),
                        muted(" hard  "),
                        key("3"),
                        muted(" good  "),
                        key("4"),
                        muted(" easy  "),
                        key("u"),
                        muted(" undo  "),
                        key("tab"),
                        muted(" view  "),
                        key("q"),
                        muted(" quit"),
                    ]
                } else {
                    spans![
                        key("space"),
                        muted(" reveal  "),
                        key("s"),
                        muted(" skip  "),
                        key("o"),
                        muted(" source  "),
                        key("u"),
                        muted(" undo  "),
                        key("tab"),
                        muted(" view  "),
                        key("q"),
                        muted(" quit"),
                    ]
                }
            }
            ActiveTab::Decks => spans![
                key("j"),
                key("k"),
                muted(" move  "),
                key("enter"),
                muted(" drill deck  "),
                key("a"),
                muted(" all decks  "),
                key("tab"),
                muted(" view  "),
                key("q"),
                muted(" quit"),
            ],
            ActiveTab::Tasks => spans![
                key("j"),
                key("k"),
                muted(" move  "),
                key("space"),
                muted(" done  "),
                key("c"),
                muted(" cycle  "),
                key("f"),
                muted(" filter  "),
                key("o"),
                muted(" open  "),
                key("tab"),
                muted(" view  "),
                key("q"),
                muted(" quit"),
            ],
        };

        ui::row()
            .key("legend")
            .justify("between")
            .align("center")
            .child(ui::text(keys).key("keys"))
            .child(ui::text(muted(&self.note)).key("note"))
    }

    fn next_upcoming_due_message(&self) -> String {
        let now = Utc::now();
        let next_due = self
            .decks
            .iter()
            .filter(|d| self.deck_filter.as_deref().is_none_or(|f| f == d.id))
            .flat_map(|d| d.cards.iter())
            .filter(|c| !c.suspended)
            .filter_map(|c| self.states.get(&c.id).and_then(CardStage::params))
            .map(|p| p.due)
            .filter(|&due| due > now)
            .min();

        match next_due {
            Some(due) => format!(
                "No cards due right now. Next card is due in {}.",
                format_duration(due - now)
            ),
            None => "No active cards in this view yet. Run /socratic-tutor to generate a deck."
                .into(),
        }
    }
}

fn rating_button(
    rating: Rating,
    hotkey: &'static str,
    interval: chrono::Duration,
    variant: &'static str,
) -> ui::Button<Msg> {
    ui::button(format!(
        "{hotkey} {} · {}",
        rating.label(),
        format_duration(interval)
    ))
    .key(format!("rate_{hotkey}"))
    .variant(variant)
    .keys([hotkey])
    .on_click(Msg::Rate(rating))
}

fn filter_button(filter: TaskFilter, active: TaskFilter) -> ui::Button<Msg> {
    let variant = if filter == active {
        "primary"
    } else {
        "quiet"
    };
    ui::button(filter.label())
        .key(format!("flt_{}", filter.label()))
        .variant(variant)
        .size("sm")
        .on_click(Msg::SetTaskFilter(filter))
}

fn code_snippet_card(code: &str, lang: Option<&str>) -> ui::Card<Msg> {
    let mut lines: Vec<Node<Msg>> = Vec::new();
    for (idx, line) in code.lines().enumerate() {
        let display = if line.is_empty() { " " } else { line };
        lines.push(ui::text(mono(display)).key(format!("cl_{idx}")).into());
    }
    ui::card()
        .key("code_block")
        .head(lang.unwrap_or("code"))
        .child(ui::col().key("code_lines").children(lines))
}

fn stage_tone(stage: CardStage) -> Tone {
    match stage {
        CardStage::New => Tone::Info,
        CardStage::Learning(_) => Tone::Warning,
        CardStage::Relearning(_) => Tone::Error,
        CardStage::Review(_) => Tone::Success,
    }
}

fn task_tone(state: TaskState, overdue: bool) -> Tone {
    if overdue {
        return Tone::Error;
    }
    match state {
        TaskState::Next => Tone::Accent,
        TaskState::Todo => Tone::Info,
        TaskState::Waiting => Tone::Warning,
        TaskState::Done => Tone::Success,
        TaskState::Cancelled => Tone::Muted,
    }
}

fn sort_tasks(tasks: &mut [Task]) {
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
}

fn resolve_source_path(vault_root: &std::path::Path, spec: &str) -> String {
    let (raw_path, suffix) = split_path_and_line(spec);
    let expanded = if let Some(rest) = raw_path.strip_prefix("~/") {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest)
    } else if PathBuf::from(raw_path).is_absolute() {
        PathBuf::from(raw_path)
    } else {
        let in_vault = vault_root.join(raw_path);
        if in_vault.exists() {
            in_vault
        } else {
            let in_nix = dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("src/nix-config")
                .join(raw_path);
            if in_nix.exists() {
                in_nix
            } else {
                in_vault
            }
        }
    };
    match suffix {
        Some(line_part) => format!("{}:{line_part}", expanded.display()),
        None => expanded.display().to_string(),
    }
}

fn split_path_and_line(spec: &str) -> (&str, Option<&str>) {
    let Some((path, tail)) = spec.rsplit_once(':') else {
        return (spec, None);
    };
    let first_num = tail.split('-').next().unwrap_or("");
    if !first_num.is_empty() && first_num.chars().all(|c| c.is_ascii_digit()) {
        (path, Some(first_num))
    } else {
        (spec, None)
    }
}

fn mono(v: impl Into<String>) -> Text {
    ui::span(v).style("mono").into()
}

pub fn run_tui(
    store: VaultStore,
    start_tab: StartTab,
    deck: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = AppState::load(store, ActiveTab::from_start(start_tab), deck)?;

    let Some(mut session) = Session::connect(Options::new().app("mneme"))? else {
        print!("{}", state.view(true).plain(100));
        return Ok(());
    };

    let sf = session.open(
        SurfaceOptions::screen()
            .title("Mneme — Wiki Drill & Tasks")
            .font(Font::Sans),
    )?;
    session.render(sf, state.view(false))?;

    loop {
        match session.next(Some(Duration::from_millis(250)))? {
            None => continue,
            Some(Input::Msg(msg, _)) => {
                state.handle_msg(msg);
            }
            Some(Input::Key(key)) => {
                if key.is("q") || key.is("escape") || key.is("ctrl+c") {
                    break;
                } else if key.is("tab") || key.is("]") {
                    state.tab = state.tab.next();
                } else if key.is("shift+tab") || key.is("[") {
                    state.tab = state.tab.prev();
                } else if key.is("r") {
                    state.handle_msg(Msg::Reload);
                } else {
                    match state.tab {
                        ActiveTab::Drill => {
                            if !state.revealed && (key.is("space") || key.is("enter")) {
                                state.handle_msg(Msg::RevealAnswer);
                            } else if state.revealed && key.is("1") {
                                state.handle_msg(Msg::Rate(Rating::Again));
                            } else if state.revealed && key.is("2") {
                                state.handle_msg(Msg::Rate(Rating::Hard));
                            } else if state.revealed && key.is("3") {
                                state.handle_msg(Msg::Rate(Rating::Good));
                            } else if state.revealed && key.is("4") {
                                state.handle_msg(Msg::Rate(Rating::Easy));
                            } else if key.is("s") {
                                state.handle_msg(Msg::SkipCard);
                            } else if key.is("u") {
                                state.handle_msg(Msg::UndoLast);
                            } else if key.is("a") && state.deck_filter.is_some() {
                                state.handle_msg(Msg::ClearDeckFilter);
                            } else if key.is("o")
                                && let Some(src) = state
                                    .current_due()
                                    .and_then(|d| d.card.source.clone())
                            {
                                state.handle_msg(Msg::OpenSource(src));
                            } else {
                                continue;
                            }
                        }
                        ActiveTab::Decks => {
                            if key.is("up") || key.is("k") {
                                state.move_selection(-1);
                            } else if key.is("down") || key.is("j") {
                                state.move_selection(1);
                            } else if key.is("enter") || key.is("space") {
                                if let Some(id) = state.selected_deck.clone() {
                                    state.handle_msg(Msg::DrillDeck(id));
                                }
                            } else if key.is("a") {
                                state.handle_msg(Msg::ClearDeckFilter);
                                state.tab = ActiveTab::Drill;
                            } else {
                                continue;
                            }
                        }
                        ActiveTab::Tasks => {
                            if key.is("up") || key.is("k") {
                                state.move_selection(-1);
                            } else if key.is("down") || key.is("j") {
                                state.move_selection(1);
                            } else if key.is("space") || key.is("enter") {
                                if let Some(loc) = state.selected_task.clone() {
                                    state.handle_msg(Msg::ToggleTask(loc));
                                }
                            } else if key.is("c") {
                                if let Some(loc) = state.selected_task.clone() {
                                    state.handle_msg(Msg::CycleTask(loc));
                                }
                            } else if key.is("f") {
                                state.handle_msg(Msg::SetTaskFilter(state.task_filter.next()));
                            } else if key.is("o") {
                                if let Some(loc) = state.selected_task.clone() {
                                    state.handle_msg(Msg::OpenSource(loc));
                                }
                            } else {
                                continue;
                            }
                        }
                    }
                }
            }
            Some(Input::Event(_) | Input::Clipboard(_)) => continue,
        }

        session.render(sf, state.view(false))?;
    }

    session.close()?;
    Ok(())
}
