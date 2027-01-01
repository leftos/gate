//! The order a routed run tries its capable builders in: a builder with a slot left for the run before a full one, then by
//! the earliest expected finish of each, read from the figures the caller gives for it ([`BuilderFigures`]), a held work
//! folder and then file order breaking an exact tie ([`order`], [`ranked`]), a builder `first` for the command with such a
//! slot going before all of them ([`ranked_with_first`]), and a top builder down to its last [`SPARE_SLOTS`] free slots
//! giving way to one with more room whose expected finish is at most [`SPARE_SHARE`] times its own, so they stay for runs
//! with no other builder, or, before either of those two, a builder without a learned duration beside one that has it going
//! first as a trial until it has one or [`TRIAL_RUNS`] runs are counted there, a caller able to leave builders out of the
//! trial and the spare;
//! the same order taken again on each pass of the run's wait, from the slots left then ([`pass_order`]);
//! and the compare that keeps a light run here when its learned local p50 is under [`FASTER_HERE_SHARE`] of the expected
//! finish of the builder it would go to and the wait for a slot, made from figures of this very command ([`faster_here`]).

/// What the PC knows of one builder for one command, each time in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BuilderFigures {
    /// How many of the builder's remote slots on this PC are left for this run: the free ones less the live tickets ahead
    /// of it there, never below 0; 0 for a builder a critical run of this PC holds, but for a run that holds a builder
    /// itself. The builder has room for the run when this is above 0, and is full otherwise.
    pub free_slots: u32,
    /// The learned duration, in seconds, of this command on the builder; `None` when it has none.
    pub duration: Option<f64>,
    /// Whether `duration` is that of this very command's exact key, not of similar commands; false without one.
    pub exact: bool,
    /// Whether the builder is known to hold a work folder for the worktree.
    pub holds_folder: bool,
    /// The learned seconds, non-negative and finite, a cold run of this command on the builder takes over `duration`;
    /// `None` when it has none.
    pub cold_gap: Option<f64>,
    /// How many runs of similar commands, passing, cold or failed, the PC has counted on the builder; 0 without any.
    pub runs: u64,
}

/// The figures every builder gets when the caller knows nothing to tell them apart: a free slot, no learned
/// duration and a work folder held, so every builder scores alike and file order decides.
pub const ALIKE: BuilderFigures = BuilderFigures {
    free_slots: 1,
    duration: None,
    exact: false,
    holds_folder: true,
    cold_gap: None,
    runs: 0,
};

/// What a pass of a run's wait ranks one builder by ([`pass_order`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassFigures {
    /// The decision's figures of the builder, [`BuilderFigures::free_slots`] being those left for the run on this pass.
    pub figures: BuilderFigures,
    /// Whether the builder is first for the command.
    pub first: bool,
    /// Whether the decision sent the run to the builder as a trial ([`Rank::trial`]).
    pub trial: bool,
}

impl PassFigures {
    /// A builder nothing is known of ([`ALIKE`]): among such builders the slots left, then the listed order, decide.
    pub const ALIKE: PassFigures = PassFigures {
        figures: ALIKE,
        first: false,
        trial: false,
    };
}

/// One builder a decision scored ([`Standings`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Standing {
    /// The builder's alias.
    pub alias: String,
    /// The figures it was scored from.
    pub figures: BuilderFigures,
    /// Whether it is first for the command.
    pub first: bool,
}

/// What a decision scored its builders from, kept for the passes of the run's wait for a slot, which rank them again by
/// the slots left then ([`pass_order`]); empty for a decision that scored fewer than two or read no figures.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Standings {
    /// Every builder scored, in the order its figures were asked.
    pub builders: Vec<Standing>,
    /// The alias of the builder the run goes to as a trial, if it does.
    pub trial: Option<String>,
}

impl Standings {
    /// What a pass ranks the builder `alias` by; [`PassFigures::ALIKE`] for one the decision did not score.
    #[must_use]
    pub fn of(&self, alias: &str) -> PassFigures {
        let scored = self.builders.iter().find(|builder| builder.alias == alias);
        scored.map_or(PassFigures::ALIKE, |builder| PassFigures {
            figures: builder.figures,
            first: builder.first,
            trial: self.trial.as_deref() == Some(alias),
        })
    }
}

/// The indexes of the listed `pools` in the order a pass of a run's wait tries them, by the rule the decision ranks its
/// builders by ([`ranked_with_first`]), but that no pass makes a new trial: the decision's one goes to the front while its
/// builder has more than [`SPARE_SLOTS`] slots left and no first builder has room.
#[must_use]
pub fn pass_order(pools: &[PassFigures]) -> Vec<usize> {
    let figures: Vec<BuilderFigures> = pools.iter().map(|pool| pool.figures).collect();
    let first: Vec<bool> = pools.iter().map(|pool| pool.first).collect();
    let trial = |index: usize| pools[index].trial && figures[index].free_slots > SPARE_SLOTS;
    placed(&figures, &finishes(&figures).0, &first, trial, |_| false).indexes
}

