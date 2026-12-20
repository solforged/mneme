use crate::model::{CardStage, MemoryParams, Rating, ReviewEvent};
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, HashSet};

/// Standard FSRS-4.5 default weights (19 parameters).
pub const DEFAULT_WEIGHTS: [f64; 19] = [
    0.40255, 1.18385, 3.173, 15.69105, // w[0..4]: initial stability (days)
    7.1949, 0.5345, 1.4604, 0.0046, // w[4..8]: difficulty initialization & update
    1.54575, 0.1192, 1.01925, // w[8..11]: recall stability gain
    1.9395, 0.11, 0.29605, 2.2698, // w[11..15]: lapse stability
    0.2315, 2.9898, // w[15..17]: hard penalty & easy bonus
    0.51655, 0.6621, // w[17..19]: short-term (same-day) stability
];

const FACTOR: f64 = 19.0 / 81.0;
const DECAY: f64 = -0.5;
const MIN_STABILITY: f64 = 0.1;
const MIN_DIFFICULTY: f64 = 1.0;
const MAX_DIFFICULTY: f64 = 10.0;
const SECONDS_PER_DAY: f64 = 86_400.0;

#[derive(Clone, Copy, Debug)]
pub struct FsrsConfig {
    pub weights: [f64; 19],
    pub desired_retention: f64,
    pub max_interval_days: f64,
}

impl Default for FsrsConfig {
    fn default() -> Self {
        Self {
            weights: DEFAULT_WEIGHTS,
            desired_retention: 0.9,
            max_interval_days: 36_500.0,
        }
    }
}

/// Probability of recall after `elapsed_days` given `stability` (days).
pub fn retrievability(elapsed_days: f64, stability: f64) -> f64 {
    let t = elapsed_days.max(0.0);
    let s = stability.max(MIN_STABILITY);
    (1.0 + FACTOR * (t / s)).powf(DECAY)
}

fn next_interval_days(stability: f64, cfg: &FsrsConfig) -> i64 {
    let r = cfg.desired_retention.clamp(0.7, 0.99);
    let raw = (stability.max(MIN_STABILITY) / FACTOR) * (r.powf(1.0 / DECAY) - 1.0);
    raw.round().clamp(1.0, cfg.max_interval_days) as i64
}

fn initial_stability(rating: Rating, w: &[f64; 19]) -> f64 {
    w[rating.index()].max(MIN_STABILITY)
}

fn initial_difficulty(rating: Rating, w: &[f64; 19]) -> f64 {
    let g = rating.grade();
    (w[4] - (w[5] * (g - 1.0)).exp() + 1.0).clamp(MIN_DIFFICULTY, MAX_DIFFICULTY)
}

fn next_difficulty(d: f64, rating: Rating, w: &[f64; 19]) -> f64 {
    let g = rating.grade();
    let delta_d = -w[6] * (g - 3.0);
    let damped = d + delta_d * ((10.0 - d) / 9.0);
    let d0_easy = initial_difficulty(Rating::Easy, w);
    (w[7] * d0_easy + (1.0 - w[7]) * damped).clamp(MIN_DIFFICULTY, MAX_DIFFICULTY)
}

fn short_term_stability(s: f64, rating: Rating, w: &[f64; 19]) -> f64 {
    let g = rating.grade();
    (s * (w[17] * (g - 3.0 + w[18])).exp()).max(MIN_STABILITY)
}

fn next_recall_stability(d: f64, s: f64, r: f64, rating: Rating, w: &[f64; 19]) -> f64 {
    let hard_penalty = if rating == Rating::Hard { w[15] } else { 1.0 };
    let easy_bonus = if rating == Rating::Easy { w[16] } else { 1.0 };
    let gain = w[8].exp()
        * (11.0 - d)
        * s.powf(-w[9])
        * ((w[10] * (1.0 - r)).exp() - 1.0)
        * hard_penalty
        * easy_bonus;
    (s * (1.0 + gain)).max(MIN_STABILITY)
}

fn next_forget_stability(d: f64, s: f64, r: f64, w: &[f64; 19]) -> f64 {
    let next = w[11]
        * d.powf(-w[12])
        * ((s + 1.0).powf(w[13]) - 1.0)
        * (w[14] * (1.0 - r)).exp();
    next.clamp(MIN_STABILITY, s.max(MIN_STABILITY))
}

