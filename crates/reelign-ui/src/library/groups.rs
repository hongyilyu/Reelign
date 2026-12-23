use std::collections::{BTreeMap, HashSet};

use reelign_app::{Edition, Episode, Item, ItemStatus};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Group {
    Library,
    Movies,
    Shows,
    Unnumbered,
    Series(String),
    Season(String, Option<u16>),
    Item(String, Option<Episode>, i64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Filter {
    All,
    Review,
    Missing,
    Blocked,
}

#[derive(Default)]
pub(super) struct Progress {
    pub waiting: usize,
    pub checking: usize,
    pub checked: usize,
    pub blocked: usize,
    pub review: usize,
    pub missing: usize,
    pub ambiguous: bool,
    pub editions: usize,
    pub unavailable: usize,
}

impl Progress {
    fn count(&mut self, item: &Item) {
        self.ambiguous |= item.ambiguous;
        self.editions += item.editions.len();
        let unavailable = item.editions.iter().filter(|e| e.unavailable).count();
        self.unavailable += unavailable;
        if unavailable == item.editions.len() {
            return;
        }
        match item.status() {
            ItemStatus::Waiting => self.waiting += 1,
            ItemStatus::Checking => self.checking += 1,
            ItemStatus::Checked => self.checked += 1,
            ItemStatus::Blocked => self.blocked += 1,
        }
        self.review += usize::from(item.review());
        self.missing += usize::from(item.missing());
    }

    pub fn total(&self) -> usize {
        self.waiting + self.checking + self.checked + self.blocked
    }
}

#[derive(Default)]
pub(super) struct Listing<'a> {
    pub progress: Progress,
    pub groups: Vec<(Group, Progress)>,
    pub editions: Vec<&'a Edition>,
}

pub(super) fn season_label(season: Option<u16>) -> String {
    match season {
        Some(0) => "Specials · Season 0".into(),
        Some(n) => format!("Season {n}"),
        None => "No season number".into(),
    }
}

impl Group {
    pub fn title(&self) -> String {
        match self {
            Self::Library => "All titles".into(),
            Self::Movies => "Movies".into(),
            Self::Shows => "TV shows".into(),
            Self::Unnumbered => "No episode number".into(),
            Self::Series(name) | Self::Item(name, None, _) => name.clone(),
            Self::Season(name, season) => format!("{name} · {}", season_label(*season)),
            Self::Item(name, Some(Episode { season, number }), _) => match season {
                Some(s) => format!("S{s:02}E{number:02} · {name}"),
                None => format!("E{number:02} · {name}"),
            },
        }
    }

    fn contains(&self, item: &Item) -> bool {
        match self {
            Self::Library => true,
            Self::Movies => !item.is_tv(),
            Self::Shows => item.is_tv(),
            Self::Unnumbered => item.episode.is_none() && item.is_tv(),
            Self::Series(name) => item.episode.is_some() && &item.title == name,
            Self::Season(name, season) => {
                item.episode.is_some_and(|e| e.season == *season) && &item.title == name
            }
            Self::Item(_, _, id) => item.editions.iter().any(|edition| edition.id == *id),
        }
    }

    pub fn list<'a>(&self, items: &'a [Item], filter: Filter) -> Listing<'a> {
        let mut movies = HashSet::new();
        let duplicates: HashSet<_> = items
            .iter()
            .filter(|i| !i.is_tv())
            .map(|i| i.title.as_str())
            .filter(|name| !movies.insert(*name))
            .collect();
        let mut listing = Listing::default();
        let mut groups = BTreeMap::<_, Progress>::new();
        for item in items.iter().filter(|item| self.contains(item)) {
            listing.progress.count(item);
            let included = match filter {
                Filter::All => true,
                Filter::Review => item.review(),
                Filter::Missing => item.missing(),
                Filter::Blocked => item.status() == ItemStatus::Blocked,
            };
            if !included {
                continue;
            }
            listing.editions.extend(&item.editions);
            let child = match (self, item.episode, filter) {
                (Self::Item(..), _, _) => continue,
                (Self::Library, _, Filter::All) if item.is_tv() => Self::Shows,
                (Self::Library, _, Filter::All) => Self::Movies,
                (Self::Shows, None, Filter::All) => Self::Unnumbered,
                (Self::Shows, Some(_), Filter::All) => Self::Series(item.title.clone()),
                (Self::Series(name), Some(Episode { season, .. }), Filter::All) => {
                    Self::Season(name.clone(), season)
                }
                _ => {
                    let Some(edition) = item.editions.first() else {
                        continue;
                    };
                    let title = if !item.is_tv()
                        && duplicates.contains(item.title.as_str())
                        && let Some(parent) = edition.path.parent()
                    {
                        format!("{} · {}", item.title, parent.display())
                    } else {
                        item.title.clone()
                    };
                    Self::Item(title, item.episode, edition.id)
                }
            };
            groups.entry(child).or_default().count(item);
        }
        listing.groups = groups.into_iter().collect();
        listing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reelign_app::{EditionState, Outcome, Target, Verdict};

    fn episode(show: &str, season: u16, number: u16, ids: &[i64]) -> Item {
        let editions = ids
            .iter()
            .map(|&id| Edition {
                id,
                root_id: 1,
                unavailable: false,
                path: format!("/tv/{id}.mkv").into(),
                state: EditionState::Checked,
                error: None,
                audio: None,
                source_summary: None,
                has_preview: true,
                publications: vec![],
                results: [Target::English, Target::Bilingual]
                    .map(|target| Outcome {
                        target,
                        verdict: Verdict::Review,
                        detail: String::new(),
                    })
                    .into(),
            })
            .collect();
        Item {
            title: show.into(),
            episode: Some(Episode {
                season: Some(season),
                number,
            }),
            unnumbered_season: None,
            ambiguous: false,
            editions,
        }
    }

    #[test]
    fn movie_rows_disambiguate_same_named_items_across_folders() {
        let items = [(1, "local"), (2, "remote")].map(|(id, folder)| {
            let mut item = episode("Film", 1, 1, &[id]);
            item.episode = None;
            item.editions[0].path = format!("/{folder}/Film/Film.mkv").into();
            item
        });
        let listing = Group::Movies.list(&items, Filter::All);
        assert_eq!(
            listing
                .groups
                .iter()
                .map(|g| g.0.title())
                .collect::<Vec<_>>(),
            ["Film · /local/Film", "Film · /remote/Film"]
        );
    }

    #[test]
    fn shows_surface_unnumbered_season_files_without_claiming_the_whole_tv_root() {
        let items = (0..16)
            .map(|i| {
                let mut item = episode("Bonus", 1, 1, &[i]);
                item.episode = None;
                item.unnumbered_season = (i < 14).then_some(1);
                item.ambiguous = i < 14;
                item.editions[0].path = if i < 14 {
                    format!("/TV/Harbor/Season 01/Bonus {i}.mkv")
                } else {
                    format!("/TV/Bonus {i}.mkv")
                }
                .into();
                item
            })
            .collect::<Vec<_>>();
        let shows = Group::Shows.list(&items, Filter::All);
        assert_eq!(shows.progress.total(), 14);
        assert_eq!(shows.groups.len(), 1);
        let group = &shows.groups[0].0;
        assert_eq!(group.title(), "No episode number");
        let unnumbered = group.list(&items, Filter::All);
        assert_eq!(unnumbered.groups.len(), 14);
        assert!(unnumbered.groups.iter().all(|(_, p)| p.ambiguous));
        assert_eq!(Group::Movies.list(&items, Filter::All).progress.total(), 2);
        assert_eq!(
            Group::Library.list(&items, Filter::All).progress.total(),
            16
        );
    }

    #[test]
    fn absolute_special_and_regular_episodes_have_distinct_groups() {
        let mut absolute = episode("Daily", 1, 1, &[3]);
        absolute.episode = Some(Episode {
            season: None,
            number: 1,
        });
        let mut items = [
            absolute,
            episode("Daily", 0, 1, &[4]),
            episode("Daily", 1, 1, &[5, 6]),
        ];
        items[1].editions[0].unavailable = true;
        items[2].editions[1].unavailable = true;
        let listing = Group::Series("Daily".into()).list(&items, Filter::All);
        assert_eq!(listing.groups.len(), 3);
        assert_eq!(listing.progress.unavailable, 2);
        assert_eq!(listing.progress.total(), 2);
        assert_eq!(listing.progress.review, 2);
        assert_eq!(listing.groups[0].0.title(), "Daily · No season number");
        assert_eq!(listing.groups[1].0.title(), "Daily · Specials · Season 0");
        assert_eq!(listing.groups[2].0.title(), "Daily · Season 1");
    }

    #[test]
    fn series_review_shows_episodes_across_seasons_and_selects_only_their_editions() {
        let mut blocked = episode("City", 2, 1, &[3, 4]);
        blocked.editions[0].state = EditionState::Blocked;
        let items = [
            episode("City", 1, 7, &[1, 2]),
            blocked,
            episode("City", 2, 2, &[5]),
            episode("Other", 1, 1, &[6]),
        ];
        let series = Group::Series("City".into());
        let all = series.list(&items, Filter::All);
        assert_eq!(all.groups.len(), 2);
        assert_eq!(all.progress.total(), 3);
        assert_eq!(all.progress.checked, 2);
        assert_eq!(all.progress.blocked, 1);
        assert_eq!(all.progress.review, 2);
        let review = series.list(&items, Filter::Review);
        let titles: Vec<_> = review.groups.iter().map(|(g, _)| g.title()).collect();
        assert_eq!(titles, ["S01E07 · City", "S02E02 · City"]);
        let ids: Vec<_> = review.editions.iter().map(|e| e.id).collect();
        assert_eq!(ids, [1, 2, 5]);
        let first = review.groups[0].0.list(&items, Filter::All);
        assert_eq!(first.editions.len(), 2);
    }
}