/// The indexes of `figures`, best first: a builder with room ([`BuilderFigures::free_slots`] above 0) before every full
/// one, then by expected finish, the duration plus, for a builder that holds no work folder for the worktree, its learned
/// cold gap, else the duration once more. The wait for a slot is no part of it, as a run waits in one line for every
/// builder that can take it. A builder without a duration is given the median of the others' (for an even count the mean
/// of the two middle ones); when no builder has one, every finish is 0. An exact tie goes to a builder that holds a work
/// folder first, then keeps the given (file) order, as the sort is stable. A trial and the spare then move a builder to
/// the front, as [`ranked_with_first`] says. Every duration and cold gap is non-negative and finite.
#[must_use]
pub fn order(figures: &[BuilderFigures]) -> Vec<usize> {
    ranked(figures).ranks.into_iter().map(|rank| rank.index).collect()
}

/// One builder's place in the order [`ranked`] gives: its index among the figures and its score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rank {
    /// The builder's index among the figures given.
    pub index: usize,
    /// Its expected finish in seconds once it has a slot: the duration and, without a held work folder, the learned cold
    /// gap, else the duration once more; 0 when no builder has a duration ([`Ranking::has_duration`]). No wait for a slot
    /// is in it.
    pub seconds: f64,
    /// Whether the builder's own duration is exact ([`BuilderFigures::exact`]); for a builder without one, whose score
    /// uses the median of the others', whether every builder with a duration has an exact one, and false when none has a
    /// duration.
    pub exact: bool,
    /// Whether the run passed this builder over to spare its last free slots ([`SPARE_SLOTS`]) for runs with no other
    /// builder.
    pub spared: bool,
    /// Whether the run goes to this builder first as a trial, to learn a duration it has none of
    /// ([`ranked_with_first`]); at most one builder of a decision.
    pub trial: bool,
}

/// The most free slots a top builder can have and still be spared for one with more ([`ranked_with_first`]).
pub const SPARE_SLOTS: u32 = 2;

/// The share of the spared builder's expected finish up to which, inclusive, a builder with room is taken in its place.
pub const SPARE_SHARE: f64 = 1.5;

/// How many counted runs of similar commands ([`BuilderFigures::runs`]) end the trials of a builder that still has no
/// duration, so a command that always fails there is not sent for ever.
pub const TRIAL_RUNS: u64 = 5;

/// The builders of one decision's figures, best first, each with its score ([`ranked`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Ranking {
    /// Each builder's place, best first.
    pub ranks: Vec<Rank>,
    /// Whether every score includes a duration, the builder's own or the median of the others': `true` when any
    /// builder has one, as then every builder without one is given that median; `false` when none has one, as
    /// every score is then 0.
    pub has_duration: bool,
}

/// The builders of `figures`, best first, each with its score: the order [`order`] gives, by the same rule.
#[must_use]
pub fn ranked(figures: &[BuilderFigures]) -> Ranking {
    ranked_with_first(figures, &[])
}

/// The builders of `figures`, best first, each with its score, as [`ranked`] gives them but for the builders `first`
/// marks (one flag per figure, in their order; a figure past the flags is not first): a first builder with a free slot
/// (`free_slots` above 0) ranks before every other builder, whatever their scores or warmth, and among several such
/// builders the chain of [`ranked`] (expected finish, a held work folder, then the given order) decides. A full first
/// builder ranks as any other full one, after every builder with room. A top builder that
/// is no free first builder and has 1 to [`SPARE_SLOTS`] free slots is spared ([`Rank::spared`]) for the best builder
/// after it with more free slots and an expected finish at most [`SPARE_SHARE`] times its own, which moves to the front
/// ahead of it. With no free first builder, the best ranked builder due a trial ([`Rank::trial`]) goes to the front
/// instead, whatever the scores, and none is spared: one without a duration while another has one, with more than
/// [`SPARE_SLOTS`] free slots, a held work folder and fewer than [`TRIAL_RUNS`] counted runs. Each score stays the
/// builder's own.
#[must_use]
pub fn ranked_with_first(figures: &[BuilderFigures], first: &[bool]) -> Ranking {
    ranked_without(figures, first, &[])
}

/// [`ranked_with_first`], with the builders `left_out` marks (one flag per figure; a figure past the flags is not left
/// out) kept from the trial and the spare: none goes to the front as either, and the spare's top builder is the best one
/// not left out. Each keeps its place and score otherwise, and still counts for the median, for another builder having a
/// duration, and as a free first builder that blocks a trial.
pub(crate) fn ranked_without(figures: &[BuilderFigures], first: &[bool], left_out: &[bool]) -> Ranking {
    let out = |index: usize| left_out.get(index).copied().unwrap_or(false);
    let usable = |seconds: f64| seconds.is_finite() && seconds >= 0.0;
    debug_assert!(
        figures
            .iter()
            .all(|builder| builder.duration.is_none_or(usable) && builder.cold_gap.is_none_or(usable)),
        "every duration and cold gap is non-negative and finite: {figures:?}"
    );
    let (scores, fill) = finishes(figures);
    let due = |index: usize| {
        let builder = &figures[index];
        let unlearned = fill.is_some() && builder.duration.is_none() && builder.runs < TRIAL_RUNS;
        unlearned && builder.free_slots > SPARE_SLOTS && builder.holds_folder && !out(index)
    };
    let Placed { indexes, trial, spared } = placed(figures, &scores, first, due, out);
    let all_exact = fill.is_some() && figures.iter().all(|builder| builder.duration.is_none() || builder.exact);
    let exact = |index: usize| match figures[index].duration {
        Some(_) => figures[index].exact,
        None => all_exact,
    };
    let ranks = indexes
        .into_iter()
        .map(|index| Rank {
            index,
            seconds: scores[index],
            exact: exact(index),
            spared: spared == Some(index),
            trial: trial == Some(index),
        })
        .collect();
    Ranking {
        ranks,
        has_duration: fill.is_some(),
    }
}