/// Pure FSRS-4.5 transition from the current `CardStage` to the next stage.
pub fn step(stage: CardStage, rating: Rating, now: DateTime<Utc>, cfg: &FsrsConfig) -> CardStage {
    let w = &cfg.weights;
    match stage {
        CardStage::New => {
            let stability = initial_stability(rating, w);
            let difficulty = initial_difficulty(rating, w);
            let (due, next_stage) = match rating {
                Rating::Again => (now + Duration::minutes(10), true),
                Rating::Hard => (now + Duration::hours(12), true),
                Rating::Good => {
                    let days = next_interval_days(stability, cfg).max(1);
                    (now + Duration::days(days), false)
                }
                Rating::Easy => {
                    let good_s = initial_stability(Rating::Good, w);
                    let min_easy = next_interval_days(good_s, cfg) + 1;
                    let days = next_interval_days(stability, cfg).max(min_easy);
                    (now + Duration::days(days), false)
                }
            };
            let params = MemoryParams {
                stability,
                difficulty,
                due,
                last_review: now,
                reps: 1,
                lapses: 0,
            };
            if next_stage {
                CardStage::Learning(params)
            } else {
                CardStage::Review(params)
            }
        }
        CardStage::Learning(prev) | CardStage::Review(prev) | CardStage::Relearning(prev) => {
            let elapsed_secs = (now - prev.last_review).num_seconds().max(0) as f64;
            let elapsed_days = elapsed_secs / SECONDS_PER_DAY;
            let difficulty = next_difficulty(prev.difficulty, rating, w);

            let stability = if elapsed_days < 1.0 {
                short_term_stability(prev.stability, rating, w)
            } else {
                let r = retrievability(elapsed_days, prev.stability);
                if rating == Rating::Again {
                    next_forget_stability(prev.difficulty, prev.stability, r, w)
                } else {
                    next_recall_stability(prev.difficulty, prev.stability, r, rating, w)
                }
            };

            if rating == Rating::Again {
                let lapses = if matches!(stage, CardStage::Review(_)) {
                    prev.lapses.saturating_add(1)
                } else {
                    prev.lapses
                };
                let params = MemoryParams {
                    stability,
                    difficulty,
                    due: now + Duration::minutes(10),
                    last_review: now,
                    reps: prev.reps.saturating_add(1),
                    lapses,
                };
                if matches!(stage, CardStage::Learning(_)) {
                    CardStage::Learning(params)
                } else {
                    CardStage::Relearning(params)
                }
            } else {
                let days = monotonic_review_days(prev, elapsed_days, rating, stability, cfg);
                let params = MemoryParams {
                    stability,
                    difficulty,
                    due: now + Duration::days(days),
                    last_review: now,
                    reps: prev.reps.saturating_add(1),
                    lapses: prev.lapses,
                };
                CardStage::Review(params)
            }
        }
    }
}

/// Ensures Hard <= Good <= Easy intervals stay monotonic even on small stability values.
fn monotonic_review_days(
    prev: MemoryParams,
    elapsed_days: f64,
    rating: Rating,
    stability: f64,
    cfg: &FsrsConfig,
) -> i64 {
    let w = &cfg.weights;
    let calc_s = |r_choice: Rating| -> f64 {
        if elapsed_days < 1.0 {
            short_term_stability(prev.stability, r_choice, w)
        } else {
            let r = retrievability(elapsed_days, prev.stability);
            next_recall_stability(prev.difficulty, prev.stability, r, r_choice, w)
        }
    };

    let hard_d = next_interval_days(calc_s(Rating::Hard), cfg).max(1);
    let good_d = next_interval_days(calc_s(Rating::Good), cfg).max(hard_d);
    let easy_d = next_interval_days(calc_s(Rating::Easy), cfg).max(good_d + 1);

    match rating {
        Rating::Hard => hard_d,
        Rating::Good => good_d,
        Rating::Easy => easy_d,
        Rating::Again => next_interval_days(stability, cfg).max(1),
    }
}

/// Preview the due duration for all four ratings without mutating anything.
pub fn preview_intervals(
    stage: CardStage,
    now: DateTime<Utc>,
    cfg: &FsrsConfig,
) -> [(Rating, Duration); 4] {
    Rating::ALL.map(|rating| {
        let next = step(stage, rating, now, cfg);
        let due = next.params().map(|p| p.due).unwrap_or(now);
        (rating, (due - now).max(Duration::zero()))
    })
}

/// Pure deterministic fold of all append-only review events into per-card states.
///
/// `Undo` events cancel the matching `(card_id, target_ts)` review event before
/// folding so the underlying JSONL logs stay strictly immutable and sync-safe.
pub fn replay_events(events: &[ReviewEvent], cfg: &FsrsConfig) -> BTreeMap<String, CardStage> {
    let undone: HashSet<(&str, DateTime<Utc>)> = events
        .iter()
        .filter_map(|ev| match ev {
            ReviewEvent::Undo {
                card_id, target_ts, ..
            } => Some((card_id.as_str(), *target_ts)),
            ReviewEvent::Review { .. } => None,
        })
        .collect();

    let mut active: Vec<(usize, &str, DateTime<Utc>, Rating)> = events
        .iter()
        .enumerate()
        .filter_map(|(seq, ev)| match ev {
            ReviewEvent::Review {
                card_id,
                ts,
                rating,
                ..
            } if !undone.contains(&(card_id.as_str(), *ts)) => {
                Some((seq, card_id.as_str(), *ts, *rating))
            }
            _ => None,
        })
        .collect();

    active.sort_by_key(|&(seq, _, ts, _)| (ts, seq));

    let mut states: BTreeMap<String, CardStage> = BTreeMap::new();
    for (_, card_id, ts, rating) in active {
        let current = states.get(card_id).copied().unwrap_or(CardStage::New);
        let next = step(current, rating, ts, cfg);
        states.insert(card_id.to_owned(), next);
    }
    states
}

