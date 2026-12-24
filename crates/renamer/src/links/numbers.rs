//! The torrent services number the episodes as Cinemeta does; the requests,
//! Reborn's catalog and Nebula, as TMDB does. This finds which is which.

use super::Season;
use reborn_worker::requests::SeasonEpisodes;
use std::collections::BTreeMap;

/// Days since 1970-01-01 of a `yyyy-MM-dd` date.
fn days(date: &str) -> Option<i64> {
    let mut parts = date.get(..10)?.splitn(3, '-').map(str::parse::<i64>);
    let (y, m, d) = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let of_era = y.rem_euclid(400);
    let of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    Some(era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468)
}

/// A name TMDB only made up: «Episodio 3».
fn made_up(name: &str) -> bool {
    crate::cached_regex(r"(?i)^(?:episodio|episode|cap[ií]tulo) \d+$").is_match(name.trim())
}

/// Says of each episode which ones it is on TMDB, its name in Spanish and
/// whether Reborn has it. A season with the same episodes in both places is
/// the same; any other goes by the date each episode was first shown.
/// Returns whether some season is numbered differently.
pub(super) fn relate(seasons: &mut [Season], tmdb: &BTreeMap<u32, SeasonEpisodes>) -> bool {
    let mut by_day: BTreeMap<i64, Vec<(u32, u32)>> = BTreeMap::new();
    for (season, list) in tmdb {
        for e in &list.episodes {
            if let Some(day) = e.air_date.as_deref().and_then(days) {
                by_day.entry(day).or_default().push((*season, e.episode));
            }
        }
    }
    let shown = |date: &str, special: bool| -> Vec<(u32, u32)> {
        let Some(day) = days(date) else {
            return Vec::new();
        };
        // the same day, or the one before or after: time zones
        for day in [day, day - 1, day + 1] {
            let found = by_day.get(&day).map(Vec::as_slice).unwrap_or_default();
            for wanted in [special, !special] {
                let mut these: Vec<_> = found
                    .iter()
                    .copied()
                    .filter(|(s, _)| (*s == 0) == wanted)
                    .collect();
                if !these.is_empty() {
                    these.sort_unstable();
                    return these;
                }
            }
        }
        Vec::new()
    };
    let mut different = false;
    for season in seasons {
        let same = tmdb.get(&season.season).is_some_and(|list| {
            let mut numbers: Vec<_> = list.episodes.iter().map(|e| e.episode).collect();
            numbers.sort_unstable();
            numbers
                == season
                    .episodes
                    .iter()
                    .map(|e| e.episode)
                    .collect::<Vec<_>>()
        });
        different |= !same;
        for episode in &mut season.episodes {
            episode.tmdb = if same {
                vec![(season.season, episode.episode)]
            } else {
                shown(&episode.date, season.season == 0)
            };
            let names: Vec<_> = episode
                .tmdb
                .iter()
                .filter_map(|(s, e)| {
                    let list = &tmdb.get(s)?.episodes;
                    list.iter().find(|x| x.episode == *e)?.name.clone()
                })
                .filter(|n| !n.trim().is_empty() && !made_up(n))
                .collect();
            if !names.is_empty() && names.len() == episode.tmdb.len() {
                episode.name = names.join(" / ");
            }
            episode.in_reborn = !episode.tmdb.is_empty()
                && episode.tmdb.iter().all(|(s, e)| {
                    let have = tmdb.get(s).and_then(|list| list.have.as_ref());
                    have.is_some_and(|have| have.contains(e))
                });
        }
    }
    different
}
