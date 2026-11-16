fn strip_feat_prefix(s: &str) -> &str {
    const PREFIXES: [&str; 5] = ["feat. ", "feat ", "ft. ", "ft ", "with "];
    for prefix in PREFIXES {
        if s.get(..prefix.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
        {
            return s[prefix.len()..].trim_start();
        }
    }
    s
}

pub(crate) fn resolve_display_artist(
    artist: &str,
    album_artist: &str,
    subtitle: &str,
    title: &str,
) -> String {
    let mut resolved = artist.trim().to_string();

    let norm_album_artist = album_artist.trim().to_lowercase();
    let is_generic = norm_album_artist == "various artists"
        || norm_album_artist == "various"
        || norm_album_artist == "soundtrack"
        || norm_album_artist.is_empty();

    if !is_generic
        && !resolved.is_empty()
        && album_artist
            .to_lowercase()
            .contains(&resolved.to_lowercase())
        && count_artist_separators(album_artist) > count_artist_separators(&resolved)
    {
        resolved = album_artist.trim().to_string();
    }

    let sub = subtitle.trim();
    if !sub.is_empty() && !resolved.to_lowercase().contains(&sub.to_lowercase()) {
        let sub_clean = strip_feat_prefix(sub);
        if !sub_clean.is_empty() && !resolved.to_lowercase().contains(&sub_clean.to_lowercase()) {
            resolved = format!("{resolved} feat. {sub_clean}");
        }
    }

    if let Some(featured) = extract_featured_from_title(title)
        && !resolved.to_lowercase().contains(&featured.to_lowercase())
    {
        resolved = format!("{resolved} feat. {featured}");
    }

    if resolved.is_empty() {
        album_artist.trim().to_string()
    } else {
        resolved
    }
}

pub(crate) fn count_artist_separators(s: &str) -> usize {
    s.chars()
        .filter(|c| *c == ',' || *c == '&' || *c == '/')
        .count()
}

pub(crate) fn extract_featured_from_title(title: &str) -> Option<String> {
    const MARKERS: [&str; 5] = ["feat. ", "feat ", "ft. ", "ft ", "with "];

    for (start, ch) in title.char_indices() {
        if ch == '(' || ch == '[' {
            let sub = &title[start + ch.len_utf8()..];
            let sub_lower = sub.to_ascii_lowercase();
            for marker in MARKERS {
                if let Some(pos) = sub_lower.find(marker) {
                    let before_marker = &sub[..pos];
                    if before_marker.contains(')') || before_marker.contains(']') {
                        continue;
                    }
                    let after = &sub[pos + marker.len()..];
                    let end = after.find(&[')', ']'][..]).unwrap_or(after.len());
                    let feat = after[..end].trim();
                    if !feat.is_empty() {
                        return Some(feat.to_string());
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_artist_resolved_from_album_artist_when_more_complete() {
        let artist = "Lil Yachty";
        let album_artist = "Lil Yachty, Veeze, Babyface Ray";
        let resolved = resolve_display_artist(artist, album_artist, "", "Sorry Not Sorry");
        assert_eq!(resolved, "Lil Yachty, Veeze, Babyface Ray");
    }

    #[test]
    fn multi_artist_resolved_from_title_when_featured() {
        let artist = "Lil Yachty";
        let album_artist = "Lil Yachty";
        let resolved = resolve_display_artist(
            artist,
            album_artist,
            "",
            "Sorry Not Sorry (feat. Veeze & Babyface Ray)",
        );
        assert_eq!(resolved, "Lil Yachty feat. Veeze & Babyface Ray");
    }

    #[test]
    fn multi_artist_resolved_from_subtitle() {
        let artist = "Artist 1";
        let album_artist = "Artist 1";
        let resolved =
            resolve_display_artist(artist, album_artist, "feat. Artist 2, Artist 3", "Song");
        assert_eq!(resolved, "Artist 1 feat. Artist 2, Artist 3");
    }

    #[test]
    fn generic_compilation_album_artist_ignored() {
        let artist = "Daft Punk";
        let album_artist = "Various Artists";
        let resolved = resolve_display_artist(artist, album_artist, "", "Get Lucky");
        assert_eq!(resolved, "Daft Punk");
    }

    #[test]
    fn multi_artist_resolved_from_subtitle_case_insensitive() {
        let artist = "Artist 1";
        let album_artist = "Artist 1";
        let resolved = resolve_display_artist(artist, album_artist, "Feat. Artist 2", "Song");
        assert_eq!(resolved, "Artist 1 feat. Artist 2");
    }

    #[test]
    fn extract_featured_with_turkish_and_german_unicode() {
        assert_eq!(
            extract_featured_from_title("Song (İSTANBUL Remix feat. Pashanim)"),
            Some("Pashanim".to_string())
        );
        assert_eq!(
            extract_featured_from_title("Track (GROẞSTADT [feat. Artist])"),
            Some("Artist".to_string())
        );
    }

    #[test]
    fn extract_featured_with_multiple_brackets() {
        assert_eq!(
            extract_featured_from_title("Song (Live) (feat. Veeze)"),
            Some("Veeze".to_string())
        );
        assert_eq!(
            extract_featured_from_title("Song (Remastered) (feat. Artist)"),
            Some("Artist".to_string())
        );
    }

    #[test]
    fn resolve_display_artist_does_not_overwrite_unrelated_guest_artist() {
        let resolved =
            resolve_display_artist("Guest Artist", "Tyler, The Creator", "", "Album Track");
        assert_eq!(resolved, "Guest Artist");
    }
}
