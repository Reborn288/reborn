//! What the name of a torrent or addon source says about it: quality, audio
//! languages, size and seeders.

use crate::cached_regex;

fn has(re: &'static str, text: &str) -> bool {
    cached_regex(re).is_match(text)
}

/// `2160p HDR10 REMUX`; empty when unknown.
pub fn quality(text: &str) -> String {
    let resolution = cached_regex(r"(?i)\b(4320p|8k|4k|2160p|1080p|720p|480p)\b")
        .captures(text)
        .map(|c| match c[1].to_ascii_lowercase().as_str() {
            "4k" => "2160p".to_owned(),
            "8k" => "4320p".to_owned(),
            other => other.to_owned(),
        });
    let mut parts: Vec<String> = resolution.into_iter().collect();
    if has(r"(?i)\b(dv|dolby[ ._-]*vision)\b", text) {
        parts.push("DV".into());
    }
    if has(r"(?i)\bhdr10\+", text) {
        parts.push("HDR10+".into());
    } else if has(r"(?i)\bhdr10\b", text) {
        parts.push("HDR10".into());
    } else if has(r"(?i)\bhdr\b", text) {
        parts.push("HDR".into());
    }
    if has(r"(?i)\bremux\b", text) {
        parts.push("REMUX".into());
    }
    parts.join(" ")
}

/// Lines of the picture (2160, 1080…), 0 when unknown.
pub fn resolution(quality: &str) -> u32 {
    quality
        .split(' ')
        .next()
        .and_then(|r| r.strip_suffix('p'))
        .and_then(|r| r.parse().ok())
        .unwrap_or(0)
}

/// Audio languages the name announces: `cast` (Spain), `lat`, `esp` (Spanish,
/// without saying which), `eng` and `multi`.
pub fn audio(text: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    let castilian = has(
        r"(?i)\b(castellano|castilian|cast)\b|spanish[ ._(-]+spain|\bes[-_]es\b",
        text,
    );
    if castilian {
        found.push("cast");
    }
    if has(r"(?i)\b(latino|latam)\b|\bes[-_](419|mx|ar)\b", text) || text.contains("🇲🇽") {
        found.push("lat");
    }
    if !castilian
        && (has(r"(?i)\b(spanish|español|espanol|spa)\b", text)
            || has(r"\[(?:[A-Z]+-)*ES(?:-[A-Z]+)*\]", text)
            || text.contains("🇪🇸"))
    {
        found.push("esp");
    }
    if has(r"(?i)\b(english|ingles|inglés|eng)\b", text)
        || has(r"\[(?:[A-Z]+-)*EN(?:-[A-Z]+)*\]", text)
        || text.contains("🇬🇧")
        || text.contains("🇺🇸")
    {
        found.push("eng");
    }
    if has(r"(?i)\bmulti", text) {
        found.push("multi");
    }
    found
}

/// Size in bytes, if the text says it.
pub fn size(text: &str) -> Option<u64> {
    let c = cached_regex(r"(?i)\b(\d+(?:[.,]\d+)?)\s*([TGM])i?B\b").captures(text)?;
    let n: f64 = c[1].replace(',', ".").parse().ok()?;
    let unit = match c[2].to_ascii_uppercase().as_str() {
        "T" => 1u64 << 40,
        "G" => 1 << 30,
        _ => 1 << 20,
    };
    Some((n * unit as f64) as u64)
}

pub fn seeders(text: &str) -> u32 {
    cached_regex(r"👤\s*(\d+)")
        .captures(text)
        .and_then(|c| c[1].parse().ok())
        .unwrap_or(0)
}

/// The file name of a video in one of the lines of `text`.
pub fn video_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| has(r"(?i)\.(mkv|mp4|avi|m4v|webm|ts|m2ts)$", line))
        .map(str::to_owned)
}

/// Whether a file name is of this episode (`S01E02`, `1x02`, `Cap.102`).
pub fn is_episode(name: &str, season: u32, episode: u32) -> bool {
    let is = |re: &'static str| {
        cached_regex(re).captures_iter(name).any(|c| {
            let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse().ok());
            n(1) == Some(season) && n(2) == Some(episode)
        })
    };
    is(r"(?i)(?:^|[^a-z0-9])s(\d{1,2})[ ._-]*e(\d{1,4})(?:\D|$)")
        || is(r"(?i)(?:^|\D)(\d{1,2})x(\d{1,4})(?:\D|$)")
        || is(r"(?i)\bcap[ ._]*(\d{1,2})(\d{2})(?:\D|$)")
}

/// Whether a file name says which episode it is.
pub fn says_an_episode(name: &str) -> bool {
    has(
        r"(?i)(?:^|[^a-z0-9])s\d{1,2}[ ._-]*e\d{1,4}(?:\D|$)|(?:^|\D)\d{1,2}x\d{1,4}(?:\D|$)",
        name,
    )
}

/// As [`is_episode`], also for a bare `Dark_102_x.mkv`. Such a number may be
/// anything: only to choose among the files of one torrent.
pub fn may_be_episode(name: &str, season: u32, episode: u32) -> bool {
    is_episode(name, season, episode)
        || name
            .split(|c: char| !c.is_alphanumeric())
            .any(|part| part == format!("{season}{episode:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_quality() {
        assert_eq!(quality("Dune 4K HDR10+ DV Remux"), "2160p DV HDR10+ REMUX");
        assert_eq!(quality("Dune.1080p.WEB"), "1080p");
        assert_eq!(quality("Dune DVDRip"), "");
        assert_eq!(resolution("2160p DV"), 2160);
        assert_eq!(resolution(""), 0);
    }

    #[test]
    fn reads_the_languages() {
        assert_eq!(audio("Dune [Castellano] eng"), ["cast", "eng"]);
        assert_eq!(audio("Dune Latino 🇪🇸"), ["lat", "esp"]);
        assert_eq!(audio("Dune [EN-ES]"), ["esp", "eng"]);
        assert_eq!(audio("Dune MULTi"), ["multi"]);
        assert!(audio("Broadcast.Telegram.2024").is_empty());
        assert!(audio("[HORRIBLES] x").is_empty());
    }

    #[test]
    fn reads_size_seeders_and_file() {
        let text = "Dune\nDune.2021.mkv\n👤 23 💾 1,5 GB ⚙️ X";
        assert_eq!(size(text), Some(3 << 29));
        assert_eq!(seeders(text), 23);
        assert_eq!(video_line(text).as_deref(), Some("Dune.2021.mkv"));
        assert_eq!(size("nada"), None);
    }

    #[test]
    fn recognises_an_episode() {
        assert!(is_episode("Dark.S01E02.mkv", 1, 2));
        assert!(is_episode("Dark 1x02 Mentiras.mkv", 1, 2));
        assert!(!is_episode("Dark.S01E12.mkv", 1, 2));
        assert!(!is_episode("Dark.1920x1080.mkv", 1, 2));
        assert!(is_episode("Dark [HDTV][Cap.102].avi", 1, 2));
        assert!(!is_episode("Dark_102_x.mkv", 1, 2));
        assert!(may_be_episode("Dark_102_x.mkv", 1, 2));
        assert!(!may_be_episode("Dark_110_x.mkv", 1, 2));
    }
}