/// Each builder's expected finish, a builder without a duration scored with the median of the others', and that median,
/// `None` when no builder has a duration.
fn finishes(figures: &[BuilderFigures]) -> (Vec<f64>, Option<f64>) {
    let fill = median(figures.iter().filter_map(|builder| builder.duration).collect());
    (figures.iter().map(|builder| expected_finish(builder, fill)).collect(), fill)
}

/// The builders of some figures in the order a run tries them ([`placed`]).
struct Placed {
    /// Their indexes, best first.
    indexes: Vec<usize>,
    /// The one put first as a trial.
    trial: Option<usize>,
    /// The one passed over to spare its last free slots.
    spared: Option<usize>,
}

/// The one rule a decision and every pass of its run's wait order the builders by: `figures` sorted by their `scores`
/// and the flags `first` ([`sorted`]), then the best one due a trial (`due`) at the front ([`trial_first`]), else the top
/// one's last slots spared ([`spare_last_slots`]), no builder `left_out` taking part in the spare.
fn placed(figures: &[BuilderFigures], scores: &[f64], first: &[bool], due: impl Fn(usize) -> bool, left_out: impl Fn(usize) -> bool) -> Placed {
    let free_first = |index: usize| first.get(index).copied().unwrap_or(false) && figures[index].free_slots > 0;
    let mut indexes = sorted(figures, scores, free_first);
    let trial = trial_first(&mut indexes, free_first, due);
    let spared = match trial {
        Some(_) => None,
        None => spare_last_slots(&mut indexes, figures, scores, free_first, left_out),
    };
    Placed { indexes, trial, spared }
}

/// The indexes of `figures` sorted best first: a free first builder (`free_first`), then a builder with room before a full
/// one, then the lower of `scores`, then a held work folder, then the given order.
fn sorted(figures: &[BuilderFigures], scores: &[f64], free_first: impl Fn(usize) -> bool) -> Vec<usize> {
    let has_room = |index: usize| figures[index].free_slots > 0;
    let mut indexes: Vec<usize> = (0..figures.len()).collect();
    indexes.sort_by(|&left, &right| {
        let first_ahead = free_first(right).cmp(&free_first(left));
        let room_ahead = has_room(right).cmp(&has_room(left));
        let warm_first = figures[right].holds_folder.cmp(&figures[left].holds_folder);
        first_ahead.then(room_ahead).then(scores[left].total_cmp(&scores[right])).then(warm_first)
    });
    indexes
}

/// Moves to the front of the sorted `indexes` the first builder `due` a trial, whatever its score, every other index
/// keeping its place in order. Its index, also when it was at the front already; `None`, the order left as sorted, when no
/// builder is due one or any is a free first builder (`free_first`).
fn trial_first(indexes: &mut Vec<usize>, free_first: impl Fn(usize) -> bool, due: impl Fn(usize) -> bool) -> Option<usize> {
    if indexes.iter().any(|&index| free_first(index)) {
        return None;
    }
    let position = indexes.iter().position(|&index| due(index))?;
    let trial = indexes.remove(position);
    indexes.insert(0, trial);
    Some(trial)
}

/// Moves to the front of the sorted `indexes` the first builder after the top one with more than [`SPARE_SLOTS`] free
/// slots and an expected finish (`scores`) at most [`SPARE_SHARE`] times the top one's, when the top builder is no free
/// first builder (`free_first`) and has 1 to [`SPARE_SLOTS`] free slots; every other index keeps its place in order. The
/// top builder is the first not left out (`left_out`), and no left-out builder is taken in its place. The index of the top
/// builder so passed over, `None` when the order stays as sorted.
fn spare_last_slots(
    indexes: &mut Vec<usize>,
    figures: &[BuilderFigures],
    scores: &[f64],
    free_first: impl Fn(usize) -> bool,
    left_out: impl Fn(usize) -> bool,
) -> Option<usize> {
    let top_at = indexes.iter().position(|&index| !left_out(index))?;
    let top = indexes[top_at];
    if free_first(top) || !(1..=SPARE_SLOTS).contains(&figures[top].free_slots) {
        return None;
    }
    let roomy = |index: usize| !left_out(index) && figures[index].free_slots > SPARE_SLOTS && scores[index] <= SPARE_SHARE * scores[top];
    let position = indexes.iter().skip(top_at + 1).position(|&index| roomy(index))? + top_at + 1;
    let alt = indexes.remove(position);
    indexes.insert(0, alt);
    Some(top)
}

