//! One canonical reading of a TV series / anime file, shared by every client (Vesta TV, Web, iOS).
//!
//! The Films folders ("TV Series", "Anime") hold episodes the way the owner keeps them: a show
//! folder, an optional season subfolder, and a file named by the group that released it
//! (`[SubsPlease] Kaiji - 06 (1080p).mkv`) or the scene convention
//! (`Breaking Bad - S01E01 - Pilot.mkv`). [`parse_series_info`] reads that back into a
//! [`SeriesInfo`] so the whole library agrees on what show, season and episode an item is, without
//! each front end re-guessing it. A plain film, whose name carries no episode, yields `None`.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// What an item is, when it is one episode of a show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesInfo {
    pub show: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    pub folder: String,
}

/// A single folder name that says which season it holds, or `Specials` (season 0).
fn season_of_segment(seg: &str) -> Option<u32> {
    static WORD: OnceLock<Regex> = OnceLock::new();
    static SHORT: OnceLock<Regex> = OnceLock::new();
    static SPECIALS: OnceLock<Regex> = OnceLock::new();
    let s = seg.trim();
    if SPECIALS
        .get_or_init(|| Regex::new(r"(?i)^specials?$").unwrap())
        .is_match(s)
    {
        return Some(0);
    }
    let word = WORD.get_or_init(|| {
        Regex::new(r"(?i)^(season|sæson|säsong|stagione|staffel|serie)\.?\s*(\d{1,2})$").unwrap()
    });
    if let Some(c) = word.captures(s) {
        return c[2].parse().ok();
    }
    let short = SHORT.get_or_init(|| Regex::new(r"(?i)^s\.?\s*(\d{1,2})$").unwrap());
    short.captures(s).and_then(|c| c[1].parse().ok())
}

/// The season a folder path names, preferring a subfolder below the show over the show segment
/// itself (so `Kaiji/Season 1` is season 1, `Specials` on its own is season 0).
fn detect_season_in_folder(folder: &str) -> Option<u32> {
    let mut fallback = None;
    for (i, seg) in folder.split('/').enumerate() {
        if let Some(n) = season_of_segment(seg) {
            if i > 0 {
                return Some(n);
            }
            fallback = Some(n);
        }
    }
    fallback
}

/// An episode marker found in a name: the number it gives, the season it implies, the text that
/// follows (a possible episode title) and the text before it (a possible show name).
struct Marker {
    season: Option<u32>,
    episode: u32,
    /// Byte offset right after the episode number in the matched string.
    number_end: usize,
    /// The name up to the marker, for a show when there is no folder.
    prefix: String,
    /// The name after the marker, for an episode title.
    rest: String,
}

/// Whether a bare number is a release tag rather than an episode: a film's year, or a resolution
/// or codec (`1080p`, `2160p`, `x264`, `10bit`).
fn not_an_episode(n: u32) -> bool {
    (1900..=2099).contains(&n) || matches!(n, 480 | 576 | 720 | 1080 | 1440 | 2160 | 4320)
}

