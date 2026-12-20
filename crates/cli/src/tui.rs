use crate::StartTab;
use chrono::{DateTime, Utc};
use mneme_core::{
    Card, CardStage, Deck, DeckStats, FsrsConfig, Rating, ReviewEvent, Task, TaskState,
    VaultStatus, VaultStore, format_duration, fsrs::count_reviewed_on_day, preview_intervals,
    replay_events, store::DueCard,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use tern_sdk::{
    Font, Input, Options, Session, SurfaceOptions, nodes, spans,
    ui::{
        self, BadgeSpec, Bound, Column, Extent, Node, Span, StatItem, TableRow, Text, TextAlign,
        TextCell, Tone, View,
    },
};

/// One fixed width for every side panel, so the layout holds still between
/// cards, decks, and tasks.
const SIDE_PANEL: Bound = Bound::w(Extent::Ch(42.0));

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

    fn deck_stats_by_id(&self, id: &str) -> Option<&DeckStats> {
        self.deck_stats.iter().find(|d| d.id == id)
    }

    fn selected_deck_stats(&self) -> Option<&DeckStats> {
        self.deck_stats_by_id(self.selected_deck.as_deref()?)
    }

    /// Today's reviews, scoped to the drilled deck when one is set.
    fn reviewed_today(&self) -> usize {
        let Some(id) = self.deck_filter.as_deref() else {
            return self.status.reviewed_today;
        };
        let deck = self.decks.iter().find(|d| d.id == id);
        count_reviewed_on_day(&self.events, Utc::now(), |card_id| {
            deck.is_some_and(|d| d.cards.iter().any(|c| c.id == card_id))
        })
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
                let title = self
                    .deck_stats_by_id(&id)
                    .map_or(id.as_str(), |d| d.title.as_str());
                self.note = format!("Drilling {title}");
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
            .args(["open", "--preview"])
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
        let scope = match self.deck_filter.as_deref() {
            Some(id) => format!(
                "deck: {}",
                self.deck_stats_by_id(id).map_or(id, |d| d.title.as_str())
            ),
            None => self.store.root().display().to_string(),
        };

        let title = ui::text(spans![
            ui::span("Mneme").style("title"),
            " ",
            ui::span(scope).style("muted"),
        ])
        .key("title");

        let mut end_children: Vec<Node<Msg>> = Vec::new();
        if self.deck_filter.is_some() && self.tab != ActiveTab::Tasks {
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
        let scoped = self
            .deck_filter
            .as_deref()
            .and_then(|id| self.deck_stats_by_id(id));
        let (due, new, learning, mastered, active, scope_sub) = match scoped {
            Some(d) => (
                d.due_now,
                d.new_cards,
                d.learning,
                d.mastered,
                d.active,
                "this deck".to_owned(),
            ),
            None => (
                self.status.cards_due,
                self.status.cards_new,
                self.status.cards_learning,
                self.deck_stats.iter().map(|d| d.mastered).sum(),
                self.status.cards_total,
                format!("{} deck(s)", self.status.decks),
            ),
        };

        let mut due_tile = StatItem::new("Due now", due.to_string())
            .sub(format!("{new} new · {learning} learning"));
        if due > 0 {
            due_tile = due_tile.tone(Tone::Accent);
        } else {
            due_tile = due_tile.tone(Tone::Success);
        }

        let reviewed = self.reviewed_today();
        let mut today_tile = StatItem::new("Reviewed today", reviewed.to_string())
            .sub(format!("host: {}", self.store.host()));
        if reviewed > 0 {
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

        let mastery_tile = StatItem::new("Mastered", format!("{mastered}/{active}")).sub(scope_sub);

        ui::stats([due_tile, today_tile, tasks_tile, mastery_tile])
    }

    fn nav(&self) -> ui::Tabs<Msg> {
        let due_count = self.due_queue.len();
        let deck_count = self.deck_stats.len();
        let task_count = self.status.tasks_open;

        let counted = |name: &str, n: usize| {
            if n == 0 {
                name.to_owned()
            } else {
                format!("{name} {n}")
            }
        };

        // Plain single-span labels: Tern 1.0.0 sometimes draws multi-span
        // tab labels twice, on the first render as well as on updates.
        ui::tabs()
            .key("nav")
            .active(self.tab.id())
            .on_select(|id| Msg::SelectTab(id.to_owned()))
            .tab("drill", counted("Drill", due_count))
            .tab("decks", format!("Decks {deck_count}"))
            .tab("tasks", counted("Tasks", task_count))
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
                .meta(format!("{} reviewed today", self.reviewed_today()))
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
            .head(format!("{}  ({} remaining)", card.id, self.due_queue.len()))
            .meta(card.source.clone().unwrap_or_default())
            .child(badges)
            .child(ui::text(inline_spans(&card.prompt)).key("prompt"));

        if let Some(code) = &card.code {
            let mut block = ui::code(code.clone()).key("code_block");
            if let Some(lang) = &card.code_lang {
                block = block.lang(lang.clone());
            }
            prompt_card = prompt_card.child(block);
        }

        let mut col_children: Vec<Node<Msg>> = nodes![prompt_card];

        if self.revealed {
            let mut answer_card = ui::card()
                .key("answer_card")
                .tone(Tone::Success)
                .head("Answer")
                .child(ui::text(inline_spans(&card.answer)).key("answer_text"));
            if let Some(notes) = &card.notes {
                let muted: Vec<Span> = inline_spans(notes)
                    .into_iter()
                    .map(|s| s.style("muted"))
                    .collect();
                answer_card = answer_card.child(ui::text(muted).key("notes"));
            }

            let rate_row = ui::row()
                .key("rate_row")
                .gap("sm")
                .child(rating_button(Rating::Again, "1", previews[0].1, "danger"))
                .child(rating_button(Rating::Hard, "2", previews[1].1, "quiet"))
                .child(rating_button(Rating::Good, "3", previews[2].1, "primary"))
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
                    meta_card.key("card_meta").min(SIDE_PANEL).max(SIDE_PANEL)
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
            kv = kv.item("Source", path(src.clone()));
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
            .col(
                Column::new("due", "Due")
                    .align(TextAlign::End)
                    .priority(5.0),
            )
            .col(
                Column::new("new", "New")
                    .align(TextAlign::End)
                    .priority(4.0),
            )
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
            let mut detail = ui::card().key("deck_detail").head(d.title.clone()).end(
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
                .item("Mastered", mono(format!("{}/{}", d.mastered, d.active)))
                .item("File", path(format!("decks/{}.json", d.id)));
            if let Some(src) = &d.source {
                kv = kv.item("Source", path(src.clone()));
            }
            detail = detail.child(kv);
            parts.push(detail.min(SIDE_PANEL).max(SIDE_PANEL).into());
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
        let any_due = filtered.iter().any(|t| t.due.is_some());

        let filter_bar = ui::row().key("task_filters").gap("sm").children(nodes![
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
            .col(Column::new("text", "Task").grow(1.0).priority(6.0));
        if any_due {
            table = table.col(
                Column::new("due", "Due")
                    .mono(true)
                    .align(TextAlign::End)
                    .priority(4.0),
            );
        }
        table = table.col(
            Column::new("file", "Source")
                .align(TextAlign::End)
                .priority(3.0),
        );

        if let Some(sel) = &self.selected_task {
            table = table.selected(sel.as_str());
        }

        for t in &filtered {
            let tone = task_tone(t.state, t.is_overdue(today));
            let file_name = t
                .file
                .rsplit_once('/')
                .map_or(t.file.as_str(), |(_, name)| name);
            let mut row = TableRow::new(t.location())
                .cell("state", BadgeSpec::new(t.state.label()).tone(tone))
                .cell("text", TextCell::new(inline_spans(&t.text)))
                .cell("file", path(file_name));
            if any_due {
                let due_str = t
                    .due
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_else(|| "—".into());
                row = row.cell("due", due_str);
            }
            table = table.row(row);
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
                .item("Location", path(loc.clone()));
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
                kv = kv.item("Tags", joined);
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
                .child(ui::text(inline_spans(&t.text)).key("task_text"))
                .child(kv)
                .child(buttons);
            parts.push(detail.min(SIDE_PANEL).max(SIDE_PANEL).into());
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
        // Only keys that do something right now.
        let mut entries: Vec<(&[&str], &str)> = Vec::new();
        match self.tab {
            ActiveTab::Drill => {
                if let Some(due) = self.current_due() {
                    if self.revealed {
                        entries.extend([
                            (&["1"][..], "again"),
                            (&["2"], "hard"),
                            (&["3"], "good"),
                            (&["4"], "easy"),
                        ]);
                    } else {
                        entries.extend([(&["space"][..], "reveal"), (&["s"], "skip")]);
                        if due.card.source.is_some() {
                            entries.push((&["o"], "source"));
                        }
                    }
                }
                if self.last_review.is_some() {
                    entries.push((&["u"], "undo"));
                }
                if self.deck_filter.is_some() {
                    entries.push((&["a"], "all decks"));
                }
            }
            ActiveTab::Decks => entries.extend([
                (&["j", "k"][..], "move"),
                (&["enter"], "drill deck"),
                (&["a"], "all decks"),
            ]),
            ActiveTab::Tasks => entries.extend([
                (&["j", "k"][..], "move"),
                (&["space"], "done"),
                (&["c"], "cycle"),
                (&["f"], "filter"),
                (&["o"], "open"),
            ]),
        }
        entries.extend([(&["tab"][..], "view"), (&["q"], "quit")]);

        let mut keys: Vec<Span> = Vec::new();
        for (i, (combo, label)) in entries.iter().enumerate() {
            keys.extend(combo.iter().map(|k| ui::span(*k).style("key")));
            let sep = if i + 1 < entries.len() { "  " } else { "" };
            keys.push(ui::span(format!(" {label}{sep}")).style("muted"));
        }

        ui::row()
            .key("legend")
            .justify("between")
            .align("center")
            .child(ui::text(keys).key("keys"))
            .child(ui::text(ui::span(&self.note).style("muted")).key("note"))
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
            None => {
                "No active cards in this view yet. Run /socratic-tutor to generate a deck.".into()
            }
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
        "{} · {}",
        rating.label(),
        format_duration(interval)
    ))
    .key(format!("rate_{hotkey}"))
    .variant(variant)
    .keys([hotkey])
    .on_click(Msg::Rate(rating))
}

fn filter_button(filter: TaskFilter, active: TaskFilter) -> ui::Button<Msg> {
    let variant = if filter == active { "primary" } else { "quiet" };
    ui::button(filter.label())
        .key(format!("flt_{}", filter.label()))
        .variant(variant)
        .size("sm")
        .on_click(Msg::SetTaskFilter(filter))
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
            if in_nix.exists() { in_nix } else { in_vault }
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

/// Tabular figures for numbers (the `mono` token is not a monospace font).
fn mono(v: impl Into<String>) -> Text {
    ui::span(v).style("mono").into()
}

fn path(v: impl Into<String>) -> Text {
    ui::span(v).style("path").into()
}

/// Inline Markdown as spans: `code`, **strong**, *em*, and `[text](url)`
/// drawn as its text (wiki links are relative, so there is nowhere to go).
/// Unclosed markers stay literal.
fn inline_spans(src: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = src;
    while let Some(c) = rest.chars().next() {
        let styled = match c {
            '`' => delimited(rest, "`").map(|(t, after)| (Some("code"), t, after)),
            '*' if rest.starts_with("**") => {
                delimited(rest, "**").map(|(t, after)| (Some("strong"), t, after))
            }
            '*' => delimited(rest, "*").map(|(t, after)| (Some("em"), t, after)),
            '[' => link_text(rest).map(|(t, after)| (None, t, after)),
            _ => None,
        };
        match styled {
            Some((None, text, after)) => {
                plain.push_str(text);
                rest = after;
            }
            Some((Some(token), text, after)) => {
                if !plain.is_empty() {
                    out.push(Span::new(std::mem::take(&mut plain)));
                }
                out.push(Span::new(text).style(token));
                rest = after;
            }
            None => {
                plain.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    if !plain.is_empty() {
        out.push(Span::new(plain));
    }
    out
}

/// Splits `delim body delim after` into `(body, after)`; the body must be
/// non-empty and must not start with a space (so `a * b` stays literal).
fn delimited<'a>(s: &'a str, delim: &str) -> Option<(&'a str, &'a str)> {
    let body = &s[delim.len()..];
    let end = body.find(delim)?;
    let inner = &body[..end];
    (!inner.is_empty() && !inner.starts_with(' ')).then(|| (inner, &body[end + delim.len()..]))
}

/// Splits `[text](url)after` into `(text, after)`.
fn link_text(s: &str) -> Option<(&str, &str)> {
    let close = s.find("](")?;
    let text = &s[1..close];
    let after = &s[close + 2..];
    let end = after.find(')')?;
    (!text.contains('[')).then(|| (text, &after[end + 1..]))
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
                                && let Some(src) =
                                    state.current_due().and_then(|d| d.card.source.clone())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn render(src: &str) -> Vec<(String, Option<String>)> {
        inline_spans(src).into_iter().map(|s| (s.t, s.s)).collect()
    }

    fn run(t: &str, s: Option<&str>) -> (String, Option<String>) {
        (t.to_owned(), s.map(str::to_owned))
    }

    #[test]
    fn inline_spans_styles_markers_and_keeps_stray_ones_literal() {
        assert_eq!(
            render("Run `cargo` on *A fork()* via [Mneme](../projects/mneme.md) **now**"),
            vec![
                run("Run ", None),
                run("cargo", Some("code")),
                run(" on ", None),
                run("A fork()", Some("em")),
                run(" via Mneme ", None),
                run("now", Some("strong")),
            ]
        );
        assert_eq!(
            render("a * b, `unclosed, [#A] ünï"),
            vec![run("a * b, `unclosed, [#A] ünï", None)]
        );
    }
}