/// The builders a routed run's decision scored from the figures this PC read, two or more, as the run's `balanced to`
/// line and its journal's `balanced` field tell them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balanced {
    /// The builder the run goes to first, then every other in rank order: a builder first for the command with a free
    /// slot ahead ([`ranked_with_first`]), then those with room before the full ones, each in score order, the pick being
    /// a builder ranked ahead of a spared one ([`BalancedEntry::spared`]) when the run spared the top builder's last free
    /// slots, or a builder on trial ([`BalancedEntry::trial`]) whatever its score.
    pub entries: Vec<BalancedEntry>,
    /// Whether the scores include a duration ([`Ranking::has_duration`]); the same for every builder of a decision.
    pub has_duration: bool,
}

/// One builder a routed run's decision scored ([`Balanced`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalancedEntry {
    /// The builder's alias.
    pub alias: String,
    /// Its score ([`Rank::seconds`]) in whole tenths of a second, rounded ([`tenths`]).
    pub tenths: u64,
    /// How many of the builder's remote slots on this PC were left for the run ([`BuilderFigures::free_slots`]).
    pub free: u32,
    /// Whether the builder is not known to hold a work folder for the worktree.
    pub cold: bool,
    /// Whether the run passed this builder over to spare its last free slots ([`Rank::spared`]).
    pub spared: bool,
    /// Whether the run goes to this builder as a trial ([`Rank::trial`]); never of a builder other than the pick.
    pub trial: bool,
}

impl Balanced {
    /// Clears the trial mark of every entry, for a run whose trial counts nowhere: the release then tells no trial.
    pub fn end_trial(&mut self) {
        for entry in &mut self.entries {
            entry.trial = false;
        }
    }
}

impl BalancedEntry {
    /// Its score in seconds, to the tenth it keeps.
    #[must_use]
    pub fn seconds(&self) -> f64 {
        from_tenths(self.tenths)
    }
}

/// `tenths` of a second in seconds, the inverse of [`tenths`] to the tenth it keeps.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "a span in tenths of a second stays far below 2^53, where an f64 holds every whole number"
)]
pub fn from_tenths(tenths: u64) -> f64 {
    tenths as f64 / 10.0
}

/// `seconds` in whole tenths of a second, rounded to the nearest; 0 for a negative or NaN span and `u64::MAX` past it,
/// as the cast saturates.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the float-to-integer cast saturates, which is the rule this function states"
)]
pub fn tenths(seconds: f64) -> u64 {
    (seconds * 10.0).round() as u64
}

/// The share of the chosen builder's expected finish (the best capable one left after the steer-offs) and the wait for a
/// slot, together, under which a light run's learned local p50 keeps it here ([`faster_here`]).
pub const FASTER_HERE_SHARE: f64 = 0.8;

/// The rank in `ranking` of the builder at index `chosen` among its figures, the one the run would go to, when a light
/// run whose learned local p50 is `local_p50` seconds is proven faster here: its p50 strictly under
/// [`FASTER_HERE_SHARE`] of that builder's expected finish plus `wait`, the seconds the run would wait in the one line for
/// every builder it may go to, 0 when one of them has room. The rank is as it stands in `ranking`, without the wait.
/// `None`, so the run routes, at or above that share, when no builder has a duration ([`Ranking::has_duration`]), as a
/// wait alone is nothing to compare a run time with, when that builder's rank is not [`Rank::exact`], as figures of
/// similar commands are no proof about this one, and when `chosen` is no index of the ranking.
#[must_use]
pub fn faster_here(local_p50: f64, ranking: &Ranking, chosen: usize, wait: f64) -> Option<Rank> {
    if !ranking.has_duration {
        return None;
    }
    let rank = ranking.ranks.iter().find(|rank| rank.index == chosen)?;
    (rank.exact && local_p50 < FASTER_HERE_SHARE * (rank.seconds + wait)).then_some(*rank)
}

/// The figure, in seconds once rounded to the whole second, from which a span is said in minutes.
const MINUTES_FROM: f64 = 90.0;

/// A span of `seconds` alone, as the gate's expected-time line says its figures: whole seconds below 90 s, whole
/// minutes from 90 s, rounded to the nearest and never below 1.
#[must_use]
pub fn span_text(seconds: f64) -> String {
    span_in(seconds, in_minutes(seconds))
}

/// Whether a span of `seconds` is said in minutes: from 90 s once rounded to the whole second, so no span reads `90 s`.
#[must_use]
pub fn in_minutes(seconds: f64) -> bool {
    seconds.round() >= MINUTES_FROM
}

/// A span of `seconds` in whole minutes when `in_minutes`, else in whole seconds, rounded to the nearest and never
/// below 1; the minutes are those of the whole seconds, so 89.6 s, which is 90 s, reads as 90 s does.
#[must_use]
pub fn span_in(seconds: f64, in_minutes: bool) -> String {
    let whole_seconds = seconds.round();
    if in_minutes {
        format!("{} min", (whole_seconds / 60.0).round().max(1.0))
    } else {
        format!("{} s", whole_seconds.max(1.0))
    }
}

/// The builder's expected finish once the run has a slot there: its duration (`fill` for a builder without one) and, when
/// it holds no work folder for the worktree, its learned cold gap, else that duration once more; 0 when `fill` is `None`,
/// as no builder has a duration.
fn expected_finish(builder: &BuilderFigures, fill: Option<f64>) -> f64 {
    let Some(duration) = builder.duration.or(fill) else {
        return 0.0;
    };
    let penalty = if builder.holds_folder {
        0.0
    } else {
        builder.cold_gap.unwrap_or(duration)
    };
    duration + penalty
}