/// Finds the first episode marker in `s`, trying the conventions most specific first.
fn parse_marker(s: &str) -> Option<Marker> {
    static SE: OnceLock<Regex> = OnceLock::new();
    static NXN: OnceLock<Regex> = OnceLock::new();
    static EPI: OnceLock<Regex> = OnceLock::new();
    static DASH: OnceLock<Regex> = OnceLock::new();

    // S01E02, S01 E02, S1-E2: the season rides along.
    let se = SE.get_or_init(|| Regex::new(r"(?i)\bS(\d{1,2})[ ._-]?E(\d{1,4})").unwrap());
    if let Some(m) = se.captures(s) {
        let whole = m.get(0).unwrap();
        let episode: u32 = m[2].parse().ok()?;
        if !not_an_episode(episode) {
            return Some(Marker {
                season: m[1].parse().ok(),
                episode,
                number_end: m.get(2).unwrap().end(),
                prefix: s[..whole.start()].to_string(),
                rest: s[whole.end()..].to_string(),
            });
        }
    }

    // 1x02: season x episode, both bounded so a codec like `x264` (no leading digit) is skipped.
    let nxn = NXN.get_or_init(|| Regex::new(r"(?i)\b(\d{1,2})x(\d{1,4})\b").unwrap());
    if let Some(m) = nxn.captures(s) {
        let whole = m.get(0).unwrap();
        let episode: u32 = m[2].parse().ok()?;
        if !not_an_episode(episode) {
            return Some(Marker {
                season: m[1].parse().ok(),
                episode,
                number_end: m.get(2).unwrap().end(),
                prefix: s[..whole.start()].to_string(),
                rest: s[whole.end()..].to_string(),
            });
        }
    }

    // Episode 4, Ep. 4, E4: the season comes from the folder.
    let epi = EPI.get_or_init(|| Regex::new(r"(?i)\b(?:Episode|Ep\.?|E)\s*(\d{1,4})\b").unwrap());
    if let Some(m) = epi.captures(s) {
        let whole = m.get(0).unwrap();
        let episode: u32 = m[1].parse().ok()?;
        if !not_an_episode(episode) {
            return Some(Marker {
                season: None,
                episode,
                number_end: m.get(1).unwrap().end(),
                prefix: s[..whole.start()].to_string(),
                rest: s[whole.end()..].to_string(),
            });
        }
    }

    // Anime fansub: ` - 06` before a space, a bracket, `v2` or the end.
    let dash = DASH.get_or_init(|| Regex::new(r"(?i) - (\d{1,4})(?:\s|\[|\(|$|v\d)").unwrap());
    dash.captures(s).and_then(|m| {
        let whole = m.get(0).unwrap();
        let episode: u32 = m[1].parse().ok()?;
        (!not_an_episode(episode)).then(|| Marker {
            season: None,
            episode,
            number_end: m.get(1).unwrap().end(),
            prefix: s[..whole.start()].to_string(),
            rest: s[whole.end()..].to_string(),
        })
    })
}

/// Byte offset right after the episode marker in `s`, for splitting an episode's edition without
/// mistaking the dash before the episode marker (`Test Show - S01E02`) for an edition.
pub(crate) fn marker_end(s: &str) -> Option<usize> {
    parse_marker(s).map(|m| m.number_end)
}

/// A show name from a bare title/filename: drop release groups (`[SubsPlease]`, `(2006)`) and any
/// trailing edition junk so what is left is the name.
fn clean_show(s: &str) -> String {
    static BRACKETS: OnceLock<Regex> = OnceLock::new();
    let b = BRACKETS.get_or_init(|| Regex::new(r"[\[(][^\])]*[\])]").unwrap());
    let without = b.replace_all(s, " ");
    let mut out: Vec<&str> = without
        .split_whitespace()
        .filter(|w| {
            let low = w.to_ascii_lowercase();
            let is_res = low.strip_suffix('p').is_some_and(|n| {
                (3..=4).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit())
            });
            let is_codec =
                low == "x264" || low == "x265" || low == "h264" || low == "h265" || low == "hevc";
            let is_bit = low
                .strip_suffix("bit")
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
            !is_res && !is_codec && !is_bit
        })
        .collect();
    // Drop trailing separators and connectors that hung off the name.
    while let Some(last) = out.last_mut() {
        let t = last.trim_matches(|c: char| "-_.".contains(c) || c.is_whitespace());
        if t.is_empty() || matches!(t.to_ascii_lowercase().as_str(), "-" | "+") {
            out.pop();
        } else {
            break;
        }
    }
    out.join(" ").trim().to_string()
}

/// The episode title: the text after the marker, cleaned of brackets, codecs and separators. A
/// leftover that is only a number (another release tag) is not a title.
fn clean_episode_title(rest: &str) -> Option<String> {
    let mut s = rest.trim_start_matches([' ', '-', '.', ':', '_']).to_string();
    static TAGS: OnceLock<Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| {
        Regex::new(
            r"[\[(][^\])]*[\])]|(?i)\b(\d{3,4}p|x26[45]|hevc|h\.?264|10\s?bit|multi|dual)\b",
        )
        .unwrap()
    });
    s = tags.replace_all(&s, " ").to_string();
    s = s.trim_matches([' ', '-', '.', ':', '_']).to_string();
    let is_number = !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    (!s.is_empty() && !is_number).then_some(s)
}

