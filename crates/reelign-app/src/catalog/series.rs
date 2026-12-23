//! Films that belong together, worked out from folders and titles.
//!
//! A wrong group misleads, while a missed one only lists its films separately.
//! Each rule therefore needs evidence beyond a shared first word.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

use reelign_core::LibraryRoot;

use super::{model::Item, scan};

/// A film's place in its series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    /// Name shared by its films.
    pub name: String,
    /// The part of the title that is this film's own, or its number.
    pub part: String,
    /// Order by year, starting at one.
    pub position: usize,
    /// Why the films were grouped.
    pub evidence: Shared,
}

/// Evidence that films belong together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shared {
    /// They share a folder named like a series.
    Folder,
    /// Their titles follow on from each other.
    Titles,
}

struct Film {
    item: usize,
    words: Vec<String>,
    year: Option<u16>,
    /// Words before a dash or colon, as in "Captain Pell - First Watch".
    head: Option<Vec<String>>,
    /// Folder that holds this film's own folder or file, and its name.
    shelf: Option<(PathBuf, String)>,
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('&', " and ")
        .replace(['\'', '’', '.'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// "Night Ferry Part II" is film 2 of "Night Ferry".
fn numbered(words: &[String]) -> Option<(&[String], usize)> {
    const NAMES: &[&str] = &[
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    const ROMAN: &[&str] = &["i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix", "x"];
    let (last, rest) = words.split_last()?;
    let labeled = rest.last().is_some_and(|word| {
        matches!(
            word.as_str(),
            "part" | "chapter" | "vol" | "volume" | "episode"
        )
    });
    let index = |list: &[&str]| list.iter().position(|name| name == last).map(|i| i + 1);
    let number = if last.len() <= 2 && last.bytes().all(|b| b.is_ascii_digit()) {
        last.parse().ok()
    } else if labeled {
        index(ROMAN).or_else(|| index(NAMES))
    } else {
        index(ROMAN).filter(|&n| n > 1)
    }?;
    let base = &rest[..rest.len() - usize::from(labeled)];
    (number > 0 && !base.is_empty()).then_some((base, number))
}

/// Remove "Collection" and similar words. Report whether there were any.
fn box_set(name: &str) -> (&str, bool) {
    const LABELS: &[&str] = &[
        "collection",
        "trilogy",
        "duology",
        "quadrilogy",
        "tetralogy",
        "anthology",
        "saga",
        "boxset",
        "box set",
    ];
    let lower = name.to_ascii_lowercase();
    let start = LABELS
        .iter()
        .filter_map(|label| {
            let at = lower.find(label)?;
            let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
            (boundary(lower[..at].chars().next_back())
                && boundary(lower[at + label.len()..].chars().next()))
            .then_some(at)
        })
        .min();
    start.map_or((name, false), |at| (name[..at].trim(), true))
}

/// Folders that sort films, such as "Horror", "4K", "2010s" or "A-F".
fn sorts_films(words: &[String]) -> bool {
    words.iter().all(|word| {
        word.chars().count() == 1
            || word
                .trim_end_matches('s')
                .bytes()
                .all(|b| b.is_ascii_digit())
            || matches!(
                word.as_str(),
                "film"
                    | "films"
                    | "movie"
                    | "movies"
                    | "video"
                    | "videos"
                    | "media"
                    | "library"
                    | "download"
                    | "downloads"
                    | "incoming"
                    | "other"
                    | "misc"
                    | "new"
                    | "old"
                    | "my"
                    | "the"
                    | "main"
                    | "full"
                    | "best"
                    | "kids"
                    | "family"
                    | "anime"
                    | "foreign"
                    | "classic"
                    | "classics"
                    | "criterion"
                    | "horror"
                    | "comedy"
                    | "drama"
                    | "action"
                    | "thriller"
                    | "documentary"
                    | "documentaries"
                    | "animation"
                    | "animated"
                    | "sci"
                    | "fi"
                    | "scifi"
                    | "4k"
                    | "uhd"
                    | "hd"
                    | "sd"
                    | "dvd"
                    | "bluray"
                    | "blu"
                    | "ray"
                    | "remux"
                    | "disney"
                    | "pixar"
                    | "studio"
                    | "ghibli"
                    | "marvel"
                    | "christmas"
            )
    })
}

impl Film {
    fn read(item: usize, film: &Item, roots: &HashMap<i64, &Path>) -> Option<Self> {
        if film.is_tv() || film.ambiguous {
            return None;
        }
        let edition = film.editions.first()?;
        let title = words(film.name());
        let relative = edition
            .path
            .strip_prefix(roots.get(&edition.root_id)?)
            .ok()?;
        let mut folder = relative.parent()?;
        let mut raw = relative.file_stem()?.to_string_lossy();
        if let Some(name) = folder.file_name() {
            let name = name.to_string_lossy();
            let own = scan::filename_title(&name);
            if scan::split_year(&own).1.is_some() || words(&own) == title {
                raw = name;
                folder = folder.parent()?;
            }
        }
        let head = raw.split_once(" - ").or_else(|| raw.split_once(": "));
        Some(Self {
            item,
            head: head
                .map(|(head, _)| words(head))
                .filter(|head| title.starts_with(head) && head.len() < title.len()),
            words: title,
            year: film.year(),
            shelf: folder
                .file_name()
                .map(|name| (folder.to_owned(), name.to_string_lossy().into_owned())),
        })
    }

    fn follows(&self, original: &Self) -> bool {
        self.year.zip(original.year).is_none_or(|(a, b)| a > b)
    }
}

#[derive(Default)]
struct Groups {
    taken: HashSet<usize>,
    found: Vec<(String, Shared, Vec<usize>)>,
}

impl Groups {
    fn add(&mut self, name: String, evidence: Shared, films: &[Film], mut list: Vec<usize>) {
        list.retain(|i| !self.taken.contains(i));
        let distinct: HashSet<_> = list
            .iter()
            .map(|&i| (&films[i].words, films[i].year))
            .collect();
        if distinct.len() > 1 {
            self.taken.extend(&list);
            self.found.push((name, evidence, list));
        }
    }
}

/// Assign a series to each film that has one. `separate` holds the names the user split up.
pub(super) fn group(items: &mut [Item], roots: &[LibraryRoot], separate: &HashSet<String>) {
    let roots = roots
        .iter()
        .map(|root| (root.id, root.path.as_path()))
        .collect();
    let films: Vec<_> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| Film::read(i, item, &roots))
        .collect();
    let mut groups = Groups::default();

    let mut shelves = BTreeMap::<_, Vec<usize>>::new();
    for (i, film) in films.iter().enumerate() {
        if let Some((path, name)) = &film.shelf {
            shelves.entry((path, name)).or_default().push(i);
        }
    }
    for ((_, folder), list) in shelves {
        let (name, labeled) = box_set(folder);
        let key = words(name);
        let named_after = |&i: &usize| films[i].words.windows(key.len()).any(|part| part == key);
        if !sorts_films(&key) && (labeled || list.iter().any(named_after)) {
            groups.add(name.to_owned(), Shared::Folder, &films, list);
        }
    }

    for (base, mut list) in follow_ups(&films) {
        list.retain(|i| !groups.taken.contains(i));
        let first = list.iter().filter_map(|&i| films[i].year).min();
        // A remake shares the title. The follow-ups belong to the latest version before them.
        let original = films
            .iter()
            .enumerate()
            .filter(|(i, film)| film.words == base && !groups.taken.contains(i))
            .filter(|(_, film)| film.year.zip(first).is_none_or(|(a, b)| a <= b))
            .max_by_key(|(_, film)| film.year);
        let source = original.map_or_else(|| list.first().copied(), |(i, _)| Some(i));
        list.extend(original.map(|(i, _)| i));
        let Some(source) = source else { continue };
        let name = title_words(&items[films[source].item])
            .take(base.len())
            .collect::<Vec<_>>()
            .join(" ");
        groups.add(name, Shared::Titles, &films, list);
    }

    for (name, evidence, mut list) in groups.found {
        if separate.contains(&scan::series_key(&name)) {
            continue;
        }
        list.sort_by_key(|&i| (films[i].year, &films[i].words));
        let key = words(&name);
        for (position, i) in list.into_iter().enumerate() {
            let film = &films[i];
            let part = match numbered(&film.words) {
                _ if film.words == key => "1".into(),
                Some((base, number)) if base == key => number.to_string(),
                _ if film.words.starts_with(&key) => title_words(&items[film.item])
                    .skip(key.len())
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => items[film.item].name().to_owned(),
            };
            items[film.item].series = Some(Series {
                name: name.clone(),
                part,
                position: position + 1,
                evidence,
            });
        }
    }
}

fn title_words(item: &Item) -> impl Iterator<Item = &str> {
    item.name()
        .split_whitespace()
        .map(|word| word.trim_end_matches([':', ',']))
}

/// Films whose titles extend a shared beginning, shortest beginning first.
fn follow_ups(films: &[Film]) -> Vec<(Vec<String>, Vec<usize>)> {
    let mut titles = HashMap::<&[String], Vec<&Film>>::new();
    for film in films {
        titles.entry(&film.words).or_default().push(film);
    }
    let mut stated = BTreeMap::<Vec<String>, Vec<usize>>::new();
    let mut extended = HashMap::<&[String], Vec<usize>>::new();
    for (i, film) in films.iter().enumerate() {
        let mut bases = vec![];
        if let Some((base, _)) = numbered(&film.words) {
            bases.push(base);
        }
        if let Some(head) = &film.head {
            bases.push(head);
            bases.extend(numbered(head).map(|(base, _)| base));
        }
        bases.sort_unstable();
        bases.dedup();
        for base in bases {
            stated.entry(base.to_vec()).or_default().push(i);
        }
        for end in 1..film.words.len() {
            let base = &film.words[..end];
            // A follow-up comes out after the film it follows.
            if titles
                .get(base)
                .is_some_and(|list| list.iter().any(|o| film.follows(o)))
            {
                extended.entry(base).or_default().push(i);
            }
        }
    }
    for (base, list) in extended {
        // "Up in the Air" does not continue "Up". One short word needs two follow-ups.
        let strong = base
            .iter()
            .filter(|w| !matches!(w.as_str(), "the" | "a" | "an"))
            .count();
        let length: usize = base.iter().map(|word| word.len()).sum();
        if strong > 1 || (list.len() > 1 && length > 3) {
            stated.entry(base.to_vec()).or_default().extend(list);
        }
    }
    let mut found: Vec<_> = stated
        .into_iter()
        .map(|(base, mut list)| {
            list.sort_unstable();
            list.dedup();
            (base, list)
        })
        .collect();
    found.sort_by_key(|(base, _)| base.len());
    found
}

#[cfg(test)]
mod tests;