/// The median of `durations`, the mean of the two middle ones for an even count; `None` when there are none.
#[must_use]
pub fn median(mut durations: Vec<f64>) -> Option<f64> {
    durations.sort_by(f64::total_cmp);
    let middle = durations.len() / 2;
    match durations.len() {
        0 => None,
        count if count % 2 == 0 => Some(f64::midpoint(durations[middle - 1], durations[middle])),
        _ => Some(durations[middle]),
    }
}

#[cfg(test)]
mod tests {
    use super::{Balanced, BalancedEntry, BuilderFigures, Rank, faster_here, order, ranked, ranked_with_first, ranked_without};

    fn figures(free_slots: u32, duration: Option<f64>, holds_folder: bool) -> BuilderFigures {
        BuilderFigures {
            free_slots,
            duration,
            exact: duration.is_some(),
            holds_folder,
            cold_gap: None,
            runs: 0,
        }
    }

    #[test]
    fn a_learned_cold_gap_replaces_the_default_penalty() {
        let cold = BuilderFigures {
            cold_gap: Some(20.0),
            ..figures(1, Some(100.0), false)
        };
        let ranking = ranked(&[figures(1, Some(150.0), true), cold]);
        assert_eq!(
            ranking.ranks[0],
            Rank {
                index: 1,
                seconds: 120.0,
                exact: true,
                spared: false,
                trial: false
            },
            "the cold 100 s builder pays its 20 s gap, not 100 s more, and beats the warm 150 s one"
        );
    }

    #[test]
    fn a_builder_holding_the_folder_pays_no_cold_gap() {
        let warm = BuilderFigures {
            cold_gap: Some(20.0),
            ..figures(0, Some(100.0), true)
        };
        assert_eq!(
            ranked(&[warm]).ranks,
            [Rank {
                index: 0,
                seconds: 100.0,
                exact: true,
                spared: false,
                trial: false
            }],
            "the duration alone"
        );
    }

    #[test]
    fn a_free_builder_beats_a_full_first_one() {
        let given = [figures(0, Some(100.0), true), figures(1, Some(100.0), true)];
        assert_eq!(order(&given), [1, 0]);
    }

    #[test]
    fn a_full_builder_ranks_after_one_with_room_whatever_their_durations() {
        let given = [figures(0, Some(50.0), true), figures(1, Some(300.0), true)];
        assert_eq!(order(&given), [1, 0]);
        let given = [figures(0, Some(50.0), true), figures(1, Some(300.0), false)];
        assert_eq!(order(&given), [1, 0], "nor for a cold folder");
    }

    #[test]
    fn among_full_builders_the_shorter_duration_goes_first() {
        let given = [figures(0, Some(300.0), true), figures(0, Some(50.0), true), figures(0, Some(100.0), true)];
        assert_eq!(order(&given), [1, 2, 0]);
    }

    #[test]
    fn a_faster_builder_wins() {
        let given = [figures(1, Some(300.0), true), figures(1, Some(100.0), true)];
        assert_eq!(order(&given), [1, 0]);
    }

    #[test]
    fn a_cold_builder_pays_one_more_duration() {
        let given = [figures(1, Some(80.0), false), figures(1, Some(100.0), true)];
        assert_eq!(order(&given), [1, 0], "160 s cold against 100 s warm");
    }

    #[test]
    fn a_much_faster_cold_builder_still_beats_a_warm_one() {
        let given = [figures(1, Some(300.0), true), figures(1, Some(100.0), false)];
        assert_eq!(order(&given), [1, 0], "200 s cold against 300 s warm");
    }

    #[test]
    fn an_exact_tie_keeps_file_order() {
        let given = [
            figures(0, Some(100.0), true),
            figures(1, Some(50.0), false),
            figures(0, Some(100.0), true),
        ];
        assert_eq!(order(&given), [1, 0, 2], "the full ones tie");
        let given = [figures(1, Some(100.0), true), figures(1, Some(50.0), true), figures(1, Some(100.0), true)];
        assert_eq!(order(&given), [1, 0, 2], "the ones with room tie");
    }

    #[test]
    fn a_builder_without_a_duration_scores_with_the_median_of_the_others() {
        let given = [
            figures(1, Some(100.0), true),
            figures(1, Some(200.0), true),
            figures(1, Some(60.0), true),
            figures(1, None, true),
        ];
        assert_eq!(
            order(&given),
            [2, 0, 3, 1],
            "the fourth scores the median 100 s, tied with the first and after it"
        );
        let given = [figures(1, Some(100.0), true), figures(1, Some(60.0), true), figures(1, None, true)];
        assert_eq!(order(&given), [1, 2, 0], "the even count's median is the mean 80 s");
        let given = [figures(1, Some(50.0), true), figures(1, None, false)];
        assert_eq!(order(&given), [0, 1], "a cold builder pays the median once more");
    }

    #[test]
    fn with_no_duration_anywhere_room_then_warmth_then_file_order_decide() {
        let given = [
            figures(0, None, true),
            figures(1, None, false),
            figures(0, None, false),
            figures(1, None, true),
        ];
        assert_eq!(
            order(&given),
            [3, 1, 0, 2],
            "no builder pays for a cold folder without a duration; a warm one wins among those with room, and among the full"
        );
        let given = [figures(0, None, false), figures(1, None, false), figures(1, None, false)];
        assert_eq!(order(&given), [1, 2, 0], "the same room and warmth keeps file order");
    }

