//! Which series a film belongs to: the `film` object of a films item, and `GET /v1/media/series`.
//!
//! - **Worked out, never stored.** Everything here comes from the item's title as the answer is
//!   made: no column, no migration, no network, no background job. A film keeps its item id, its
//!   album, its progress and its prepared files; only the reading of its name is new, so renaming a
//!   file or correcting the table below changes nothing else.
//! - **The table** ([`FILMS`]) holds the films whose names can be trusted: the eight Harry Potter
//!   films with their place in the series, the numbered Pokémon films (by number and by the words
//!   people use, so `Pokemon6 Jirachi` and `Pokemon Jirachi Wish Maker (2003)` are one film), and the
//!   animated films of Walt Disney Animation Studios and Pixar with no place of their own — the apps
//!   sort those by year. Letters are compared without case and without accents ([`fold`]), and only
//!   films we are certain of are in it: a wrong place is worse than a missing one.
//! - **A name that is an ordinary word, or that another film shares** (`Up`, `Cinderella`) matches as
//!   the whole name only, with its year written and right ([`FilmDef::needs_year`]). So
//!   `Upgrade (2018)` and `Up (1984)` are not the Pixar film, and `Harry Potter documentary` is not
//!   one of the eight.
//! - **What cannot be known stays honest.** A film joins a series on its own name only when that name
//!   says nothing but the series (`POKEMON dvd`, `POKEMON-vol`): it is in the series with `order` null
//!   and keeps a key of its own. `Monster House` is in no series, and `G4 59373` keeps its name.
//! - **The owner corrects it without a new version** in the TOML file `LUCINA_MEDIA_SERIES_FILE`
//!   names ([`overlay_at`]): it wins over the table, it is read again when it changes, and a broken
//!   one is logged once with the table alone deciding after it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::Config;
use crate::db;

// ---- what an answer says ----------------------------------------------------------------------

/// A film's series, as the item answer says it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SeriesOut {
    pub id: String,
    pub name: String,
    /// The film's place in the series, or null when it is not known.
    pub order: Option<u32>,
}

/// The `film` object of an item of `scope=films`, exactly as the apps read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FilmOut {
    /// The same for every file of one film: `<series>-<order>` when its place is known, else its
    /// plain name and its year.
    pub key: String,
    /// The film's own title, clean: no edition, no year, no disc label.
    pub name: String,
    pub year: Option<i32>,
    /// What tells this file from another of the same film, as the file name says it.
    pub edition: Option<String>,
    pub series: Option<SeriesOut>,
}

/// The `film` of a stored title, from the table alone.
pub fn film(title: &str) -> FilmOut {
    resolve(title, None)
}

/// The `film` of a stored title, with the library's own corrections applied.
pub fn film_of(cfg: &Config, title: &str) -> FilmOut {
    resolve(title, overlay_of(cfg).as_deref())
}

/// The `film` of an item in a film album, taking into account its parsed episode info (when it is a
/// video that reads as an episode) and the library's own corrections.
pub fn film_for(
    cfg: &Config,
    title: &str,
    episode: Option<&crate::episodes::SeriesInfo>,
) -> FilmOut {
    resolve_item(title, episode, overlay_of(cfg).as_deref())
}

// ---- the table --------------------------------------------------------------------------------

/// A series. A `loose` word names the series on its own: a film whose name says nothing but that word
/// is in the series without a place in it.
struct SeriesDef {
    id: &'static str,
    name: &'static str,
    loose: &'static [&'static str],
}

/// The order `GET /v1/media/series` answers in, one series to a line.
#[rustfmt::skip]
static SERIES: &[SeriesDef] = &[
    SeriesDef { id: "pokemon", name: "Pokémon", loose: &["pokemon"] },
    SeriesDef { id: "harry-potter", name: "Harry Potter", loose: &[] },
    SeriesDef { id: "disney", name: "Disney", loose: &[] },
];

struct FilmDef {
    name: &'static str,
    year: Option<i32>,
    series: &'static str,
    order: Option<u32>,
    /// Other whole titles of this film.
    aliases: &'static [&'static str],
    /// Words people use for it after the series name (`Pokemon Darkrai`). For a numbered series.
    words: &'static [&'static str],
    /// The name is an ordinary word, or another film's name too: it matches as the whole name only,
    /// with the year written and right.
    year_required: bool,
}

/// A title two films of the table share: it decides nothing.
static AMBIGUOUS: FilmDef = FilmDef {
    name: "?",
    year: None,
    series: "",
    order: None,
    aliases: &[],
    words: &[],
    year_required: false,
};

impl FilmDef {
    /// A film with a known place in its series.
    const fn placed(series: &'static str, order: u32, name: &'static str, year: i32) -> Self {
        Self {
            name,
            year: Some(year),
            series,
            order: Some(order),
            aliases: &[],
            words: &[],
            year_required: false,
        }
    }
    /// A film of a series with no places in it; the apps sort these by year.
    const fn by_year(series: &'static str, name: &'static str, year: i32) -> Self {
        Self {
            name,
            year: Some(year),
            series,
            order: None,
            aliases: &[],
            words: &[],
            year_required: false,
        }
    }
    const fn also(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }
    const fn words(mut self, words: &'static [&'static str]) -> Self {
        self.words = words;
        self
    }
    const fn needs_year(mut self) -> Self {
        self.year_required = true;
        self
    }
}

const HP: &str = "harry-potter";
const POK: &str = "pokemon";
const DIS: &str = "disney";