/// Count non-undone reviews of cards `in_scope` accepts, recorded on the UTC
/// calendar day of `now`.
pub fn count_reviewed_on_day(
    events: &[ReviewEvent],
    now: DateTime<Utc>,
    in_scope: impl Fn(&str) -> bool,
) -> usize {
    let day = now.date_naive();
    let undone: HashSet<(&str, DateTime<Utc>)> = events
        .iter()
        .filter_map(|ev| match ev {
            ReviewEvent::Undo {
                card_id, target_ts, ..
            } => Some((card_id.as_str(), *target_ts)),
            ReviewEvent::Review { .. } => None,
        })
        .collect();

    events
        .iter()
        .filter(|ev| match ev {
            ReviewEvent::Review { card_id, ts, .. } => {
                ts.date_naive() == day
                    && in_scope(card_id)
                    && !undone.contains(&(card_id.as_str(), *ts))
            }
            ReviewEvent::Undo { .. } => false,
        })
        .count()
}

pub fn format_duration(dur: Duration) -> String {
    let mins = dur.num_minutes().max(0);
    if mins < 60 {
        format!("{mins}m")
    } else if mins < 60 * 24 {
        let hrs = (mins + 30) / 60;
        format!("{hrs}h")
    } else {
        let days = (mins + 720) / (60 * 24);
        if days < 30 {
            format!("{days}d")
        } else if days < 365 {
            format!("{:.1}mo", days as f64 / 30.0)
        } else {
            format!("{:.1}y", days as f64 / 365.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SCHEMA_VERSION;

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_766_200_000 + secs, 0).expect("valid timestamp")
    }

    #[test]
    fn new_card_preview_is_strictly_monotonic() {
        let cfg = FsrsConfig::default();
        let previews = preview_intervals(CardStage::New, ts(0), &cfg);
        assert!(previews[0].1 < previews[1].1);
        assert!(previews[1].1 < previews[2].1);
        assert!(previews[2].1 < previews[3].1);
        assert_eq!(format_duration(previews[0].1), "10m");
        assert_eq!(format_duration(previews[1].1), "12h");
    }

    #[test]
    fn repeated_good_reviews_grow_stability_and_interval() {
        let cfg = FsrsConfig::default();
        let mut stage = CardStage::New;
        let mut now = ts(0);
        let mut last_stability = 0.0;

        for _ in 0..5 {
            stage = step(stage, Rating::Good, now, &cfg);
            let params = stage.params().expect("reviewed card has params");
            assert!(params.stability > last_stability);
            assert!(params.due > now);
            last_stability = params.stability;
            now = params.due;
        }
        assert!(stage.is_mastered());
    }

    #[test]
    fn again_on_new_card_is_not_a_lapse() {
        let cfg = FsrsConfig::default();
        let learning = step(CardStage::New, Rating::Again, ts(0), &cfg);
        assert_eq!(learning.params().unwrap().lapses, 0);
        let due = learning.params().unwrap().due;
        let again = step(learning, Rating::Again, due, &cfg);
        assert_eq!(again.params().unwrap().lapses, 0);
    }

    #[test]
    fn lapse_moves_review_card_to_relearning_and_increments_lapses() {
        let cfg = FsrsConfig::default();
        let t0 = ts(0);
        let after_good = step(CardStage::New, Rating::Good, t0, &cfg);
        let due = after_good.params().unwrap().due;
        let lapsed = step(after_good, Rating::Again, due, &cfg);

        match lapsed {
            CardStage::Relearning(p) => {
                assert_eq!(p.lapses, 1);
                assert_eq!(p.due - due, Duration::minutes(10));
            }
            other => panic!("expected Relearning, got {other:?}"),
        }
    }

    #[test]
    fn replay_is_order_independent_and_respects_undo() {
        let cfg = FsrsConfig::default();
        let e1 = ReviewEvent::Review {
            schema: SCHEMA_VERSION,
            card_id: "nix/a".into(),
            ts: ts(0),
            rating: Rating::Good,
            elapsed_ms: Some(3200),
            host: "amarna".into(),
        };
        let e2 = ReviewEvent::Review {
            schema: SCHEMA_VERSION,
            card_id: "nix/a".into(),
            ts: ts(86_400 * 4),
            rating: Rating::Easy,
            elapsed_ms: Some(2100),
            host: "hyperion".into(),
        };
        let undo_e2 = ReviewEvent::Undo {
            schema: SCHEMA_VERSION,
            card_id: "nix/a".into(),
            ts: ts(86_400 * 4 + 5),
            target_ts: ts(86_400 * 4),
            host: "hyperion".into(),
        };

        let forward = replay_events(&[e1.clone(), e2.clone()], &cfg);
        let shuffled = replay_events(&[e2.clone(), e1.clone()], &cfg);
        assert_eq!(forward, shuffled);

        let with_undo = replay_events(&[e1.clone(), e2, undo_e2], &cfg);
        let only_e1 = replay_events(&[e1], &cfg);
        assert_eq!(with_undo, only_e1);
    }
}