    #[test]
    fn an_exact_tie_goes_to_the_warm_builder_before_file_order() {
        let given = [
            figures(1, Some(100.0), false),
            figures(1, Some(200.0), true),
            figures(1, Some(50.0), true),
            figures(0, Some(50.0), true),
        ];
        assert_eq!(
            order(&given),
            [2, 1, 0, 3],
            "the first two tie at 200 s and the warm one goes first; the full one is last"
        );
    }

    fn first_order(figures: &[BuilderFigures], first: &[bool]) -> Vec<usize> {
        ranked_with_first(figures, first).ranks.into_iter().map(|rank| rank.index).collect()
    }

    #[test]
    fn a_free_first_builder_ranks_before_a_warm_faster_one() {
        let given = [figures(1, Some(100.0), true), figures(1, Some(300.0), false)];
        assert_eq!(first_order(&given, &[false, true]), [1, 0], "first and free beats 100 s warm");
        let ranking = ranked_with_first(&given, &[false, true]);
        assert_eq!(
            ranking.ranks[0],
            Rank {
                index: 1,
                seconds: 600.0,
                exact: true,
                spared: false,
                trial: false
            },
            "it keeps its own score"
        );
    }

    #[test]
    fn a_full_first_builder_ranks_as_any_full_one() {
        let given = [figures(0, Some(100.0), true), figures(1, Some(60.0), true)];
        assert_eq!(first_order(&given, &[true, false]), [1, 0], "100 s full against 60 s free");
        let given = [figures(0, Some(30.0), true), figures(1, Some(60.0), true)];
        assert_eq!(
            first_order(&given, &[true, false]),
            [1, 0],
            "a builder with room goes before a full first one, its better score or not"
        );
        let given = [figures(0, Some(100.0), true), figures(0, Some(60.0), true)];
        assert_eq!(first_order(&given, &[true, false]), [1, 0], "both full, the score decides");
    }

    #[test]
    fn two_free_first_builders_keep_the_chain_between_them() {
        let given = [
            figures(1, Some(10.0), true),
            figures(1, Some(300.0), true),
            figures(1, Some(200.0), true),
            figures(1, Some(200.0), false),
        ];
        assert_eq!(
            first_order(&given, &[false, true, true, false]),
            [2, 1, 0, 3],
            "the two first ones by score, then the rest"
        );
        let given = [figures(1, None, false), figures(1, None, true), figures(1, None, false)];
        assert_eq!(first_order(&given, &[true, true, true]), [1, 0, 2], "warmth, then file order");
    }

    #[test]
    fn no_builder_first_ranks_as_ranked_does() {
        let given = [
            figures(1, Some(100.0), false),
            figures(1, Some(200.0), true),
            figures(1, Some(50.0), true),
            figures(0, Some(100.0), true),
        ];
        assert_eq!(first_order(&given, &[false; 4]), order(&given));
        assert_eq!(first_order(&given, &[]), order(&given), "a builder past the flags is not first");
    }

    #[test]
    fn a_local_p50_under_80_percent_of_the_chosen_finish_stays_here() {
        let ranking = ranked(&[figures(1, Some(20.0), true), figures(1, Some(10.0), true)]);
        assert_eq!(
            faster_here(7.9, &ranking, 1, 0.0),
            Some(Rank {
                index: 1,
                seconds: 10.0,
                exact: true,
                spared: false,
                trial: false
            })
        );
        assert_eq!(
            faster_here(15.9, &ranking, 0, 0.0),
            Some(Rank {
                index: 0,
                seconds: 20.0,
                exact: true,
                spared: false,
                trial: false
            }),
            "compared with the chosen builder, not the best"
        );
    }

    #[test]
    fn only_exact_figures_prove_a_run_faster_here() {
        let exact = figures(1, Some(10.0), true);
        let family = BuilderFigures { exact: false, ..exact };
        let none = figures(1, None, true);
        let cases: [(&str, &[BuilderFigures], bool); 8] = [
            ("10 s exact, alone", &[exact], true),
            ("10 s family, alone", &[family], false),
            ("10 s family beside 10 s exact", &[family, exact], false),
            ("10 s exact beside 10 s family", &[exact, family], true),
            ("no duration beside 10 s exact", &[none, exact], true),
            ("no duration beside 10 s family", &[none, family], false),
            ("no duration beside one exact and one family", &[none, exact, family], false),
            ("no duration anywhere", &[none, none], false),
        ];
        for (name, given, proven) in cases {
            assert_eq!(faster_here(1.0, &ranked(given), 0, 0.0).is_some(), proven, "{name}");
        }
    }

    #[test]
    fn a_local_p50_at_80_percent_routes() {
        let ranking = ranked(&[figures(1, Some(10.0), true)]);
        assert_eq!(faster_here(8.0, &ranking, 0, 0.0), None, "equal to the share routes");
        assert_eq!(faster_here(9.0, &ranking, 0, 0.0), None);
    }