/// The films we are certain of, one film to a line.
#[rustfmt::skip]
static FILMS: &[FilmDef] = &[
    // ---- Harry Potter: all eight, with their place in the series ----
    FilmDef::placed(HP, 1, "Harry Potter and the Philosopher's Stone", 2001)
        .also(&["Harry Potter and the Sorcerer's Stone"]),
    FilmDef::placed(HP, 2, "Harry Potter and the Chamber of Secrets", 2002),
    FilmDef::placed(HP, 3, "Harry Potter and the Prisoner of Azkaban", 2004),
    FilmDef::placed(HP, 4, "Harry Potter and the Goblet of Fire", 2005),
    FilmDef::placed(HP, 5, "Harry Potter and the Order of the Phoenix", 2007),
    FilmDef::placed(HP, 6, "Harry Potter and the Half-Blood Prince", 2009),
    FilmDef::placed(HP, 7, "Harry Potter and the Deathly Hallows – Part 1", 2010)
        .also(&["Harry Potter and the Deathly Hallows: Part One"]),
    FilmDef::placed(HP, 8, "Harry Potter and the Deathly Hallows – Part 2", 2011)
        .also(&["Harry Potter and the Deathly Hallows: Part Two"]),
    // ---- Pokémon: the numbered films ----
    // The fourteenth came out twice, as Black and as White, so it has no place of its own here: a
    // disc of it joins the series without one rather than stand for the wrong film.
    FilmDef::placed(POK, 1, "Pokémon: The First Movie – Mewtwo Strikes Back", 1998)
        .also(&["Pokémon: The First Movie"])
        .words(&["the first movie"]),
    FilmDef::placed(POK, 2, "Pokémon: The Power of One", 1999),
    FilmDef::placed(POK, 3, "Pokémon: Spell of the Unown", 2000).words(&["unown"]),
    FilmDef::placed(POK, 4, "Pokémon: Celebi – Voice of the Forest", 2001).words(&["celebi"]),
    FilmDef::placed(POK, 5, "Pokémon Heroes", 2002),
    FilmDef::placed(POK, 6, "Pokémon: Jirachi – Wish Maker", 2003).words(&["jirachi"]),
    FilmDef::placed(POK, 7, "Pokémon: Destiny Deoxys", 2004).words(&["deoxys"]),
    FilmDef::placed(POK, 8, "Pokémon: Lucario and the Mystery of Mew", 2005).words(&["lucario"]),
    FilmDef::placed(POK, 9, "Pokémon Ranger and the Temple of the Sea", 2006)
        .words(&["ranger", "temple of the sea"]),
    FilmDef::placed(POK, 10, "Pokémon: The Rise of Darkrai", 2007).words(&["darkrai"]),
    FilmDef::placed(POK, 11, "Pokémon: Giratina and the Sky Warrior", 2008).words(&["giratina"]),
    FilmDef::placed(POK, 12, "Pokémon: Arceus – To a Conquering Spacetime", 2009).words(&["arceus"]),
    FilmDef::placed(POK, 13, "Pokémon: Zoroark – Master of Illusions", 2010).words(&["zoroark"]),
    FilmDef::placed(POK, 15, "Pokémon: Kyurem vs. the Sword of Justice", 2012).words(&["kyurem"]),
    FilmDef::placed(POK, 16, "Pokémon: Genesect and the Legend Awakened", 2013)
        .words(&["genesect"]),
    FilmDef::placed(POK, 17, "Pokémon: Diancie and the Cocoon of Destruction", 2014)
        .words(&["diancie"]),
    FilmDef::placed(POK, 18, "Pokémon: Hoopa and the Clash of Ages", 2015).words(&["hoopa"]),
    FilmDef::placed(POK, 19, "Pokémon: Volcanion and the Mechanical Marvel", 2016)
        .words(&["volcanion"]),
    FilmDef::placed(POK, 20, "Pokémon: I Choose You!", 2017),
    FilmDef::placed(POK, 21, "Pokémon: The Power of Us", 2018),
    FilmDef::placed(POK, 22, "Pokémon: Mewtwo Strikes Back – Evolution", 2019),
    FilmDef::placed(POK, 23, "Pokémon: Secrets of the Jungle", 2020),
    // ---- Disney: Walt Disney Animation Studios and Pixar, with no place of their own ----
    // `needs_year` stands on every name another film shares: the live-action remakes, and the ordinary
    // words a whole shelf of other films uses too.
    FilmDef::by_year(DIS, "Snow White and the Seven Dwarfs", 1937),
    FilmDef::by_year(DIS, "Pinocchio", 1940).needs_year(),
    FilmDef::by_year(DIS, "Fantasia", 1940).needs_year(),
    FilmDef::by_year(DIS, "Dumbo", 1941).needs_year(),
    FilmDef::by_year(DIS, "Bambi", 1942).needs_year(),
    FilmDef::by_year(DIS, "Cinderella", 1950).needs_year(),
    FilmDef::by_year(DIS, "Alice in Wonderland", 1951).needs_year(),
    FilmDef::by_year(DIS, "Peter Pan", 1953).needs_year(),
    FilmDef::by_year(DIS, "Lady and the Tramp", 1955).needs_year(),
    FilmDef::by_year(DIS, "Sleeping Beauty", 1959).needs_year(),
    FilmDef::by_year(DIS, "One Hundred and One Dalmatians", 1961)
        .also(&["101 Dalmatians"])
        .needs_year(),
    FilmDef::by_year(DIS, "The Sword in the Stone", 1963),
    FilmDef::by_year(DIS, "The Jungle Book", 1967).needs_year(),
    FilmDef::by_year(DIS, "The Aristocats", 1970),
    FilmDef::by_year(DIS, "Robin Hood", 1973).needs_year(),
    FilmDef::by_year(DIS, "The Many Adventures of Winnie the Pooh", 1977),
    FilmDef::by_year(DIS, "The Rescuers", 1977),
    FilmDef::by_year(DIS, "The Fox and the Hound", 1981),
    FilmDef::by_year(DIS, "The Black Cauldron", 1985),
    FilmDef::by_year(DIS, "The Great Mouse Detective", 1986),
    FilmDef::by_year(DIS, "Oliver & Company", 1988),
    FilmDef::by_year(DIS, "The Little Mermaid", 1989).needs_year(),
    FilmDef::by_year(DIS, "The Rescuers Down Under", 1990),
    FilmDef::by_year(DIS, "Beauty and the Beast", 1991).needs_year(),
    FilmDef::by_year(DIS, "Aladdin", 1992).needs_year(),
    FilmDef::by_year(DIS, "The Lion King", 1994),
    FilmDef::by_year(DIS, "Pocahontas", 1995).needs_year(),
    FilmDef::by_year(DIS, "Toy Story", 1995),
    FilmDef::by_year(DIS, "The Hunchback of Notre Dame", 1996),
    FilmDef::by_year(DIS, "Hercules", 1997).needs_year(),
    FilmDef::by_year(DIS, "A Bug's Life", 1998),
    FilmDef::by_year(DIS, "Mulan", 1998).needs_year(),
    FilmDef::by_year(DIS, "Toy Story 2", 1999),
    FilmDef::by_year(DIS, "Tarzan", 1999).needs_year(),
    FilmDef::by_year(DIS, "The Emperor's New Groove", 2000),
    FilmDef::by_year(DIS, "Monsters, Inc.", 2001),
    FilmDef::by_year(DIS, "Atlantis: The Lost Empire", 2001),
    FilmDef::by_year(DIS, "Lilo & Stitch", 2002).needs_year(),
    FilmDef::by_year(DIS, "Treasure Planet", 2002),
    FilmDef::by_year(DIS, "Finding Nemo", 2003),
    FilmDef::by_year(DIS, "Brother Bear", 2003),
    FilmDef::by_year(DIS, "The Incredibles", 2004),
    FilmDef::by_year(DIS, "Home on the Range", 2004),
    FilmDef::by_year(DIS, "Chicken Little", 2005),
    FilmDef::by_year(DIS, "Cars", 2006).needs_year(),
    FilmDef::by_year(DIS, "Ratatouille", 2007),
    FilmDef::by_year(DIS, "Meet the Robinsons", 2007),
    FilmDef::by_year(DIS, "WALL·E", 2008).also(&["Walle"]),
    FilmDef::by_year(DIS, "Bolt", 2008).needs_year(),
    FilmDef::by_year(DIS, "Up", 2009).needs_year(),
    FilmDef::by_year(DIS, "The Princess and the Frog", 2009),
    FilmDef::by_year(DIS, "Tangled", 2010).needs_year(),
    FilmDef::by_year(DIS, "Toy Story 3", 2010),
    FilmDef::by_year(DIS, "Cars 2", 2011),
    FilmDef::by_year(DIS, "Winnie the Pooh", 2011).needs_year(),
    FilmDef::by_year(DIS, "Brave", 2012).needs_year(),
    FilmDef::by_year(DIS, "Wreck-It Ralph", 2012),
    FilmDef::by_year(DIS, "Monsters University", 2013),
    FilmDef::by_year(DIS, "Frozen", 2013).needs_year(),
    FilmDef::by_year(DIS, "Big Hero 6", 2014),
    FilmDef::by_year(DIS, "Inside Out", 2015).needs_year(),
    FilmDef::by_year(DIS, "The Good Dinosaur", 2015),
    FilmDef::by_year(DIS, "Zootopia", 2016),
    FilmDef::by_year(DIS, "Finding Dory", 2016),
    FilmDef::by_year(DIS, "Moana", 2016).needs_year(),
    FilmDef::by_year(DIS, "Cars 3", 2017),
    FilmDef::by_year(DIS, "Coco", 2017).needs_year(),
    FilmDef::by_year(DIS, "Incredibles 2", 2018),
    FilmDef::by_year(DIS, "Ralph Breaks the Internet", 2018)
        .also(&["Ralph Breaks the Internet: Wreck-It Ralph 2"]),
    FilmDef::by_year(DIS, "Frozen II", 2019).also(&["Frozen 2"]),
    FilmDef::by_year(DIS, "Toy Story 4", 2019),
    FilmDef::by_year(DIS, "Onward", 2020).needs_year(),
    FilmDef::by_year(DIS, "Soul", 2020).needs_year(),
    FilmDef::by_year(DIS, "Raya and the Last Dragon", 2021),
    FilmDef::by_year(DIS, "Luca", 2021).needs_year(),
    FilmDef::by_year(DIS, "Encanto", 2021).needs_year(),
    FilmDef::by_year(DIS, "Turning Red", 2022),
    FilmDef::by_year(DIS, "Lightyear", 2022),
    FilmDef::by_year(DIS, "Strange World", 2022),
    FilmDef::by_year(DIS, "Elemental", 2023).needs_year(),
    FilmDef::by_year(DIS, "Wish", 2023).needs_year(),
    FilmDef::by_year(DIS, "Inside Out 2", 2024).needs_year(),
    FilmDef::by_year(DIS, "Moana 2", 2024).needs_year(),
    FilmDef::by_year(DIS, "Elio", 2025).needs_year(),
];