/// Reads a file back into a [`SeriesInfo`], or `None` when it is a plain film.
///
/// - `album`: the item's first album title (the Films category, e.g. "TV Series", "Anime").
/// - `origin_folder`: the folder under the import root, e.g. "Breaking Bad/Season 1".
/// - `title`: the item's title (usually the file stem).
/// - `filename`: the original file name, when known.
pub fn parse_series_info(
    album: Option<&str>,
    origin_folder: Option<&str>,
    title: &str,
    filename: Option<&str>,
) -> Option<SeriesInfo> {
    let folder = origin_folder.map(str::trim).filter(|f| !f.is_empty());
    let stem = filename
        .map(|f| f.rsplit_once('/').map_or(f, |(_, n)| n))
        .map(|n| n.rsplit_once('.').map_or(n, |(s, _)| s))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| title.to_string());
    // Scene names separate words with dots ("The.Office.S02E03"); expand them so the show and the
    // episode title read back with spaces. A stem already using spaces is unchanged.
    let stem = stem.replace('.', " ");

    let marker = parse_marker(&stem).or_else(|| {
        if stem != title {
            parse_marker(title)
        } else {
            None
        }
    });

    let album_is_series = album
        .map(|a| a.eq_ignore_ascii_case("TV Series") || a.eq_ignore_ascii_case("Anime"))
        .unwrap_or(false);

    // Emit only under a folder, or in a series/anime album where an episode marker was found.
    if folder.is_none() && !(album_is_series && marker.is_some()) {
        return None;
    }

    let season = folder
        .and_then(detect_season_in_folder)
        .or_else(|| marker.as_ref().and_then(|m| m.season));

    let show = match folder {
        Some(f) => clean_show(f.split('/').next().unwrap_or(f)),
        None => String::new(),
    };
    let show = if show.is_empty() {
        marker
            .as_ref()
            .map(|m| clean_show(&m.prefix))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| clean_show(title))
    } else {
        show
    };
    if show.is_empty() {
        return None;
    }

    let (episode, episode_title) = match &marker {
        Some(m) => (Some(m.episode), clean_episode_title(&m.rest)),
        None => (None, None),
    };
    let folder_out = folder.map(str::to_string).unwrap_or_else(|| show.clone());

    Some(SeriesInfo {
        show,
        season,
        episode,
        episode_title,
        folder: folder_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_tv_episode_with_folder() {
        let s = parse_series_info(
            Some("TV Series"),
            Some("Breaking Bad/Season 1"),
            "Breaking Bad - S01E01 - Pilot",
            Some("Breaking Bad - S01E01 - Pilot.mkv"),
        )
        .expect("episode");
        assert_eq!(s.show, "Breaking Bad");
        assert_eq!(s.season, Some(1));
        assert_eq!(s.episode, Some(1));
        assert_eq!(s.episode_title.as_deref(), Some("Pilot"));
        assert_eq!(s.folder, "Breaking Bad/Season 1");
    }

    #[test]
    fn anime_fansub_bracket_group_and_resolution() {
        let s = parse_series_info(
            Some("Anime"),
            Some("Kaiji/Season 1"),
            "[SubsPlease] Kaiji - 06 (1080p)",
            Some("[SubsPlease] Kaiji - 06 (1080p).mkv"),
        )
        .expect("episode");
        assert_eq!(s.show, "Kaiji");
        assert_eq!(s.season, Some(1));
        assert_eq!(s.episode, Some(6));
        assert_eq!(s.episode_title, None);
    }

    #[test]
    fn flat_anime_folder_ep_number() {
        let s = parse_series_info(
            Some("Anime"),
            Some("Kaiji"),
            "Kaiji - Ep 04",
            Some("Kaiji - Ep 04.mkv"),
        )
        .expect("episode");
        assert_eq!(s.show, "Kaiji");
        assert_eq!(s.season, None);
        assert_eq!(s.episode, Some(4));
        assert_eq!(s.folder, "Kaiji");
    }

    #[test]
    fn danish_season_word_folder() {
        let s = parse_series_info(
            Some("TV Series"),
            Some("Borgen/Sæson 2"),
            "Borgen S02E03",
            Some("Borgen S02E03.mkv"),
        )
        .expect("episode");
        assert_eq!(s.show, "Borgen");
        assert_eq!(s.season, Some(2));
        assert_eq!(s.episode, Some(3));
    }

    #[test]
    fn specials_folder_is_season_zero() {
        let s = parse_series_info(
            Some("Anime"),
            Some("Specials"),
            "OVA 01",
            Some("OVA 01.mkv"),
        )
        .expect("specials");
        assert_eq!(s.season, Some(0));
        assert_eq!(s.folder, "Specials");
    }

    #[test]
    fn short_season_folder_and_nxn() {
        let s = parse_series_info(
            Some("TV Series"),
            Some("Firefly/S01"),
            "Firefly 1x04",
            Some("Firefly.1x04.Shindig.mkv"),
        )
        .expect("episode");
        assert_eq!(s.show, "Firefly");
        assert_eq!(s.season, Some(1));
        assert_eq!(s.episode, Some(4));
    }

    #[test]
    fn no_folder_series_album_still_parses() {
        let s = parse_series_info(
            Some("TV Series"),
            None,
            "The Office S02E03 The Negotiation",
            Some("The.Office.S02E03.The.Negotiation.mkv"),
        )
        .expect("episode");
        assert_eq!(s.show, "The Office");
        assert_eq!(s.season, Some(2));
        assert_eq!(s.episode, Some(3));
        assert_eq!(s.episode_title.as_deref(), Some("The Negotiation"));
        assert_eq!(s.folder, "The Office");
    }

    #[test]
    fn plain_film_is_none() {
        assert_eq!(
            parse_series_info(
                Some("Film"),
                None,
                "Monster House (2006) - Dansk dub + Dansk subs",
                Some("Monster House (2006) - Dansk dub + Dansk subs.mkv"),
            ),
            None
        );
    }

    #[test]
    fn resolution_and_year_are_not_episodes() {
        // A release name that only carries resolution, codec and a year must yield no episode.
        let s = parse_series_info(
            Some("TV Series"),
            Some("Some Show/Season 1"),
            "Some Show 2006 1080p x264",
            Some("Some.Show.2006.1080p.x264.mkv"),
        )
        .expect("folder makes it a series, but with no episode");
        assert_eq!(s.episode, None);
        assert_eq!(s.season, Some(1));

        // Even a dash number that is a year is rejected.
        let s = parse_series_info(
            Some("Anime"),
            Some("Show"),
            "[grp] Show - 2006 (1080p)",
            Some("[grp] Show - 2006 (1080p).mkv"),
        )
        .expect("folder");
        assert_eq!(s.episode, None);
    }

    #[test]
    fn show_names_with_letter_p_and_bit_are_preserved() {
        let s = parse_series_info(
            Some("Anime"),
            Some("One Piece/Season 1"),
            "[SubsPlease] One Piece - 1071 (1080p)",
            Some("[SubsPlease] One Piece - 1071 (1080p).mkv"),
        )
        .expect("one piece");
        assert_eq!(s.show, "One Piece");
        assert_eq!(s.episode, Some(1071));

        let s2 = parse_series_info(
            Some("TV Series"),
            Some("The Sopranos/Season 1"),
            "The Sopranos S01E01",
            Some("The.Sopranos.S01E01.1080p.10bit.x265.mkv"),
        )
        .expect("sopranos");
        assert_eq!(s2.show, "The Sopranos");

        let s3 = parse_series_info(
            Some("Anime"),
            Some("Cowboy Bebop"),
            "Cowboy Bebop - 05 1080p 10bit x264",
            Some("Cowboy Bebop - 05 1080p 10bit x264.mkv"),
        )
        .expect("cowboy bebop");
        assert_eq!(s3.show, "Cowboy Bebop");
        assert_eq!(s3.episode, Some(5));
    }
}