    #[test]
    fn no_builder_duration_or_no_chosen_rank_means_route() {
        let ranking = ranked(&[figures(0, None, true), figures(0, None, false)]);
        assert_eq!(faster_here(1.0, &ranking, 0, 0.0), None, "no duration is nothing to compare with");
        assert_eq!(faster_here(1.0, &ranked(&[]), 0, 0.0), None, "no builder at all routes too");
        let ranking = ranked(&[figures(1, Some(10.0), true)]);
        assert_eq!(faster_here(1.0, &ranking, 1, 0.0), None, "an index the ranking does not hold routes");
    }

    #[test]
    fn the_chosen_finish_is_its_score_with_its_cold_penalty() {
        let ranking = ranked(&[figures(1, Some(6.0), false), figures(1, Some(10.0), true)]);
        assert_eq!(
            faster_here(9.5, &ranking, 0, 0.0),
            Some(Rank {
                index: 0,
                seconds: 12.0,
                exact: true,
                spared: false,
                trial: false
            }),
            "the cold 6 s builder finishes at 12 s"
        );
        assert_eq!(faster_here(10.0, &ranking, 0, 0.0), None, "at or above 80% of its 12 s");
        let ranking = ranked(&[figures(0, Some(10.0), true)]);
        assert_eq!(
            faster_here(11.9, &ranking, 0, 5.0),
            Some(Rank {
                index: 0,
                seconds: 10.0,
                exact: true,
                spared: false,
                trial: false
            }),
            "the line's wait counts: 11.9 s is under 80% of 10 s and 5 s"
        );
        assert_eq!(faster_here(12.0, &ranking, 0, 5.0), None, "at 80% of the 15 s");
    }

    /// A builder with `free_slots` free and a learned `duration`, holding a work folder when `holds_folder`.
    fn with_free(free_slots: u32, duration: f64, holds_folder: bool) -> BuilderFigures {
        figures(free_slots, Some(duration), holds_folder)
    }

    /// The indexes `ranked` gives `given`, best first, and the indexes it marks spared.
    fn order_and_spared(given: &[BuilderFigures]) -> (Vec<usize>, Vec<usize>) {
        let ranks = ranked(given).ranks;
        let spared = ranks.iter().filter(|rank| rank.spared).map(|rank| rank.index).collect();
        (ranks.into_iter().map(|rank| rank.index).collect(), spared)
    }

    #[test]
    fn a_builder_down_to_its_last_two_slots_is_spared_for_one_with_room_within_half_again() {
        let given = [with_free(2, 587.0, true), with_free(6, 375.5, false)];
        assert_eq!(
            ranked(&given).ranks,
            [
                Rank {
                    index: 1,
                    seconds: 751.0,
                    exact: true,
                    spared: false,
                    trial: false
                },
                Rank {
                    index: 0,
                    seconds: 587.0,
                    exact: true,
                    spared: true,
                    trial: false
                }
            ],
            "751 s with room is within 1.5 times 587 s on its last two slots; each keeps its own score"
        );
    }

    #[test]
    fn a_builder_with_three_free_slots_is_not_spared() {
        let given = [with_free(3, 587.0, true), with_free(6, 375.5, false)];
        assert_eq!(order_and_spared(&given), (vec![0, 1], vec![]));
    }

    #[test]
    fn a_builder_with_one_free_slot_is_spared() {
        let given = [with_free(1, 587.0, true), with_free(6, 375.5, false)];
        assert_eq!(order_and_spared(&given), (vec![1, 0], vec![0]));
    }

    #[test]
    fn no_builder_is_spared_without_another_with_more_than_two_free() {
        let given = [with_free(2, 587.0, true), with_free(2, 375.5, false)];
        assert_eq!(order_and_spared(&given), (vec![0, 1], vec![]));
    }

    #[test]
    fn a_spare_at_exactly_half_again_the_time_is_taken() {
        let given = [with_free(2, 600.0, true), with_free(6, 900.0, true)];
        assert_eq!(order_and_spared(&given), (vec![1, 0], vec![0]));
    }

    #[test]
    fn a_spare_past_half_again_the_time_is_not_taken() {
        let given = [with_free(2, 600.0, true), with_free(6, 901.0, true)];
        assert_eq!(order_and_spared(&given), (vec![0, 1], vec![]));
    }

    #[test]
    fn a_free_first_builder_on_its_last_slot_is_not_spared() {
        let given = [with_free(1, 587.0, true), with_free(6, 600.0, true)];
        let ranks = ranked_with_first(&given, &[true, false]).ranks;
        assert_eq!(ranks.iter().map(|rank| rank.index).collect::<Vec<_>>(), [0, 1]);
        assert!(ranks.iter().all(|rank| !rank.spared), "{ranks:?}");
    }

    #[test]
    fn a_full_top_builder_is_not_spared() {
        let given = [with_free(0, 100.0, true), with_free(6, 140.0, true)];
        assert_eq!(
            order_and_spared(&given),
            (vec![1, 0], vec![]),
            "the full builder ranks after the one with room, and is not said spared"
        );
    }

    #[test]
    fn a_roomy_builder_with_exactly_three_free_slots_takes_the_spare() {
        let given = [with_free(2, 600.0, true), with_free(3, 700.0, true)];
        assert_eq!(order_and_spared(&given), (vec![1, 0], vec![0]));
    }