// ---- reading a name ---------------------------------------------------------------------------

/// The letters a name is compared by: without case, without accents, one space between the words. An
/// apostrophe disappears (`Philosopher's` is `Philosophers`), a `&` is the word `and`, and anything
/// else that is neither a letter nor a digit separates.
fn fold(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str(" and "),
            '\'' | '’' | '`' | '´' => {}
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'ß' | 'ẞ' => out.push_str("ss"),
            'þ' | 'Þ' => out.push_str("th"),
            'ð' | 'Ð' => out.push('d'),
            'ø' | 'Ø' => out.push('o'),
            'å' | 'Å' => out.push('a'),
            c if c.is_alphanumeric() => out.extend(c.to_lowercase().map(deaccent)),
            _ => out.push(' '),
        }
    }
    out.split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The letter an accented one stands for.
fn deaccent(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ª' => 'a',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => 'i',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'ç' | 'ć' | 'ĉ' | 'ċ' => 'c',
        'ñ' | 'ń' | 'ņ' => 'n',
        'ž' | 'ź' | 'ż' => 'z',
        'š' | 'ş' => 's',
        'ř' => 'r',
        'ł' | 'ľ' => 'l',
        'ğ' | 'ģ' => 'g',
        _ => c,
    }
}

/// A name part read: the plain name as it is written, the year it carries, and the folded words the
/// table is looked up with.
#[derive(Debug)]
struct Name {
    plain: String,
    year: Option<i32>,
    norm: String,
}

/// The four digits of a year, standing on their own: `Pokemon10` and `G4 59373` are not years.
fn is_year(word: &str) -> Option<i32> {
    let core = word.trim_matches(|c: char| !c.is_alphanumeric());
    let four_digits = core.len() == 4 && core.chars().all(|c| c.is_ascii_digit());
    let Ok(year) = core.parse::<i32>() else {
        return None;
    };
    (four_digits && (1900..=2099).contains(&year)).then_some(year)
}

/// The name part without its year and without a disc label: a film's name is what is left of the file
/// name once the edition, the year and a `Disc 2` are gone.
fn read_name(part: &str) -> Name {
    let mut words: Vec<&str> = part.split_whitespace().collect();
    let mut year = None;
    if let Some(i) = words.iter().rposition(|w| is_year(w).is_some()) {
        year = is_year(words[i]);
        words.remove(i);
    }
    loop {
        let n = words.len();
        if n < 2 {
            break;
        }
        let label = fold(words[n - 2]);
        let last = words[n - 1].trim_matches(|c: char| !c.is_ascii_digit());
        if !matches!(label.as_str(), "disc" | "cd" | "dvd" | "disk")
            || last.is_empty()
            || !last.chars().all(|c| c.is_ascii_digit())
        {
            break;
        }
        words.truncate(n - 2);
    }
    // What a cut leaves standing at the end of the name is not part of it: `Film - Disc 2` is `Film`.
    let kept = join(&words);
    let plain = kept
        .trim_end_matches(['-', '–', '—', ',', '(', '['])
        .trim()
        .to_string();
    let norm = fold(&plain);
    Name { plain, norm, year }
}

fn join(words: &[&str]) -> String {
    words.join(" ")
}

/// What a name says about the series: the number glued to the series word or standing after it, and
/// the words left over. A word that is only like the series word (`pokemonish`) says nothing.
fn series_said(norm: &str, word: &str) -> Option<(Option<u32>, String)> {
    let mut it = norm.split(' ');
    let first = it.next()?;
    if !first.starts_with(word) {
        return None;
    }
    let glued = &first[word.len()..];
    if !glued.is_empty() {
        if !glued.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        return Some((glued.parse().ok(), it.collect::<Vec<_>>().join(" ")));
    }
    let next = it.next();
    let mut rest: Vec<&str> = it.collect();
    let number = match next {
        // `Pokemon 6 Jirachi`: the number says which film it is, the words after it say the same.
        Some(w) if !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()) => w.parse().ok(),
        Some(w) => {
            rest.insert(0, w);
            None
        }
        None => None,
    };
    Some((number, rest.join(" ")))
}

/// Where the table puts a name: the film it is, or only the series it belongs to.
#[derive(Default)]
struct Found {
    film: Option<&'static FilmDef>,
    series: Option<&'static SeriesDef>,
}

fn found(name: &Name) -> Found {
    if let Some(d) = whole(&name.norm, name.year) {
        return Found {
            film: Some(d),
            series: series_of(d.series),
        };
    }
    for s in SERIES.iter().filter(|s| !s.loose.is_empty()) {
        let Some(word) = s.loose.first() else {
            continue;
        };
        let Some((number, rest)) = series_said(&name.norm, word) else {
            continue;
        };
        // The films of a numbered series say their number: `Pokemon6 Jirachi` is the sixth.
        if let Some(n) = number {
            if let Some(d) = index().numbers.get(&(s.id, n)) {
                return Found {
                    film: Some(d),
                    series: Some(s),
                };
            }
        }
        // Otherwise the words after the series name decide, and only they do: `Pokemon Darkrai`.
        if let Some(d) = index()
            .words
            .get(&without_numbers(rest.trim()))
            .filter(|d| !d.series.is_empty())
        {
            return Found {
                film: Some(d),
                series: Some(s),
            };
        }
        // What is not known stays unknown: the series, with no place in it.
        return Found {
            film: None,
            series: Some(s),
        };
    }
    Found::default()
}

fn series_of(id: &str) -> Option<&'static SeriesDef> {
    SERIES.iter().find(|s| s.id == id)
}

/// A whole title of the table. The ordinary-word names only answer to their year.
fn whole(norm: &str, year: Option<i32>) -> Option<&'static FilmDef> {
    let d = index().full.get(norm)?;
    if d.series.is_empty() || (d.year_required && year != d.year) {
        return None;
    }
    Some(d)
}

// ---- the index of the table -------------------------------------------------------------------

struct Index {
    /// A whole title, as the table writes it or as one of its aliases.
    full: HashMap<String, &'static FilmDef>,
    /// The words after a series name, for the numbered series.
    words: HashMap<String, &'static FilmDef>,
    /// A series and a place in it.
    numbers: HashMap<(&'static str, u32), &'static FilmDef>,
}

static INDEX: OnceLock<Index> = OnceLock::new();

fn index() -> &'static Index {
    INDEX.get_or_init(Index::build)
}

impl Index {
    fn build() -> Self {
        let mut ix = Index {
            full: HashMap::new(),
            words: HashMap::new(),
            numbers: HashMap::new(),
        };
        for f in FILMS {
            for title in std::iter::once(f.name).chain(f.aliases.iter().copied()) {
                let full = fold(title);
                put(&mut ix.full, &full, f);
                // The words of the name carry it too, with the number it repeats left out:
                // `Pokemon Celebi`, `Pokemon 4 Celebi` and `Pokemon Celebi 4` are the fourth film.
                for w in series_of(f.series).map(|s| s.loose).unwrap_or(&[]) {
                    let Some(rest) = full.strip_prefix(&format!("{w} ")) else {
                        continue;
                    };
                    put(&mut ix.words, &without_numbers(rest), f);
                }
            }
            for w in f.words {
                put(&mut ix.words, w, f);
            }
            if let Some(o) = f.order {
                ix.numbers.insert((f.series, o), f);
            }
        }
        ix
    }
}

