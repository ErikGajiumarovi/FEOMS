pub(crate) fn search_text(input: &str) -> String {
    icu_normalizer::ComposingNormalizer::new_nfc()
        .normalize(input)
        .to_lowercase()
        .replace('ё', "е")
}

pub(crate) fn sort_tracks_by_title(tracks: &mut [crate::domain::Track]) {
    tracks.sort_by_cached_key(|track| (search_text(&track.title), track.id.clone()));
}
