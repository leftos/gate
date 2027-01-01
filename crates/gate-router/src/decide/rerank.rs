//! What a decision ranks again once a steer-off turned its macOS pick away, what it tells of the builders it scored, and
//! which of them a light run's learned local p50 is compared with.

use super::{Builder, BuilderOs, Scored, Scores, pick};
use crate::balance::{self, Balanced, BalancedEntry, BuilderFigures, Ranking, Standing, Standings};

/// The builders of `ranking` as a decision tells them ([`Balanced`]), in its order, `aliases` and `figures` being those
/// its indexes count.
pub(super) fn balanced_of(aliases: &[String], figures: &[BuilderFigures], ranking: &Ranking) -> Balanced {
    let entries = ranking
        .ranks
        .iter()
        .map(|rank| BalancedEntry {
            alias: aliases[rank.index].clone(),
            tenths: balance::tenths(rank.seconds),
            free: figures[rank.index].free_slots,
            cold: !figures[rank.index].holds_folder,
            spared: rank.spared,
            trial: rank.trial,
        })
        .collect();
    Balanced {
        entries,
        has_duration: ranking.has_duration,
    }
}

/// What the passes of a run's wait rank the builders of `scores` by, the trial being the one the run's `balanced` value tells.
pub(super) fn standings_of(balanced: &Balanced, scores: Scores) -> Standings {
    let Scores { aliases, figures, first, .. } = scores;
    let builders = aliases.into_iter().zip(figures).zip(first);
    Standings {
        builders: builders.map(|((alias, figures), first)| Standing { alias, figures, first }).collect(),
        trial: balanced.entries.iter().find(|entry| entry.trial).map(|entry| entry.alias.clone()),
    }
}

/// The decision `ranked` and the builder `kept` for it once the steer-offs are done. When they turned the first pick, a
/// builder of `picked_os`, away from the macOS builders and the figures had been read, the builders are ranked again from
/// those same figures with every macOS builder left out of the trial and the spare
/// ([`balance::ranked_without`]), and the first builder of that order that is no macOS one is kept. Both are as given
/// otherwise. No fact is asked.
pub(super) fn after_steer_off(ranked: Scored, picked_os: BuilderOs, kept: (Builder, String)) -> (Scored, (Builder, String)) {
    if picked_os != BuilderOs::Macos || kept.0.os == BuilderOs::Macos {
        return (ranked, kept);
    }
    let Scored {
        order,
        balanced,
        scores: Some(scores),
    } = ranked
    else {
        return (ranked, kept);
    };
    let routes: Vec<(Builder, String)> = scores
        .aliases
        .iter()
        .filter_map(|alias| order.iter().find(|(builder, _)| builder.alias == *alias).cloned())
        .collect();
    let left_out: Vec<bool> = routes.iter().map(|(builder, _)| builder.os == BuilderOs::Macos).collect();
    let ranking = balance::ranked_without(&scores.figures, &scores.first, &left_out);
    let balanced = balanced.map(|_| balanced_of(&scores.aliases, &scores.figures, &ranking));
    let order = super::in_rank_order(routes, &ranking);
    let kept = pick(&order, |builder| builder.os != BuilderOs::Macos).unwrap_or(kept);
    let scores = Some(Scores { left_out, ranking, ..scores });
    (Scored { order, balanced, scores }, kept)
}

/// The index, among the figures of `scores`, of the builder whose expected finish a light run that goes to the builder at
/// `chosen` must beat: that one, but for one without a duration of its own while two or more builders have one, then
/// whichever scores lower of it and the best builder with a duration that is not left out, it on a tie and when none is
/// left in. So a learned builder's cold penalty, which the run would not pay, never keeps it here. The wait for a slot is in
/// neither score, as the one line of every builder is waited in alike.
pub(super) fn compared_with(scores: &Scores, chosen: usize) -> usize {
    let learned = |index: usize| scores.figures[index].duration.is_some();
    if learned(chosen) || (0..scores.figures.len()).filter(|&index| learned(index)).count() < 2 {
        return chosen;
    }
    let ranks = &scores.ranking.ranks;
    let best = ranks
        .iter()
        .filter(|rank| learned(rank.index) && scores.left_in(rank.index))
        .min_by(|left, right| left.seconds.total_cmp(&right.seconds));
    let own = ranks.iter().find(|rank| rank.index == chosen);
    match (best, own) {
        (Some(best), Some(own)) if best.seconds < own.seconds => best.index,
        _ => chosen,
    }
}