/// One title, one film: a name two films share decides nothing. A title that ends with a year is
/// found from a name that does not carry one.
fn put(map: &mut HashMap<String, &'static FilmDef>, title: &str, f: &'static FilmDef) {
    let key = fold(title);
    for k in [key.clone(), without_year(&key)] {
        if k.is_empty() {
            continue;
        }
        match map.get(k.as_str()) {
            Some(d) if std::ptr::eq(*d, f) => {}
            Some(_) => {
                map.insert(k, &AMBIGUOUS);
            }
            None => {
                map.insert(k, f);
            }
        }
    }
}

fn without_year(folded: &str) -> String {
    let words: Vec<&str> = folded.split(' ').collect();
    match words.last() {
        Some(last) if is_year(last).is_some() => join(&words[..words.len() - 1]),
        _ => folded.to_string(),
    }
}

/// The words without a number standing on its own: a numbered series writes its place into its name,
/// and saying it once is enough to know which film is meant.
fn without_numbers(folded: &str) -> String {
    folded
        .split(' ')
        .filter(|w| w.is_empty() || !w.chars().all(|c| c.is_ascii_digit()))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- the answer -------------------------------------------------------------------------------

/// A title read as a name and an edition.
struct Half {
    name: Name,
    edition: Option<String>,
}

/// The `film` object of a stored title, with the owner's corrections applied.
pub fn resolve(title: &str, ov: Option<&Overlay>) -> FilmOut {
    let halves = halves(title);
    // A title that carries a dash of its own is read from the first one when the last says no film.
    let half = halves
        .iter()
        .find(|h| {
            ov.is_some_and(|o| o.film(&h.name, title).is_some()) || found(&h.name).film.is_some()
        })
        .unwrap_or(&halves[0]);
    let name = &half.name;
    let Found { film, series } = found(name);
    let o = ov.and_then(|o| o.film(name, title));
    // The file wins over the table: what it says is used, and what it leaves out comes from the table,
    // then from the name itself.
    let table_series = film.map(|f| f.series).or_else(|| series.map(|s| s.id));
    let (sid, order) = match (o.and_then(|o| o.series.as_deref()), o.and_then(|o| o.order)) {
        (Some(s), Some(order)) => (Some(s), Some(order)),
        (Some(s), None) => {
            // A place in the series survives only while the film stays in the same series.
            let order = if table_series == Some(s) {
                film.and_then(|f| f.order)
            } else {
                None
            };
            (Some(s), order)
        }
        (None, Some(order)) => (table_series, Some(order)),
        (None, None) => (table_series, film.and_then(|f| f.order)),
    };
    let plain = o
        .and_then(|o| o.name.clone())
        .or_else(|| film.map(|f| f.name.to_string()))
        .unwrap_or_else(|| name.plain.clone());
    let year = o
        .and_then(|o| o.year)
        .or_else(|| film.and_then(|f| f.year))
        .or(name.year);
    let series = sid.map(|id| SeriesOut {
        id: id.to_string(),
        name: series_name(id, ov),
        order,
    });
    let key = match (sid, order) {
        (Some(id), Some(order)) => format!("{id}-{order}"),
        _ => match year {
            Some(y) => format!("{}-{y}", slug(&plain)),
            None => slug(&plain),
        },
    };
    FilmOut {
        key,
        name: plain,
        year,
        edition: half.edition.clone(),
        series,
    }
}

/// The `film` object of an item in a film album: an episode when `episode` carries an episode
/// number, otherwise a film. The owner's corrections (`ov`) win over both.
pub fn resolve_item(
    title: &str,
    episode: Option<&crate::episodes::SeriesInfo>,
    ov: Option<&Overlay>,
) -> FilmOut {
    if let Some(ep) = episode {
        if let Some(ep_num) = ep.episode {
            return resolve_episode(title, ep, ep_num, ov);
        }
    }
    resolve(title, ov)
}

/// The series id of a show: its slug, disambiguated if it would collide with a built-in film series
/// so an episode never joins Harry Potter, Pokémon or Disney by its show name.
fn show_id(show: &str) -> String {
    let s = slug(show);
    if series_of(&s).is_some() {
        format!("{s}-show")
    } else {
        s
    }
}

/// Splits an episode title into its base part and optional edition, the same way a film splits on
/// ` - ` / ` – ` / ` — `, except dashes before the episode marker (`Test Show - S01E02`) belong to
/// the episode name, not to an edition.
fn episode_split(title: &str) -> (&str, Option<String>) {
    let title = title.trim();
    let after = crate::episodes::marker_end(title).unwrap_or(0);
    let tail = &title[after..];
    let last_cut = [" - ", " – ", " — "]
        .iter()
        .filter_map(|p| tail.rfind(p).map(|i| (after + i, p.len())))
        .max_by_key(|&(i, _)| i);
    if let Some((i, len)) = last_cut {
        let head = title[..i].trim();
        let edition = title[i + len..].trim();
        if !head.is_empty() && !edition.is_empty() {
            return (head, Some(edition.to_string()));
        }
    }
    (title, None)
}

/// An episode rendered as a `FilmOut`, so apps that only know films and series show a show as one
/// ordered row. Season 1 (and shows without a season) keeps orders 1, 2, 3 and `"Episode N"`;
/// season 2+ uses `season * 100 + ep` and `"Season S, episode N"`.
fn resolve_episode(
    title: &str,
    ep: &crate::episodes::SeriesInfo,
    ep_num: u32,
    ov: Option<&Overlay>,
) -> FilmOut {
    let (base, edition) = episode_split(title);
    let base_name = read_name(base);
    let o = ov.and_then(|o| o.film(&base_name, title));

    let season = ep.season.unwrap_or(1);
    let default_id = show_id(&ep.show);
    let (default_name, default_order) = if season >= 2 {
        (
            format!("Season {season}, episode {ep_num}"),
            season * 100 + ep_num,
        )
    } else {
        (format!("Episode {ep_num}"), ep_num)
    };

    let (sid, order, series_changed) = match (
        o.and_then(|o| o.series.as_deref()),
        o.and_then(|o| o.order),
    ) {
        (Some(s), Some(order)) => (s.to_string(), Some(order), true),
        (Some(s), None) => {
            let same = s == default_id;
            let order = if same { Some(default_order) } else { None };
            (s.to_string(), order, !same)
        }
        (None, Some(order)) => (default_id.clone(), Some(order), true),
        (None, None) => (default_id.clone(), Some(default_order), false),
    };

    let name = o.and_then(|o| o.name.clone()).unwrap_or(default_name);
    let year = o.and_then(|o| o.year);
    let sname = ov
        .and_then(|o| o.series_name(&sid))
        .or_else(|| series_of(&sid).map(|s| s.name.to_string()))
        .unwrap_or_else(|| {
            if sid == default_id {
                ep.show.clone()
            } else {
                sid.clone()
            }
        });
    let key = if !series_changed {
        format!("{sid}-s{season:02}e{ep_num:02}")
    } else {
        match order {
            Some(ord) => format!("{sid}-{ord}"),
            None => match year {
                Some(y) => format!("{}-{y}", slug(&name)),
                None => slug(&name),
            },
        }
    };
    FilmOut {
        key,
        name,
        year,
        edition,
        series: Some(SeriesOut {
            id: sid,
            name: sname,
            order,
        }),
    }
}

/// The name and the edition a file name holds. The edition is what stands after the dash the owner's
/// names use (`<Title> (<Year>) - <edition>`); when the half before the last dash says no film, the
/// name is read from the first dash, and then from no dash at all, so `Jirachi – Wish Maker` is
/// still one film.
fn halves(title: &str) -> Vec<Half> {
    let title = title.trim();
    let mut cuts: Vec<(usize, usize)> = [" - ", " – ", " — "]
        .iter()
        .flat_map(|p| title.match_indices(p).map(move |(i, _)| (i, p.len())))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut out: Vec<Half> = Vec::new();
    for (i, len) in [cuts.last().copied(), cuts.first().copied()]
        .into_iter()
        .flatten()
    {
        let head = title[..i].trim();
        let edition = title[i + len..].trim();
        if head.is_empty() || edition.is_empty() {
            continue;
        }
        let h = Half {
            name: read_name(head),
            edition: Some(edition.to_string()),
        };
        if !out.iter().any(|o| o.name.norm == h.name.norm) {
            out.push(h);
        }
    }
    // And the whole title: a name whose dash belongs to the film (`Jirachi – Wish Maker (2003)`) is
    // still read as one name when the dash splits it in two.
    let whole = Half {
        name: read_name(title),
        edition: None,
    };
    if !out.iter().any(|o| o.name.norm == whole.name.norm) {
        out.push(whole);
    }
    out
}

/// The key of a film with no place in a series: its plain name, and its year when one is known.
fn slug(name: &str) -> String {
    let s = fold(name).replace(' ', "-");
    if s.is_empty() {
        "film".into()
    } else {
        s
    }
}

fn series_name(id: &str, ov: Option<&Overlay>) -> String {
    ov.and_then(|o| o.series_name(id))
        .or_else(|| series_of(id).map(|s| s.name.to_string()))
        .unwrap_or_else(|| id.to_string())
}

// ---- the owner's file -------------------------------------------------------------------------

/// One `[[film]]` of the file: `match` is the name it stands for, the rest what is true of it.
#[derive(Clone, Debug, Deserialize)]
pub struct FilmToml {
    #[serde(rename = "match")]
    match_: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    series: Option<String>,
    #[serde(default)]
    order: Option<u32>,
}

/// One `[[series]]` of the file: a series the table does not have.
#[derive(Clone, Debug, Deserialize)]
pub struct SeriesToml {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct FileToml {
    #[serde(default)]
    film: Vec<FilmToml>,
    #[serde(default)]
    series: Vec<SeriesToml>,
}

/// The owner's corrections: what the file said the last time it was read.
#[derive(Debug)]
pub struct Overlay {
    films: Vec<FilmToml>,
    /// Where each `[[film]]` answers: the folded name it matches, and the folded whole title.
    keys: HashMap<String, usize>,
    series: Vec<SeriesToml>,
}

impl Overlay {
    fn parse(text: &str) -> Result<Self, String> {
        let f: FileToml = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut keys = HashMap::new();
        for (i, film) in f.film.iter().enumerate() {
            for k in [read_name(&film.match_).norm, fold(&film.match_)] {
                if !k.is_empty() {
                    keys.insert(k, i);
                }
            }
        }
        Ok(Self {
            films: f.film,
            keys,
            series: f.series,
        })
    }

    fn film(&self, name: &Name, title: &str) -> Option<&FilmToml> {
        let i = self
            .keys
            .get(&name.norm)
            .or_else(|| self.keys.get(&fold(title)))?;
        self.films.get(*i)
    }

    fn series_name(&self, id: &str) -> Option<String> {
        self.series
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
    }
}

/// What a file last said: the moment it said it. A change is read again, and warned about once.
struct Cached {
    stamp: Stamp,
    overlay: Option<Arc<Overlay>>,
}

type Stamp = Option<(std::time::SystemTime, u64)>;

fn stamp_of(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

static OVERLAYS: OnceLock<Mutex<HashMap<PathBuf, Cached>>> = OnceLock::new();

/// The corrections of one file, read again when it changes and never before. A file that cannot be
/// read, or that is not TOML, is logged once for every change and answers with nothing: the table
/// alone decides then, exactly as before the file was there.
pub fn overlay_at(path: &Path) -> Option<Arc<Overlay>> {
    let cache = OVERLAYS.get_or_init(|| Mutex::new(HashMap::new()));
    let stamp = stamp_of(path);
    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(c) = guard.get(path) {
        if c.stamp == stamp {
            return c.overlay.clone();
        }
        if stamp.is_none() {
            // The file is gone: as if it was never named.
            guard.remove(path);
            return None;
        }
    }
    let read = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot be read: {e}"))
        .and_then(|t| Overlay::parse(&t).map_err(|e| format!("is not the file's TOML: {e}")));
    let overlay = match read {
        Ok(o) => Some(Arc::new(o)),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "series file: the table alone decides");
            None
        }
    };
    guard.insert(
        path.to_path_buf(),
        Cached {
            stamp,
            overlay: overlay.clone(),
        },
    );
    overlay
}

/// The corrections of the library's configuration, when it names a file.
pub fn overlay_of(cfg: &Config) -> Option<Arc<Overlay>> {
    cfg.series_file.as_deref().and_then(overlay_at)
}

// ---- the series of the library ----------------------------------------------------------------

/// The series there are, in the order of the answers: the table's first, then the file's new ones.
pub fn series_ids(ov: Option<&Overlay>) -> Vec<String> {
    let mut ids: Vec<String> = SERIES.iter().map(|s| s.id.to_string()).collect();
    if let Some(o) = ov {
        for s in &o.series {
            if !ids.contains(&s.id) {
                ids.push(s.id.clone());
            }
        }
    }
    ids
}

fn has_column(c: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut st = c.prepare(&format!(
        "SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"
    ))?;
    st.exists([col])
}

/// `GET /v1/media/series`: the series of the films and shows in the catalog — film series first in
/// the order of the table (and owner's file), then shows sorted by name — with how many different
/// films/episodes and how many files each holds. A series with no item is left out, and the counts
/// use the same reading the items themselves answer with.
pub fn counts(
    c: &Connection,
    films: &[String],
    ov: Option<&Overlay>,
) -> rusqlite::Result<Vec<Value>> {
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    let cond =
        db::scope_condition(Some("films"), films, &mut args).expect("films always has a condition");
    let album_subquery = format!(
        "(SELECT a.title FROM album_items ai JOIN albums a ON a.id = ai.album_id \
          WHERE ai.item_id = i.id AND {} ORDER BY a.system_key IS NOT NULL, ai.added_at LIMIT 1)",
        db::not_share_album("a")
    );
    let full_schema = has_column(c, "items", "origin_folder")?;
    let sql = if full_schema {
        format!(
            "SELECT i.title, i.kind, i.source, i.origin_name, i.origin_folder, i.origin_root, {album_subquery} \
             FROM items i \
             WHERE i.trashed_at IS NULL AND i.hidden = 0 AND i.archived = 0 AND {} AND {cond}",
            db::NOT_HIDDEN_FOLDER_SQL
        )
    } else {
        format!(
            "SELECT i.title, i.kind, i.source, NULL, NULL, NULL, {album_subquery} \
             FROM items i WHERE i.trashed_at IS NULL AND {cond}"
        )
    };
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut items: HashMap<String, usize> = HashMap::new();
    let mut keys: HashMap<String, HashSet<String>> = HashMap::new();
    let mut names: HashMap<String, String> = HashMap::new();
    for row in rows {
        let (title, kind, source, origin_name, origin_folder, origin_root, album) = row?;
        let cols = crate::gallery::OriginCols {
            name: origin_name,
            folder: origin_folder,
            root: origin_root,
        };
        let origin = crate::gallery::origin_of(&cols, &title, &source, None);
        let ep = (kind == "video")
            .then(|| {
                crate::episodes::parse_series_info(
                    album.as_deref(),
                    origin.folder.as_deref(),
                    &title,
                    origin.filename.as_deref(),
                )
            })
            .flatten();
        let film = resolve_item(&title, ep.as_ref(), ov);
        let Some(s) = film.series else { continue };
        *items.entry(s.id.clone()).or_default() += 1;
        keys.entry(s.id.clone()).or_default().insert(film.key);
        names.entry(s.id).or_insert(s.name);
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for id in series_ids(ov) {
        let count_films = keys.get(&id).map(|k| k.len()).unwrap_or(0);
        if count_films > 0 {
            let name = ov
                .and_then(|o| o.series_name(&id))
                .or_else(|| series_of(&id).map(|s| s.name.to_string()))
                .or_else(|| names.get(&id).cloned())
                .unwrap_or_else(|| id.clone());
            out.push(json!({ "id": id, "name": name, "films": count_films, "items": items[&id] }));
            seen.insert(id);
        }
    }
    let mut shows: Vec<(String, String, usize, usize)> = keys
        .into_iter()
        .filter(|(id, k)| !seen.contains(id) && !k.is_empty())
        .map(|(id, k)| {
            let name = names.remove(&id).unwrap_or_else(|| series_name(&id, ov));
            let count_items = items[&id];
            (id, name, k.len(), count_items)
        })
        .collect();
    shows.sort_by(|a, b| {
        fold(&a.1)
            .cmp(&fold(&b.1))
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    for (id, name, count_films, count_items) in shows {
        out.push(json!({ "id": id, "name": name, "films": count_films, "items": count_items }));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole `film` object, as an answer says it.
    fn out(title: &str) -> Value {
        serde_json::to_value(film(title)).expect("a film object is JSON")
    }

    fn place(id: &str, name: &str, order: Option<u32>) -> Value {
        json!({ "id": id, "name": name, "order": order })
    }

    /// The names the owner gave, each with the object his app will read.
    #[test]
    fn the_names_of_the_film_shelf_answer_their_whole_object() {
        assert_eq!(
            out("Harry Potter and the Chamber of Secrets (2002) - Dansk dub + Dansk subs"),
            json!({
                "key": "harry-potter-2",
                "name": "Harry Potter and the Chamber of Secrets",
                "year": 2002,
                "edition": "Dansk dub + Dansk subs",
                "series": place("harry-potter", "Harry Potter", Some(2)),
            }),
            "the contract's own example"
        );
        assert_eq!(
            out("Harry Potter and the Prisoner of Azkaban - Dansk dub + Dansk subs"),
            json!({
                "key": "harry-potter-3",
                "name": "Harry Potter and the Prisoner of Azkaban",
                "year": 2004,
                "edition": "Dansk dub + Dansk subs",
                "series": place("harry-potter", "Harry Potter", Some(3)),
            }),
            "no year written: the name alone says which of the eight it is"
        );
        assert_eq!(
            out("Pokemon10 Darkrai 2007 - Dansk dub (AC3)"),
            json!({
                "key": "pokemon-10",
                "name": "Pokémon: The Rise of Darkrai",
                "year": 2007,
                "edition": "Dansk dub (AC3)",
                "series": place("pokemon", "Pokémon", Some(10)),
            })
        );
        assert_eq!(
            out("Pokemon10 Darkrai 2007 - Dansk dub + Whisper dansk subs"),
            json!({
                "key": "pokemon-10",
                "name": "Pokémon: The Rise of Darkrai",
                "year": 2007,
                "edition": "Dansk dub + Whisper dansk subs",
                "series": place("pokemon", "Pokémon", Some(10)),
            }),
            "the same film again, in another edition"
        );
        assert_eq!(
            out("Pokemon6 Jirachi - Dansk dub (AC3)"),
            json!({
                "key": "pokemon-6",
                "name": "Pokémon: Jirachi – Wish Maker",
                "year": 2003,
                "edition": "Dansk dub (AC3)",
                "series": place("pokemon", "Pokémon", Some(6)),
            })
        );
        assert_eq!(
            out(
                "Pokemon Jirachi Wish Maker (2003) - Dansk, Norsk, Svenska, Suomi dub + Dansk subs"
            ),
            json!({
                "key": "pokemon-6",
                "name": "Pokémon: Jirachi – Wish Maker",
                "year": 2003,
                "edition": "Dansk, Norsk, Svenska, Suomi dub + Dansk subs",
                "series": place("pokemon", "Pokémon", Some(6)),
            })
        );
        assert_eq!(
            out("POKEMON dvd - Dansk dub + Whisper dansk subs"),
            json!({
                "key": "pokemon-dvd",
                "name": "POKEMON dvd",
                "year": Value::Null,
                "edition": "Dansk dub + Whisper dansk subs",
                "series": place("pokemon", "Pokémon", None),
            }),
            "a Pokémon that cannot be placed joins the series with no place and keeps its own key"
        );
        assert_eq!(
            out("POKEMON-vol - Dansk dub (AC3)"),
            json!({
                "key": "pokemon-vol",
                "name": "POKEMON-vol",
                "year": Value::Null,
                "edition": "Dansk dub (AC3)",
                "series": place("pokemon", "Pokémon", None),
            })
        );
        assert_eq!(
            out("Up (2009) - Dansk dub + Dansk subs"),
            json!({
                "key": "up-2009",
                "name": "Up",
                "year": 2009,
                "edition": "Dansk dub + Dansk subs",
                "series": place("disney", "Disney", None),
            }),
            "Disney has no places, so the apps sort its films by year"
        );
        assert_eq!(
            out("The Sword in the Stone (1963) - Dansk dub"),
            json!({
                "key": "the-sword-in-the-stone-1963",
                "name": "The Sword in the Stone",
                "year": 1963,
                "edition": "Dansk dub",
                "series": place("disney", "Disney", None),
            })
        );
        assert_eq!(
            out("Monster House (2006) - Dansk dub + Dansk subs"),
            json!({
                "key": "monster-house-2006",
                "name": "Monster House",
                "year": 2006,
                "edition": "Dansk dub + Dansk subs",
                "series": Value::Null,
            }),
            "none of the three series"
        );
        assert_eq!(
            out("G4 59373 - Dansk dub"),
            json!({
                "key": "g4-59373",
                "name": "G4 59373",
                "year": Value::Null,
                "edition": "Dansk dub",
                "series": Value::Null,
            }),
            "a name that says nothing keeps itself"
        );
    }

    #[test]
    fn one_film_wears_several_names_and_still_has_one_key() {
        for t in [
            "Pokemon6 Jirachi - Dansk dub (AC3)",
            "Pokemon Jirachi Wish Maker (2003) - Dansk, Norsk, Svenska, Suomi dub + Dansk subs",
            "Pokemon Jirachi - Wish Maker - Dansk dub",
            "Pokémon: Jirachi – Wish Maker (2003) - Dansk dub",
            "POKEMON 6 JIRACHI",
        ] {
            assert_eq!(film(t).key, "pokemon-6", "{t} is the sixth Pokémon film");
        }
        for t in [
            "Pokemon10 Darkrai 2007 - Dansk dub (AC3)",
            "Pokemon10 Darkrai 2007 - Dansk dub + Whisper dansk subs",
            "Pokemon Darkrai - Dansk dub",
            "Pokemon The Rise of Darkrai (2007) - Dansk dub",
        ] {
            assert_eq!(film(t).key, "pokemon-10", "{t} is the tenth");
        }
        for t in [
            "Harry Potter and the Chamber of Secrets (2002) - Dansk dub + Dansk subs",
            "harry potter and the chamber of secrets (2002) - dansk dub",
            "Harry Potter and the Chamber of Secrets (2002) - Dansk dub",
            "Harry Potter and the Chamber of Secrets (2002) - Disc 2 - Dansk dub",
        ] {
            assert_eq!(film(t).key, "harry-potter-2", "{t} is the second");
        }
        assert_ne!(
            film("POKEMON dvd").key,
            film("POKEMON-vol").key,
            "two names that say nothing else are two films"
        );
    }

    #[test]
    fn a_name_that_is_only_like_a_film_is_no_film_at_all() {
        for t in [
            "Upgrade (2018) - Dansk dub",
            "Up (1984) - Dansk dub",
            "Harry Potter documentary - Dansk dub",
            "Cinderella (2021) - Dansk dub",
            "Pokemonish - Dansk dub",
            "A Room with a View (1985) - Dansk dub",
        ] {
            assert_eq!(film(t).series, None, "{t} belongs to no series");
        }
        assert_eq!(
            film("Up (1984)").key,
            "up-1984",
            "an ordinary word needs its year to be right"
        );
        assert_eq!(film("Upgrade (2018)").key, "upgrade-2018");
        let dubbed = film("Cinderella (1950) - Dansk dub");
        assert_eq!(dubbed.key, ["cinderella", "1950"].join("-"));
        assert_eq!(
            film("Cinderella (1950)").series.map(|s| s.id).as_deref(),
            Some("disney")
        );
        assert_eq!(
            film("Harry Potter documentary").key,
            "harry-potter-documentary"
        );
    }

    #[test]
    fn letters_are_compared_without_case_and_without_accents() {
        assert_eq!(fold("Ærlig talt – Pokémon"), "aerlig talt pokemon");
        assert_eq!(
            fold("Snow White & the Seven Dwarfs"),
            "snow white and the seven dwarfs"
        );
        assert_eq!(
            film("POKEMON JIRACHI WISH MAKER (2003) - DANSK DUB").key,
            "pokemon-6"
        );
        assert_eq!(
            film("pokemon: the rise of darkrai (2007)").key,
            "pokemon-10"
        );
        assert_eq!(
            film("SWORD IN THE STONE, THE (1963)").series,
            None,
            "a scrambled name is not the film"
        );
        assert_eq!(
            film("The Sword in the Stone (1963)").series.map(|s| s.id),
            Some("disney".into())
        );
    }

    #[test]
    fn the_table_holds_the_eight_harry_potter_films_and_the_numbered_pokemon() {
        let years = [2001, 2002, 2004, 2005, 2007, 2009, 2010, 2011];
        for (i, y) in years.iter().enumerate() {
            let order = i as u32 + 1;
            let d = index()
                .numbers
                .get(&("harry-potter", order))
                .expect("all eight are in");
            assert_eq!(d.year, Some(*y), "number {order} came out in {y}");
        }
        assert!(
            !index().numbers.contains_key(&("pokemon", 14)),
            "the fourteenth came out twice"
        );
        assert!(
            index()
                .numbers
                .keys()
                .filter(|(s, _)| s == &"pokemon")
                .count()
                >= 22
        );
        assert!(FILMS
            .iter()
            .all(|f| !f.name.is_empty() && !f.series.is_empty()));
        assert_eq!(
            film("Harry Potter and the Sorcerer's Stone (2001) - Dansk dub").key,
            "harry-potter-1"
        );
        assert_eq!(
            film("Harry Potter and the Deathly Hallows: Part Two (2011)").key,
            "harry-potter-8"
        );
        assert_eq!(
            film("Harry Potter and the Deathly Hallows - Part 1 (2010) - Dansk dub").key,
            "harry-potter-7"
        );
        assert_eq!(film("Toy Story (1995) - Dansk dub").key, "toy-story-1995");
        assert_eq!(
            film("Monsters, Inc. (2001) - Dansk dub").key,
            "monsters-inc-2001"
        );
        assert_eq!(film("WALL-E (2008) - Dansk dub").key, "wall-e-2008");
    }

    #[test]
    fn the_edition_is_what_the_file_name_says_it_is() {
        assert_eq!(
            film("Up (2009)").edition,
            None,
            "a name with no dash has no edition to tell"
        );
        assert_eq!(
            film("Up (2009) - ").edition,
            None,
            "a dash with nothing after it says nothing"
        );
        assert_eq!(
            film("Harry Potter and the Chamber of Secrets (2002) – Dansk dub")
                .edition
                .as_deref(),
            Some("Dansk dub"),
            "an en dash splits a name from its edition too"
        );
        assert_eq!(
            film("POKEMON dvd - Dansk dub").name,
            "POKEMON dvd",
            "the disc label is part of the name"
        );
        assert_eq!(
            film("Monster House (2006) - Disc 2 - Dansk dub").name,
            "Monster House"
        );
    }

    /// The owner's file, written as he writes it, read again when he changes it.
    #[test]
    fn the_owners_file_wins_and_a_broken_one_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("series.toml");
        let cfg = Config {
            series_file: Some(path.clone()),
            ..Config::for_dirs(dir.path().join("data"), dir.path().join("store"))
        };
        // Nothing named: the table alone decides.
        assert!(overlay_of(&cfg).is_none());
        assert_eq!(
            film_of(&cfg, "G4 59373 - Dansk dub"),
            film("G4 59373 - Dansk dub")
        );

        std::fs::write(
            &path,
            "[[series]]\nid = \"monster\"\nname = \"Monster House\"\n\n\
             [[film]]\nmatch = \"G4 59373\"\nname = \"Monster House\"\nyear = 2006\nseries = \"monster\"\n",
        )
        .unwrap();
        assert!(overlay_of(&cfg).is_some(), "a file that is there is used");
        assert_eq!(
            serde_json::to_value(film_of(&cfg, "G4 59373 - Dansk dub")).unwrap(),
            json!({
                "key": "monster-house-2006",
                "name": "Monster House",
                "year": 2006,
                "edition": "Dansk dub",
                "series": place("monster", "Monster House", None),
            }),
            "what nobody could know from the name is true because he wrote it"
        );

        std::fs::write(
            &path,
            "[[film]]\nmatch = \"Up\"\nseries = \"pixar\"\norder = 5\n",
        )
        .unwrap();
        let f = film_of(&cfg, "Up (2009) - Dansk dub + Dansk subs");
        assert_eq!(
            f.key, "pixar-5",
            "the file's series and place win over the table's"
        );
        assert_eq!(f.name, "Up", "what it leaves out comes from the table");
        assert_eq!(f.year, Some(2009));
        assert_eq!(
            f.series.map(|s| (s.id, s.order)),
            Some(("pixar".to_string(), Some(5)))
        );
        // Read again: the same title is on the shelf, but the file no longer names it.
        assert_eq!(
            film_of(&cfg, "G4 59373 - Dansk dub"),
            film("G4 59373 - Dansk dub")
        );

        std::fs::write(&path, "[[film]]\nmatch = \"Up\"\nyear = \"not a year\"\n").unwrap();
        assert!(
            overlay_of(&cfg).is_none(),
            "a file that is not TOML decides nothing"
        );
        for t in [
            "Up (2009) - Dansk dub + Dansk subs",
            "G4 59373 - Dansk dub",
            "Pokemon6 Jirachi - Dansk dub (AC3)",
        ] {
            assert_eq!(
                film_of(&cfg, t),
                film(t),
                "the table alone decides, as if the file were not there"
            );
        }

        std::fs::remove_file(&path).unwrap();
        assert!(
            overlay_of(&cfg).is_none(),
            "a file that went away is a file that was never named"
        );
        assert_eq!(
            film_of(&cfg, "Up (2009) - Dansk dub"),
            film("Up (2009) - Dansk dub")
        );
    }

    #[test]
    fn the_series_are_answered_in_the_order_of_the_table() {
        let table = series_ids(None);
        let ids: Vec<&str> = table.iter().map(String::as_str).collect();
        assert_eq!(ids, ["pokemon", "harry-potter", "disney"]);
        let o = Overlay::parse("[[series]]\nid = \"monster\"\nname = \"Monster House\"\n").unwrap();
        let mine = series_ids(Some(&o));
        let ids: Vec<&str> = mine.iter().map(String::as_str).collect();
        assert_eq!(
            ids,
            ["pokemon", "harry-potter", "disney", "monster"],
            "a new series comes last"
        );
        assert_eq!(series_name("monster", Some(&o)), "Monster House");
        assert_eq!(
            series_name("disney", Some(&o)),
            "Disney",
            "the table's own names stand"
        );
        assert_eq!(
            series_name("gone", None),
            "gone",
            "a series nobody named is called by its id"
        );
    }

    #[test]
    fn the_counts_are_the_films_and_the_files_a_series_holds() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (id TEXT PRIMARY KEY, title TEXT, kind TEXT, source TEXT, device TEXT, trashed_at TEXT);
             CREATE TABLE albums (id TEXT PRIMARY KEY, title TEXT, system_key TEXT);
             CREATE TABLE album_items (album_id TEXT, item_id TEXT, added_at TEXT);
             INSERT INTO albums (id, title) VALUES ('f', 'Film'), ('d', 'Nextcloud');
             INSERT INTO items (id, title, kind, source) VALUES
                 ('1', 'Pokemon6 Jirachi - Dansk dub (AC3)', 'video', 'folder'),
                 ('2', 'Pokemon Jirachi Wish Maker (2003) - Dansk subs', 'video', 'folder'),
                 ('3', 'Pokemon10 Darkrai 2007 - Dansk dub', 'video', 'folder'),
                 ('4', 'POKEMON dvd - Dansk dub', 'video', 'folder'),
                 ('5', 'Monster House (2006) - Dansk dub', 'video', 'folder'),
                 ('6', 'Up (2009) - Dansk dub', 'video', 'folder'),
                 ('7', 'Toy Story (1995) - Dansk dub', 'video', 'folder'),
                 ('8', 'Harry Potter documentary - Dansk dub', 'video', 'folder'),
                 ('9', 'Pokemon10 Darkrai 2007 - Dansk dub', 'video', 'folder'),
                 ('10', 'Up (2009) - Dansk dub', 'video', 'folder');
             INSERT INTO album_items SELECT 'f', id, '2026-01-01' FROM items WHERE id NOT IN ('8', '10');
             INSERT INTO album_items VALUES ('d', '8', '2026-01-01'), ('d', '10', '2026-01-01');
             UPDATE items SET trashed_at = '2026-01-02' WHERE id = '9';",
        )
        .unwrap();
        let films = ["Film".to_string()];
        assert_eq!(
            json!(counts(&c, &films, None).unwrap()),
            json!([
                { "id": "pokemon", "name": "Pokémon", "films": 3, "items": 4 },
                { "id": "disney", "name": "Disney", "films": 2, "items": 2 },
            ]),
            "in the order of the table, a film counted once, a trashed file and a Drive file left out"
        );
        // The same shelf with the owner's corrections: a series the table does not have.
        let o = Overlay::parse(
            "[[series]]\nid = \"monster\"\nname = \"Monster House\"\n\n[[film]]\nmatch = \"Monster House (2006)\"\nseries = \"monster\"\n",
        )
        .unwrap();
        assert_eq!(
            json!(counts(&c, &films, Some(&o)).unwrap()),
            json!([
                { "id": "pokemon", "name": "Pokémon", "films": 3, "items": 4 },
                { "id": "disney", "name": "Disney", "films": 2, "items": 2 },
                { "id": "monster", "name": "Monster House", "films": 1, "items": 1 },
            ])
        );
    }

    #[test]
    fn episodes_answer_their_film_object_and_never_join_film_series() {
        let parse = |album: &str, folder: Option<&str>, title: &str, filename: &str| {
            let ep = crate::episodes::parse_series_info(
                Some(album),
                folder,
                title,
                Some(filename),
            );
            serde_json::to_value(resolve_item(title, ep.as_ref(), None)).unwrap()
        };

        // Season 1: Episode N, order N.
        assert_eq!(
            parse(
                "TV Series",
                Some("Test Show/Season 01"),
                "Test Show - S01E02",
                "Test Show - S01E02.mkv",
            ),
            json!({
                "key": "test-show-s01e02",
                "name": "Episode 2",
                "year": Value::Null,
                "edition": Value::Null,
                "series": place("test-show", "Test Show", Some(2)),
            })
        );

        // Season 2+: "Season S, episode N", order S*100 + N.
        assert_eq!(
            parse(
                "TV Series",
                Some("Test Show/Season 02"),
                "Test Show - S02E03",
                "Test Show - S02E03.mkv",
            ),
            json!({
                "key": "test-show-s02e03",
                "name": "Season 2, episode 3",
                "year": Value::Null,
                "edition": Value::Null,
                "series": place("test-show", "Test Show", Some(203)),
            })
        );

        // Show without season folders defaults to season 1.
        assert_eq!(
            parse(
                "Anime",
                Some("Flat Show"),
                "Flat Show - Ep 04",
                "Flat Show - Ep 04.mkv",
            ),
            json!({
                "key": "flat-show-s01e04",
                "name": "Episode 4",
                "year": Value::Null,
                "edition": Value::Null,
                "series": place("flat-show", "Flat Show", Some(4)),
            })
        );

        // Two files of one episode share one key and carry their editions.
        let dub = parse(
            "TV Series",
            Some("Test Show/Season 01"),
            "Test Show - S01E02 - Dansk dub",
            "Test Show - S01E02 - Dansk dub.mkv",
        );
        let orig = parse(
            "TV Series",
            Some("Test Show/Season 01"),
            "Test Show - S01E02 - English",
            "Test Show - S01E02 - English.mkv",
        );
        assert_eq!(dub["key"], "test-show-s01e02");
        assert_eq!(orig["key"], "test-show-s01e02");
        assert_eq!(dub["edition"], "Dansk dub");
        assert_eq!(orig["edition"], "English");

        // A film in a subfolder (no episode number) never becomes an episode.
        assert_eq!(
            parse(
                "Film",
                Some("Harry Potter"),
                "Harry Potter and the Chamber of Secrets (2002) - Dansk dub",
                "Harry Potter and the Chamber of Secrets (2002) - Dansk dub.mkv",
            ),
            json!({
                "key": "harry-potter-2",
                "name": "Harry Potter and the Chamber of Secrets",
                "year": 2002,
                "edition": "Dansk dub",
                "series": place("harry-potter", "Harry Potter", Some(2)),
            })
        );

        // An episode never joins Harry Potter, Pokémon or Disney by its name.
        for (album, folder, title, filename, forbidden) in [
            (
                "Anime",
                Some("Pokémon/Season 01"),
                "Pokémon - S01E06",
                "Pokémon - S01E06.mkv",
                "pokemon",
            ),
            (
                "Anime",
                Some("Pokemon Horizons/Season 01"),
                "Pokemon Horizons - 06 (1080p)",
                "Pokemon Horizons - 06 (1080p).mkv",
                "pokemon",
            ),
            (
                "TV Series",
                Some("Harry Potter/Season 01"),
                "Harry Potter - S01E01",
                "Harry Potter - S01E01.mkv",
                "harry-potter",
            ),
            (
                "TV Series",
                Some("Disney/Season 01"),
                "Disney - S01E01",
                "Disney - S01E01.mkv",
                "disney",
            ),
            (
                "TV Series",
                Some("Up/Season 01"),
                "Up - S01E01",
                "Up - S01E01.mkv",
                "disney",
            ),
        ] {
            let got = parse(album, folder, title, filename);
            assert_ne!(
                got["series"]["id"].as_str(),
                Some(forbidden),
                "{title} must never join {forbidden}: {got}"
            );
        }

        // The owner's file wins over an episode's parsed show and name.
        let ov = Overlay::parse(
            "[[series]]\nid = \"test-show\"\nname = \"Owner Show\"\n\n\
             [[film]]\nmatch = \"Test Show - S01E02\"\nname = \"Custom Pilot\"\n",
        )
        .unwrap();
        let ep = crate::episodes::parse_series_info(
            Some("TV Series"),
            Some("Test Show/Season 01"),
            "Test Show - S01E02 - Dansk dub",
            Some("Test Show - S01E02 - Dansk dub.mkv"),
        );
        assert_eq!(
            serde_json::to_value(resolve_item(
                "Test Show - S01E02 - Dansk dub",
                ep.as_ref(),
                Some(&ov),
            ))
            .unwrap(),
            json!({
                "key": "test-show-s01e02",
                "name": "Custom Pilot",
                "year": Value::Null,
                "edition": "Dansk dub",
                "series": place("test-show", "Owner Show", Some(2)),
            })
        );
    }
}
