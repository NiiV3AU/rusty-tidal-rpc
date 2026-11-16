use serde::Deserialize;

use crate::model::Track;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchResult {
    #[serde(default)]
    pub(crate) track_name: String,
    #[serde(default)]
    pub(crate) artist_name: String,
    #[serde(default)]
    pub(crate) collection_name: String,
    pub(crate) artwork_url100: Option<String>,
}

pub(crate) fn clean_title(title: &str) -> String {
    let mut clean = title.to_string();
    while let Some(start) = clean.find('(') {
        if let Some(end) = clean[start..].find(')') {
            clean.replace_range(start..=(start + end), " ");
        } else {
            break;
        }
    }
    while let Some(start) = clean.find('[') {
        if let Some(end) = clean[start..].find(']') {
            clean.replace_range(start..=(start + end), " ");
        } else {
            break;
        }
    }
    if let Some((base, _)) = clean.split_once(" - ")
        && !base.trim().is_empty()
    {
        clean = base.to_string();
    }
    let collapsed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if !collapsed.is_empty() {
        return collapsed;
    }

    let stripped_brackets: String = title
        .chars()
        .map(|ch| {
            if matches!(ch, '(' | ')' | '[' | ']') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let fallback = stripped_brackets
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if fallback.is_empty() {
        title.trim().to_string()
    } else {
        fallback
    }
}

pub(crate) fn primary_artist(artist: &str) -> String {
    const SEPARATORS: [&str; 10] = [
        ",", " & ", "&", " feat. ", " feat ", " ft. ", " ft ", " / ", " + ", " with ",
    ];
    let mut first = artist.trim();
    for sep in SEPARATORS {
        let lower = first.to_ascii_lowercase();
        if let Some(idx) = lower.find(sep) {
            let candidate = first[..idx].trim();
            if !candidate.is_empty() {
                first = candidate;
            }
        }
    }
    first.to_string()
}

pub(crate) fn normalize(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

pub(crate) fn artist_compatible(
    track_artist: &str,
    track_title: &str,
    cand_artist: &str,
    cand_title: &str,
) -> bool {
    let track_tokens = extract_artist_tokens(track_artist, track_title);
    let cand_tokens = extract_artist_tokens(cand_artist, cand_title);
    if track_tokens.is_empty() || cand_tokens.is_empty() {
        return false;
    }
    track_tokens.iter().any(|token| cand_tokens.contains(token))
}

pub(crate) fn extract_artist_tokens(artist: &str, title: &str) -> Vec<String> {
    let mut raw_parts = vec![artist.to_string()];
    let separators = [
        ",", "&", " feat. ", " feat ", " ft. ", " ft ", "/", " x ", " + ", " with ", " vs ",
        " vs. ",
    ];
    for sep in separators {
        raw_parts = raw_parts
            .into_iter()
            .flat_map(|p| {
                p.split(sep)
                    .map(str::trim)
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    for (idx, ch) in title.match_indices(['(', '[']) {
        let sub = &title[idx + ch.len()..];
        let sub_lower = sub.to_ascii_lowercase();
        for feat_marker in ["feat.", "feat ", "ft.", "ft ", "with "] {
            if let Some(pos) = sub_lower.find(feat_marker) {
                let before_marker = &sub[..pos];
                if before_marker.contains(')') || before_marker.contains(']') {
                    continue;
                }
                let after = &sub[pos + feat_marker.len()..];
                let end = after.find(&[')', ']'][..]).unwrap_or(after.len());
                let feat_part = &after[..end];
                for p in feat_part.split(&[',', '&', '/'][..]) {
                    raw_parts.push(p.trim().to_string());
                }
            }
        }
    }
    raw_parts
        .into_iter()
        .map(|p| normalize(&p))
        .filter(|p| !p.is_empty())
        .collect()
}

pub(crate) fn album_compatible(track_album: &str, candidate_album: &str) -> bool {
    let norm_track = normalize(track_album);
    let norm_cand = normalize(candidate_album);
    if norm_track.is_empty() || norm_cand.is_empty() {
        return false;
    }
    if norm_track == norm_cand {
        return true;
    }

    let base_cand = candidate_album
        .split(&['(', '[', '-'][..])
        .next()
        .unwrap_or(candidate_album);
    if normalize(base_cand) == norm_track {
        return true;
    }

    let base_track = track_album
        .split(&['(', '[', '-'][..])
        .next()
        .unwrap_or(track_album);
    normalize(base_track) == norm_cand
}

pub(crate) fn score_candidate(
    track: &Track,
    cand_title: &str,
    cand_artist: &str,
    cand_album: &str,
) -> u8 {
    let mut score = 0;

    let norm_track_title = normalize(&track.title);
    let norm_cand_title = normalize(cand_title);
    let clean_track_title = normalize(&clean_title(&track.title));
    let clean_cand_title = normalize(&clean_title(cand_title));

    if norm_track_title == norm_cand_title
        || (!clean_track_title.is_empty() && clean_track_title == clean_cand_title)
    {
        score += 6;
    } else if clean_track_title.len() >= 4
        && clean_cand_title.len() >= 4
        && (norm_cand_title.starts_with(&clean_track_title)
            || norm_track_title.starts_with(&clean_cand_title))
    {
        score += 5;
    }

    if artist_compatible(&track.artist, &track.title, cand_artist, cand_title) {
        score += 4;
    }
    if album_compatible(&track.album, cand_album) {
        score += 3;
    }
    score
}

pub(crate) fn match_score(track: &Track, candidate: &SearchResult) -> u8 {
    score_candidate(
        track,
        &candidate.track_name,
        &candidate.artist_name,
        &candidate.collection_name,
    )
}

pub(crate) fn high_resolution(url: &str) -> String {
    url.replace("/100x100bb.", "/600x600bb.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PlaybackState;

    fn track() -> Track {
        Track {
            title: "Get Lucky".into(),
            artist: "Daft Punk".into(),
            album: "Random Access Memories".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 1,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        }
    }

    #[test]
    fn accepts_featured_artist_and_exact_album() {
        let candidate = SearchResult {
            track_name: "Get Lucky".into(),
            artist_name: "Daft Punk, Pharrell Williams & Nile Rodgers".into(),
            collection_name: "Random Access Memories".into(),
            artwork_url100: None,
        };
        assert_eq!(match_score(&track(), &candidate), 13);
    }

    #[test]
    fn rejects_unrelated_song() {
        let candidate = SearchResult {
            track_name: "Around the World".into(),
            artist_name: "Daft Punk".into(),
            collection_name: "Homework".into(),
            artwork_url100: None,
        };
        assert!(match_score(&track(), &candidate) < 8);
    }

    #[test]
    fn short_artist_names_do_not_match_unrelated_substrings() {
        let track_a = Track {
            title: "Song".into(),
            artist: "A".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 1,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };
        let candidate_daft = SearchResult {
            track_name: "Song".into(),
            artist_name: "Daft Punk".into(),
            collection_name: "Album".into(),
            artwork_url100: None,
        };
        assert!(!artist_compatible(
            &track_a.artist,
            &track_a.title,
            &candidate_daft.artist_name,
            &candidate_daft.track_name,
        ));
        assert!(match_score(&track_a, &candidate_daft) < 10);
    }

    #[test]
    fn matches_song_with_featured_artists_in_title_and_artist() {
        let track = Track {
            title: "Sorry Not Sorry (feat. Veeze)".into(),
            artist: "Lil Yachty".into(),
            album: "Sorry Not Sorry - Single".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 1,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };
        let candidate = SearchResult {
            track_name: "Sorry Not Sorry".into(),
            artist_name: "Lil Yachty & Veeze".into(),
            collection_name: "Sorry Not Sorry - Single".into(),
            artwork_url100: Some("http://example.com/cover.jpg".into()),
        };
        assert!(match_score(&track, &candidate) >= 8);
    }

    #[test]
    fn clean_title_strips_brackets_and_suffixes() {
        assert_eq!(
            clean_title("Sorry Not Sorry (feat. Veeze)"),
            "Sorry Not Sorry"
        );
        assert_eq!(
            clean_title("Track Name [Deluxe Edition] - Remastered 2021"),
            "Track Name"
        );
    }

    #[test]
    fn album_with_deluxe_bracket_matches_clean_album() {
        assert!(album_compatible(
            "Random Access Memories",
            "Random Access Memories (10th Anniversary Edition)"
        ));
    }

    #[test]
    fn matches_overseas_lucki_on_deezer_and_tidal() {
        let track = Track {
            title: "overseas".into(),
            artist: "LUCKI".into(),
            album: "Last Laugh [archive tape]".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 120_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };

        let score_dz = score_candidate(&track, "overseas", "Lucki", "Last Laugh [archive tape]");
        assert!(score_dz >= 8, "Deezer score was {score_dz}");

        let score_td = score_candidate(&track, "overseas", "LUCKI", "Last Laugh [archive tape]");
        assert!(score_td >= 8, "Tidal score was {score_td}");
    }

    #[test]
    fn matches_gangster_and_efendi_with_collaborators() {
        let track = Track {
            title: "gangster & efendi".into(),
            artist: "CANEY030, Pashanim & Selim61".into(),
            album: "gangster & efendi".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 163_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };

        let score = score_candidate(
            &track,
            "gangster & efendi",
            "CANEY030, Pashanim, Selim61",
            "gangster & efendi",
        );
        assert!(score >= 8, "Score was {score}");
    }

    #[test]
    fn matches_suv_freestyle_karamel19() {
        let track = Track {
            title: "SUV Freestyle".into(),
            artist: "Karamel19".into(),
            album: "SUV Freestyle".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 125_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };

        let score = score_candidate(&track, "SUV Freestyle", "Karamel19", "SUV Freestyle");
        assert!(score >= 8, "Score was {score}");
    }

    #[test]
    fn extract_artist_tokens_handles_unicode_uppercase_without_panicking() {
        let tokens = extract_artist_tokens("Main Artist", "Song (İSTANBUL Remix feat. Veeze)");
        assert!(tokens.contains(&"veeze".to_string()));
        assert!(tokens.contains(&"mainartist".to_string()));

        let tokens_eszett = extract_artist_tokens("Main Artist", "Song [GROẞ Remix feat. Veeze]");
        assert!(tokens_eszett.contains(&"veeze".to_string()));
    }

    #[test]
    fn extract_artist_tokens_iterates_all_brackets() {
        let tokens = extract_artist_tokens(
            "Artist",
            "Song (Deluxe Edition) [feat. Veeze] (feat. Lil Baby)",
        );
        assert!(tokens.contains(&"veeze".to_string()));
        assert!(tokens.contains(&"lilbaby".to_string()));
    }

    #[test]
    fn short_title_does_not_match_intro_prefix() {
        let track = Track {
            title: "i".into(),
            artist: "Kendrick Lamar".into(),
            album: "To Pimp a Butterfly".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 230_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };
        let score = score_candidate(&track, "Intro", "Kendrick Lamar", "To Pimp a Butterfly");
        assert!(
            score < 8,
            "Score was {score}, expected < 8 to avoid false match"
        );
    }

    #[test]
    fn clean_title_preserves_bracket_only_titles() {
        assert_eq!(clean_title("[sic]"), "sic");
        assert_eq!(clean_title("(Intro)"), "Intro");
    }

    #[test]
    fn primary_artist_preserves_band_names_with_slash() {
        assert_eq!(primary_artist("AC/DC"), "AC/DC");
        assert_eq!(primary_artist("Artist A / Artist B"), "Artist A");
    }
}