    #[test]
    fn the_better_ranked_of_two_roomy_builders_takes_the_spare() {
        let given = [with_free(2, 600.0, true), with_free(3, 700.0, true), with_free(6, 650.0, true)];
        assert_eq!(order_and_spared(&given), (vec![2, 0, 1], vec![0]));
    }

    #[test]
    fn the_spare_keeps_the_others_in_score_order() {
        let given = [with_free(2, 500.0, true), with_free(1, 550.0, true), with_free(6, 700.0, true)];
        assert_eq!(order_and_spared(&given), (vec![2, 0, 1], vec![0]));
    }

    #[test]
    fn an_ended_trial_leaves_the_rest_of_the_balanced_value() {
        let entry = |alias: &str, spared: bool, trial: bool| BalancedEntry {
            alias: alias.to_owned(),
            tenths: 100,
            free: 6,
            cold: true,
            spared,
            trial,
        };
        let value = |trial: bool| Balanced {
            entries: vec![entry("win-1", false, trial), entry("win-2", true, false)],
            has_duration: true,
        };
        let mut ended = value(true);
        ended.end_trial();
        assert_eq!(ended, value(false));
    }

    #[test]
    fn a_left_out_builder_is_no_trial_and_no_spare() {
        /// A case's name, its figures, the builders first for it, those left out, the order, the trial and the spared.
        type Row<'a> = (
            &'a str,
            &'a [BuilderFigures],
            &'a [bool],
            &'a [bool],
            &'a [usize],
            Option<usize>,
            Option<usize>,
        );
        let known = with_free(6, 100.0, true);
        let unknown = BuilderFigures {
            duration: None,
            exact: false,
            ..known
        };
        let low = with_free(2, 90.0, true);
        let rows: [Row; 4] = [
            (
                "the next due one is the trial",
                &[unknown, known, unknown],
                &[],
                &[true],
                &[2, 0, 1],
                Some(2),
                None,
            ),
            (
                "a left-out free first one blocks",
                &[known, unknown],
                &[true, false],
                &[true],
                &[0, 1],
                None,
                None,
            ),
            (
                "the top is the best one left in",
                &[known, low, known],
                &[],
                &[true],
                &[2, 1, 0],
                None,
                Some(1),
            ),
            ("a left-out one takes no spare", &[low, known], &[], &[false, true], &[0, 1], None, None),
        ];
        for (name, given, first, left_out, order, trial, spared) in rows {
            let ranks = ranked_without(given, first, left_out).ranks;
            assert_eq!(ranks.iter().map(|rank| rank.index).collect::<Vec<_>>(), order, "{name}");
            assert_eq!(ranks.iter().find(|rank| rank.trial).map(|rank| rank.index), trial, "{name}");
            assert_eq!(ranks.iter().find(|rank| rank.spared).map(|rank| rank.index), spared, "{name}");
        }
    }

    #[test]
    fn a_builder_without_a_duration_gets_a_trial() {
        /// A case's name, its figures, the builders first for it, the order and the trial.
        type Row<'a> = (&'a str, &'a [BuilderFigures], &'a [bool], &'a [usize], Option<usize>);
        let known = with_free(6, 10.0, true);
        let unknown = BuilderFigures {
            duration: None,
            exact: false,
            ..known
        };
        let after = |runs: u64| BuilderFigures { runs, ..unknown };
        let free = |free_slots: u32, of: BuilderFigures| BuilderFigures { free_slots, ..of };
        let cold = BuilderFigures {
            holds_folder: false,
            ..unknown
        };
        let rows: [Row; 13] = [
            ("as given", &[known, unknown], &[], &[1, 0], Some(1)),
            ("the unknown one listed first", &[unknown, known], &[], &[0, 1], Some(0)),
            ("4 runs", &[known, after(4)], &[], &[1, 0], Some(1)),
            ("5 runs", &[known, after(5)], &[], &[0, 1], None),
            ("3 free slots", &[known, free(3, unknown)], &[], &[1, 0], Some(1)),
            ("2 free slots", &[known, free(2, unknown)], &[], &[0, 1], None),
            ("no folder held", &[known, cold], &[], &[0, 1], None),
            ("no duration anywhere", &[unknown, unknown], &[], &[0, 1], None),
            ("the known one free and first", &[known, unknown], &[true, false], &[0, 1], None),
            ("the unknown one free and first", &[known, unknown], &[false, true], &[1, 0], None),
            ("the known one on its last two slots", &[free(2, known), unknown], &[], &[1, 0], Some(1)),
            ("two unknown ones", &[known, unknown, unknown], &[], &[1, 0, 2], Some(1)),
            (
                "the known one first but full",
                &[free(0, known), unknown],
                &[true, false],
                &[1, 0],
                Some(1),
            ),
        ];
        for (name, given, first, order, trial) in rows {
            let ranks = ranked_with_first(given, first).ranks;
            assert_eq!(ranks.iter().map(|rank| rank.index).collect::<Vec<_>>(), order, "{name}");
            let trials: Vec<usize> = ranks.iter().filter(|rank| rank.trial).map(|rank| rank.index).collect();
            assert_eq!(trials, trial.into_iter().collect::<Vec<_>>(), "{name}");
            assert!(ranks.iter().all(|rank| !rank.spared), "{name}: {ranks:?}");
        }
    }
}
